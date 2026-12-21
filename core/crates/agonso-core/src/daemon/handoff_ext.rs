//! Moving a project and its agent session to another machine.
//!
//! Whoever asks (the user's machine) sends `HandoffStart` to the machine the
//! work is on (or runs it locally); that machine stops the session, packs
//! the project and conversation, and streams them to the target with
//! `HandoffReceive`; the target mirrors the files in, shares the project
//! back with both machines and resumes the agent.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};

use super::Daemon;
use crate::{
    MachineId,
    agents::StartAgent,
    control::types::{MoveRequest, MoveView},
    net::protocol::{Request, Response, read_frame},
    projects::{
        ProjectInfo, ProjectOrigin, canonical, default_name,
        handoff::{self, AgentHandoff, HandoffOffer, HandoffRequest, HandoffResult},
    },
    services::Visibility,
    util::now_secs,
};

/// Largest archive a machine accepts.
const MAX_ARCHIVE: u64 = 50 * 1024 * 1024 * 1024;
/// How long the target may take to unpack and start the agent.
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Output of the old session passed to agents that can't resume.
const TRANSCRIPT_BYTES: usize = 16 * 1024;

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Whether a machine that isn't the controller may move `project` to `to`:
/// it works on it (sees it, for writing), and `to` is itself or sees it too.
fn may_move(project: &ProjectInfo, peer: &MachineId, to: &MachineId) -> bool {
    project.visibility.allows(peer)
        && !project.read_only
        && (to == peer || project.visibility.allows(to))
}

impl Daemon {
    /// `POST /v1/projects/move`: move work from `machine` (default: here)
    /// to `to`, then mount the moved project here.
    pub async fn move_work(self: &Arc<Self>, request: MoveRequest) -> Result<MoveView> {
        let source = self.resolve_machine(request.machine.as_deref().unwrap_or(""))?;
        let to = self.resolve_machine(&request.to)?;
        ensure!(source != to, "the work is already on that machine");
        ensure!(
            request.session.is_some() || request.path.is_some(),
            "say which session or folder to move"
        );
        let handoff = HandoffRequest {
            session: request.session,
            path: request.path,
            to,
            adapter: request.adapter,
            prompt: request.prompt,
            requested_by: Some(self.id()),
        };
        let result = if source == self.id() {
            self.handoff_out(handoff).await?
        } else {
            // Asking for work to come here: remember it, so the delivery is
            // accepted as ours (see `handoff_receive`). Forgotten when the
            // request ends, however it ends.
            let with_agent = handoff.session.is_some() || handoff.adapter.is_some();
            let _expected =
                (to == self.id()).then(|| ExpectedHandoff::new(self, source, with_agent));
            let (mut send, mut recv) = self
                .node
                .open_stream(source, &Request::HandoffStart(handoff))
                .await?;
            let _ = send.finish();
            let response: Response = tokio::time::timeout(RECEIVE_TIMEOUT, read_frame(&mut recv))
                .await
                .map_err(|_| anyhow!("the move timed out"))??;
            match response.into_result()? {
                Response::HandoffDone(result) => {
                    // The project name becomes a folder name when it is mounted.
                    crate::services::validate_label(&result.project)?;
                    if let Some(session) = &result.session {
                        self.started_remote.add(result.machine, &session.id);
                    }
                    result
                }
                other => bail!("unexpected response {other:?}"),
            }
        };
        let mount = if request.mount.unwrap_or(true) && result.machine != self.id() {
            match self
                .mount_project_id(result.machine, &result.project, false)
                .await
            {
                Ok(mount) => Some(mount),
                Err(err) => {
                    warn!("could not mount the moved project: {err:#}");
                    None
                }
            }
        } else {
            None
        };
        Ok(MoveView {
            from: self.machine_view(&source).await,
            to: self.machine_view(&to).await,
            result,
            mount,
        })
    }

