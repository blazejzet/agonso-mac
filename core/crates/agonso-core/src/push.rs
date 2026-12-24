//! Push notifications to the circle's phones when something waits for the user.
//!
//! A phone tells the circle where it can be reached: its APNs device token
//! and which push app it belongs to ([`PushTarget`], part of its
//! [`crate::net::PeerStatus`]). Every Mac then reports **its own** waiting
//! items (an agent session asking for an answer, a workshop file or a board
//! note waiting for approval) through the push service, so each item comes
//! from exactly one machine and nothing is sent twice.
//!
//! The push service is Simplito Notify (the official edition's server is
//! [`crate::edition::DEFAULT_PUSH_URL`]): it holds the Apple key,
//! so Macs never need one. Each Mac registers itself as an *instance* of the
//! push app once (per app: `agonso` for App Store and TestFlight builds,
//! `agonso-dev` for debug builds, which get sandbox tokens), keeps the secret
//! in `push.json`, adds each phone as a *subscription* (user reference = the
//! phone's machine id) and sends notifications to it.
//!
//! What a push says: the agent's and the machine's names and the kind of
//! thing that waits, never prompts, messages, file names or note text
//! (the same rule as [`crate::agents::activity`]). Details come from the
//! circle, end to end, when the user opens the app.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::util::{now_secs, read_json, write_private_atomic};

/// Push apps a phone may name (the push service's app ids).
pub const APPS: &[&str] = &["agonso", "agonso-dev"];

/// An item stays "already pushed" this long after it was last seen, so a
/// state that flickers (a prompt redrawn) is not pushed twice.
const FORGET_AFTER_SECS: u64 = 60;
/// After a failed call to the push service, wait this long before sending again.
pub const BACKOFF_SECS: u64 = 60;

/// Where a phone receives pushes. Sent by the phone in its status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTarget {
    /// Push app id ([`APPS`]).
    pub app: String,
    /// APNs device token, hex.
    pub token: String,
}

impl PushTarget {
    /// Check a target set locally or received from another machine.
    pub fn validate(&self) -> Result<()> {
        if !APPS.contains(&self.app.as_str()) {
            bail!("unknown push app \"{}\"", self.app);
        }
        if !(32..=512).contains(&self.token.len())
            || !self.token.chars().all(|c| c.is_ascii_hexdigit())
        {
            bail!("push token must be 32 to 512 hex characters");
        }
        Ok(())
    }

    /// Short fingerprint of the token, for state and logs.
    pub fn fingerprint(&self) -> String {
        let digest = Sha256::digest(format!("{}:{}", self.app, self.token.to_ascii_lowercase()));
        hex::encode(&digest[..8])
    }
}

/// Who should hear about an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Audience {
    /// Every phone of the circle.
    Everyone,
    /// Phones that may approve on this machine.
    Approvers,
    /// These phones (machine ids), e.g. those that can open a secret.
    Only(Vec<String>),
}

/// Something on this machine that waits for the user.
#[derive(Debug, Clone, PartialEq)]
pub struct WaitingItem {
    /// Stable id on this machine (`wait:…`, `appr:…`, `note:…`).
    pub key: String,
    pub audience: Audience,
    /// `session`, `approval`, `note` or `secret`: what the app opens when tapped.
    pub kind: &'static str,
    pub title: String,
    pub body: String,
    /// The session to open, for `session` items started by Agonso.
    pub session: Option<String>,
    /// The session outside Agonso to open, as `<agent>:<conversation>`.
    pub external: Option<String>,
    /// How long the push service may keep trying to deliver it.
    pub ttl_secs: u64,
}

/// `push.json`: this machine's registrations with the push service.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PushState {
    /// Push app id → this machine's instance there.
    pub instances: BTreeMap<String, Instance>,
    /// Phone (machine id) → where it was last seen to receive pushes.
    pub phones: BTreeMap<String, Phone>,
    /// Item key → last time it was seen (unix seconds); pushed already.
    pub pushed: BTreeMap<String, u64>,
    /// The first round only records what waits already.
    pub seeded: bool,
    pub last_error: Option<String>,
    pub last_error_at: Option<u64>,
    pub last_sent_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instance {
    /// Push service base URL the instance belongs to.
    pub url: String,
    pub id: String,
    pub secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Phone {
    pub target: PushTarget,
    /// The push service's subscription id, once added.
    #[serde(default)]
    pub subscription: Option<String>,
    /// Push service URL the subscription was made at.
    #[serde(default)]
    pub url: Option<String>,
    /// The push service said the token no longer works; wait for a new one.
    #[serde(default)]
    pub invalid: bool,
}

impl PushState {
    pub fn path(home: &Path) -> PathBuf {
        home.join("push.json")
    }

    pub fn load(home: &Path) -> Self {
        read_json(&Self::path(home))
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    /// Saved readable by the owner only: it holds instance secrets.
    pub fn save(&self, home: &Path) -> Result<()> {
        write_private_atomic(&Self::path(home), &serde_json::to_vec_pretty(self)?)
    }

    /// Remember where `phone` receives pushes. Returns whether anything changed.
    pub fn see_phone(&mut self, phone: &str, target: &PushTarget) -> bool {
        match self.phones.get_mut(phone) {
            Some(known) if known.target == *target => false,
            Some(known) => {
                known.target = target.clone();
                known.invalid = false;
                true
            }
            None => {
                self.phones.insert(
                    phone.to_string(),
                    Phone {
                        target: target.clone(),
                        subscription: None,
                        url: None,
                        invalid: false,
                    },
                );
                true
            }
        }
    }

    /// Items not pushed yet; records every current item as seen now and
    /// forgets items gone for a while. The first round ever pushes nothing.
    pub fn fresh<'a>(&mut self, items: &'a [WaitingItem], now: u64) -> Vec<&'a WaitingItem> {
        let fresh: Vec<&WaitingItem> = if self.seeded {
            items
                .iter()
                .filter(|i| !self.pushed.contains_key(&i.key))
                .collect()
        } else {
            Vec::new()
        };
        self.seeded = true;
        for item in items {
            self.pushed.insert(item.key.clone(), now);
        }
        self.pushed
            .retain(|_, seen| now.saturating_sub(*seen) < FORGET_AFTER_SECS);
        fresh
    }

    pub fn in_backoff(&self, now: u64) -> bool {
        self.last_error_at
            .is_some_and(|at| now.saturating_sub(at) < BACKOFF_SECS)
    }

    pub fn record_error(&mut self, error: &anyhow::Error) {
        self.last_error = Some(format!("{error:#}"));
        self.last_error_at = Some(now_secs());
    }
}

