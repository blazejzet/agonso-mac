//! The vault on this machine (see [`crate::vault`]).
//!
//! * On a phone: its public vault key (`POST /v1/vault/key`, from the app's
//!   Secure Enclave) goes to the circle with its status; the app sees the
//!   Macs' requests among its approvals and answers them
//!   (`POST /v1/vault/answer` → [`Request::VaultAnswer`]).
//! * On a Mac: `vault put` seals to the phones' keys and writes into the
//!   workshop; `vault get` makes a request with a one-time key, shows it to
//!   the phones that can open the secret (status, push) and hands the answer
//!   to its one caller, once.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use tracing::{info, warn};

use super::Daemon;
use crate::{
    MachineId,
    control::types::{
        SecretApprovalItem, VaultPhoneView, VaultRequestState, VaultRequestView, VaultSecretView,
        VaultView,
    },
    net::{Request, Response, VaultRequestInfo},
    util::{now_secs, read_json, write_json, write_private_atomic},
    vault::{self, OneTimeKey, Sealed, VaultKey},
    vault_recipients::{SignedVaultRecipients, VaultRecipients, same_key},
};

/// How long a request waits for the user.
const REQUEST_TTL_SECS: u64 = 10 * 60;
/// Requests waiting at once on one machine.
const MAX_REQUESTS: usize = 16;
/// Longest single wait of `GET /v1/vault/request/{id}`.
pub const MAX_WAIT_SECS: u64 = 120;
/// Where the controller's list of phones is kept.
const LIST_FILE: &str = "vault_recipients.json";
/// The first version whose phones answer export requests.
const EXPORT_SINCE: (u64, u64, u64) = (0, 6, 23);

/// `a.b.c` (anything after a `-` or `+` ignored), if it parses.
fn version(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v
        .split(['-', '+'])
        .next()?
        .split('.')
        .map(|p| p.parse().ok());
    Some((
        parts.next()??,
        parts.next()??,
        parts.next().flatten().unwrap_or(0),
    ))
}

enum Outcome {
    Value { value: Vec<u8>, by: String },
    Declined { by: String },
}

struct Pending {
    info: VaultRequestInfo,
    key: OneTimeKey,
    outcome: Option<Outcome>,
}

#[derive(Default)]
pub struct VaultRuntime {
    /// This machine's own key (a phone's public key).
    own: std::sync::Mutex<Option<VaultKey>>,
    /// The phones' keys this machine seals to (machine id → key), kept for
    /// offline phones: the controller's list once there is one; before that,
    /// the keys known from earlier versions.
    keys: std::sync::Mutex<BTreeMap<String, VaultKey>>,
    /// The controller's newest list of phones (see [`crate::vault_recipients`]).
    list: std::sync::Mutex<Option<SignedVaultRecipients>>,
    /// Controller: keys the person here declined (machine id, key), not asked
    /// about again until the daemon restarts.
    declined: std::sync::Mutex<HashSet<(String, String)>>,
    /// Controller: a question about a key is on screen.
    asking: AtomicBool,
    requests: std::sync::Mutex<HashMap<String, Pending>>,
    answered: tokio::sync::Notify,
}

impl VaultRuntime {
    pub fn load(home: &std::path::Path) -> Self {
        let own = read_json::<VaultKey>(&home.join("vault_key.json"))
            .ok()
            .flatten()
            .filter(|k| k.validate().is_ok());
        let keys = read_json::<BTreeMap<String, VaultKey>>(&home.join("vault_keys.json"))
            .ok()
            .flatten()
            .unwrap_or_default();
        let list = read_json::<SignedVaultRecipients>(&home.join(LIST_FILE))
            .ok()
            .flatten();
        Self {
            own: std::sync::Mutex::new(own),
            keys: std::sync::Mutex::new(keys),
            list: std::sync::Mutex::new(list),
            ..Default::default()
        }
    }
}

impl Daemon {
    // MARK: Phone side

    pub(super) fn vault_own_key(&self) -> Option<VaultKey> {
        self.vault.own.lock().unwrap().clone()
    }