    /// Whether `peer` may have work moved away from here. A move stops the
    /// session and hands over its folder, git history and conversation, so
    /// letting other machines start agents is not enough:
    /// * a session: only who may drive it (`check_drives_session`);
    /// * a folder: a project shared with `peer` for writing, going to `peer`
    ///   itself or to a machine that sees the project too. The controller,
    ///   which may run anything here, names any project folder.
    pub(super) fn check_moves_work(
        &self,
        peer: &MachineId,
        request: &HandoffRequest,
    ) -> Result<()> {
        if let Some(id) = &request.session {
            self.check_drives_session(peer, id)?;
        }
        if self.circle_state().is_some_and(|s| s.controller == *peer) {
            return Ok(());
        }
        let folder = match (&request.session, &request.path) {
            (Some(id), _) => {
                let info = self.sessions.info(id)?;
                let project = self.projects.by_path(&canonical(Path::new(&info.cwd))?);
                if project.is_none() && info.started_by == *peer {
                    return Ok(()); // its own session, in a folder it chose
                }
                project
            }
            (None, Some(path)) => match self.projects.get(path) {
                Some(project) => Some(project),
                None => canonical(Path::new(path))
                    .ok()
                    .and_then(|path| self.projects.by_path(&path)),
            },
            (None, None) => bail!("say which session or folder to move"),
        };
        ensure!(
            folder.is_some_and(|p| may_move(&p, peer, &request.to)),
            "{} does not let {} move this work: it takes a folder shared with it for writing, or \
             the circle's controller",
            self.config().machine_name,
            self.machine_name(peer)
        );
        Ok(())
    }

    /// Source side: pack the project (stopping the session first) and send
    /// it to the target.
    pub(super) async fn handoff_out(&self, request: HandoffRequest) -> Result<HandoffResult> {
        let requested_by = request.requested_by.unwrap_or_else(|| self.id());
        ensure!(
            request.to != self.id(),
            "the work is already on this machine"
        );
        ensure!(
            self.is_member(&request.to),
            "the target is not in the circle"
        );
        ensure!(
            !self.isolation_between(&request.to),
            "work can't be moved to or from an isolated machine"
        );

        // Which folder, which session.
        let session = match &request.session {
            Some(id) => Some(self.sessions.info(id)?),
            None => None,
        };
        // Check the target before stopping anything here.
        let adapter = session
            .as_ref()
            .map(|s| s.adapter.clone())
            .or_else(|| request.adapter.clone());
        self.check_handoff_target(request.to, requested_by, adapter.as_deref())?;
        let root = match (&session, &request.path) {
            (Some(info), _) => canonical(Path::new(&info.cwd))?,
            (None, Some(path)) => match self.projects.get(path) {
                Some(project) => PathBuf::from(project.path),
                None => canonical(Path::new(path))?,
            },
            (None, None) => bail!("say which session or folder to move"),
        };
        // Canonical, like `root`, so the target can place it relative to home.
        let home = canonical(&home_dir()).unwrap_or_else(|_| home_dir());
        ensure!(root.is_dir(), "{} is not a folder", root.display());
        ensure!(
            root != home && root != Path::new("/"),
            "move a project folder, not {}",
            root.display()
        );
        // Moving hands the folder over: the same folders are off limits as
        // for sharing (keys, settings, system folders, Agonso's own).
        self.check_shareable(&root)?;
        let registered = self.projects.by_path(&root);
        let name = registered
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| default_name(&root));
        // Moving back to where it came from?
        let target_path = registered
            .as_ref()
            .and_then(|p| p.origin.as_ref())
            .filter(|o| o.machine == request.to)
            .map(|o| o.path.clone());