/// The same notification identifier on every device and in every app
/// version, short enough for APNs' collapse id (64 bytes).
pub fn collapse_id(machine: &str, key: &str) -> String {
    let digest = Sha256::digest(format!("{machine}\n{key}"));
    format!("agonso-{}", hex::encode(&digest[..16]))
}

/// Display name of an agent adapter id.
pub fn agent_name(id: &str) -> String {
    match id {
        "claude-code" => "Claude Code".into(),
        "codex" => "Codex".into(),
        "opencode" => "OpenCode".into(),
        "stewart" => "Stewart".into(),
        "gemini" => "Gemini".into(),
        "antigravity" => "Antigravity".into(),
        "cursor" => "Cursor".into(),
        other => other
            .split('-')
            .map(|w| {
                let mut c = w.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c).collect::<String>())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// A client for one push service (Simplito Notify's instance API).
pub struct Client {
    http: reqwest::Client,
    base: String,
}

impl Client {
    pub fn new(base: &str) -> Result<Self> {
        Ok(Self {
            http: crate::usage::http_client()?,
            base: base.trim_end_matches('/').to_string(),
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// Register this machine as an instance of `app`.
    pub async fn register(&self, app: &str, machine_short: &str) -> Result<Instance> {
        let body = json!({
            "appId": app,
            "name": format!("Agonso machine {machine_short}"),
            // The service asks for a contact; machines have none of their own.
            "adminEmail": "machines@agonso.com",
            "version": crate::VERSION,
            "acceptTerms": true,
        });
        let reply = self
            .call(
                reqwest::Method::POST,
                "/v1/instances/register",
                None,
                Some(body),
            )
            .await
            .with_context(|| format!("registering with {} (app {app})", self.base))?;
        let id = reply["instance"]["instanceId"]
            .as_str()
            .ok_or_else(|| anyhow!("push service: no instanceId"))?;
        let secret = reply["instanceSecret"]
            .as_str()
            .ok_or_else(|| anyhow!("push service: no instanceSecret"))?;
        Ok(Instance {
            url: self.base.clone(),
            id: id.to_string(),
            secret: secret.to_string(),
        })
    }

    /// Add (or refresh) a phone; returns the subscription id.
    pub async fn subscribe(
        &self,
        instance: &Instance,
        phone: &str,
        target: &PushTarget,
    ) -> Result<String> {
        let body = json!({
            "userRef": phone,
            "channel": "apns",
            "address": { "token": target.token },
            "meta": { "platform": "ios" },
        });
        let reply = self
            .call(
                reqwest::Method::PUT,
                "/v1/subscriptions",
                Some(&instance.secret),
                Some(body),
            )
            .await?;
        reply["subscription"]["subscriptionId"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("push service: no subscriptionId"))
    }

    pub async fn unsubscribe(&self, instance: &Instance, subscription: &str) -> Result<()> {
        let path = format!("/v1/subscriptions/{subscription}");
        match self
            .call(reqwest::Method::DELETE, &path, Some(&instance.secret), None)
            .await
        {
            Ok(_) => Ok(()),
            Err(err) if format!("{err:#}").contains("404") => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Send one item to `phones`. Returns the phones whose subscription the
    /// service found invalid.
    pub async fn send(
        &self,
        instance: &Instance,
        machine: &str,
        phones: &[String],
        item: &WaitingItem,
        idempotency: &str,
    ) -> Result<Vec<String>> {
        let collapse = collapse_id(machine, &item.key);
        let mut data = json!({ "kind": item.kind, "machine": machine, "id": collapse });
        if let Some(session) = &item.session {
            data["session"] = json!(session);
        }
        if let Some(external) = &item.external {
            data["external"] = json!(external);
        }
        let body = json!({
            "idempotencyKey": idempotency,
            "to": phones.iter().map(|p| json!({ "userRef": p })).collect::<Vec<_>>(),
            "channels": ["push"],
            "priority": "high",
            "ttl": item.ttl_secs,
            "collapseId": collapse,
            "category": item.kind,
            "message": {
                "title": item.title,
                "body": item.body,
                "data": data,
                "threadId": format!("{}-{machine}", item.kind),
            },
        });
        let reply = self
            .call(
                reqwest::Method::POST,
                "/v1/notifications",
                Some(&instance.secret),
                Some(body),
            )
            .await?;
        Ok(invalidated(&reply))
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        secret: Option<&str>,
        body: Option<Value>,
    ) -> Result<Value> {
        crate::edition::check_endpoint(&self.base)?;
        let mut request = self.http.request(method, format!("{}{path}", self.base));
        if let Some(secret) = secret {
            request = request.bearer_auth(secret);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("push service {}", self.base))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            let reason: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let message = reason["message"]
                .as_str()
                .or_else(|| reason["error"].as_str())
                .unwrap_or("")
                .chars()
                .take(200)
                .collect::<String>();
            bail!("push service answered {status}: {message}");
        }
        if text.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).context("push service: unreadable reply")
    }
}

/// Phones (user references) the push service dropped in a send reply.
fn invalidated(reply: &Value) -> Vec<String> {
    let mut phones: Vec<String> = Vec::new();
    if let Some(items) = reply["invalidatedSubscriptions"].as_array() {
        phones.extend(
            items
                .iter()
                .filter_map(|s| s["userRef"].as_str().map(str::to_string)),
        );
    }
    if let Some(rejected) = reply["rejected"].as_array() {
        phones.extend(rejected.iter().filter_map(|r| {
            matches!(
                r["reason"].as_str(),
                Some("SUBSCRIPTION_INVALID" | "NO_SUBSCRIPTIONS")
            )
            .then(|| r["recipient"]["userRef"].as_str().map(str::to_string))
            .flatten()
        }));
    }
    phones.sort();
    phones.dedup();
    phones
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &str) -> WaitingItem {
        WaitingItem {
            key: key.into(),
            audience: Audience::Everyone,
            kind: "session",
            title: "t".into(),
            body: "b".into(),
            session: None,
            external: None,
            ttl_secs: 60,
        }
    }

    #[test]
    fn first_round_only_seeds_then_new_items_are_fresh_once() {
        let mut state = PushState::default();
        let old = [item("a")];
        assert!(state.fresh(&old, 100).is_empty());
        let now = [item("a"), item("b")];
        let fresh: Vec<_> = state
            .fresh(&now, 101)
            .iter()
            .map(|i| i.key.clone())
            .collect();
        assert_eq!(fresh, ["b"]);
        assert!(state.fresh(&now, 102).is_empty());
    }

    #[test]
    fn an_item_gone_for_a_while_is_pushed_again() {
        let mut state = PushState {
            seeded: true,
            ..Default::default()
        };
        assert_eq!(state.fresh(&[item("a")], 100).len(), 1);
        // Gone briefly (a prompt redrawn): not pushed again.
        assert!(state.fresh(&[], 110).is_empty());
        assert!(state.fresh(&[item("a")], 120).is_empty());
        // Gone for longer than FORGET_AFTER_SECS: a new question.
        assert!(state.fresh(&[], 120 + FORGET_AFTER_SECS).is_empty());
        assert_eq!(state.fresh(&[item("a")], 121 + FORGET_AFTER_SECS).len(), 1);
    }

    #[test]
    fn targets_are_checked() {
        let ok = PushTarget {
            app: "agonso".into(),
            token: "ab".repeat(32),
        };
        assert!(ok.validate().is_ok());
        assert!(
            PushTarget {
                app: "other".into(),
                ..ok.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            PushTarget {
                token: "zz".repeat(32),
                ..ok.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            PushTarget {
                token: "ab".into(),
                ..ok
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn collapse_ids_are_short_and_stable() {
        let id = collapse_id("m1", "wait:agonso:s1");
        assert!(id.len() <= 64);
        assert_eq!(id, collapse_id("m1", "wait:agonso:s1"));
        assert_ne!(id, collapse_id("m2", "wait:agonso:s1"));
    }

    #[test]
    fn invalid_phones_are_read_from_replies() {
        let reply = json!({
            "invalidatedSubscriptions": [{ "subscriptionId": "s", "userRef": "p1", "reason": "Unregistered" }],
            "rejected": [{ "recipient": { "userRef": "p2" }, "reason": "SUBSCRIPTION_INVALID" },
                         { "recipient": { "userRef": "p3" }, "reason": "DEVICE_DAILY_LIMIT" }],
        });
        assert_eq!(invalidated(&reply), ["p1", "p2"]);
    }

    #[test]
    fn agent_names() {
        assert_eq!(agent_name("claude-code"), "Claude Code");
        assert_eq!(agent_name("my-agent"), "My Agent");
    }
}
