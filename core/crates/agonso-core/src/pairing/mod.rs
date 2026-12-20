//! Short-code pairing.
//!
//! ```text
//!  host (new machine, shows code)          guest (controller, types code)
//!  ──────────────────────────────          ──────────────────────────────
//!  claim nameplate on rendezvous
//!  display 482193-amber-tiger-maple   ── user reads the code aloud / types it ──▶
//!  ── pake(msg_h) ──────────────── mailbox ─────────────────▶
//!  ◀─────────────────────────────  mailbox ── pake(msg_g) ───
//!            both derive the same key iff the codes match
//!  ── sealed HostHello{addr,name,proof} ────────────────────▶ verify proof,
//!                                                              ask the user
//!  ◀──────── sealed Welcome{signed circle log incl. AddMember, addr, proof} ─
//!  verify log + proof, ask the user (check words),
//!  store circle
//!  ── sealed HostAck ───────────────────────────────────────▶
//! ```
//!
//! Each `proof` is the sender's machine-key signature over the session
//! transcript, so the endpoint ids exchanged are bound to this pairing.
//! The rendezvous never learns the code, cannot read the messages, and cannot
//! add anyone: only the controller's signature on the circle log does.

pub mod channel;
pub mod code;
pub mod rendezvous;

use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use iroh::{EndpointAddr, SecretKey};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    MachineId,
    circle::CircleLog,
    identity::{sign_hex, verify_hex},
};
use channel::{Pake, Role, SecureChannel};
use rendezvous::{Mailbox, RendezvousError, WireMessage};

const HOST_PROOF: &str = "agonso/pair-proof/host/v1";
const GUEST_PROOF: &str = "agonso/pair-proof/guest/v1";

/// How long a displayed code waits for someone to type it in.
pub const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// How long the host waits for the controller's user to confirm.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// How long the controller waits for the host's answer: the host asks its
/// own user first (a dialog waits up to 90 s).
const ACK_TIMEOUT: Duration = Duration::from_secs(150);
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// What a machine says about itself during pairing.
#[derive(Debug, Clone)]
pub struct LocalIdentity {
    pub key: SecretKey,
    pub name: String,
    pub addr: EndpointAddr,
}

/// The machine asking to join, as seen by the controller.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub id: MachineId,
    pub name: String,
    pub platform: String,
    pub version: String,
    pub addr: EndpointAddr,
    /// Check words of this pairing ([`code::check_words`]); the joining
    /// machine shows the same ones before it joins.
    #[serde(default)]
    pub check: String,
}