        // The agent: stop it, then find its conversation (final on disk).
        let agent = match &session {
            Some(info) => {
                let transcript = self
                    .sessions
                    .transcript_tail(&info.id, TRANSCRIPT_BYTES)
                    .unwrap_or_default();
                self.sessions
                    .stop_and_wait(&info.id, Duration::from_secs(8))
                    .await
                    .context("stopping the session")?;
                // The agent may know its folder by the path it was started
                // with or by the resolved one.
                let conversation = self.sessions.adapter(&info.adapter).and_then(|a| {
                    let store = a.conversations()?;
                    [PathBuf::from(&info.cwd), root.clone()]
                        .iter()
                        .find_map(|cwd| store.find(&home_dir(), cwd, info.started_at))
                });
                Some((
                    AgentHandoff {
                        adapter: info.adapter.clone(),
                        runtime: Some(info.runtime.clone()),
                        conversation,
                        note: request.prompt.clone().unwrap_or_default(),
                        cols: 120,
                        rows: 36,
                    },
                    transcript,
                ))
            }
            None => request.adapter.clone().map(|adapter| {
                (
                    AgentHandoff {
                        adapter,
                        runtime: None,
                        conversation: None,
                        note: request.prompt.clone().unwrap_or_default(),
                        cols: 120,
                        rows: 36,
                    },
                    String::new(),
                )
            }),
        };
        let (agent, transcript) = match agent {
            Some((a, t)) => (Some(a), t),
            None => (None, String::new()),
        };
        // Agents that can't resume get the old transcript in their note.
        let agent = agent.map(|mut a| {
            if a.conversation.is_none() && !transcript.trim().is_empty() {
                a.note = handoff::fresh_note(&a.note, &transcript);
            }
            a
        });

        // Pack.
        std::fs::create_dir_all(self.paths.handoff_dir())?;
        let archive = self.paths.handoff_dir().join(format!(
            "out-{}.tar.gz",
            hex::encode(rand::random::<[u8; 6]>())
        ));
        let (files, git, size) = {
            let root = root.clone();
            let home = home.clone();
            let archive = archive.clone();
            let conversation = agent.as_ref().and_then(|a| a.conversation.clone());
            tokio::task::spawn_blocking(move || -> Result<(Vec<String>, bool, u64)> {
                let (files, git) = handoff::project_files(&root)?;
                let size =
                    handoff::write_archive(&root, &files, &home, conversation.as_ref(), &archive)?;
                Ok((files, git, size))
            })
            .await??
        };
        info!(
            "moving {} ({} files, {} MB) to {}",
            root.display(),
            files.len(),
            size / 1_000_000,
            self.machine_name(&request.to)
        );

        let offer = HandoffOffer {
            project: name.clone(),
            source_path: root.to_string_lossy().into(),
            source_home: home.to_string_lossy().into(),
            target_path,
            files,
            git,
            agent,
            requested_by,
            archive_size: size,
        };
        let sent = self.send_archive(request.to, offer, &archive).await;
        let _ = std::fs::remove_file(&archive);
        let result = sent?;