    /// Set this machine's (a phone's) public vault key, or clear it.
    pub fn set_vault_key(&self, key: Option<VaultKey>) -> Result<()> {
        let path = self.paths.home.join("vault_key.json");
        match &key {
            Some(key) => {
                key.validate()?;
                write_private_atomic(&path, &serde_json::to_vec_pretty(key)?)?;
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
        *self.vault.own.lock().unwrap() = key;
        Ok(())
    }

    /// Requests of the circle's machines this phone may answer.
    pub(super) async fn secret_approvals(&self) -> Vec<SecretApprovalItem> {
        let own = self.vault_own_key().and_then(|k| k.id().ok());
        let peers: Vec<(MachineId, Vec<VaultRequestInfo>)> = self
            .peers
            .read()
            .unwrap()
            .iter()
            .filter(|(id, p)| p.online && self.is_member(id))
            .filter_map(|(id, p)| Some((*id, p.status.as_ref()?.vault_requests.clone())))
            .filter(|(_, r)| !r.is_empty())
            .collect();
        let mut items = Vec::new();
        for (id, requests) in peers {
            let machine = self.machine_view(&id).await;
            for info in requests {
                let can_approve = own
                    .as_ref()
                    .is_some_and(|own| info.sealed.key_ids().contains(own));
                items.push(SecretApprovalItem {
                    machine: machine.clone(),
                    can_approve,
                    info,
                });
            }
        }
        items
    }

    /// Answer a request on `machine` (the phone app has opened and resealed the secret).
    pub async fn vault_answer(
        &self,
        machine: &str,
        id: &str,
        approve: bool,
        sealed: Option<Sealed>,
    ) -> Result<()> {
        let target = self.resolve_machine(machine)?;
        ensure!(
            target != self.id(),
            "requests are answered on another machine"
        );
        ensure!(
            !approve || sealed.is_some(),
            "an approval carries the sealed answer"
        );
        self.check_reachable(&target)?;
        let request = Request::VaultAnswer {
            id: id.to_string(),
            approve,
            sealed,
        };
        let response =
            tokio::time::timeout(Duration::from_secs(20), self.node.request(target, &request))
                .await
                .map_err(|_| anyhow!("{} did not answer in time", self.machine_name(&target)))??;
        response.into_result().map(|_| ())
    }

    // MARK: Mac side

    /// Phones' keys (members only) that secrets are sealed to: the ones on the
    /// controller's signed list. A key a member offers in its status counts
    /// only once the controller has put it there (see
    /// [`crate::vault_recipients`]), so no member can make itself a phone.
    /// Until the controller's first list arrives, the keys this machine knew
    /// before lists existed stay in use.
    pub(super) fn vault_phone_keys(&self) -> BTreeMap<MachineId, VaultKey> {
        let members: HashMap<String, MachineId> = self
            .member_ids()
            .into_iter()
            .map(|id| (id.to_string(), id))
            .collect();
        let list = self.vault_list();
        let mut keys = self.vault.keys.lock().unwrap();
        let before = keys.clone();
        if let Some(list) = list {
            *keys = list
                .recipients
                .keys
                .iter()
                .map(|(id, key)| (id.to_string(), key.clone()))
                .collect();
        }
        keys.retain(|id, _| members.contains_key(id));
        if *keys != before
            && let Err(err) = write_json(&self.paths.home.join("vault_keys.json"), &*keys)
        {
            warn!("vault: saving keys: {err:#}");
        }
        keys.iter()
            .filter_map(|(id, key)| Some((*members.get(id)?, key.clone())))
            .collect()
    }

    /// The controller's list of phones, if it is for this circle.
    pub(super) fn vault_list(&self) -> Option<SignedVaultRecipients> {
        let state = self.circle_state()?;
        self.vault
            .list
            .lock()
            .unwrap()
            .clone()
            .filter(|l| l.verify(&state).is_ok())
    }

    /// Whether the person at the controller's screen confirmed `id` as one of
    /// the circle's phones: it is on the list the controller signed. A machine
    /// calling itself a phone in its status is not enough.
    pub(super) fn is_confirmed_phone(&self, id: &MachineId) -> bool {
        self.is_member(id)
            && self
                .vault_list()
                .is_some_and(|l| l.recipients.keys.contains_key(id))
    }

    /// Take a newer list of phones from a peer's status.
    pub(super) fn adopt_vault_list(&self, other: &SignedVaultRecipients) {
        let Some(state) = self.circle_state() else {
            return;
        };
        {
            let mut current = self.vault.list.lock().unwrap();
            if !SignedVaultRecipients::newer(current.as_ref(), other, &state) {
                return;
            }
            *current = Some(other.clone());
        }
        if let Err(err) = write_json(&self.paths.home.join(LIST_FILE), other) {
            warn!("vault: saving the list of phones: {err:#}");
        }
        info!(
            "vault: the controller's list of phones (#{}) names {}",
            other.recipients.seq,
            other.recipients.keys.len()
        );
    }

    /// Controller: sign `keys` as the circle's phones and keep the list.
    fn vault_sign_list(&self, keys: BTreeMap<MachineId, VaultKey>) -> Result<()> {
        let state = self.circle_state().context("not in a circle")?;
        ensure!(
            state.controller == self.id(),
            "only the controller names the phones"
        );
        let seq = self
            .vault
            .list
            .lock()
            .unwrap()
            .as_ref()
            .map(|l| l.recipients.seq)
            .unwrap_or(0)
            + 1;
        let signed = SignedVaultRecipients::sign(
            &self.key,
            VaultRecipients {
                circle_id: state.circle_id,
                seq,
                ts: now_secs(),
                keys,
            },
        )?;
        write_json(&self.paths.home.join(LIST_FILE), &signed)?;
        *self.vault.list.lock().unwrap() = Some(signed);
        self.gossip_wake.notify_waiters();
        Ok(())
    }

    /// Controller, after a peer's status: start the list from the keys known
    /// so far, and ask the person here about a key not on it yet.
    pub(super) fn vault_review(self: &Arc<Self>) {
        let Some(state) = self.circle_state() else {
            return;
        };
        if state.controller != self.id() {
            return;
        }
        if self.vault_list().is_none() {
            // The keys this machine already sealed to (earlier versions took
            // them from statuses) become the first list, without asking.
            let keys: BTreeMap<MachineId, VaultKey> = self
                .vault
                .keys
                .lock()
                .unwrap()
                .iter()
                .filter_map(|(id, key)| Some((id.parse().ok()?, key.clone())))
                .filter(|(id, _)| state.is_member(id))
                .collect();
            if let Err(err) = self.vault_sign_list(keys) {
                warn!("vault: starting the list of phones: {err:#}");
                return;
            }
        }
        let list = self.vault_list();
        let declined = self.vault.declined.lock().unwrap().clone();
        let offered = self
            .peers
            .read()
            .unwrap()
            .iter()
            .filter(|(id, _)| state.is_member(id) && **id != self.id())
            .filter_map(|(id, p)| {
                let status = p.status.as_ref()?;
                Some((*id, status.vault_key.clone()?, status.device_kind.clone()))
            })
            .find(|(id, key, _)| {
                !list.as_ref().is_some_and(|l| l.allows(id, key))
                    && !declined.contains(&(id.to_string(), key.public_key.clone()))
            });
        let Some((peer, key, kind)) = offered else {
            return;
        };
        if self.vault.asking.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            if let Err(err) = me.vault_ask_recipient(peer, key, kind).await {
                warn!("vault: {err:#}");
            }
            me.vault.asking.store(false, Ordering::SeqCst);
        });
    }

