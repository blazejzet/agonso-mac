//! Push notifications to the circle's phones (see [`crate::push`]).
//!
//! On a phone: the app hands its APNs token to the daemon
//! (`POST /v1/push/device`), which keeps it in `push_device.json` and sends
//! it to the circle's members with its status.
//!
//! On a Mac: [`Daemon::push_loop`] looks every few seconds at what waits for
//! the user here, and pushes each new item once to the phones that should
//! hear about it.

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use super::Daemon;
use crate::{
    MachineId,
    agents::activity::ActivityState,
    board::{NoteKind, NoteState},
    control::types::{PushPhoneView, PushView},
    push::{self, Audience, Client, PushState, PushTarget, WaitingItem},
    util::{now_secs, read_json, write_private_atomic},
};

/// How often a Mac looks for new waiting items.
const EVERY: Duration = Duration::from_secs(3);

/// Push state of this machine.
#[derive(Default)]
pub struct PushRuntime {
    /// This machine's own target (phones).
    device: std::sync::Mutex<Option<PushTarget>>,
    /// Registrations with the push service (Macs).
    state: tokio::sync::Mutex<Option<PushState>>,
}

impl PushRuntime {
    pub fn load(home: &std::path::Path) -> Self {
        let device = read_json::<PushTarget>(&home.join("push_device.json"))
            .ok()
            .flatten()
            .filter(|t| t.validate().is_ok());
        Self {
            device: std::sync::Mutex::new(device),
            state: tokio::sync::Mutex::new(None),
        }
    }
}

impl Daemon {
    /// Where this machine (a phone) receives pushes, if it told us.
    pub(super) fn push_device(&self) -> Option<PushTarget> {
        self.push.device.lock().unwrap().clone()
    }