        // Remember where the work went.
        let moved_to = ProjectOrigin {
            machine: request.to,
            path: result.path.clone(),
            project: result.project.clone(),
            at: now_secs(),
        };
        let went_home = registered
            .as_ref()
            .and_then(|p| p.origin.as_ref())
            .is_some_and(|o| o.machine == request.to);
        if went_home {
            // The work is back where it came from: this copy's entry is done
            // (its files stay; the other machine's mount of it goes away).
            self.projects.unshare(&name)?;
        } else if registered.is_some() {
            self.projects
                .update(&name, |p| p.moved_to = Some(moved_to))?;
        } else {
            self.projects.share(ProjectInfo {
                name: self.projects.free_name(&name),
                path: root.to_string_lossy().into(),
                // A record only: not shared with anyone.
                visibility: Visibility::Machines { ids: Vec::new() },
                read_only: false,
                description: None,
                origin: None,
                moved_to: Some(moved_to),
                auto: false,
            })?;
        }
        Ok(result)
    }

    /// Fail early when the target can't take the work (as far as we know
    /// from its last status): it must accept sessions from other machines
    /// (unless it asked for the work itself) and have the agent installed.
    fn check_handoff_target(
        &self,
        to: MachineId,
        requested_by: MachineId,
        adapter: Option<&str>,
    ) -> Result<()> {
        let status = self
            .peers
            .read()
            .unwrap()
            .get(&to)
            .and_then(|p| p.status.clone());
        let Some(status) = status else {
            return Ok(()); // unknown yet: let the target decide
        };
        let name = self.machine_name(&to);
        ensure!(
            status.accepts_remote_agents || requested_by == to,
            "{name} does not accept work from other machines (enable it in Agonso settings there)"
        );
        if let Some(adapter) = adapter {
            let installed = status
                .adapters
                .iter()
                .any(|a| a.id == adapter && !a.runtimes.is_empty());
            ensure!(installed, "{adapter} is not installed on {name}");
        }
        Ok(())
    }

    async fn send_archive(
        &self,
        to: MachineId,
        offer: HandoffOffer,
        archive: &Path,
    ) -> Result<HandoffResult> {
        let (mut send, mut recv) = self
            .node
            .open_stream(to, &Request::HandoffReceive(Box::new(offer)))
            .await?;
        let mut file = tokio::fs::File::open(archive).await?;
        let conn = self.node.connection(to).await.ok();
        tokio::io::copy(&mut file, &mut self.node.throttled(&mut send, conn))
            .await
            .context("sending the project")?;
        send.flush().await?;
        let _ = send.finish();
        let response: Response = tokio::time::timeout(RECEIVE_TIMEOUT, read_frame(&mut recv))
            .await
            .map_err(|_| anyhow!("the target did not finish in time"))??;
        match response.into_result()? {
            Response::HandoffDone(result) => Ok(result),
            other => bail!("unexpected response {other:?}"),
        }
    }

    /// Target side: receive the archive, mirror it into place, resume the agent.
    pub(super) async fn handoff_receive(
        &self,
        peer: MachineId,
        offer: HandoffOffer,
        recv: &mut iroh::endpoint::RecvStream,
    ) -> Result<HandoffResult> {
        offer.validate()?;
        // Bringing work back that this machine moved away doesn't need remote
        // agents enabled, but only when this machine asked for it just now:
        // `requested_by` is the sender's word, the pending request is ours.
        let expected = self
            .handoff_expected
            .lock()
            .unwrap()
            .get(&peer)
            .copied()
            .filter(|(until, _)| *until > std::time::Instant::now());
        let asked = expected.is_some();
        // An agent comes along only if this machine asked for one (a session,
        // or an agent to start), or lets other machines start agents anyway.
        let agent_wanted =
            expected.is_some_and(|(_, agent)| agent) || self.config().allow_remote_agents;
        let bring_back = asked
            && offer.requested_by == self.id()
            && offer.target_path.as_ref().is_some_and(|path| {
                self.projects
                    .by_path(Path::new(path))
                    .is_some_and(|p| p.moved_to.as_ref().is_some_and(|m| m.machine == peer))
            });
        if !bring_back {
            self.check_remote_agents()?;
        }
        ensure!(
            offer.archive_size <= MAX_ARCHIVE,
            "the project is too large"
        );
        let home = home_dir();

        // Where it goes.
        let existing_copy = self.projects.list().into_iter().find(|p| {
            p.origin
                .as_ref()
                .is_some_and(|o| o.machine == peer && o.path == offer.source_path)
        });
        let target = if let Some(path) = &offer.target_path {
            let original = self
                .projects
                .by_path(Path::new(path))
                .filter(|p| p.moved_to.as_ref().is_some_and(|m| m.machine == peer))
                .with_context(|| format!("{path} did not move to that machine"))?;
            PathBuf::from(original.path)
        } else if let Some(copy) = &existing_copy {
            PathBuf::from(&copy.path)
        } else {
            let mounts = self.config().mounts_dir;
            handoff::default_target(
                &home,
                &offer.source_home,
                &offer.source_path,
                &offer.project,
                |p| handoff::is_free(p) && !p.starts_with(&mounts),
            )
        };

        // Receive the archive.
        std::fs::create_dir_all(self.paths.handoff_dir())?;
        let tag = hex::encode(rand::random::<[u8; 6]>());
        let archive = self.paths.handoff_dir().join(format!("in-{tag}.tar.gz"));
        {
            let mut file = tokio::fs::File::create(&archive).await?;
            let mut limited = tokio::io::AsyncReadExt::take(&mut *recv, offer.archive_size);
            let got = tokio::io::copy(&mut limited, &mut file).await?;
            file.flush().await?;
            ensure!(got == offer.archive_size, "the transfer was cut short");
        }

        // Unpack next to the target and mirror it in.
        let parent = target.parent().context("invalid target")?.to_path_buf();
        std::fs::create_dir_all(&parent)?;
        let staging = parent.join(format!(".agonso-incoming-{tag}"));
        let unpacked = {
            let (archive, staging, target) = (archive.clone(), staging.clone(), target.clone());
            let (files, git) = (offer.files.clone(), offer.git);
            tokio::task::spawn_blocking(move || -> Result<(usize, PathBuf)> {
                let (incoming, agent_dir) = handoff::unpack(&archive, &staging)?;
                let written = handoff::mirror(&incoming, &target, &files, git)?;
                Ok((written, agent_dir))
            })
            .await?
        };
        let _ = std::fs::remove_file(&archive);
        let (written, agent_dir) = match unpacked {
            Ok(ok) => ok,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(err);
            }
        };

        // Conversation files go where the agent looks for them.
        let adapter = offer
            .agent
            .as_ref()
            .and_then(|a| self.sessions.adapter(&a.adapter));
        let mut resumable = None;
        if let (Some(agent), Some(adapter)) = (&offer.agent, &adapter)
            && let (Some(conversation), Some(store)) =
                (&agent.conversation, adapter.conversations())
        {
            let placed = (|| -> Result<()> {
                for rel in &conversation.paths {
                    // `rel` was checked by `offer.validate()`: plain components only.
                    let dest = store.relocate(rel, Path::new(&offer.source_path), &target);
                    handoff::safe_conversation_path(&dest)?;
                    move_merge(&agent_dir.join(rel), &home.join(&dest))?;
                }
                Ok(())
            })();
            match placed {
                Ok(()) => resumable = Some(conversation.id.clone()),
                Err(err) => warn!("could not place the agent conversation: {err:#}"),
            }
        }
        let _ = std::fs::remove_dir_all(&staging);

        // Share the project with the machines involved.
        let mut ids = vec![peer];
        if offer.requested_by != self.id() && offer.requested_by != peer {
            ids.push(offer.requested_by);
        }
        let target_str = target.to_string_lossy().to_string();
        let name = if offer.target_path.is_some() {
            let original = self
                .projects
                .by_path(&target)
                .context("project record vanished")?;
            self.projects
                .update(&original.name, |p| p.moved_to = None)?;
            // An entry that only recorded the move has nothing left to say.
            if super::membership::is_bare_record(&ProjectInfo {
                moved_to: None,
                ..original.clone()
            }) {
                self.projects.unshare(&original.name)?;
            }
            original.name
        } else {
            let name = existing_copy
                .as_ref()
                .map(|c| c.name.clone())
                .unwrap_or_else(|| self.projects.free_name(&offer.project));
            self.projects.share(ProjectInfo {
                name: name.clone(),
                path: target_str.clone(),
                visibility: Visibility::Machines { ids },
                read_only: false,
                description: None,
                origin: Some(ProjectOrigin {
                    machine: peer,
                    path: offer.source_path.clone(),
                    project: offer.project.clone(),
                    at: now_secs(),
                }),
                moved_to: None,
                auto: false,
            })?;
            name
        };

        // Resume the agent.
        let mut session = None;
        let mut resumed = false;
        if let Some(agent) = offer.agent.as_ref().filter(|_| agent_wanted) {
            let adapter = adapter
                .as_ref()
                .with_context(|| format!("{} is not available on this machine", agent.adapter))?;
            let note = handoff::note(
                &self.machine_name(&peer),
                &offer.source_path,
                &self.config().machine_name,
                &target_str,
                Some(&agent.note),
            );
            let args = match (&resumable, adapter.conversations()) {
                (Some(id), Some(store)) => {
                    resumed = true;
                    store.resume_args(id)
                }
                _ => Vec::new(),
            };
            let start = StartAgent {
                adapter: agent.adapter.clone(),
                runtime: agent.runtime.clone(),
                cwd: Some(target_str.clone()),
                args,
                prompt: Some(note),
                cols: agent.cols,
                rows: agent.rows,
            };
            session = Some(self.sessions.start(&start, offer.requested_by)?);
        }
        info!(
            "received {} from {} into {} ({written} files)",
            offer.project,
            self.machine_name(&peer),
            target.display()
        );
        Ok(HandoffResult {
            machine: self.id(),
            project: name,
            path: target_str,
            files: written,
            bytes: offer.archive_size,
            session,
            resumed,
        })
    }
}