    /// Controller: ask the person here whether `peer` may open secrets with
    /// `key`, and put it on the list if so.
    async fn vault_ask_recipient(
        &self,
        peer: MachineId,
        key: VaultKey,
        kind: String,
    ) -> Result<()> {
        let name = self.machine_name(&peer);
        let replaces = self
            .vault_list()
            .is_some_and(|l| l.recipients.keys.contains_key(&peer));
        let answer = self
            .confirm_on_screen(
                &format!("Is \"{name}\" your phone?"),
                &format!(
                    "\"{name}\" ({}) offers {} vault key ({}). Secrets stored from now on are \
                     sealed to it as well, so whoever holds it can read them, and it may type \
                     into agent sessions on machines that accept them from others. Allow only if \
                     this is your phone and you just added it or set it up again.",
                    if kind == "mobile" {
                        "a phone"
                    } else {
                        "not a phone"
                    },
                    if replaces { "a new" } else { "a" },
                    key.id().unwrap_or_default(),
                ),
            )
            .await;
        if let Err(err) = answer {
            self.vault
                .declined
                .lock()
                .unwrap()
                .insert((peer.to_string(), key.public_key.clone()));
            bail!("{name}'s vault key was not added: {err:#}");
        }
        let mut keys = self
            .vault_list()
            .map(|l| l.recipients.keys)
            .unwrap_or_default();
        if same_key(keys.get(&peer), &key) {
            return Ok(());
        }
        keys.insert(peer, key);
        self.vault_sign_list(keys)?;
        info!("vault: {name} may open secrets from now on");
        Ok(())
    }

