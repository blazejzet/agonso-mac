//! `agonso` — command line interface and daemon.
//!
//! `agonso daemon` runs the long-lived process; every other command talks to
//! it over the local control API (starting it in the background if needed).

mod attach;
mod autostart;
mod output;
mod pipe;
mod update;

use std::{io::Write, time::Duration};

use agonso_core::{
    agents::external::{ExternalSession, ExternalTranscript},
    config::Paths,
    control::{client::ControlClient, client::urlencode, types::*},
    daemon::{Daemon, RunOutcome},
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use update::update;

#[derive(Parser)]
#[command(
    name = "agonso",
    version,
    about = "One workshop for all your agents and machines"
)]
struct Cli {
    /// Print raw JSON instead of human-readable output.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the Agonso daemon in the foreground.
    Daemon,
    /// Stop the background daemon.
    Stop,
    /// Start the daemon at login (a LaunchAgent on macOS, a systemd user unit
    /// on Linux): on, off or status.
    Autostart {
        #[arg(value_parser = ["on", "off", "status"], default_value = "status")]
        state: String,
    },
    /// Show this machine, the circle and who is online.
    Status,
    /// Relay usage this month and the circle's plan (traffic through Agonso's
    /// relay, used only when machines can't connect directly).
    Usage {
        /// Report to Agonso now and show the fresh numbers.
        #[arg(long)]
        refresh: bool,
    },
    /// Join a circle: show a one-time code to type in on the controller.
    Pair,
    /// Add a machine to your circle with the code it shows.
    Add {
        /// The code shown on the other machine, e.g. 482193-amber-tiger-maple.
        code: Vec<String>,
        /// Do not ask for confirmation.
        #[arg(long, short)]
        yes: bool,
    },
    /// Remove a machine from the circle (controller only).
    Remove { machine: String },
    /// Leave the circle on this machine.
    Leave,
    /// Expose a local port to the circle as a named service.
    Expose {
        name: String,
        port: u16,
        /// Machines allowed to use it (names or ids). Default: the whole circle.
        #[arg(long = "to", value_delimiter = ',')]
        to: Vec<String>,
        /// Protocol: http, https (a server that speaks TLS; others still open it as http://), tcp, openai.
        #[arg(long, default_value = "tcp")]
        protocol: String,
        #[arg(long)]
        description: Option<String>,
    },
    /// Stop exposing a service.
    Unexpose { name: String },
    /// List services in the circle and active forwards.
    Services,
    /// Forward a remote service to a local port: `agonso forward web.mac-studio`.
    Forward {
        /// `<service>.<machine>`
        target: String,
        /// Local port (default: pick one).
        #[arg(long, short)]
        port: Option<u16>,
    },
    /// Stop a local forward.
    Unforward { port: u16 },
    /// The shared workshop.
    Workshop {
        #[command(subcommand)]
        command: Option<WorkshopCommand>,
    },
    /// Project folders: share, mount another machine's, move work between machines.
    Project {
        #[command(subcommand)]
        command: Option<ProjectCommand>,
    },
    /// Agents installed on this Mac that know about Agonso (MCP server + instructions).
    Integrations {
        #[command(subcommand)]
        command: Option<IntegrationsCommand>,
    },
    /// Open VS Code for a folder on any machine (VS Code runs there, you edit
    /// in the browser): `agonso code shop.mac-studio`, `agonso code mac-studio:~/code/app`,
    /// `agonso code mac-studio/1a2b3c4d` (a session's folder).
    Code {
        target: String,
        /// Print the URL instead of opening it.
        #[arg(long)]
        print: bool,
    },
    /// SSH to a machine of the circle (keys are exchanged automatically):
    /// `agonso ssh mac-studio`, `agonso ssh mac-studio -- uptime`. Without a machine:
    /// SSH sharing here and the machines you can reach (`ssh <machine>.agonso`).
    Ssh {
        machine: Option<String>,
        /// Arguments passed to ssh after the host (e.g. a command).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
        /// Share this Mac's SSH with the circle (needs Remote Login on).
        #[arg(long, conflicts_with_all = ["machine", "unshare"])]
        share: bool,
        /// Stop sharing this Mac's SSH.
        #[arg(long, conflicts_with = "machine")]
        unshare: bool,
    },
    /// Connect stdin/stdout to a service of a machine (for proxy commands,
    /// e.g. ssh's `ProxyCommand agonso pipe %h ssh`).
    Pipe { machine: String, service: String },
    /// Every agent session on every machine in one list, whether Agonso
    /// started it or not (VS Code, Xcode, a terminal, the Codex app).
    /// `agonso console open` (controller): every machine sees and controls
    /// every other machine's sessions.
    Console {
        #[command(subcommand)]
        command: Option<ConsoleCommand>,
    },
    /// What agents are told about the circle right now (machines, sessions,
    /// services, models). Claude Code runs `agonso context --hook` at the
    /// start of every session (a SessionStart hook Agonso adds).
    Context {
        /// Print it as Claude Code hook output (JSON); print nothing and
        /// succeed if the daemon isn't running.
        #[arg(long)]
        hook: bool,
    },
    /// What every agent session of the circle is doing: agent, project
    /// folder, state and kind of work (no text). Claude Code runs
    /// `agonso activity --hook` on every notification (a hook Agonso adds),
    /// which notes permission prompts and questions so the circle sees the
    /// session waits for you.
    Activity {
        /// Note a Claude Code hook event read from stdin; print nothing and
        /// always succeed.
        #[arg(long)]
        hook: bool,
    },
    /// Let your phone answer what a Claude Code session outside Agonso asks:
    /// Claude Code runs `agonso ask --hook` next to its own dialog (a hook
    /// Agonso adds) and takes whichever answers first.
    #[command(hide = true)]
    Ask {
        /// Read a PermissionRequest hook event from stdin.
        #[arg(long)]
        hook: bool,
    },
    /// For Claude Code's hooks: what the user's phone wrote to this session.
    #[command(hide = true)]
    Steer {
        /// Read a PostToolUse or Stop hook event from stdin.
        #[arg(long)]
        hook: bool,
    },
    /// Boards: every machine has one, with notes (tasks, questions,
    /// threads) that other machines and their agents leave there. The only
    /// way to reach an isolated machine.
    Board {
        #[command(subcommand)]
        command: Option<BoardCommand>,
    },
    /// Machines reached only through their board (controller only):
    /// `agonso isolate studio`, `agonso isolate studio --off`, or no
    /// machine to list them.
    Isolate {
        machine: Option<String>,
        /// Let the machine back into the circle.
        #[arg(long)]
        off: bool,
    },
    /// Push notifications to your phones when something here waits for you
    /// (an agent's question, an approval): `agonso push` shows the phones,
    /// `agonso push test` sends a test notification.
    Push {
        #[command(subcommand)]
        command: Option<PushCommand>,
    },
    /// Secrets sealed to your phone's key, kept in the workshop:
    /// `agonso vault` lists them, `agonso vault put NAME --file key.p8`
    /// seals one, `agonso vault get NAME --reason "…"` asks your phone for it.
    Vault {
        #[command(subcommand)]
        command: Option<VaultCommand>,
    },
    /// API keys and tokens for agents in containers, kept in this Mac's
    /// Keychain: `agonso credentials set CLAUDE_CODE_OAUTH_TOKEN` (value from
    /// `claude setup-token`), then `agonso agent start claude-code --runtime container`.
    Credentials {
        #[command(subcommand)]
        command: Option<CredentialsCommand>,
    },
    /// Agent CLIs and sessions on every machine.
    Agents,
    /// Start, attach to, or control agent sessions.
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Agent sessions started outside Agonso (Claude Code and Codex in
    /// VS Code, Xcode, a terminal...): list, read, continue in Agonso.
    External {
        #[command(subcommand)]
        command: Option<ExternalCommand>,
    },
    /// Models in the circle and the OpenAI-compatible gateway.
    Models {
        #[command(subcommand)]
        command: Option<ModelsCommand>,
    },
    /// Suggest local things worth exposing (Docker containers, model servers).
    Discover,
    /// Native macOS Screen Sharing through the circle.
    Desktop {
        #[command(subcommand)]
        command: DesktopCommand,
    },
    /// Check connectivity, relays, peers, workshop and agents.
    Doctor,
    /// Check for a new version of Agonso and install it.
    Update {
        /// Only check; don't install.
        #[arg(long)]
        check: bool,
        /// Restart the daemon into an already installed version now.
        #[arg(long, conflicts_with = "check")]
        restart: bool,
        /// With --restart: restart even if agent sessions are running (stops them).
        #[arg(long, requires = "restart")]
        force: bool,
    },
    /// Workshop files waiting for approval on any machine; approve one with --approve.
    Approvals {
        /// Approve this path ...
        #[arg(long)]
        approve: Option<String>,
        /// ... on this machine (default: this one).
        #[arg(long)]
        on: Option<String>,
    },
    /// Run the MCP server on stdio (register with: claude mcp add agonso -- agonso mcp).
    Mcp,
    /// Read or change settings.
    Config {
        /// Another machine's settings (the circle's controller only):
        /// `agonso config --machine mac-studio set auto-mount off`.
        #[arg(long, global = true, conflicts_with = "all")]
        machine: Option<String>,
        /// Change the setting on every machine of the circle (controller only).
        #[arg(long, global = true)]
        all: bool,
        #[command(subcommand)]
        command: Option<ConfigCommand>,
    },
}

#[derive(Subcommand)]
enum ModelsCommand {
    /// List models and model servers (default).
    List,
    /// Share a local model server with the circle: `agonso models share lmstudio`.
    Share {
        server: String,
        #[arg(long = "to", value_delimiter = ',')]
        to: Vec<String>,
    },
    /// Stop sharing a model server.
    Unshare { server: String },
    /// Ask DeepFellow Local MLX for an API key for Agonso (approve it in the
    /// local-mlx menu bar app): `agonso models register mlx`.
    Register { server: String },
    /// Forget Agonso's key for a model server (revoke it in the server too).
    Forget { server: String },
    /// Give Agonso a model server's API key (DeepFellow Infra reads it from
    /// its installation by itself): `agonso models key deepfellow`, then
    /// paste the key. It stays on this machine.
    Key {
        server: String,
        /// The key (read from standard input when left out, to keep it out of
        /// the shell's history).
        key: Option<String>,
        /// Drop the key given before.
        #[arg(long, conflicts_with = "key")]
        clear: bool,
    },
}

#[derive(Subcommand)]
enum DesktopCommand {
    /// Share this Mac's screen with the circle (Screen Sharing must be on).
    Share {
        #[arg(long = "to", value_delimiter = ',')]
        to: Vec<String>,
    },
    /// Stop sharing this Mac's screen.
    Unshare,
    /// Open another machine's screen in Screen Sharing.
    Open { machine: String },
}

#[derive(Subcommand)]
enum WorkshopCommand {
    /// List workshop files (default).
    List,
    /// Print the workshop directory.
    Path,
    /// Approve a file from another machine (restores its executable bit).
    Approve { path: String },
    /// Scan and sync now.
    Sync,
    /// Print a snippet for CLAUDE.md / AGENTS.md pointing agents at the workshop.
    Instructions,
    /// Add the workshop instructions to CLAUDE.md / AGENTS.md (project and/or global).
    Link {
        /// Project directory (default: current directory, unless --global only).
        dir: Option<String>,
        /// Update agents' global instruction files (~/.claude/CLAUDE.md, ~/.codex/AGENTS.md, ...).
        #[arg(long)]
        global: bool,
    },
    /// Every kept version of a file, synced to all machines (usable at `.versions/<path>@v<N>`).
    Versions { path: String },
    /// Store the workshop in a git repository too: `agonso workshop git git@github.com:me/workshop.git`.
    /// Without a remote: show the state and sync now. `--off` disconnects (files stay).
    Git {
        remote: Option<String>,
        /// Branch (default: main).
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        off: bool,
    },
    /// Show earlier versions of a file kept locally (replaced or deleted here).
    History { path: String },
    /// Restore an earlier version (id from `history`).
    Restore { path: String, id: String },
}

#[derive(Subcommand)]
enum CredentialsCommand {
    /// Stored credentials (names only) and which agents get them (default).
    List,
    /// Store a value in the Keychain (asked for without echo, or read from stdin).
    Set {
        /// Environment variable name, e.g. CLAUDE_CODE_OAUTH_TOKEN, ANTHROPIC_API_KEY,
        /// OPENAI_API_KEY, GEMINI_API_KEY.
        name: String,
        /// Agents that get it, comma-separated (default: the usual ones for
        /// well-known names, else all), e.g. --for claude-code,codex.
        #[arg(long = "for", value_delimiter = ',')]
        agents: Option<Vec<String>>,
    },
    /// Remove a credential from the Keychain and from the list.
    Remove { name: String },
}

#[derive(Subcommand)]
enum BoardCommand {
    /// Notes on a board (default: this machine's).
    Show {
        machine: Option<String>,
        /// Only this note and its answers.
        #[arg(long)]
        thread: Option<String>,
    },
    /// Leave a note: `agonso board post studio --task "build the docs"`.
    Post {
        /// Whose board.
        machine: String,
        text: String,
        #[arg(long, conflicts_with_all = ["question", "thread"])]
        task: bool,
        #[arg(long, conflicts_with = "thread")]
        question: bool,
        /// A conversation (the default).
        #[arg(long)]
        thread: bool,
    },
    /// Answer a note: `agonso board reply studio 1a2b3c4d5e6f "done, see PR"`.
    Reply {
        machine: String,
        id: String,
        text: String,
    },
    /// Mark a note on this machine's board: open, taken, done or closed.
    Mark {
        id: String,
        #[arg(value_parser = ["open", "taken", "done", "closed"])]
        state: String,
    },
    /// Approve a note that waits for approval, so the board's agent of that
    /// machine starts on it: `agonso board approve studio 1a2b3c4d5e6f`.
    Approve {
        machine: String,
        id: String,
        /// Decline it instead: the note is closed.
        #[arg(long)]
        decline: bool,
    },
    /// Print notes as they arrive on this machine's board, one JSON object a
    /// line, for a process that answers them. Runs until stopped.
    Watch,
}

#[derive(Subcommand)]
enum ConsoleCommand {
    /// All sessions on all machines (default).
    List,
    /// On every machine of the circle: allow sessions to be started and
    /// controlled from the other machines, and show sessions started outside
    /// Agonso to every member (controller only).
    Open,
    /// Undo `open`: only this machine's own controls and the controller see them.
    Close,
}

#[derive(Subcommand)]
enum ExternalCommand {
    /// List them on this Mac and on every machine showing theirs to you.
    List,
    /// Print a session's recent messages: `agonso external show 042b600e`.
    Show {
        /// Conversation id (or its start).
        session: String,
        /// Machine it is on (default: wherever the id is found).
        #[arg(long)]
        on: Option<String>,
        /// How many messages.
        #[arg(long, default_value_t = 40)]
        limit: usize,
    },
    /// Continue a session in an Agonso session on its machine and attach.
    Resume {
        session: String,
        #[arg(long)]
        on: Option<String>,
        /// Continue as a new conversation even if the original is closed.
        #[arg(long, conflicts_with = "no_fork")]
        fork: bool,
        /// Take over the conversation itself even if its app still has it open.
        #[arg(long)]
        no_fork: bool,
        /// Do not attach after starting.
        #[arg(long, short)]
        detach: bool,
    },
}

#[derive(Subcommand)]
enum AgentCommand {
    /// Start a session: `agonso agent start claude-code --on mac-studio --cwd ~/code/app`.
    Start {
        /// Adapter id: claude-code, codex, opencode, antigravity, stewart.
        adapter: String,
        /// Machine to run on (default: this one).
        #[arg(long)]
        on: Option<String>,
        /// Working directory on that machine.
        #[arg(long)]
        cwd: Option<String>,
        /// Runtime: native (default) or container.
        #[arg(long)]
        runtime: Option<String>,
        /// Initial task for the agent, e.g. --prompt "fix the failing tests".
        #[arg(long)]
        prompt: Option<String>,
        /// Do not attach after starting.
        #[arg(long, short)]
        detach: bool,
        /// Extra arguments for the agent CLI (after `--`).
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Attach your terminal to a session (detach with Ctrl-]).
    Attach { session: String },
    /// Type a line into a session without attaching.
    Send {
        session: String,
        text: Vec<String>,
        /// Do not press Enter after the text.
        #[arg(long)]
        no_enter: bool,
    },
    /// Stop a session.
    Stop { session: String },
    /// Continue a session on another machine: its folder, git state and
    /// conversation move along, and the agent resumes there.
    Move {
        session: String,
        /// Target machine.
        #[arg(long)]
        to: String,
        /// Extra instruction for the agent on the target.
        #[arg(long)]
        prompt: Option<String>,
        /// Don't mount the moved project on this machine.
        #[arg(long)]
        no_mount: bool,
    },
    /// Print a session's recent output without attaching.
    Peek {
        session: String,
        /// How many bytes of output to show.
        #[arg(long, default_value_t = 8192)]
        bytes: usize,
    },
}

#[derive(Subcommand)]
enum IntegrationsCommand {
    /// Which agents are connected (default).
    List,
    /// Register Agonso with an agent (`claude-code`, `codex`, ...) or all of them.
    Connect { id: Option<String> },
    /// Remove Agonso from an agent's configuration, or from all of them.
    Disconnect { id: Option<String> },
}

#[derive(Subcommand)]
enum ProjectCommand {
    /// Shared, remote and mounted projects (default).
    List,
    /// Share a folder so other machines can mount it.
    Share {
        /// Folder (default: the current directory).
        path: Option<String>,
        /// Name (default: the folder name).
        #[arg(long)]
        name: Option<String>,
        /// Machines allowed to mount it (comma-separated; default: whole circle).
        #[arg(long, value_delimiter = ',')]
        to: Vec<String>,
        /// Others may read but not change files.
        #[arg(long)]
        read_only: bool,
    },
    /// Stop sharing a project.
    Unshare { name: String },
    /// Mount another machine's project: `agonso project mount shop.mac-studio`.
    Mount {
        /// `<project>.<machine>`
        target: String,
    },
    /// Unmount a project.
    Unmount {
        /// `<project>.<machine>`
        target: String,
    },
    /// Move a folder's work to another machine and start an agent there.
    Move {
        /// Folder or shared project name (default: the current directory).
        path: Option<String>,
        /// Target machine.
        #[arg(long)]
        to: String,
        /// Machine the folder is on (default: this one).
        #[arg(long)]
        from: Option<String>,
        /// Agent to start on the target (claude-code, codex, ...).
        #[arg(long)]
        agent: Option<String>,
        /// Instruction for the agent.
        #[arg(long)]
        prompt: Option<String>,
        /// Don't mount the moved project on this machine.
        #[arg(long)]
        no_mount: bool,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Show the configuration (default).
    Show,
    /// Set a value: machine-name, allow-remote-agents, rendezvous-url, remote-approvers
    /// (comma-separated), relay-url (default, n0, off or https://your-relay; checked from
    /// each machine, which then restarts to use it), auto-update (on/off), update-channel (stable/beta),
    /// auto-forward-ports, auto-expose-docker, auto-mount, auto-share-screen, auto-share-ssh, ssh-client-config,
    /// auto-share-session-folders, auto-share-models, keep-awake, workshop-auto-approve, external-sessions,
    /// share-external-with-controller, share-external-with-circle, session-mcp (all on/off), or any
    /// other config.json key (value as JSON, e.g. `ssh_port 2222`). With --machine or
    /// --all (controller only) on other machines too.
    Set { key: String, value: String },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run(cli));
    if let Err(err) = &result {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
    Ok(())
}

async fn run(cli: Cli) -> Result<()> {
    let paths = Paths::resolve()?;
    if matches!(cli.command, Command::Daemon) {
        init_logging();
        // Replacing a daemon after an update: let it finish exiting first.
        agonso_core::launcher::wait_for_predecessor(Duration::from_secs(60));
        // Remember where we were started from: an update replaces this file.
        let exe = std::env::current_exe()?;
        if agonso_core::launcher::respawn_if_attributed_elsewhere(&exe, &paths.daemon_log()) {
            std::process::exit(0);
        }
        let daemon = Daemon::start(paths.clone()).await?;
        let result = daemon.run().await;
        // Don't wait for blocking helpers (e.g. a login shell probing agent
        // CLIs) once the daemon is done: exit right away.
        match result {
            Ok(RunOutcome::Stopped) => std::process::exit(0),
            Ok(RunOutcome::Restart) => {
                std::process::exit(agonso_core::updates::restart::relaunch(&paths, &exe))
            }
            Err(err) => {
                eprintln!("error: {err:#}");
                std::process::exit(1);
            }
        }
    }
    if matches!(cli.command, Command::Stop) {
        match ControlClient::connect(&paths).await {
            Ok(client) => {
                let _: Value = client.post("/v1/shutdown", &json!({})).await?;
                println!("daemon stopped");
            }
            Err(_) => println!("daemon is not running"),
        }
        return Ok(());
    }

    if let Command::Autostart { state } = &cli.command {
        match state.as_str() {
            "on" => {
                // Stop a manually started daemon so launchd (systemd) owns the process.
                if let Ok(client) = ControlClient::connect(&paths).await {
                    let _: Value = client.post("/v1/shutdown", &json!({})).await?;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                paths.ensure()?;
                let plist = autostart::enable(&paths.daemon_log())?;
                println!("the daemon now starts at login ({})", plist.display());
                #[cfg(target_os = "linux")]
                {
                    let lingering = std::env::var("USER")
                        .map(|u| {
                            std::path::Path::new("/var/lib/systemd/linger")
                                .join(u)
                                .exists()
                        })
                        .unwrap_or(false);
                    if !lingering {
                        println!(
                            "To keep it running while nobody is logged in (a server): sudo loginctl enable-linger $USER"
                        );
                    }
                }
            }
            "off" => {
                let removed = autostart::disable()?;
                println!(
                    "{}",
                    if removed {
                        "autostart disabled"
                    } else {
                        "autostart was not enabled"
                    }
                );
            }
            _ => println!(
                "autostart is {}",
                if autostart::is_enabled() { "on" } else { "off" }
            ),
        }
        return Ok(());
    }

    if let Command::Activity { hook: true } = &cli.command {
        // Never slow down or break the agent: no daemon needed, errors ignored.
        use std::io::Read;
        let mut input = Vec::new();
        let _ = std::io::stdin().take(256 * 1024).read_to_end(&mut input);
        if let Ok(value) = serde_json::from_slice::<Value>(&input) {
            let marks = agonso_core::agents::activity::Marks::new(paths.activity_marks());
            let _ = agonso_core::agents::activity::record_hook(&marks, &value);
        }
        return Ok(());
    }

    if let Command::Steer { .. } = &cli.command {
        use std::io::Read;
        let mut input = Vec::new();
        let _ = std::io::stdin()
            .take(64 * 1024 * 1024)
            .read_to_end(&mut input);
        // What a tool returned may be large and is not needed.
        if let Ok(value) = serde_json::from_slice::<Value>(&input)
            && let Ok(client) = ControlClient::connect(&paths).await
            && let Ok(Some(output)) = client
                .post::<_, Option<Value>>(
                    "/v1/steer/take",
                    &serde_json::json!({
                        "hook_event_name": value["hook_event_name"],
                        "session_id": value["session_id"],
                        "agent_id": value["agent_id"],
                    }),
                )
                .await
        {
            println!("{output}");
        }
        return Ok(());
    }

    if let Command::Ask { .. } = &cli.command {
        // Silence means "no opinion": Claude Code's own dialog decides.
        // Sessions Agonso started are answered in their terminal.
        if std::env::var_os("AGONSO_SESSION").is_some() {
            return Ok(());
        }
        use std::io::Read;
        let mut input = Vec::new();
        let _ = std::io::stdin()
            .take(8 * 1024 * 1024)
            .read_to_end(&mut input);
        if let Ok(value) = serde_json::from_slice::<Value>(&input)
            && let Ok(client) = ControlClient::connect(&paths).await
            && let Ok(Some(decision)) = client
                .post::<_, Option<Value>>("/v1/questions", &value)
                .await
        {
            println!("{decision}");
        }
        return Ok(());
    }

    if let Command::Context { hook: true } = &cli.command {
        // Never slow down or break an agent's start: no daemon, no context.
        let text = tokio::time::timeout(Duration::from_secs(4), async {
            let client = ControlClient::connect(&paths).await.ok()?;
            let reply: Value = client.get("/v1/context").await.ok()?;
            reply
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .await
        .ok()
        .flatten();
        if let Some(text) = text {
            println!(
                "{}",
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "SessionStart",
                        "additionalContext": text,
                    }
                })
            );
        }
        return Ok(());
    }

    let client = ensure_daemon(&paths).await?;
    let out = output::Output { json: cli.json };
    match cli.command {
        Command::Ask { .. } | Command::Steer { .. } => unreachable!("handled above"),
        Command::Daemon | Command::Stop | Command::Autostart { .. } => unreachable!(),
        Command::Status => {
            let status: StatusView = client.get("/v1/status").await?;
            // Older daemons have no usage endpoint.
            let usage: Option<UsageView> = client.get("/v1/usage").await.ok();
            out.status(&status, usage.as_ref())?;
        }
        Command::Usage { refresh } => {
            if !agonso_core::edition::RELAY_PLANS {
                anyhow::bail!("relay usage and plans are not part of this edition");
            }
            let view: UsageView = if refresh {
                client
                    .post("/v1/usage/refresh", &serde_json::json!({}))
                    .await?
            } else {
                client.get("/v1/usage").await?
            };
            out.usage(&view)?;
        }
        Command::Pair => pair_host(&client, &out).await?,
        Command::Add { code, yes } => pair_guest(&client, &out, &code.join("-"), yes).await?,
        Command::Remove { machine } => {
            note_machine(&client, &machine).await;
            let _: Value = client
                .delete(&format!("/v1/circle/members/{}", urlencode(&machine)))
                .await?;
            println!("removed {machine} from the circle");
        }
        Command::Leave => {
            let left: Value = client.post("/v1/circle/leave", &json!({})).await?;
            println!("left the circle");
            if left["controller_told"] == json!(false) {
                println!(
                    "the controller could not be reached: remove this machine there too \
                     (agonso remove <machine>)"
                );
            }
            if left["new_identity"] == json!(true) {
                println!("Agonso restarts with a new machine key");
            }
        }
        Command::Expose {
            name,
            port,
            to,
            protocol,
            description,
        } => {
            let request = ExposeRequest {
                name,
                port,
                host: None,
                protocol: Some(protocol),
                description,
                allow: to,
            };
            let service: agonso_core::services::ServiceInfo =
                client.post("/v1/services", &request).await?;
            out.value(&service, || {
                let who = match &service.visibility {
                    agonso_core::services::Visibility::Circle => "the whole circle".to_string(),
                    agonso_core::services::Visibility::Machines { ids } => {
                        format!("{} machine(s)", ids.len())
                    }
                };
                format!(
                    "exposed '{}' (127.0.0.1:{}) to {who}",
                    service.name, service.port
                )
            })?;
        }
        Command::Unexpose { name } => {
            let _: Value = client
                .delete(&format!("/v1/services/{}", urlencode(&name)))
                .await?;
            println!("'{name}' is no longer exposed");
        }
        Command::Services => {
            let view: ServicesView = client.get("/v1/services").await?;
            out.services(&view)?;
        }
        Command::Forward { target, port } => {
            let Some((service, machine)) = target.rsplit_once('.') else {
                bail!("use <service>.<machine>, e.g. web.mac-studio");
            };
            let request = ForwardRequest {
                machine: machine.into(),
                service: service.into(),
                local_port: port,
            };
            let view: ForwardView = client.post("/v1/forwards", &request).await?;
            out.value(&view, || {
                format!(
                    "{}.{} is now on 127.0.0.1:{}",
                    view.service, view.machine.slug, view.local_port
                )
            })?;
        }
        Command::Unforward { port } => {
            let _: Value = client.delete(&format!("/v1/forwards/{port}")).await?;
            println!("stopped forwarding port {port}");
        }
        Command::Workshop { command } => {
            workshop(&client, &out, command.unwrap_or(WorkshopCommand::List)).await?
        }
        Command::Pipe { machine, service } => {
            pipe::run(&client, &machine, &service).await?;
        }
        Command::Ssh {
            machine,
            args,
            share,
            unshare,
        } => {
            if share || unshare {
                let view: SshView = client
                    .post("/v1/ssh/share", &SshShareRequest { on: share })
                    .await?;
                out.value(&view, || ssh_summary(&view))?;
                return Ok(());
            }
            let view: SshView = client.get("/v1/ssh").await?;
            let Some(target) = machine else {
                out.value(&view, || ssh_summary(&view))?;
                return Ok(());
            };
            let host = find_ssh_host(&view, &target)?;
            if host.machine.slug != target.trim().trim_end_matches(".agonso").to_lowercase()
                && host.machine.name.to_lowercase() != target.trim().to_lowercase()
            {
                eprintln!("{target} → {}", host.machine.slug);
            }
            use std::os::unix::process::CommandExt;
            let err = std::process::Command::new("ssh")
                .arg(&host.alias)
                .args(&args)
                .exec();
            bail!("running ssh: {err}");
        }
        Command::Code { target, print } => {
            let (machine, path) = resolve_code_target(&client, &target).await?;
            let opened: VsCodeOpened = client
                .post("/v1/vscode/open", &VsCodeOpenRequest { machine, path })
                .await?;
            if opened.local_port.is_some() && !print {
                std::process::Command::new("/usr/bin/open")
                    .arg(&opened.url)
                    .status()?;
            }
            out.value(&opened, || {
                if opened.local_port.is_some() {
                    format!(
                        "VS Code on {} ({}): {}",
                        opened.machine.name, opened.path, opened.url
                    )
                } else {
                    format!("opened {} in VS Code", opened.path)
                }
            })?;
        }
        Command::Integrations { command } => {
            let views: Vec<agonso_core::integrations::IntegrationView> =
                match command.unwrap_or(IntegrationsCommand::List) {
                    IntegrationsCommand::List => client.get("/v1/integrations").await?,
                    IntegrationsCommand::Connect { id } => {
                        client
                            .post(
                                "/v1/integrations",
                                &IntegrationRequest { id, connect: true },
                            )
                            .await?
                    }
                    IntegrationsCommand::Disconnect { id } => {
                        client
                            .post(
                                "/v1/integrations",
                                &IntegrationRequest { id, connect: false },
                            )
                            .await?
                    }
                };
            out.value(&views, || {
                use agonso_core::integrations::IntegrationState as S;
                views
                    .iter()
                    .filter(|v| v.detected)
                    .map(|v| {
                        let state = match &v.state {
                            S::Connected => "connected".to_string(),
                            S::NotConnected if v.enabled => "not connected yet".into(),
                            S::NotConnected => "off".into(),
                            S::Manual => "your own agonso entry (left alone)".into(),
                            S::Unsupported { reason } => format!("needs manual setup: {reason}"),
                        };
                        format!(
                            "  {:<14} {:<36} {state}\n                 {}",
                            v.id, v.name, v.config_path
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
        }
        Command::Project { command } => {
            project(&client, &out, command.unwrap_or(ProjectCommand::List)).await?
        }
        Command::Console { command } => {
            console(&client, &out, command.unwrap_or(ConsoleCommand::List)).await?
        }
        Command::Credentials { command } => {
            credentials(&client, &out, command.unwrap_or(CredentialsCommand::List)).await?
        }
        Command::Context { .. } => {
            let reply: Value = client.get("/v1/context").await?;
            let text = reply
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            out.value(&reply, || text.trim_end().to_string())?;
        }
        Command::Activity { .. } => {
            let view: ActivityView = client.get("/v1/activity").await?;
            let reply = serde_json::to_value(&view)?;
            out.value(&reply, || output::activity(&view))?;
        }
        Command::Board { command } => {
            board(
                &client,
                &out,
                command.unwrap_or(BoardCommand::Show {
                    machine: None,
                    thread: None,
                }),
            )
            .await?
        }
        Command::Isolate { machine, off } => {
            let view: IsolationView = match machine {
                Some(machine) => {
                    eprintln!("Confirm on this Mac's screen…");
                    client
                        .post(
                            "/v1/isolation",
                            &IsolationRequest {
                                machine,
                                isolated: !off,
                            },
                        )
                        .await?
                }
                None => client.get("/v1/isolation").await?,
            };
            out.value(&view, || {
                if view.machines.is_empty() {
                    "No machine is isolated.".to_string()
                } else {
                    let names: Vec<String> = view
                        .machines
                        .iter()
                        .map(|m| format!("{} ({})", m.name, m.slug))
                        .collect();
                    format!(
                        "Isolated (reached only through their board): {}",
                        names.join(", ")
                    )
                }
            })?;
        }
        Command::Vault { command } => vault(&client, &out, command).await?,
        Command::Push { command } => match command {
            Some(PushCommand::Test) => {
                let result: PushTestResult = client.post("/v1/push/test", &json!({})).await?;
                out.value(&result, || {
                    format!(
                        "Sent a test notification to {} phone{}.",
                        result.sent,
                        if result.sent == 1 { "" } else { "s" }
                    )
                })?;
            }
            None => {
                let view: PushView = client.get("/v1/push").await?;
                out.value(&view, || push_text(&view))?;
            }
        },
        Command::Agents => {
            let view: AgentsView = client.get("/v1/agents").await?;
            out.agents(&view)?;
        }
        Command::Agent { command } => agent(&client, &out, command).await?,
        Command::External { command } => {
            external(&client, &out, command.unwrap_or(ExternalCommand::List)).await?
        }
        Command::Models { command } => {
            match command.unwrap_or(ModelsCommand::List) {
                ModelsCommand::List => {
                    let view: ModelsView = client.get("/v1/models").await?;
                    out.models(&view)?;
                }
                ModelsCommand::Share { server, to } => {
                    let service: agonso_core::services::ServiceInfo = client
                        .post("/v1/models/share", &ShareModelRequest { server, allow: to })
                        .await?;
                    println!(
                        "sharing {} (port {}) with the circle as '{}'",
                        service.description.unwrap_or_default(),
                        service.port,
                        service.name
                    );
                }
                ModelsCommand::Unshare { server } => {
                    let _: Value = client
                        .delete(&format!("/v1/models/share/{}", urlencode(&server)))
                        .await?;
                    println!("stopped sharing {server}");
                }
                ModelsCommand::Register { server } => {
                    let access: agonso_core::models::ServerAccess = client
                        .post(
                            &format!("/v1/models/register/{}", urlencode(&server)),
                            &serde_json::json!({}),
                        )
                        .await?;
                    out.value(&access, || match access.state.as_str() {
                    "approved" => format!("Agonso already has a key for {server}."),
                    "pending" => format!(
                        "Asked {server} for access. Approve \"Agonso\" in the DeepFellow Local MLX menu bar app (Apps & Keys)."
                    ),
                    other => format!(
                        "{server}: {other}{}",
                        access.message.as_deref().map(|m| format!(" ({m})")).unwrap_or_default()
                    ),
                })?;
                }
                ModelsCommand::Key { server, key, clear } => {
                    let key = if clear {
                        None
                    } else {
                        match key {
                            Some(key) => Some(key),
                            None => {
                                if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                                    eprint!("API key for {server}: ");
                                }
                                let mut line = String::new();
                                std::io::stdin().read_line(&mut line)?;
                                Some(line.trim().to_string()).filter(|k| !k.is_empty())
                            }
                        }
                    };
                    let given = key.is_some();
                    let access: agonso_core::models::ServerAccess = client
                        .post(
                            &format!("/v1/models/key/{}", urlencode(&server)),
                            &serde_json::json!({ "key": key }),
                        )
                        .await?;
                    out.value(&access, || {
                    if given {
                        format!("Agonso uses this key for {server} on this machine; it is not shared.")
                    } else {
                        format!("Dropped the key for {server}.")
                    }
                })?;
                }
                ModelsCommand::Forget { server } => {
                    let _: agonso_core::models::ServerAccess = client
                        .delete(&format!("/v1/models/register/{}", urlencode(&server)))
                        .await?;
                    println!(
                        "Forgot Agonso's key for {server}. Remove \"Agonso\" under Apps & Keys in the server too; `agonso models register {server}` asks again."
                    );
                }
            }
        }
        Command::Discover => {
            let candidates: Vec<agonso_core::services::ServiceInfo> =
                client.get("/v1/services/candidates").await?;
            out.value(&candidates, || {
                if candidates.is_empty() {
                    return "Nothing new to expose (no running Docker containers with published ports or model servers).".into();
                }
                let mut text = String::from("Worth exposing (nothing is shared until you do):\n");
                for c in &candidates {
                    let command = if c.protocol == "openai" {
                        format!("agonso models share {}", c.name)
                    } else {
                        format!("agonso expose {} {} --protocol {}", c.name, c.port, c.protocol)
                    };
                    text.push_str(&format!("  {:<24} {:<40} {command}\n", c.name, c.description.clone().unwrap_or_default()));
                }
                text
            })?;
        }
        Command::Desktop { command } => match command {
            DesktopCommand::Share { to } => {
                let view: DesktopShareView = client
                    .post("/v1/desktop/share", &json!({ "allow": to }))
                    .await?;
                out.value(&view, || {
                    "this Mac's screen is shared with the circle".into()
                })?;
            }
            DesktopCommand::Unshare => {
                let view: DesktopShareView = client.delete("/v1/desktop/share").await?;
                out.value(&view, || "screen sharing through Agonso is off".into())?;
            }
            DesktopCommand::Open { machine } => {
                note_machine(&client, &machine).await;
                let opened: DesktopOpened = client
                    .post("/v1/desktop/open", &DesktopOpenRequest { machine })
                    .await?;
                out.value(&opened, || {
                    let mut text = format!("opening {} ({})", opened.machine.name, opened.url);
                    if opened.machine.connection.as_deref() == Some("relay") {
                        text.push_str(&format!(
                            "\nnote: no direct connection to {} — the screen goes through the relay, \
                             so expect a slower picture than on a direct connection",
                            opened.machine.name
                        ));
                    }
                    text
                })?;
            }
        },
        Command::Mcp => agonso_core::mcp::serve_stdio(client.clone()).await?,
        Command::Approvals { approve, on } => {
            let view: ApprovalsView = match approve {
                Some(path) => {
                    client
                        .post(
                            "/v1/approvals",
                            &ApproveOnRequest {
                                machine: on,
                                path,
                                hash: None,
                            },
                        )
                        .await?
                }
                None => client.get("/v1/approvals").await?,
            };
            out.value(&view, || {
                if view.items.is_empty() {
                    return "nothing waits for approval".into();
                }
                view.items
                    .iter()
                    .map(|i| {
                        format!(
                            "  {:<12} {:<40} from {:<16}{}",
                            i.machine.slug,
                            i.path,
                            i.author_name,
                            if i.can_approve {
                                ""
                            } else {
                                "  (approve on that machine)"
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
        }
        Command::Update {
            check,
            restart,
            force,
        } => update(&client, &out, check, restart, force).await?,
        Command::Doctor => {
            let report: DoctorReport = client.get("/v1/doctor").await?;
            out.value(&report, || {
                report
                    .checks
                    .iter()
                    .map(|c| {
                        let mark = match c.status.as_str() {
                            "ok" => "✓",
                            "warn" => "!",
                            _ => "✗",
                        };
                        format!("{mark} {:<20} {}", c.name, c.detail)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
        }
        Command::Config {
            command,
            machine,
            all,
        } => {
            if let Some(m) = &machine {
                note_machine(&client, m).await;
            }
            match command.unwrap_or(ConfigCommand::Show) {
                ConfigCommand::Show => {
                    let path = match &machine {
                        Some(m) => format!("/v1/machines/{}/config", urlencode(m)),
                        None => "/v1/config".to_string(),
                    };
                    let config: Value = client.get(&path).await?;
                    println!("{}", serde_json::to_string_pretty(&config)?);
                }
                ConfigCommand::Set { key, value } => {
                    let mut patch = ConfigPatch::default();
                    let mut relay = None;
                    match key.as_str() {
                        "relay-url" | "relay" => {
                            // Checked here first, for a clear error before anything is sent.
                            relay = Some(agonso_core::config::RelayChoice::parse(&value)?);
                            patch.relay = Some(value);
                        }
                        "machine-name" | "machine_name" | "name" => {
                            patch.machine_name = Some(value)
                        }
                        "allow-remote-agents" | "allow_remote_agents" => {
                            patch.allow_remote_agents = Some(parse_bool(&value)?)
                        }
                        "rendezvous-url" | "rendezvous_url" => patch.rendezvous_url = Some(value),
                        "auto-update" | "auto_update" => {
                            patch.auto_update = Some(parse_bool(&value)?)
                        }
                        "update-channel" | "update_channel" => patch.update_channel = Some(value),
                        "auto-forward-ports" | "auto_forward_session_ports" => {
                            patch.auto_forward_session_ports = Some(parse_bool(&value)?)
                        }
                        "auto-expose-docker" | "auto_expose_docker" => {
                            patch.auto_expose_docker = Some(parse_bool(&value)?)
                        }
                        "auto-mount" | "auto_mount_projects" => {
                            patch.auto_mount_projects = Some(parse_bool(&value)?)
                        }
                        "auto-share-screen" | "auto_share_screen" => {
                            patch.auto_share_screen = Some(parse_bool(&value)?)
                        }
                        "auto-share-models" | "auto_share_models" => {
                            patch.auto_share_models = Some(parse_bool(&value)?)
                        }
                        "keep-awake" | "keep_awake" => patch.keep_awake = Some(parse_bool(&value)?),
                        "external-sessions" | "external_sessions" => {
                            patch.external_sessions = Some(parse_bool(&value)?)
                        }
                        "share-external-with-controller" | "share_external_with_controller" => {
                            patch.share_external_with_controller = Some(parse_bool(&value)?)
                        }
                        "phones-answer-external" | "phones_answer_external" => {
                            patch.phones_answer_external = Some(parse_bool(&value)?)
                        }
                        "share-external-with-circle" | "share_external_with_circle" => {
                            patch.share_external_with_circle = Some(parse_bool(&value)?)
                        }
                        "workshop-auto-approve" | "workshop_auto_approve" => {
                            patch.workshop_auto_approve = Some(parse_bool(&value)?)
                        }
                        "auto-share-ssh" | "auto_share_ssh" => {
                            patch.auto_share_ssh = Some(parse_bool(&value)?)
                        }
                        "ssh-client-config" | "ssh_client_config" => {
                            patch.ssh_client_config = Some(parse_bool(&value)?)
                        }
                        "auto-share-session-folders" | "auto_share_session_folders" => {
                            patch.auto_share_session_folders = Some(parse_bool(&value)?)
                        }
                        "session-mcp" | "session_mcp" => {
                            patch.session_mcp = Some(parse_bool(&value)?)
                        }
                        "board-agent" | "board_agent" => {
                            // `off` / `none` takes the agent away.
                            let agent = match value.trim() {
                                "" | "off" | "none" | "null" => Value::Null,
                                name => Value::String(name.to_string()),
                            };
                            patch.other = Some(serde_json::Map::from_iter([(
                                "board_agent".to_string(),
                                agent,
                            )]));
                        }
                        "remote-approvers" | "remote_approvers" => {
                            patch.remote_approvers = Some(
                                value
                                    .split(',')
                                    .map(|v| v.trim().to_string())
                                    .filter(|v| !v.is_empty())
                                    .collect(),
                            )
                        }
                        // Any other setting by its config.json key; the value is
                        // JSON if it parses (numbers, lists, objects), else text.
                        other => {
                            let parsed = serde_json::from_str::<Value>(&value)
                                .unwrap_or_else(|_| Value::String(value.clone()));
                            let mut map = serde_json::Map::new();
                            map.insert(other.replace('-', "_"), parsed);
                            patch.other = Some(map);
                        }
                    }
                    if all {
                        let results: Vec<MachineConfigResult> =
                            client.patch("/v1/circle/config", &patch).await?;
                        out.value(&results, || {
                            results
                                .iter()
                                .map(|r| match (&r.error, &r.config, &relay) {
                                    (Some(err), _, _) => format!("✗ {}: {err}", r.machine.name),
                                    // Versions before relay-url ignore it.
                                    (None, Some(config), Some(relay))
                                        if !relay_applied(config, relay) =>
                                    {
                                        format!(
                                            "✗ {}: not changed (its Agonso is too old for relay-url; update it first)",
                                            r.machine.name
                                        )
                                    }
                                    (None, _, _) => format!("✓ {}", r.machine.name),
                                })
                                .chain(relay.as_ref().map(|_| RELAY_RESTART_NOTE.to_string()))
                                .collect::<Vec<_>>()
                                .join("\n")
                        })?;
                    } else if let Some(m) = &machine {
                        let _: Value = client
                            .patch(&format!("/v1/machines/{}/config", urlencode(m)), &patch)
                            .await?;
                        println!("saved on {m}");
                        if relay.is_some() {
                            println!("{RELAY_RESTART_NOTE}");
                        }
                    } else {
                        let _: Value = client.patch("/v1/config", &patch).await?;
                        println!("saved");
                        if relay.is_some() {
                            let status: Value = client.get("/v1/status").await?;
                            if status["relay_restart_pending"].as_bool().unwrap_or(false) {
                                println!("{RELAY_RESTART_NOTE}");
                            } else {
                                println!("This Mac already uses that relay.");
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Printed after `config set relay-url`.
const RELAY_RESTART_NOTE: &str = "Agonso restarts to switch relays as soon as no agent session \
runs (`agonso status` shows the relay in use).";

/// Whether a machine's settings now hold `relay` (an older daemon ignores it).
fn relay_applied(
    config: &agonso_core::config::Config,
    relay: &agonso_core::config::RelayChoice,
) -> bool {
    let mut expected = config.clone();
    relay.apply(&mut expected);
    expected.relay_url == config.relay_url && expected.disable_relay == config.disable_relay
}

async fn pair_host(client: &ControlClient, out: &output::Output) -> Result<()> {
    let mut job: PairingView = client.post("/v1/circle/pair/host", &json!({})).await?;
    if let PairingState::ShowingCode { code, .. } = &job.state {
        if out.json {
            println!("{}", serde_json::to_string(&job)?);
        } else {
            println!();
            println!("  On your controller, run:   agonso add {code}");
            println!("  or type this code in the Agonso app:");
            println!();
            println!("      {code}");
            println!();
            println!("  The code works once and expires in 10 minutes. Waiting...");
            println!("  Before joining, this Mac asks on its screen, with check words");
            println!("  that your controller shows too.");
        }
    }
    loop {
        tokio::time::sleep(Duration::from_millis(700)).await;
        job = client.get(&format!("/v1/circle/pair/{}", job.id)).await?;
        match &job.state {
            PairingState::Done {
                circle_name,
                machine_name,
            } => {
                out.value(&job, || {
                    format!("joined '{circle_name}' (controller: {machine_name})")
                })?;
                return Ok(());
            }
            PairingState::Failed { error } => bail!("pairing failed: {error}"),
            PairingState::Cancelled => bail!("pairing cancelled"),
            _ => {}
        }
    }
}

async fn pair_guest(
    client: &ControlClient,
    out: &output::Output,
    code: &str,
    yes: bool,
) -> Result<()> {
    let mut job: PairingView = client
        .post(
            "/v1/circle/pair/guest",
            &GuestPairRequest { code: code.into() },
        )
        .await?;
    loop {
        match &job.state {
            PairingState::AwaitingConfirmation { request } => {
                let accept = yes || {
                    if !request.check.is_empty() {
                        println!("Check words: {}", request.check);
                        println!("(the machine you add shows the same words before it joins)");
                    }
                    print!(
                        "Add \"{}\" ({}, {}) to your circle? [y/N] ",
                        request.name,
                        request.platform,
                        &request.id.to_string()[..10]
                    );
                    std::io::stdout().flush()?;
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line)?;
                    matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
                };
                job = client
                    .post(
                        &format!("/v1/circle/pair/{}/confirm", job.id),
                        &ConfirmRequest { accept },
                    )
                    .await?;
                continue;
            }
            PairingState::Done {
                machine_name,
                circle_name,
            } => {
                out.value(&job, || format!("added {machine_name} to '{circle_name}'"))?;
                return Ok(());
            }
            PairingState::Failed { error } => bail!("pairing failed: {error}"),
            PairingState::Cancelled => bail!("not added"),
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        job = client.get(&format!("/v1/circle/pair/{}", job.id)).await?;
    }
}

async fn workshop(
    client: &ControlClient,
    out: &output::Output,
    command: WorkshopCommand,
) -> Result<()> {
    match command {
        WorkshopCommand::List => {
            let view: WorkshopView = client.get("/v1/workshop").await?;
            out.workshop(&view)?;
        }
        WorkshopCommand::Path => {
            let view: WorkshopView = client.get("/v1/workshop").await?;
            println!("{}", view.dir);
        }
        WorkshopCommand::Approve { path } => {
            let _: WorkshopView = client
                .post(
                    "/v1/workshop/approve",
                    &ApproveRequest {
                        path: path.clone(),
                        hash: None,
                    },
                )
                .await?;
            println!("approved {path}");
        }
        WorkshopCommand::Sync => {
            let view: WorkshopView = client.post("/v1/workshop/sync", &json!({})).await?;
            out.workshop(&view)?;
        }
        WorkshopCommand::Instructions => {
            let view: WorkshopView = client.get("/v1/workshop").await?;
            println!(
                "{}",
                agonso_core::workshop::link::agent_instructions(&view.dir)
            );
        }
        WorkshopCommand::Link { dir, global } => {
            let project_dir = match (&dir, global) {
                (Some(dir), _) => Some(std::fs::canonicalize(dir)?.display().to_string()),
                (None, true) => None,
                (None, false) => Some(std::env::current_dir()?.display().to_string()),
            };
            let result: WorkshopLinkResult = client
                .post(
                    "/v1/workshop/link",
                    &WorkshopLinkRequest {
                        project_dir,
                        global,
                    },
                )
                .await?;
            out.value(&result, || {
                let mut text = if result.files.is_empty() {
                    "already up to date".to_string()
                } else {
                    format!("updated:\n  {}", result.files.join("\n  "))
                };
                text.push_str(&format!("\nFor MCP tools as well: {}", result.mcp_hint));
                text
            })?;
        }
        WorkshopCommand::Versions { path } => {
            let view: WorkshopView = client.get("/v1/workshop").await?;
            let entry = view
                .entries
                .iter()
                .find(|e| e.entry.path == path)
                .ok_or_else(|| anyhow::anyhow!("no workshop file {path}"))?;
            out.value(&entry.entry.versions, || {
                entry
                    .entry
                    .versions
                    .iter()
                    .map(|v| {
                        format!(
                            "v{:<4} {}{}",
                            v.version,
                            v.file,
                            if v.current { "  (current)" } else { "" }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
        }
        WorkshopCommand::Git {
            remote,
            branch,
            off,
        } => {
            let view: WorkshopView = if off || remote.is_some() || branch.is_some() {
                let current: WorkshopView = client.get("/v1/workshop").await?;
                let remote = if off {
                    None
                } else {
                    remote.or_else(|| current.git.as_ref().map(|g| g.remote.clone()))
                };
                anyhow::ensure!(
                    off || remote.is_some(),
                    "no repository connected: agonso workshop git <remote>"
                );
                client
                    .post(
                        "/v1/workshop/git",
                        &agonso_core::control::types::WorkshopGitRequest { remote, branch },
                    )
                    .await?
            } else {
                client.get("/v1/workshop").await?
            };
            out.value(&view.git, || match &view.git {
                None => "No git repository connected (agonso workshop git <remote>).".into(),
                Some(git) => format!(
                    "{} ({}): {}",
                    git.remote,
                    git.branch,
                    match (&git.error, &git.commit) {
                        (Some(err), _) => format!("error: {err}"),
                        (None, Some(commit)) => format!("in sync at {commit}"),
                        (None, None) => "connected, nothing to store yet".into(),
                    }
                ),
            })?;
        }
        WorkshopCommand::History { path } => {
            let history: Vec<agonso_core::workshop::HistoryEntry> = client
                .get(&format!("/v1/workshop/history?path={}", urlencode(&path)))
                .await?;
            out.value(&history, || {
                if history.is_empty() {
                    return format!("no earlier versions of {path}");
                }
                history
                    .iter()
                    .map(|h| format!("  {:<40} {:>8} bytes  {}", h.id, h.size, h.label))
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
        }
        WorkshopCommand::Restore { path, id } => {
            let _: Value = client
                .post(
                    "/v1/workshop/restore",
                    &WorkshopRestoreRequest {
                        path: path.clone(),
                        id,
                    },
                )
                .await?;
            println!("restored {path}; it will sync as a new version");
        }
    }
    Ok(())
}

/// Machine and session matching `session` (an id or its start).
async fn find_external(
    client: &ControlClient,
    session: &str,
    on: Option<&str>,
) -> Result<(String, ExternalSession)> {
    let view: ExternalView = client.get("/v1/external").await?;
    let keyed: Vec<(String, String)> = view
        .machines
        .iter()
        .map(|m| (m.machine.id.to_string(), m.machine.name.clone()))
        .collect();
    let on = match on {
        None => None,
        Some(o) => match agonso_core::util::match_machine(o, &keyed) {
            agonso_core::util::MachineMatch::Exact(i) => Some(view.machines[i].machine.id),
            agonso_core::util::MachineMatch::Partial(i) => {
                eprintln!("{o} → {}", view.machines[i].machine.slug);
                Some(view.machines[i].machine.id)
            }
            _ => bail!("no machine '{o}' shows its outside sessions to this one"),
        },
    };
    let matches: Vec<(String, ExternalSession)> = view
        .machines
        .iter()
        .filter(|m| on.is_none_or(|o| m.machine.id == o))
        .flat_map(|m| {
            m.sessions
                .iter()
                .filter(|s| s.id.starts_with(session))
                .map(|s| (m.machine.id.to_string(), s.clone()))
        })
        .collect();
    match matches.len() {
        0 => bail!("no recent outside session '{session}' (see `agonso external`)"),
        1 => Ok(matches.into_iter().next().unwrap()),
        n => bail!("'{session}' matches {n} sessions; give more of the id or --on"),
    }
}

async fn external(
    client: &ControlClient,
    out: &output::Output,
    command: ExternalCommand,
) -> Result<()> {
    match command {
        ExternalCommand::List => {
            let view: ExternalView = client.get("/v1/external").await?;
            out.external(&view)?;
        }
        ExternalCommand::Show { session, on, limit } => {
            let (machine, found) = find_external(client, &session, on.as_deref()).await?;
            let transcript: ExternalTranscript = client
                .get(&format!(
                    "/v1/external/{machine}/{}?agent={}&limit={limit}",
                    urlencode(&found.id),
                    found.agent
                ))
                .await?;
            out.transcript(&transcript)?;
        }
        ExternalCommand::Resume {
            session,
            on,
            fork,
            no_fork,
            detach,
        } => {
            let (machine, found) = find_external(client, &session, on.as_deref()).await?;
            let (cols, rows) = crossterm::terminal::size().unwrap_or((120, 36));
            let request = ExternalResumeRequest {
                machine: Some(machine),
                id: found.id.clone(),
                agent: Some(found.agent.clone()),
                fork: if fork {
                    Some(true)
                } else if no_fork {
                    Some(false)
                } else {
                    None
                },
                cols: Some(cols),
                rows: Some(rows),
                prompt: None,
            };
            let started: StartedAgent = client.post("/v1/external/resume", &request).await?;
            let target = format!("{}/{}", started.machine.slug, started.session.id);
            if detach || out.json {
                out.value(&started, || {
                    format!(
                        "continuing \"{}\" in {} — attach with: agonso agent attach {target}",
                        found.title, started.session.title
                    )
                })?;
            } else {
                eprintln!(
                    "continuing \"{}\" on {} — detach with Ctrl-]",
                    found.title, started.machine.name
                );
                attach::run(client, &started.machine.id.to_string(), &started.session.id).await?;
            }
        }
    }
    Ok(())
}

async fn credentials(
    client: &ControlClient,
    out: &output::Output,
    command: CredentialsCommand,
) -> Result<()> {
    let view: CredentialsView = match command {
        CredentialsCommand::List => client.get("/v1/credentials").await?,
        CredentialsCommand::Set { name, agents } => {
            let name = name.trim().to_ascii_uppercase();
            agonso_core::credentials::validate_name(&name)?;
            let value = read_secret(&format!("Value of {name}: "))?;
            client
                .post(
                    "/v1/credentials",
                    &SetCredentialRequest {
                        name,
                        value,
                        agents,
                    },
                )
                .await?
        }
        CredentialsCommand::Remove { name } => {
            client
                .delete(&format!(
                    "/v1/credentials/{}",
                    urlencode(&name.trim().to_ascii_uppercase())
                ))
                .await?
        }
    };
    out.value(&view, || {
        if view.credentials.is_empty() {
            return "No credentials for sandboxed agents on this Mac.\n\
                    Add one with e.g. `agonso credentials set CLAUDE_CODE_OAUTH_TOKEN` \
                    (the value comes from `claude setup-token`)."
                .to_string();
        }
        let width = view
            .credentials
            .iter()
            .map(|c| c.name.len())
            .max()
            .unwrap_or(4);
        let mut text = format!(
            "Given to agents in containers on this Mac (values in the Keychain, \"{}\"):\n",
            view.keychain_service
        );
        for c in &view.credentials {
            let agents = if c.agents.is_empty() {
                "every agent".to_string()
            } else {
                c.agents.join(", ")
            };
            let missing = if c.stored {
                ""
            } else {
                "  (no value in the Keychain)"
            };
            text.push_str(&format!("  {:<width$}  → {agents}{missing}\n", c.name));
        }
        text.push_str("\nNative sessions use your own logins; credentials never leave this Mac.");
        text
    })
}

/// Read a secret: without echo from a terminal, else one line from stdin.
fn read_secret(prompt: &str) -> Result<String> {
    use std::io::{IsTerminal, Read, Write};
    if !std::io::stdin().is_terminal() {
        let mut value = String::new();
        std::io::stdin().read_to_string(&mut value)?;
        return Ok(value.trim().to_string());
    }
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, read};
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    crossterm::terminal::enable_raw_mode()?;
    let mut value = String::new();
    let result = loop {
        match read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    break Err(anyhow::anyhow!("cancelled"));
                }
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char(c) => value.push(c),
                _ => {}
            },
            Ok(Event::Paste(text)) => value.push_str(&text),
            Ok(_) => {}
            Err(err) => break Err(err.into()),
        }
    };
    crossterm::terminal::disable_raw_mode()?;
    eprintln!();
    result?;
    Ok(value.trim().to_string())
}

async fn console(
    client: &ControlClient,
    out: &output::Output,
    command: ConsoleCommand,
) -> Result<()> {
    let status: StatusView = client.get("/v1/status").await?;
    let is_controller = status.circle.as_ref().is_some_and(|c| c.is_controller);
    match command {
        ConsoleCommand::List => {
            let view: ConsoleView = client.get("/v1/console").await?;
            out.console(&view, is_controller)?;
        }
        ConsoleCommand::Open | ConsoleCommand::Close => {
            let open = matches!(command, ConsoleCommand::Open);
            if !is_controller {
                bail!("run this on the circle's controller (★ in `agonso status`)");
            }
            let patch = ConfigPatch {
                allow_remote_agents: Some(open),
                share_external_with_circle: Some(open),
                ..Default::default()
            };
            let results: Vec<MachineConfigResult> =
                client.patch("/v1/circle/config", &patch).await?;
            out.value(&results, || {
                let mut text = String::new();
                for r in &results {
                    match &r.error {
                        None => {
                            text.push_str(&format!("✓ {} ({})\n", r.machine.name, r.machine.slug))
                        }
                        Some(err) => text.push_str(&format!(
                            "✗ {} ({}): {err}\n",
                            r.machine.name, r.machine.slug
                        )),
                    }
                }
                if open {
                    text.push_str(
                        "\nEvery machine of the circle can now see every agent session (also the \
                         ones started outside Agonso) and start, attach to, type into and stop \
                         Agonso sessions on the others. `agonso console close` undoes it.",
                    );
                } else {
                    text.push_str(
                        "\nSessions are controlled only on their own machine again; outside \
                         sessions are shown only to the controller.",
                    );
                }
                if results.iter().any(|r| r.error.is_some()) {
                    text.push_str("\nRun it again when the machines marked ✗ are online.");
                }
                text
            })?;
        }
    }
    Ok(())
}

/// The console entry for `input` (`slug/id`, or an id or its start), if it
/// is a session started outside Agonso.
async fn find_outside(client: &ControlClient, input: &str) -> Option<ConsoleSession> {
    let view: ConsoleView = client.get("/v1/console").await.ok()?;
    let (machine, id) = match input.split_once('/') {
        Some((m, id)) => (Some(m.to_lowercase()), id),
        None => (None, input),
    };
    let keyed: Vec<(String, String)> = view
        .machines
        .iter()
        .map(|m| (m.machine.id.to_string(), m.machine.name.clone()))
        .collect();
    let machine_id = match machine {
        Some(m) => match agonso_core::util::match_machine(&m, &keyed) {
            agonso_core::util::MachineMatch::Exact(i)
            | agonso_core::util::MachineMatch::Partial(i) => Some(view.machines[i].machine.id),
            _ => return None,
        },
        None => None,
    };
    let matches: Vec<&ConsoleSession> = view
        .sessions
        .iter()
        .filter(|s| machine_id.is_none_or(|m| s.machine.id == m) && s.id.starts_with(id))
        .collect();
    match matches.as_slice() {
        [one] if one.origin == "outside" => Some((*one).clone()),
        _ => None,
    }
}

async fn agent(client: &ControlClient, out: &output::Output, command: AgentCommand) -> Result<()> {
    match command {
        AgentCommand::Start {
            adapter,
            on,
            cwd,
            runtime,
            prompt,
            detach,
            args,
        } => {
            if let Some(on) = &on {
                note_machine(client, on).await;
            }
            let (cols, rows) = crossterm::terminal::size().unwrap_or((120, 36));
            let request = StartAgentRequest {
                machine: on,
                adapter,
                runtime,
                cwd,
                args,
                prompt,
                cols: Some(cols),
                rows: Some(rows),
            };
            let started: StartedAgent = client.post("/v1/agents", &request).await?;
            let target = format!("{}/{}", started.machine.slug, started.session.id);
            if detach || out.json {
                out.value(&started, || {
                    format!(
                        "started {} — attach with: agonso agent attach {target}",
                        started.session.title
                    )
                })?;
            } else {
                eprintln!(
                    "started {} on {} — detach with Ctrl-]",
                    started.session.title, started.machine.name
                );
                attach::run(client, &started.machine.id.to_string(), &started.session.id).await?;
            }
        }
        AgentCommand::Attach { session } => {
            if let Some(found) = find_outside(client, &session).await {
                // Started outside Agonso: continue it in an Agonso session there.
                return external(
                    client,
                    out,
                    ExternalCommand::Resume {
                        session: found.id,
                        on: Some(found.machine.id.to_string()),
                        fork: false,
                        no_fork: false,
                        detach: false,
                    },
                )
                .await;
            }
            let (machine, id) = find_session(client, &session).await?;
            attach::run(client, &machine, &id).await?;
        }
        AgentCommand::Send {
            session,
            text,
            no_enter,
        } => {
            let (machine, id) = find_session(client, &session).await?;
            let body = InputRequest {
                text: text.join(" "),
                enter: !no_enter,
            };
            let _: Value = client
                .post(
                    &format!(
                        "/v1/agents/{}/{}/input",
                        urlencode(&machine),
                        urlencode(&id)
                    ),
                    &body,
                )
                .await?;
        }
        AgentCommand::Peek { session, bytes } => {
            if let Some(found) = find_outside(client, &session).await {
                return external(
                    client,
                    out,
                    ExternalCommand::Show {
                        session: found.id,
                        on: Some(found.machine.id.to_string()),
                        limit: 20,
                    },
                )
                .await;
            }
            let (machine, id) = find_session(client, &session).await?;
            let peek: SessionPeek = client
                .get(&format!(
                    "/v1/agents/{}/{}/peek?bytes={bytes}",
                    urlencode(&machine),
                    urlencode(&id)
                ))
                .await?;
            out.value(&peek, || peek.text.clone())?;
        }
        AgentCommand::Move {
            session,
            to,
            prompt,
            no_mount,
        } => {
            let (machine, id) = find_session(client, &session).await?;
            note_machine(client, &to).await;
            let request = MoveRequest {
                machine: Some(machine),
                session: Some(id),
                path: None,
                to,
                adapter: None,
                prompt,
                mount: Some(!no_mount),
            };
            print_move(out, client.post("/v1/projects/move", &request).await?)?;
        }
        AgentCommand::Stop { session } => {
            let (machine, id) = find_session(client, &session).await?;
            let _: Value = client
                .post(
                    &format!("/v1/agents/{}/{}/stop", urlencode(&machine), urlencode(&id)),
                    &json!({}),
                )
                .await?;
            println!("stopped {id}");
        }
    }
    Ok(())
}

/// Accept `machine/id` or a bare id (looked up across the circle).
async fn project(
    client: &ControlClient,
    out: &output::Output,
    command: ProjectCommand,
) -> Result<()> {
    let split = |target: &str| -> Result<(String, String)> {
        let Some((project, machine)) = target.rsplit_once('.') else {
            bail!("use <project>.<machine>, e.g. shop.mac-studio");
        };
        Ok((project.to_string(), machine.to_string()))
    };
    let here = || -> Result<String> { Ok(std::env::current_dir()?.to_string_lossy().to_string()) };
    match command {
        ProjectCommand::List => {
            let view: ProjectsView = client.get("/v1/projects").await?;
            out.value(&view, || describe_projects(&view))?;
        }
        ProjectCommand::Share {
            path,
            name,
            to,
            read_only,
        } => {
            let path = match path {
                Some(p) => p,
                None => here()?,
            };
            let request = ShareProjectRequest {
                path,
                name,
                allow: to,
                read_only,
                description: None,
            };
            let project: agonso_core::projects::ProjectInfo =
                client.post("/v1/projects/share", &request).await?;
            out.value(&project, || {
                format!(
                    "sharing {} as '{}'{} — other machines: agonso project mount {}.<this machine>",
                    project.path,
                    project.name,
                    if project.read_only {
                        " (read-only)"
                    } else {
                        ""
                    },
                    project.name
                )
            })?;
        }
        ProjectCommand::Unshare { name } => {
            let _: Value = client
                .post(
                    "/v1/projects/unshare",
                    &UnshareProjectRequest { name: name.clone() },
                )
                .await?;
            println!("stopped sharing {name}");
        }
        ProjectCommand::Mount { target } => {
            let (project, machine) = split(&target)?;
            note_machine(client, &machine).await;
            let mount: MountView = client
                .post("/v1/projects/mount", &MountRequest { machine, project })
                .await?;
            out.value(&mount, || {
                format!(
                    "{} from {} is at {}{}",
                    mount.project,
                    mount.machine.name,
                    mount.path,
                    if mount.read_only { " (read-only)" } else { "" }
                )
            })?;
        }
        ProjectCommand::Unmount { target } => {
            let (project, machine) = split(&target)?;
            let _: Value = client
                .post("/v1/projects/unmount", &MountRequest { machine, project })
                .await?;
            println!("unmounted {target}");
        }
        ProjectCommand::Move {
            path,
            to,
            from,
            agent,
            prompt,
            no_mount,
        } => {
            let path = match (path, &from) {
                (Some(p), _) => p,
                (None, None) => here()?,
                (None, Some(_)) => bail!("say which folder or project to move from that machine"),
            };
            note_machine(client, &to).await;
            if let Some(from) = &from {
                note_machine(client, from).await;
            }
            let request = MoveRequest {
                machine: from,
                session: None,
                path: Some(path),
                to,
                adapter: agent,
                prompt,
                mount: Some(!no_mount),
            };
            print_move(out, client.post("/v1/projects/move", &request).await?)?;
        }
    }
    Ok(())
}

fn describe_projects(view: &ProjectsView) -> String {
    let mut lines = Vec::new();
    let shared: Vec<_> = view
        .local
        .iter()
        .filter(|p| !matches!(&p.visibility, agonso_core::services::Visibility::Machines { ids } if ids.is_empty()))
        .collect();
    lines.push("Shared from this machine:".to_string());
    if shared.is_empty() {
        lines.push("  (none — agonso project share <folder>)".into());
    }
    for p in &shared {
        let mut line = format!("  {:<20} {}", p.name, p.path);
        if p.read_only {
            line.push_str("  read-only");
        }
        if p.origin.is_some() {
            line.push_str("  (moved here)");
        }
        lines.push(line);
    }
    for p in view.local.iter().filter(|p| p.moved_to.is_some()) {
        lines.push(format!(
            "  {:<20} {}  → work moved to another machine",
            p.name, p.path
        ));
    }
    lines.push(String::new());
    lines.push("On other machines:".to_string());
    if view.remote.is_empty() {
        lines.push("  (none)".into());
    }
    for remote in &view.remote {
        for p in &remote.projects {
            let mounted = view
                .mounts
                .iter()
                .find(|m| m.machine.id == remote.machine.id && m.project == p.name);
            lines.push(format!(
                "  {:<20} {}  {}",
                format!("{}.{}", p.name, remote.machine.slug),
                p.path,
                match mounted {
                    Some(m) => format!("mounted at {}", m.path),
                    None if view.mounts_supported => "agonso project mount …".into(),
                    None => String::new(),
                }
            ));
        }
    }
    lines.join("\n")
}

fn print_move(out: &output::Output, view: MoveView) -> Result<()> {
    out.value(&view, || {
        let r = &view.result;
        let mut text = format!(
            "moved to {}: {} ({} files, {:.1} MB)",
            view.to.name,
            r.path,
            r.files,
            r.bytes as f64 / 1_000_000.0
        );
        if let Some(session) = &r.session {
            text.push_str(&format!(
                "\n{} {} there as session {} — agonso agent attach {}/{}",
                session.adapter_name,
                if r.resumed {
                    "resumed the conversation"
                } else {
                    "started"
                },
                session.id,
                view.to.slug,
                session.id
            ));
        }
        if let Some(mount) = &view.mount {
            text.push_str(&format!(
                "\nthe moved project is mounted here at {}",
                mount.path
            ));
        }
        text.push_str(&format!(
            "\nmove it back later with: agonso project move {} --from {} --to {}",
            r.project, view.to.slug, view.from.slug
        ));
        text
    })
}

/// `machine:path`, `machine/session`, or `project.machine` → (machine, folder).
/// The host `target` names (alias, slug or machine name; unique prefix ok).
fn find_ssh_host<'a>(view: &'a SshView, target: &str) -> Result<&'a SshHostView> {
    let wanted = target.trim().trim_end_matches(".agonso").to_lowercase();
    let exact: Vec<_> = view
        .hosts
        .iter()
        .filter(|h| {
            h.machine.slug == wanted
                || h.machine.name.to_lowercase() == wanted
                || h.machine.id.to_string() == wanted
        })
        .collect();
    let candidates: Vec<_> = if exact.is_empty() {
        view.hosts
            .iter()
            .filter(|h| {
                h.machine.slug.contains(&wanted) || h.machine.name.to_lowercase().contains(&wanted)
            })
            .collect()
    } else {
        exact
    };
    match candidates.as_slice() {
        [one] => Ok(one),
        [] => bail!(
            "no machine '{target}' shares SSH with this one. On that Mac, turn on System \
             Settings → General → Sharing → Remote Login (Agonso shares it then); \
             `agonso ssh` lists the machines you can reach"
        ),
        many => bail!(
            "'{target}' matches {}; be more specific",
            many.iter()
                .map(|h| h.machine.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn ssh_summary(view: &SshView) -> String {
    let mut text = String::new();
    let here = match (view.remote_login, view.shared) {
        (_, true) => format!("shared with the circle (log in as {})", view.user),
        (true, false) => "not shared (agonso ssh --share)".to_string(),
        (false, _) => "Remote Login is off (System Settings → General → Sharing)".to_string(),
    };
    text.push_str(&format!("SSH on this Mac: {here}\n"));
    if !view.authorized.is_empty() {
        text.push_str(&format!(
            "  may log in here: {}\n",
            view.authorized.join(", ")
        ));
    }
    if view.hosts.is_empty() {
        text.push_str("\nNo other machine shares SSH with this one yet.");
    } else {
        text.push_str("\nReachable with ssh, scp, rsync, git and VS Code Remote-SSH:\n");
        for host in &view.hosts {
            text.push_str(&format!(
                "  ssh {:<28} {} ({}@)\n",
                host.alias, host.machine.name, host.user
            ));
        }
    }
    text.trim_end().to_string()
}

async fn resolve_code_target(client: &ControlClient, target: &str) -> Result<(String, String)> {
    if let Some((machine, path)) = target.split_once(':') {
        return Ok((machine.to_string(), path.to_string()));
    }
    if target.contains('/') {
        let (machine, id) = find_session(client, target).await?;
        let view: AgentsView = client.get("/v1/agents").await?;
        let cwd = view
            .machines
            .iter()
            .filter(|m| m.machine.id.to_string() == machine || m.machine.slug == machine)
            .flat_map(|m| m.sessions.iter())
            .find(|s| s.id == id)
            .map(|s| s.cwd.clone())
            .ok_or_else(|| anyhow::anyhow!("no session '{target}'"))?;
        return Ok((machine, cwd));
    }
    let Some((project, machine)) = target.rsplit_once('.') else {
        bail!("use <project>.<machine>, <machine>:<folder> or <machine>/<session>");
    };
    let view: ProjectsView = client.get("/v1/projects").await?;
    let path = view
        .remote
        .iter()
        .filter(|r| {
            r.machine.slug == machine
                || r.machine.name == machine
                || r.machine.slug.contains(machine)
        })
        .flat_map(|r| r.projects.iter())
        .find(|p| p.name == project)
        .map(|p| p.path.clone())
        .ok_or_else(|| {
            anyhow::anyhow!("no project '{project}' on '{machine}' (see `agonso project`)")
        })?;
    Ok((machine.to_string(), path))
}

/// When `input` names a machine only by part of its name or slug, say which
/// machine that is (`studio → studio-dom`) on stderr, so the user learns the
/// slug used in session ids, service addresses and `ssh <slug>.agonso`.
async fn note_machine(client: &ControlClient, input: &str) {
    let input = input.trim();
    if input.is_empty() || matches!(input, "self" | "local" | "me" | "this") {
        return;
    }
    let Ok(status) = client.get::<StatusView>("/v1/status").await else {
        return;
    };
    let members: Vec<MachineView> = match status.circle {
        Some(circle) => circle.members,
        None => vec![status.me],
    };
    let keyed: Vec<(String, String)> = members
        .iter()
        .map(|m| (m.id.to_string(), m.name.clone()))
        .collect();
    if let agonso_core::util::MachineMatch::Partial(i) =
        agonso_core::util::match_machine(input, &keyed)
    {
        eprintln!("{input} → {}", members[i].slug);
    }
}

async fn find_session(client: &ControlClient, input: &str) -> Result<(String, String)> {
    if let Some((machine, id)) = input.split_once('/') {
        note_machine(client, machine).await;
        return Ok((machine.to_string(), id.to_string()));
    }
    let view: AgentsView = client.get("/v1/agents").await?;
    let matches: Vec<(String, String)> = view
        .machines
        .iter()
        .flat_map(|m| {
            m.sessions
                .iter()
                .filter(|s| s.id.starts_with(input))
                .map(|s| (m.machine.id.to_string(), s.id.clone()))
        })
        .collect();
    match matches.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!("no session '{input}' (see `agonso agents`)"),
        _ => bail!("'{input}' matches several sessions; use machine/id"),
    }
}

/// Connect to the daemon, starting it in the background if necessary.
async fn ensure_daemon(paths: &Paths) -> Result<ControlClient> {
    if let Ok(client) = ControlClient::connect(paths).await {
        return Ok(client);
    }
    // The daemon is restarting into a new version, or a daemon process is
    // still starting up: wait for it instead of starting a second one.
    if agonso_core::updates::restart::in_progress(paths)
        || agonso_core::daemon::instance_running(paths)
    {
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if let Ok(client) = ControlClient::connect(paths).await {
                return Ok(client);
            }
        }
    }
    paths.ensure()?;
    rotate_log(&paths.daemon_log());
    let exe = std::env::current_exe()?;
    agonso_core::launcher::spawn_daemon(&exe, &paths.daemon_log(), &[])
        .context("starting the Agonso daemon")?;
    eprintln!(
        "started the Agonso daemon (log: {})",
        paths.daemon_log().display()
    );
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Ok(client) = ControlClient::connect(paths).await {
            return Ok(client);
        }
    }
    bail!(
        "the daemon did not start; see {}",
        paths.daemon_log().display()
    )
}

/// Keep one previous log once it grows past 10 MB.
fn rotate_log(path: &std::path::Path) {
    if std::fs::metadata(path)
        .map(|m| m.len() > 10 * 1024 * 1024)
        .unwrap_or(false)
    {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
}

fn parse_bool(value: &str) -> Result<bool> {
    match value.to_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => bail!("expected true/false, got '{other}'"),
    }
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("AGONSO_LOG").unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new(
            "info,iroh=warn,noq=warn,portmapper=warn,iroh_relay=warn,nfsserve=warn",
        )
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
}

async fn board(client: &ControlClient, out: &output::Output, command: BoardCommand) -> Result<()> {
    use agonso_core::board::{Note, NoteKind, NoteState, render};
    let show = |view: &BoardView| {
        let notes = render(&view.notes, view.at, |id| {
            view.authors
                .get(id)
                .cloned()
                .unwrap_or_else(|| id.fmt_short().to_string())
        });
        format!(
            "Board of {}{}\n{}",
            view.machine.name,
            if view.machine.isolated {
                " (isolated)"
            } else {
                ""
            },
            if notes.is_empty() {
                "No notes.".to_string()
            } else {
                notes.trim_end().to_string()
            }
        )
    };
    match command {
        BoardCommand::Show { machine, thread } => {
            let mut path = format!(
                "/v1/board?machine={}",
                urlencode(machine.as_deref().unwrap_or("self"))
            );
            if let Some(thread) = thread {
                path.push_str(&format!("&thread={}", urlencode(&thread)));
            }
            let view: BoardView = client.get(&path).await?;
            out.value(&view, || show(&view))?;
        }
        BoardCommand::Post {
            machine,
            text,
            task,
            question,
            ..
        } => {
            let kind = if task {
                NoteKind::Task
            } else if question {
                NoteKind::Question
            } else {
                NoteKind::Thread
            };
            let note: Note = client
                .post(
                    "/v1/board",
                    &BoardPostRequest {
                        machine: Some(machine.clone()),
                        kind,
                        text,
                        reply_to: None,
                        agent: None,
                    },
                )
                .await?;
            out.value(&note, || {
                format!("Left note {} on {machine}'s board.", note.id)
            })?;
        }
        BoardCommand::Reply { machine, id, text } => {
            let note: Note = client
                .post(
                    "/v1/board",
                    &BoardPostRequest {
                        machine: Some(machine.clone()),
                        kind: NoteKind::Reply,
                        text,
                        reply_to: Some(id.clone()),
                        agent: None,
                    },
                )
                .await?;
            out.value(&note, || {
                format!("Answered {id} on {machine}'s board ({}).", note.id)
            })?;
        }
        BoardCommand::Mark { id, state } => {
            let state = match state.as_str() {
                "taken" => NoteState::Taken,
                "done" => NoteState::Done,
                "closed" => NoteState::Closed,
                _ => NoteState::Open,
            };
            let note: Note = client
                .post("/v1/board/mark", &BoardMarkRequest { id, state })
                .await?;
            out.value(&note, || {
                format!(
                    "{} is {}.",
                    note.id,
                    json!(note.state).as_str().unwrap_or("?")
                )
            })?;
        }
        BoardCommand::Approve {
            machine,
            id,
            decline,
        } => {
            let note: Note = client
                .post(
                    "/v1/board/approve",
                    &BoardApproveRequest {
                        machine: Some(machine.clone()),
                        id,
                        approve: !decline,
                    },
                )
                .await?;
            out.value(&note, || {
                if decline {
                    format!("Declined {} on {machine}'s board.", note.id)
                } else {
                    format!(
                        "Approved {}: the board's agent on {machine} starts on it.",
                        note.id
                    )
                }
            })?;
        }
        BoardCommand::Watch => {
            // Start from now: only notes that arrive from here on.
            let mut since = agonso_core::util::now_secs();
            let mut seen = std::collections::HashSet::new();
            loop {
                let view: BoardView = client
                    .get(&format!("/v1/board?since={since}&wait=60"))
                    .await?;
                let mut printed = false;
                for note in &view.notes {
                    // A note changes (answers, state): print each version once.
                    if seen.insert((note.id.clone(), note.updated_at)) {
                        println!("{}", serde_json::to_string(note)?);
                        printed = true;
                    }
                }
                std::io::stdout().flush()?;
                // Times are in seconds: what changed in the second just read
                // comes back once more, so don't ask again within it.
                if !printed && !view.notes.is_empty() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                seen.retain(|(_, at)| *at + 5 >= view.at);
                since = view.at;
            }
        }
    }
    Ok(())
}

#[derive(Subcommand)]
enum PushCommand {
    /// Send a test notification to every phone now.
    Test,
}

fn push_text(view: &PushView) -> String {
    let mut lines = Vec::new();
    match (&view.url, view.sends) {
        (Some(url), true) => lines.push(format!(
            "Pushes what waits here to your phones through {url}."
        )),
        (Some(_), false) => {
            lines.push("Push notifications are off on this machine (push_notifications).".into())
        }
        (None, _) => lines.push("No push service is set (push_url).".into()),
    }
    if let Some(device) = &view.device {
        lines.push(format!("This device receives pushes (app {}).", device.app));
    }
    if view.phones.is_empty() {
        if view.sends {
            lines.push("No phone has turned on notifications in Agonso yet.".into());
        }
    } else {
        for phone in &view.phones {
            let approvals = if phone.approvals {
                ", approvals too"
            } else {
                ""
            };
            lines.push(format!(
                "  {}  {} ({}{approvals})",
                phone.name, phone.state, phone.app
            ));
        }
    }
    if let Some(error) = &view.last_error {
        lines.push(format!("Last problem: {error}"));
    }
    lines.join("\n")
}

#[derive(Subcommand)]
enum VaultCommand {
    /// Seal a secret for your phones (from --file, or standard input).
    Put {
        name: String,
        #[arg(long)]
        file: Option<std::path::PathBuf>,
        /// What it is (not secret; shown on the phone).
        #[arg(long)]
        note: Option<String>,
    },
    /// Ask your phone for a secret; prints it once you approve there.
    Get {
        name: String,
        /// Why it is needed (shown on the phone).
        #[arg(long)]
        reason: String,
        /// Give up after this many seconds.
        #[arg(long, default_value_t = 300)]
        wait: u64,
    },
    /// Export every secret into a new folder (one file each), once you
    /// approve on your phone. The files are plain: keep the folder safe.
    Export {
        /// A folder that does not exist yet.
        dir: std::path::PathBuf,
        /// Give up after this many seconds.
        #[arg(long, default_value_t = 300)]
        wait: u64,
    },
}

/// Write an export into `dir` (new): `dir/<name>` per secret, owner-only.
fn write_export(dir: &std::path::Path, export: &agonso_core::vault::Export) -> Result<()> {
    use base64::Engine;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    ensure!(
        !dir.exists(),
        "{} exists already: give a new folder",
        dir.display()
    );
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    for secret in &export.secrets {
        agonso_core::vault::check_name(&secret.name)?;
        let path = dir.join(&secret.name);
        if let Some(parent) = path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(&secret.value_b64)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("writing {}", path.display()))?;
        file.write_all(&bytes)?;
    }
    Ok(())
}

async fn vault(
    client: &agonso_core::control::client::ControlClient,
    out: &output::Output,
    command: Option<VaultCommand>,
) -> Result<()> {
    use base64::Engine;
    match command {
        None => {
            let view: VaultView = client.get("/v1/vault").await?;
            out.value(&view, || {
                let mut lines = Vec::new();
                if let Some(why) = &view.unavailable {
                    lines.push(format!("Not available here: {why}."));
                }
                if view.phones.is_empty() {
                    lines.push(
                        "No phone has a vault key yet: open Agonso on your iPhone.".to_string(),
                    );
                } else {
                    let names: Vec<_> = view.phones.iter().map(|p| p.name.clone()).collect();
                    lines.push(format!("New secrets open on: {}", names.join(", ")));
                }
                if view.secrets.is_empty() {
                    lines.push("The vault is empty.".into());
                }
                for s in &view.secrets {
                    lines.push(format!(
                        "  {}{}  (opens on: {})",
                        s.name,
                        s.note
                            .as_deref()
                            .map(|n| format!(" — {n}"))
                            .unwrap_or_default(),
                        s.readable_by.join(", ")
                    ));
                }
                for r in &view.requests {
                    lines.push(format!("  request {} for {}: {}", r.id, r.name, r.state));
                }
                lines.join("\n")
            })?;
        }
        Some(VaultCommand::Put { name, file, note }) => {
            let bytes = match file {
                Some(path) => {
                    std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?
                }
                None => {
                    let mut bytes = Vec::new();
                    std::io::Read::read_to_end(&mut std::io::stdin(), &mut bytes)?;
                    bytes
                }
            };
            let request = VaultPutRequest {
                name,
                value: None,
                value_b64: Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
                note,
            };
            let secret: VaultSecretView = client.post("/v1/vault/put", &request).await?;
            out.value(&secret, || {
                format!(
                    "Sealed \"{}\"; it opens only on: {}.",
                    secret.name,
                    secret.readable_by.join(", ")
                )
            })?;
        }
        Some(VaultCommand::Get { name, reason, wait }) => {
            let request = VaultAskRequest {
                name,
                reason,
                agent: Some("terminal".into()),
            };
            let mut state: VaultRequestState = client.post("/v1/vault/request", &request).await?;
            eprintln!("Approve it on your phone (Agonso → Approvals)…");
            let deadline = std::time::Instant::now() + Duration::from_secs(wait);
            while state.state == "waiting" && std::time::Instant::now() < deadline {
                state = client
                    .get(&format!("/v1/vault/request/{}?wait=30", state.id))
                    .await?;
            }
            match state.state.as_str() {
                "answered" => {
                    let bytes = match (state.value, state.value_b64) {
                        (Some(text), _) => text.into_bytes(),
                        (None, Some(b64)) => {
                            base64::engine::general_purpose::STANDARD.decode(b64)?
                        }
                        _ => Vec::new(),
                    };
                    std::io::stdout().write_all(&bytes)?;
                }
                "declined" => bail!(
                    "{} declined",
                    state.by.unwrap_or_else(|| "your phone".into())
                ),
                _ => bail!("no answer in {wait} s (request {})", state.id),
            }
        }
        Some(VaultCommand::Export { dir, wait }) => {
            ensure!(
                !dir.exists(),
                "{} exists already: give a new folder",
                dir.display()
            );
            let mut state: VaultRequestState = client
                .post("/v1/vault/export", &serde_json::json!({}))
                .await?;
            eprintln!("Approve the export on your phone (Agonso → Approvals)…");
            let deadline = std::time::Instant::now() + Duration::from_secs(wait);
            while state.state == "waiting" && std::time::Instant::now() < deadline {
                state = client
                    .get(&format!("/v1/vault/request/{}?wait=30", state.id))
                    .await?;
            }
            match state.state.as_str() {
                "answered" => {
                    let export: agonso_core::vault::Export =
                        serde_json::from_str(state.value.as_deref().unwrap_or_default())
                            .context("the export is not readable")?;
                    write_export(&dir, &export)?;
                    out.value(&export.missing, || {
                        let mut text = format!(
                            "Exported {} secret(s) into {}.",
                            export.secrets.len(),
                            dir.display()
                        );
                        if !export.missing.is_empty() {
                            text.push_str(&format!(
                                "\nThe phone could not open: {}.",
                                export.missing.join(", ")
                            ));
                        }
                        text
                    })?;
                }
                "declined" => bail!(
                    "{} declined",
                    state.by.unwrap_or_else(|| "your phone".into())
                ),
                _ => bail!("no answer in {wait} s (request {})", state.id),
            }
        }
    }
    Ok(())
}