    /// Set or clear where this machine receives pushes (the phone app calls it).
    pub fn set_push_device(&self, target: Option<PushTarget>) -> Result<()> {
        let path = self.paths.home.join("push_device.json");
        match &target {
            Some(target) => {
                target.validate()?;
                write_private_atomic(&path, &serde_json::to_vec_pretty(target)?)?;
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
        let changed = {
            let mut device = self.push.device.lock().unwrap();
            let changed = *device != target;
            *device = target;
            changed
        };
        if changed {
            info!(
                "push: this device's push address {}",
                if self.push_device().is_some() {
                    "set"
                } else {
                    "cleared"
                }
            );
        }
        Ok(())
    }

    /// The push service this machine sends through, if any.
    fn push_url(&self) -> Option<String> {
        let config = self.config();
        config
            .push_url
            .clone()
            .filter(|u| !u.trim().is_empty())
            .or_else(|| crate::edition::DEFAULT_PUSH_URL.map(str::to_string))
    }

    fn sends_pushes(&self) -> bool {
        cfg!(not(any(target_os = "ios", target_os = "tvos")))
            && self.config().push_notifications
            && self.push_url().is_some()
    }

    pub async fn push_view(&self) -> PushView {
        let mut guard = self.push.state.lock().await;
        let state = guard.get_or_insert_with(|| PushState::load(&self.paths.home));
        let members: HashMap<String, MachineId> = self
            .member_ids()
            .into_iter()
            .map(|id| (id.to_string(), id))
            .collect();
        let phones = state
            .phones
            .iter()
            .filter_map(|(id, phone)| {
                let machine = members.get(id)?;
                Some(PushPhoneView {
                    machine: id.clone(),
                    name: self.machine_name(machine),
                    app: phone.target.app.clone(),
                    state: if phone.invalid {
                        "invalid"
                    } else if phone.subscription.is_some() {
                        "subscribed"
                    } else {
                        "pending"
                    }
                    .into(),
                    approvals: self.accepts_approvals_from(machine),
                })
            })
            .collect();
        PushView {
            sends: self.sends_pushes(),
            url: self.push_url(),
            device: self.push_device(),
            phones,
            last_error: state.last_error.clone(),
            last_error_at: state.last_error_at,
            last_sent_at: state.last_sent_at,
        }
    }

    /// Send a test notification to every phone now.
    pub async fn push_test(&self) -> Result<usize> {
        if !self.sends_pushes() {
            bail!(
                "this machine does not send push notifications (push_notifications is off or there is no push service)"
            );
        }
        let item = WaitingItem {
            key: format!("test:{}", now_secs()),
            audience: Audience::Everyone,
            kind: "test",
            title: format!("Agonso on {}", self.config().machine_name),
            body: "Push notifications work. You'll hear here when something waits for you.".into(),
            session: None,
            external: None,
            ttl_secs: 600,
        };
        let client = Client::new(&self.push_url().unwrap_or_default())?;
        let mut guard = self.push.state.lock().await;
        let state = guard.get_or_insert_with(|| PushState::load(&self.paths.home));
        self.push_sync_phones(state, &client).await?;
        let sent = self.push_send(state, &client, &item).await?;
        state.save(&self.paths.home)?;
        if sent == 0 {
            bail!("no phone of the circle has turned on notifications in Agonso yet");
        }
        Ok(sent)
    }

    pub(super) async fn push_loop(self: Arc<Self>) {
        if cfg!(any(target_os = "ios", target_os = "tvos")) {
            return;
        }
        let mut last_saved = String::new();
        loop {
            tokio::time::sleep(EVERY).await;
            if !self.sends_pushes() {
                continue;
            }
            let Some(url) = self.push_url() else { continue };
            let client = match Client::new(&url) {
                Ok(client) => client,
                Err(err) => {
                    warn!("push: {err:#}");
                    continue;
                }
            };
            let items = self.waiting_items().await;
            let mut guard = self.push.state.lock().await;
            let state = guard.get_or_insert_with(|| PushState::load(&self.paths.home));
            if let Err(err) = self.push_round(state, &client, &items).await {
                warn!("push: {err:#}");
                state.record_error(&err);
            }
            let now = serde_json::to_string(&*state).unwrap_or_default();
            if now != last_saved {
                if let Err(err) = state.save(&self.paths.home) {
                    warn!("push: saving state: {err:#}");
                }
                last_saved = now;
            }
        }
    }

    async fn push_round(
        &self,
        state: &mut PushState,
        client: &Client,
        items: &[WaitingItem],
    ) -> Result<()> {
        let now = now_secs();
        if state.in_backoff(now) {
            // Keep what was pushed marked as such; send nothing yet.
            for item in items {
                if let Some(seen) = state.pushed.get_mut(&item.key) {
                    *seen = now;
                }
            }
            return Ok(());
        }
        self.push_sync_phones(state, client).await?;
        let fresh: Vec<WaitingItem> = state.fresh(items, now).into_iter().cloned().collect();
        for item in fresh {
            if let Err(err) = self.push_send(state, client, &item).await {
                // Try this one again after the pause.
                state.pushed.remove(&item.key);
                return Err(err);
            }
        }
        Ok(())
    }

    /// Learn the phones' current targets from their statuses, forget
    /// machines that left, and add phones to the push service.
    async fn push_sync_phones(&self, state: &mut PushState, client: &Client) -> Result<()> {
        let members: HashMap<String, MachineId> = self
            .member_ids()
            .into_iter()
            .map(|id| (id.to_string(), id))
            .collect();
        // A phone online now says where it receives pushes, or that it
        // doesn't any more; an offline one keeps the address it last gave.
        let (seen, turned_off): (Vec<(String, PushTarget)>, Vec<String>) = {
            let peers = self.peers.read().unwrap();
            let mut seen = Vec::new();
            let mut off = Vec::new();
            for (id, view) in peers
                .iter()
                .filter(|(id, _)| members.contains_key(&id.to_string()))
            {
                match view.status.as_ref().map(|s| s.push.clone()) {
                    Some(Some(target)) => seen.push((id.to_string(), target)),
                    Some(None) if view.online => off.push(id.to_string()),
                    _ => {}
                }
            }
            (seen, off)
        };
        for (phone, target) in &seen {
            let old = state.phones.get(phone).cloned();
            if state.see_phone(phone, target)
                && let Some(old) = old
                && let (Some(subscription), Some(instance)) =
                    (old.subscription, state.instances.get(&old.target.app))
            {
                // A new token or app: the old address goes.
                let _ = client.unsubscribe(instance, &subscription).await;
                if let Some(entry) = state.phones.get_mut(phone) {
                    entry.subscription = None;
                }
            }
        }
        let gone: Vec<String> = state
            .phones
            .keys()
            .filter(|id| !members.contains_key(*id) || turned_off.contains(id))
            .cloned()
            .collect();
        for phone in gone {
            if let Some(old) = state.phones.remove(&phone)
                && let (Some(subscription), Some(instance)) =
                    (old.subscription, state.instances.get(&old.target.app))
            {
                let _ = client.unsubscribe(instance, &subscription).await;
            }
        }

        let pending: Vec<(String, PushTarget)> = state
            .phones
            .iter()
            .filter(|(_, p)| {
                !p.invalid && (p.subscription.is_none() || p.url.as_deref() != Some(client.base()))
            })
            .map(|(id, p)| (id.clone(), p.target.clone()))
            .collect();
        for (phone, target) in pending {
            let instance = self.push_instance(state, client, &target.app).await?;
            let subscription = match client.subscribe(&instance, &phone, &target).await {
                Ok(subscription) => subscription,
                Err(err) => {
                    if format!("{err:#}").contains("401") {
                        // The service no longer knows this machine: register again.
                        state.instances.remove(&target.app);
                    }
                    return Err(err).context("adding a phone to the push service");
                }
            };
            info!(
                "push: {} added to {}",
                self.machine_name(&members[&phone]),
                client.base()
            );
            if let Some(entry) = state.phones.get_mut(&phone) {
                entry.subscription = Some(subscription);
                entry.url = Some(client.base().to_string());
            }
        }
        Ok(())
    }

    /// This machine's instance of `app` at the push service, registered on first use.
    async fn push_instance(
        &self,
        state: &mut PushState,
        client: &Client,
        app: &str,
    ) -> Result<push::Instance> {
        if let Some(instance) = state.instances.get(app)
            && instance.url == client.base()
        {
            return Ok(instance.clone());
        }
        let short = self.id().fmt_short().to_string();
        let instance = client.register(app, &short).await?;
        info!(
            "push: registered with {} as {} (app {app})",
            client.base(),
            instance.id
        );
        state.instances.insert(app.to_string(), instance.clone());
        // Saved at once: the secret is shown only once.
        state.save(&self.paths.home)?;
        Ok(instance)
    }

    /// Send `item` to the phones that should hear about it; returns how many.
    async fn push_send(
        &self,
        state: &mut PushState,
        client: &Client,
        item: &WaitingItem,
    ) -> Result<usize> {
        let members: HashMap<String, MachineId> = self
            .member_ids()
            .into_iter()
            .map(|id| (id.to_string(), id))
            .collect();
        let mut by_app: HashMap<String, Vec<String>> = HashMap::new();
        for (id, phone) in &state.phones {
            let Some(machine) = members.get(id) else {
                continue;
            };
            if phone.invalid || phone.subscription.is_none() {
                continue;
            }
            match &item.audience {
                Audience::Everyone => {}
                Audience::Approvers if self.accepts_approvals_from(machine) => {}
                Audience::Only(phones) if phones.contains(id) => {}
                _ => continue,
            }
            by_app
                .entry(phone.target.app.clone())
                .or_default()
                .push(id.clone());
        }
        let me = self.id().to_string();
        let mut sent = 0;
        for (app, phones) in by_app {
            let Some(instance) = state.instances.get(&app).cloned() else {
                continue;
            };
            let idempotency = push::collapse_id(&me, &format!("{}@{}", item.key, now_secs() / 60));
            let invalid = client
                .send(&instance, &me, &phones, item, &idempotency)
                .await?;
            sent += phones.len() - invalid.len().min(phones.len());
            for phone in invalid {
                if let Some(entry) = state.phones.get_mut(&phone) {
                    warn!("push: the push service dropped the address of {}", phone);
                    entry.invalid = true;
                    entry.subscription = None;
                }
            }
        }
        if sent > 0 {
            state.last_sent_at = Some(now_secs());
            state.last_error = None;
            state.last_error_at = None;
        }
        Ok(sent)
    }

    /// What waits for the user on this machine now.
    async fn waiting_items(&self) -> Vec<WaitingItem> {
        let config = self.config();
        let machine = config.machine_name.clone();
        let mut items = Vec::new();
        if config.agents_enabled {
            for session in self
                .activity_local()
                .await
                .sessions
                .into_iter()
                .filter(|s| s.state == ActivityState::Waiting)
            {
                let agent = push::agent_name(&session.agent);
                let place = if session.project.is_empty() {
                    machine.clone()
                } else {
                    format!("{} on {machine}", session.project)
                };
                items.push(WaitingItem {
                    key: format!("wait:{}", session.id),
                    audience: Audience::Everyone,
                    kind: "session",
                    title: format!("{agent} needs you"),
                    body: format!("Waiting for your answer in {place}."),
                    session: session.id.strip_prefix("agonso:").map(str::to_string),
                    external: (!session.id.starts_with("agonso:")).then(|| session.id.clone()),
                    ttl_secs: 3600,
                });
            }
        }
        if config.workshop_enabled {
            for approval in self.pending_approvals() {
                items.push(WaitingItem {
                    key: format!("appr:{}@{}", approval.path, approval.version),
                    audience: Audience::Approvers,
                    kind: "approval",
                    title: format!("Approval needed on {machine}"),
                    body: format!(
                        "A workshop script from {} waits for your approval.",
                        self.machine_name(&approval.author)
                    ),
                    session: None,
                    external: None,
                    ttl_secs: 24 * 3600,
                });
            }
        }
        for note in self
            .board
            .list(0, None)
            .into_iter()
            .filter(|n| n.state == NoteState::Asking)
        {
            let what = match note.kind {
                NoteKind::Question => "A question",
                _ => "A task",
            };
            items.push(WaitingItem {
                key: format!("note:{}", note.id),
                audience: Audience::Approvers,
                kind: "note",
                title: format!(
                    "{} asks the agent on {machine}",
                    self.machine_name(&note.author)
                ),
                body: format!("{what} waits for your yes."),
                session: None,
                external: None,
                ttl_secs: 24 * 3600,
            });
        }
        for (request, phones) in self.vault_waiting() {
            let agent = request
                .agent
                .as_deref()
                .map(push::agent_name)
                .unwrap_or_else(|| "An agent".into());
            items.push(WaitingItem {
                key: format!("vault:{}", request.id),
                audience: Audience::Only(phones.iter().map(|p| p.to_string()).collect()),
                kind: "secret",
                title: if request.is_export() {
                    format!("{machine} asks to export every secret")
                } else {
                    format!("{agent} on {machine} asks for a secret")
                },
                body: if request.is_export() {
                    "Open Agonso to share them all with it once, or to say no.".into()
                } else {
                    "Open Agonso to see which one and why, and to share it or say no.".into()
                },
                session: None,
                external: None,
                ttl_secs: request.expires_at.saturating_sub(now_secs()).max(60),
            });
        }
        items
    }
}