    /// The vault is part of the paid plans (official edition). `Err` says why not.
    pub(super) fn vault_allowed(&self) -> Result<()> {
        if !crate::edition::RELAY_PLANS {
            return Ok(()); // no plans in this edition
        }
        let status = self.usage_status();
        let Some(status) = status else {
            bail!(
                "the vault comes with a paid plan, and this circle's plan is not known yet: try again in a minute"
            );
        };
        let plan = &status.plan;
        let paid = !matches!(plan.id.as_str(), "" | "free")
            && plan.expires_at.is_none_or(|t| t > now_secs());
        ensure!(
            paid,
            "the vault comes with a paid plan (this circle is on {}): upgrade in the Agonso iPhone app",
            crate::usage::plan_name(&status)
        );
        Ok(())
    }

    /// The workshop folder the vault lives in. Listing and exporting what is
    /// there stay open without a plan (the user's own data); storing secrets
    /// and handing them to agents need [`Self::vault_allowed`].
    fn vault_dir(&self) -> Result<std::path::PathBuf> {
        let config = self.config();
        ensure!(
            config.workshop_enabled,
            "the vault lives in the workshop, which is off on this machine"
        );
        Ok(config.workshop_dir.clone())
    }

    /// Seal `plain` to every phone's key and keep it in the workshop as `name`.
    pub fn vault_put(
        &self,
        name: &str,
        plain: &[u8],
        note: Option<String>,
    ) -> Result<VaultSecretView> {
        vault::check_name(name)?;
        self.vault_allowed()?;
        let dir = self.vault_dir()?;
        let recipients: Vec<_> = self
            .vault_phone_keys()
            .into_iter()
            .filter_map(|(id, key)| Some((key.parse().ok()?, Some(id.to_string()))))
            .collect();
        let mut sealed = vault::seal(name, plain, &recipients)?;
        sealed.created_by = Some(self.id().to_string());
        sealed.note = note
            .map(|n| crate::net::sanitize::clean_line(&n, 200))
            .filter(|n| !n.is_empty());
        let path = vault::path(&dir, name)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_json(&path, &sealed)?;
        info!(
            "vault: sealed \"{name}\" for {} phone(s)",
            sealed.recipients.len()
        );
        Ok(self.secret_view(&sealed))
    }

    fn secret_view(&self, sealed: &Sealed) -> VaultSecretView {
        let names = |s: &Sealed| -> Vec<String> {
            s.recipients
                .iter()
                .map(|r| {
                    match r
                        .machine
                        .as_deref()
                        .and_then(|m| m.parse::<MachineId>().ok())
                    {
                        Some(id) => self.machine_name(&id),
                        None => r.key_id.clone(),
                    }
                })
                .collect()
        };
        VaultSecretView {
            name: sealed.name.clone(),
            note: sealed.note.clone(),
            created_at: sealed.created_at,
            created_by: sealed
                .created_by
                .as_deref()
                .and_then(|m| m.parse::<MachineId>().ok())
                .map(|id| self.machine_name(&id)),
            readable_by: names(sealed),
        }
    }

    pub async fn vault_view(&self) -> VaultView {
        let phones = self
            .vault_phone_keys()
            .into_iter()
            .map(|(id, key)| VaultPhoneView {
                machine: id.to_string(),
                name: self.machine_name(&id),
                key_id: key.id().unwrap_or_default(),
                exports: self.phone_exports(&id),
            })
            .collect();
        let secrets = match self.vault_dir() {
            Ok(dir) => vault::list(&dir)
                .iter()
                .map(|s| self.secret_view(s))
                .collect(),
            Err(_) => Vec::new(),
        };
        self.vault_sweep();
        let requests = self
            .vault
            .requests
            .lock()
            .unwrap()
            .values()
            .map(|p| VaultRequestView {
                id: p.info.id.clone(),
                export: p.info.is_export(),
                name: p.info.name.clone(),
                reason: p.info.reason.clone(),
                agent: p.info.agent.clone(),
                created_at: p.info.created_at,
                expires_at: p.info.expires_at,
                state: match p.outcome {
                    None => "waiting",
                    Some(Outcome::Value { .. }) => "answered",
                    Some(Outcome::Declined { .. }) => "declined",
                }
                .into(),
            })
            .collect();
        VaultView {
            unavailable: self.vault_allowed().err().map(|e| e.to_string()),
            own_key_id: self.vault_own_key().and_then(|k| k.id().ok()),
            phones,
            secrets,
            requests,
        }
    }