/// Move `from` (file or folder) to `to`, merging into an existing folder.
/// Symbolic links are never moved or followed: `from` is unpacked from
/// another machine's archive, and a link there could point at any folder of
/// this machine, whose contents would then be "moved".
fn move_merge(from: &Path, to: &Path) -> Result<()> {
    let Ok(meta) = std::fs::symlink_metadata(from) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if let Ok(existing) = std::fs::symlink_metadata(to)
        && existing.file_type().is_symlink()
    {
        bail!("{} is a symbolic link", to.display());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if meta.is_dir() {
        // Always entry by entry, so links deeper down are skipped too.
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            move_merge(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::rename(from, to)?;
        Ok(())
    }
}

/// An outstanding request of this machine for work from `source`; ends
/// (and is forgotten) when dropped.
struct ExpectedHandoff<'a> {
    daemon: &'a Daemon,
    source: MachineId,
}

impl<'a> ExpectedHandoff<'a> {
    fn new(daemon: &'a Daemon, source: MachineId, agent: bool) -> Self {
        daemon
            .handoff_expected
            .lock()
            .unwrap()
            .insert(source, (std::time::Instant::now() + RECEIVE_TIMEOUT, agent));
        Self { daemon, source }
    }
}

impl Drop for ExpectedHandoff<'_> {
    fn drop(&mut self) {
        self.daemon
            .handoff_expected
            .lock()
            .unwrap()
            .remove(&self.source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_moves_only_what_it_works_on() {
        let id = || iroh::SecretKey::generate().public();
        let (peer, third) = (id(), id());
        let project = |visibility, read_only| ProjectInfo {
            name: "shop".into(),
            path: "/code/shop".into(),
            visibility,
            read_only,
            description: None,
            origin: None,
            moved_to: None,
            auto: false,
        };
        let only = |ids: &[MachineId]| Visibility::Machines { ids: ids.to_vec() };

        assert!(may_move(&project(only(&[peer]), false), &peer, &peer));
        assert!(may_move(&project(Visibility::Circle, false), &peer, &third));
        // Not shared with it, only for reading, or on to someone who can't see it.
        assert!(!may_move(&project(only(&[third]), false), &peer, &peer));
        assert!(!may_move(&project(only(&[]), false), &peer, &peer));
        assert!(!may_move(&project(Visibility::Circle, true), &peer, &peer));
        assert!(!may_move(&project(only(&[peer]), false), &peer, &third));
    }
}