/// The circle the host joined.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Joined {
    pub circle: CircleLog,
    pub circle_name: String,
    pub controller: MachineId,
    pub controller_name: String,
    pub controller_addr: EndpointAddr,
    /// Check words of this pairing, as the controller showed them.
    #[serde(default)]
    pub check: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct HostHello {
    addr: EndpointAddr,
    name: String,
    platform: String,
    version: String,
    proof: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum GuestReply {
    Welcome {
        circle: CircleLog,
        addr: EndpointAddr,
        name: String,
        proof: String,
    },
    Rejected {
        reason: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct HostAck {
    ok: bool,
    error: Option<String>,
}

/// Host side: the machine being added. Created with [`HostPairing::open`],
/// which yields the code to display, then driven by [`HostPairing::complete`].
pub struct HostPairing {
    mailbox: Mailbox,
    pake: Pake,
    pub code: String,
}

impl HostPairing {
    /// Claim a nameplate and produce a code to display.
    pub async fn open(rendezvous_url: &str) -> Result<Self> {
        for _ in 0..8 {
            let nameplate = code::random_nameplate();
            match Mailbox::connect(rendezvous_url, &nameplate, Role::Host).await {
                Ok(mut mailbox) => {
                    let code = code::generate(&nameplate);
                    let pake = Pake::start(&code);
                    mailbox
                        .send(&WireMessage::Pake {
                            body: hex::encode(&pake.outbound),
                        })
                        .await?;
                    return Ok(Self {
                        mailbox,
                        pake,
                        code,
                    });
                }
                Err(RendezvousError::InUse) | Err(RendezvousError::Used) => continue,
                Err(err) => return Err(err.into()),
            }
        }
        bail!("could not allocate a pairing code, try again")
    }

    /// Wait for the controller, prove our identity, verify and accept the
    /// circle. `accept` asks the user and persists the circle; if it fails,
    /// pairing fails and the controller is told why.
    pub async fn complete(
        mut self,
        me: &LocalIdentity,
        accept: impl AsyncFnOnce(&Joined) -> Result<()>,
    ) -> Result<Joined> {
        let result = self.run(me, accept).await;
        self.mailbox.close().await;
        result
    }

    async fn run(
        &mut self,
        me: &LocalIdentity,
        accept: impl AsyncFnOnce(&Joined) -> Result<()>,
    ) -> Result<Joined> {
        let inbound = expect_pake(self.mailbox.recv(CODE_LIFETIME).await?)?;
        let pake = std::mem::replace(&mut self.pake, Pake::start(""));
        let mut channel = pake.finish(&inbound, Role::Host)?;

        let hello = HostHello {
            addr: me.addr.clone(),
            name: me.name.clone(),
            platform: std::env::consts::OS.to_string(),
            version: crate::VERSION.to_string(),
            proof: sign_hex(&me.key, HOST_PROOF, &channel.transcript),
        };
        send_sealed(&mut self.mailbox, &mut channel, &hello).await?;

        let reply: GuestReply =
            recv_sealed(&mut self.mailbox, &mut channel, CONFIRM_TIMEOUT).await?;
        let (circle, addr, name, proof) = match reply {
            GuestReply::Welcome {
                circle,
                addr,
                name,
                proof,
            } => (circle, addr, name, proof),
            GuestReply::Rejected { reason } => bail!("the controller declined: {reason}"),
        };

        let verdict = async {
            verify_hex(&addr.id, GUEST_PROOF, &channel.transcript, &proof)
                .context("controller failed to prove its identity")?;
            let state = circle.verify().context("received an invalid circle log")?;
            ensure!(
                state.controller == addr.id,
                "the circle is not controlled by the machine we paired with"
            );
            ensure!(
                state.is_member(&me.key.public()),
                "the circle does not include this machine"
            );
            let controller_name = state
                .members
                .get(&state.controller)
                .map(|m| m.name.clone())
                .unwrap_or(name);
            let joined = Joined {
                circle: circle.clone(),
                circle_name: state.name.clone(),
                controller: state.controller,
                controller_name,
                controller_addr: addr.clone(),
                check: code::check_words(&channel.transcript),
            };
            accept(&joined).await?;
            Ok::<_, anyhow::Error>(joined)
        }
        .await;

        let ack = HostAck {
            ok: verdict.is_ok(),
            error: verdict.as_ref().err().map(|e| format!("{e:#}")),
        };
        send_sealed(&mut self.mailbox, &mut channel, &ack).await?;
        verdict
    }
}

/// Guest side: the controller that typed the code in.
pub struct GuestPairing {
    mailbox: Mailbox,
    channel: SecureChannel,
    /// The machine that wants to join; show this to the user before confirming.
    pub request: JoinRequest,
}

impl GuestPairing {
    /// Connect with a code typed by the user and learn who is asking to join.
    pub async fn begin(rendezvous_url: &str, typed_code: &str) -> Result<Self> {
        let parsed = code::parse(typed_code)?;
        let mut mailbox = Mailbox::connect(rendezvous_url, &parsed.nameplate, Role::Guest).await?;
        let pake = Pake::start(&parsed.full);
        mailbox
            .send(&WireMessage::Pake {
                body: hex::encode(&pake.outbound),
            })
            .await?;
        let inbound = expect_pake(mailbox.recv(STEP_TIMEOUT).await?)?;
        let mut channel = pake.finish(&inbound, Role::Guest)?;

        let hello: HostHello = recv_sealed(&mut mailbox, &mut channel, STEP_TIMEOUT).await?;
        verify_hex(
            &hello.addr.id,
            HOST_PROOF,
            &channel.transcript,
            &hello.proof,
        )
        .context("the joining machine failed to prove its identity")?;
        let request = JoinRequest {
            id: hello.addr.id,
            // Shown in the confirmation prompt and written to the log.
            name: crate::net::sanitize::clean_name(&hello.name),
            platform: crate::net::sanitize::clean_line(&hello.platform, 32),
            version: crate::net::sanitize::clean_line(&hello.version, 32),
            addr: hello.addr,
            check: code::check_words(&channel.transcript),
        };
        Ok(Self {
            mailbox,
            channel,
            request,
        })
    }

    /// Send the signed circle (which must already contain the new member) and
    /// wait for the host to accept it.
    pub async fn confirm(mut self, me: &LocalIdentity, circle: &CircleLog) -> Result<()> {
        let result = async {
            let welcome = GuestReply::Welcome {
                circle: circle.clone(),
                addr: me.addr.clone(),
                name: me.name.clone(),
                proof: sign_hex(&me.key, GUEST_PROOF, &self.channel.transcript),
            };
            send_sealed(&mut self.mailbox, &mut self.channel, &welcome).await?;
            let ack: HostAck =
                recv_sealed(&mut self.mailbox, &mut self.channel, ACK_TIMEOUT).await?;
            if !ack.ok {
                bail!(
                    "the machine refused to join: {}",
                    ack.error.unwrap_or_default()
                );
            }
            Ok(())
        }
        .await;
        self.mailbox.close().await;
        result
    }

    pub async fn reject(mut self, reason: &str) {
        let reply = GuestReply::Rejected {
            reason: reason.to_string(),
        };
        let _ = send_sealed(&mut self.mailbox, &mut self.channel, &reply).await;
        self.mailbox.close().await;
    }
}

fn expect_pake(message: WireMessage) -> Result<Vec<u8>> {
    match message {
        WireMessage::Pake { body } => hex::decode(body).context("bad pake message"),
        other => bail!("unexpected message during key exchange: {other:?}"),
    }
}

async fn send_sealed<T: Serialize>(
    mailbox: &mut Mailbox,
    channel: &mut SecureChannel,
    value: &T,
) -> Result<()> {
    let ciphertext = channel.seal(&serde_json::to_vec(value)?)?;
    mailbox
        .send(&WireMessage::Sealed {
            body: hex::encode(ciphertext),
        })
        .await
}

async fn recv_sealed<T: DeserializeOwned>(
    mailbox: &mut Mailbox,
    channel: &mut SecureChannel,
    timeout: Duration,
) -> Result<T> {
    match mailbox.recv(timeout).await? {
        WireMessage::Sealed { body } => {
            let plain = channel.open(&hex::decode(body).context("bad sealed message")?)?;
            serde_json::from_slice(&plain).context("bad pairing message")
        }
        other => bail!("unexpected message: {other:?}"),
    }
}