    /// Ask the phones for the secret `name`; returns the request to wait on.
    pub fn vault_request(
        &self,
        name: &str,
        reason: &str,
        agent: Option<String>,
    ) -> Result<VaultRequestState> {
        self.vault_allowed()?;
        let sealed = vault::read(&self.vault_dir()?, name)?;
        let reason = crate::net::sanitize::clean_line(reason, 300);
        ensure!(
            !reason.is_empty(),
            "say why the secret is needed (the user reads it before approving)"
        );
        let phones = self.vault_phone_keys();
        let ids = sealed.key_ids();
        ensure!(
            phones
                .values()
                .any(|k| k.id().is_ok_and(|id| ids.contains(&id))),
            "no phone of the circle can open \"{name}\" (sealed for keys that are gone)"
        );
        let agent = agent.map(|a| crate::net::sanitize::clean_line(&a, 40));
        info!(
            "vault: {} asks for \"{name}\"",
            agent.as_deref().unwrap_or("someone")
        );
        self.vault_enqueue(name, reason, agent, sealed, Vec::new())
    }

    /// Ask the phones for every secret at once, to export them; returns the
    /// request to wait on. Its answer (`value`) is a [`vault::Export`] as JSON.
    pub fn vault_export(&self) -> Result<VaultRequestState> {
        let bundle = vault::list(&self.vault_dir()?);
        ensure!(!bundle.is_empty(), "the vault is empty");
        ensure!(
            bundle.len() <= vault::MAX_EXPORT,
            "the vault holds more than {} secrets, more than one export carries",
            vault::MAX_EXPORT
        );
        let phones = self.vault_phone_keys();
        ensure!(
            phones.keys().any(|id| self.phone_exports(id)),
            "no phone of the circle can export yet: update Agonso on your iPhone"
        );
        let recipients: Vec<_> = phones
            .iter()
            .filter_map(|(id, key)| Some((key.parse().ok()?, Some(id.to_string()))))
            .collect();
        // The phones open `bundle`; `sealed` only says who may answer.
        let marker = vault::seal(vault::EXPORT_NAME, b"export", &recipients)?;
        let reason = format!(
            "Export every secret ({}) to {}",
            bundle.len(),
            self.machine_name(&self.id())
        );
        info!("vault: export of {} secret(s) asked", bundle.len());
        self.vault_enqueue(vault::EXPORT_NAME, reason, None, marker, bundle)
    }

    /// Whether `phone` answers export requests (by the version it reports).
    fn phone_exports(&self, phone: &MachineId) -> bool {
        self.peers
            .read()
            .unwrap()
            .get(phone)
            .and_then(|p| version(&p.status.as_ref()?.version))
            .is_some_and(|v| v >= EXPORT_SINCE)
    }

    fn vault_enqueue(
        &self,
        name: &str,
        reason: String,
        agent: Option<String>,
        sealed: Sealed,
        bundle: Vec<Sealed>,
    ) -> Result<VaultRequestState> {
        self.vault_sweep();
        let mut requests = self.vault.requests.lock().unwrap();
        ensure!(
            requests.len() < MAX_REQUESTS,
            "too many secret requests wait already"
        );
        let key = OneTimeKey::new();
        let now = now_secs();
        let info = VaultRequestInfo {
            id: hex::encode(rand::random::<[u8; 12]>()),
            name: name.to_string(),
            reason,
            agent,
            created_at: now,
            expires_at: now + REQUEST_TTL_SECS,
            reply_key: key.public(),
            sealed,
            bundle,
        };
        let state = VaultRequestState::waiting(&info);
        requests.insert(
            info.id.clone(),
            Pending {
                info,
                key,
                outcome: None,
            },
        );
        drop(requests);
        self.gossip_wake.notify_waiters();
        Ok(state)
    }

    /// Wait up to `wait` seconds for the answer to request `id`. A value is
    /// given out once: the request is gone afterwards.
    pub async fn vault_wait(&self, id: &str, wait: u64) -> Result<VaultRequestState> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(wait.min(MAX_WAIT_SECS));
        loop {
            let notified = self.vault.answered.notified();
            self.vault_sweep();
            {
                let mut requests = self.vault.requests.lock().unwrap();
                let pending = requests.get(id).ok_or_else(|| {
                    anyhow!("no such request (expired, or its answer was already taken)")
                })?;
                if pending.outcome.is_some() {
                    let pending = requests.remove(id).expect("present");
                    return Ok(match pending.outcome.expect("some") {
                        Outcome::Value { value, by } => {
                            VaultRequestState::answered(&pending.info, value, by)
                        }
                        Outcome::Declined { by } => VaultRequestState::declined(&pending.info, by),
                    });
                }
                if tokio::time::Instant::now() >= deadline {
                    return Ok(VaultRequestState::waiting(&pending.info));
                }
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep_until(deadline) => {}
            }
        }
    }

    fn vault_sweep(&self) {
        let now = now_secs();
        self.vault
            .requests
            .lock()
            .unwrap()
            .retain(|_, p| p.info.expires_at > now);
    }

    /// Requests `peer` can open (for its status).
    pub(super) fn vault_requests_for(&self, peer: &MachineId) -> Vec<VaultRequestInfo> {
        let Some(key) = self.vault_phone_keys().get(peer).and_then(|k| k.id().ok()) else {
            return Vec::new();
        };
        let now = now_secs();
        self.vault
            .requests
            .lock()
            .unwrap()
            .values()
            .filter(|p| {
                p.outcome.is_none()
                    && p.info.expires_at > now
                    && p.info.sealed.key_ids().contains(&key)
            })
            .map(|p| p.info.clone())
            .collect()
    }

    /// Waiting requests and the phones that can answer each (for pushes).
    pub(super) fn vault_waiting(&self) -> Vec<(VaultRequestInfo, Vec<MachineId>)> {
        let phones = self.vault_phone_keys();
        let now = now_secs();
        self.vault
            .requests
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.outcome.is_none() && p.info.expires_at > now)
            .map(|p| {
                let ids = p.info.sealed.key_ids();
                let who = phones
                    .iter()
                    .filter(|(_, k)| k.id().is_ok_and(|id| ids.contains(&id)))
                    .map(|(id, _)| *id)
                    .collect();
                (p.info.clone(), who)
            })
            .collect()
    }

    /// A phone's answer to one of this machine's requests.
    pub(super) fn serve_vault_answer(
        &self,
        peer: MachineId,
        id: &str,
        approve: bool,
        sealed: Option<Sealed>,
    ) -> Response {
        match self.take_vault_answer(peer, id, approve, sealed) {
            Ok(()) => Response::Ok,
            Err(err) => Response::error(err),
        }
    }

    fn take_vault_answer(
        &self,
        peer: MachineId,
        id: &str,
        approve: bool,
        sealed: Option<Sealed>,
    ) -> Result<()> {
        ensure!(self.is_member(&peer), "not a member");
        let key_id = self
            .vault_phone_keys()
            .get(&peer)
            .and_then(|k| k.id().ok())
            .context("this machine has no vault key")?;
        let by = self.machine_name(&peer);
        let mut requests = self.vault.requests.lock().unwrap();
        let pending = requests
            .get_mut(id)
            .context("no such request (it may have expired)")?;
        ensure!(
            pending.outcome.is_none(),
            "the request was already answered"
        );
        ensure!(pending.info.expires_at > now_secs(), "the request expired");
        ensure!(
            pending.info.sealed.key_ids().contains(&key_id),
            "{by} cannot open this secret"
        );
        if !approve {
            info!("vault: {by} declined request {id}");
            pending.outcome = Some(Outcome::Declined { by });
        } else {
            let sealed = sealed.context("no answer")?;
            if sealed.name != pending.info.id {
                bail!("the answer belongs to another request");
            }
            let mut value = pending.key.open(&sealed)?;
            if pending.info.is_export() {
                // Checked here, so the caller gets a well-formed export or nothing.
                let asked: Vec<String> =
                    pending.info.bundle.iter().map(|s| s.name.clone()).collect();
                value = serde_json::to_vec(&vault::Export::parse(&value, &asked)?)?;
            }
            info!("vault: {by} approved request {id}");
            pending.outcome = Some(Outcome::Value { value, by });
        }
        drop(requests);
        self.vault.answered.notify_waiters();
        Ok(())
    }
}
