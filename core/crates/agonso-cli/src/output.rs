//! Human-readable rendering of control API responses (or raw JSON with `--json`).

use agonso_core::control::types::*;
use anyhow::Result;
use serde::Serialize;

pub struct Output {
    pub json: bool,
}

impl Output {
    pub fn value<T: Serialize>(&self, value: &T, human: impl FnOnce() -> String) -> Result<()> {
        if self.json {
            println!("{}", serde_json::to_string_pretty(value)?);
        } else {
            println!("{}", human());
        }
        Ok(())
    }

    pub fn status(&self, s: &StatusView, usage: Option<&UsageView>) -> Result<()> {
        if self.json {
            return self.value(s, String::new);
        }
        println!(
            "This machine: {}  (slug {})  agonso {}",
            s.me.name, s.me.slug, s.version
        );
        match &s.circle {
            None => {
                println!("\nNot in a circle yet.");
                println!(
                    "  • To add another Mac:   run `agonso pair` there, then `agonso add <code>` here."
                );
                println!("  • To join a circle:     run `agonso pair` here.");
            }
            Some(circle) => {
                let role = if circle.is_controller {
                    "controller"
                } else {
                    "member"
                };
                println!("\nCircle '{}' — this machine is the {role}", circle.name);
                let slug_w = circle
                    .members
                    .iter()
                    .map(|m| m.slug.chars().count())
                    .chain(std::iter::once(4))
                    .max()
                    .unwrap_or(4);
                let name_w = circle
                    .members
                    .iter()
                    .map(|m| m.name.chars().count() + if m.is_controller { 2 } else { 0 })
                    .chain(std::iter::once(4))
                    .max()
                    .unwrap_or(4);
                println!("  {:<slug_w$}  {:<name_w$}  STATE", "SLUG", "NAME");
                for m in &circle.members {
                    let state = if m.is_self {
                        "this machine".to_string()
                    } else if m.online {
                        let mut details = Vec::new();
                        if let Some(c) = &m.connection {
                            details.push(c.clone());
                        }
                        if let Some(ms) = m.latency_ms {
                            details.push(format!("{ms} ms"));
                        }
                        if details.is_empty() {
                            "online".to_string()
                        } else {
                            format!("online ({})", details.join(", "))
                        }
                    } else {
                        match m.last_seen {
                            Some(t) => format!("offline, seen {}", ago(t)),
                            None => "offline".to_string(),
                        }
                    };
                    let crown = if m.is_controller { " ★" } else { "" };
                    println!(
                        "  {:<slug_w$}  {:<name_w$}  {}",
                        m.slug,
                        format!("{}{crown}", m.name),
                        state
                    );
                }
            }
        }
        println!("\nWorkshop:  {}", s.workshop_dir);
        if let Some(line) = usage.and_then(agonso_core::usage::summary_line) {
            println!("Relay:     {line}");
            if let Some(relay) = &s.relay_url {
                println!("           via {relay}");
            }
        } else {
            match &s.relay_url {
                Some(relay) => println!("Relay:     {relay}"),
                None => println!("Relay:     none (only direct connections right now)"),
            }
        }
        if s.relay_restart_pending {
            println!(
                "           relay setting changed: Agonso restarts to switch once no agent session runs"
            );
        }
        if s.models_port != 0 {
            println!("Models:    http://127.0.0.1:{}/v1", s.models_port);
        }
        if s.proxy_port != 0 {
            println!(
                "Services:  http://<service>.<slug>.localhost:{}",
                s.proxy_port
            );
        }
        println!(
            "Remote agents on this machine: {}",
            if s.allow_remote_agents {
                "allowed"
            } else {
                "not allowed (agonso config set allow-remote-agents true)"
            }
        );
        Ok(())
    }

    pub fn usage(&self, v: &UsageView) -> Result<()> {
        if self.json {
            return self.value(v, String::new);
        }
        use agonso_core::usage::{date_of, format_bytes, format_speed, plan_name};
        let mine = &v.this_machine;
        match &v.status {
            None => {
                println!("Plan:      not known yet (no report has reached Agonso)");
            }
            Some(st) => {
                let mut plan = plan_name(st);
                let source = match st.plan.source.as_str() {
                    "appstore" => Some("App Store"),
                    "admin" => Some("granted"),
                    _ => None,
                };
                let mut details: Vec<String> = source.map(String::from).into_iter().collect();
                if let Some(expires) = st.plan.expires_at {
                    let verb = if st.plan.will_renew == Some(true) {
                        "renews"
                    } else {
                        "until"
                    };
                    details.push(format!("{verb} {}", date_of(expires)));
                }
                if !details.is_empty() {
                    plan.push_str(&format!(" ({})", details.join(", ")));
                }
                println!("Plan:      {plan}");
                let ratio = if st.limit_bytes > 0 {
                    st.used_bytes as f64 / st.limit_bytes as f64
                } else {
                    st.ratio
                };
                let state = match st.state.as_str() {
                    "over" => "over the limit",
                    "warning" => "close to the limit",
                    _ => "ok",
                };
                println!(
                    "Relay:     {} {} of {}  {:.0} %  {state}",
                    bar(ratio, 24),
                    format_bytes(st.used_bytes),
                    format_bytes(st.limit_bytes),
                    ratio * 100.0
                );
                let reset = if st.reset_at > 0 {
                    Some(st.reset_at)
                } else {
                    agonso_core::usage::next_month_start(&st.month)
                };
                if let Some(reset) = reset {
                    println!("Resets:    {} (UTC)", date_of(reset));
                }
                if st.state == "over" {
                    match (v.throttled, st.throttle_bps) {
                        (true, Some(bps)) => println!(
                            "Throttle:  this machine sends at most {} over the relay until the reset; direct connections are not limited",
                            format_speed(bps)
                        ),
                        _ => println!("Throttle:  none (warning only)"),
                    }
                }
                if st.state != "ok" && st.plan.id != "tier3" {
                    println!("Upgrade:   in the Agonso iPhone app");
                }
                if !st.machines.is_empty() {
                    let name_w = st
                        .machines
                        .iter()
                        .map(|m| m.name.chars().count())
                        .chain(std::iter::once(7))
                        .max()
                        .unwrap_or(7);
                    println!(
                        "\n  {:<name_w$}  {:<8}  {:>9}  LAST REPORT",
                        "MACHINE", "PLATFORM", "RELAYED"
                    );
                    let mut machines = st.machines.clone();
                    machines.sort_by_key(|m| std::cmp::Reverse(m.relay_tx));
                    for m in &machines {
                        println!(
                            "  {:<name_w$}  {:<8}  {:>9}  {}",
                            m.name,
                            m.platform,
                            format_bytes(m.relay_tx),
                            m.last_seen.map(ago).unwrap_or_else(|| "-".into())
                        );
                    }
                }
            }
        }
        println!(
            "\nThis machine ({}): relay sent {}, received {}; direct sent {}, received {}",
            mine.month,
            format_bytes(mine.relay_tx),
            format_bytes(mine.relay_rx),
            format_bytes(mine.direct_tx),
            format_bytes(mine.direct_rx)
        );
        match (&v.error, v.updated_at) {
            (Some(err), Some(at)) => println!("Last report: {} — since then: {err}", ago(at)),
            (Some(err), None) => println!("Not reported yet: {err}"),
            (None, Some(at)) => println!("Last report: {}", ago(at)),
            (None, None) => {}
        }
        if v.circle.is_none() {
            println!("Not in a circle yet: usage is reported once this machine joins one.");
        }
        Ok(())
    }

    pub fn services(&self, v: &ServicesView) -> Result<()> {
        if self.json {
            return self.value(v, String::new);
        }
        println!("Exposed by this machine:");
        if v.local.is_empty() {
            println!("  (nothing — `agonso expose <name> <port>`)");
        }
        for s in &v.local {
            let who = match &s.visibility {
                agonso_core::services::Visibility::Circle => "circle".to_string(),
                agonso_core::services::Visibility::Machines { ids } => {
                    format!("{} machine(s)", ids.len())
                }
            };
            println!(
                "  {:<16} 127.0.0.1:{:<6} {:<6} → {who}",
                s.name, s.port, s.protocol
            );
        }
        for remote in &v.remote {
            println!(
                "\nOn {}{}:",
                remote.machine.name,
                if remote.machine.online {
                    ""
                } else {
                    " (offline)"
                }
            );
            if remote.services.is_empty() {
                println!("  (nothing shared with you)");
            }
            for s in &remote.services {
                let url = if matches!(s.protocol.as_str(), "http" | "https" | "openai") {
                    format!(
                        "http://{}.{}.localhost:{}",
                        s.name, remote.machine.slug, v.proxy_port
                    )
                } else {
                    format!("agonso forward {}.{}", s.name, remote.machine.slug)
                };
                println!("  {:<16} {:<6} {url}", s.name, s.protocol);
            }
        }
        if !v.forwards.is_empty() {
            println!("\nForwards:");
            for f in &v.forwards {
                println!(
                    "  127.0.0.1:{:<6} → {}.{}",
                    f.local_port, f.service, f.machine.slug
                );
            }
        }
        Ok(())
    }

    pub fn workshop(&self, v: &WorkshopView) -> Result<()> {
        if self.json {
            return self.value(v, String::new);
        }
        println!("Workshop: {}", v.dir);
        if v.entries.is_empty() {
            println!("  (empty — drop scripts, tools and skills here; they sync to every machine)");
        }
        for e in &v.entries {
            let flag = if e.entry.needs_approval {
                "needs approval"
            } else if e.entry.exec {
                "executable"
            } else {
                ""
            };
            let kept = e.entry.versions.len();
            let kept = if kept > 1 {
                format!("{kept} versions")
            } else {
                String::new()
            };
            println!(
                "  {:<40} v{:<3} {:<20} {flag:<15} {kept}",
                e.entry.path, e.entry.version, e.author_name
            );
        }
        if v.entries.iter().any(|e| e.entry.versions.len() > 1) {
            println!(
                "\nEarlier versions: {}/.versions/<path>@v<N> (agonso workshop versions <path>)",
                v.dir
            );
        }
        if v.auto_approve {
            println!("Files from your Macs are approved automatically.");
        }
        if let Some(git) = &v.git {
            let state = match (&git.error, &git.commit) {
                (Some(err), _) => format!("error: {err}"),
                (None, Some(commit)) => format!("in sync at {commit}"),
                (None, None) => "connected".into(),
            };
            println!("Git: {} ({}) — {state}", git.remote, git.branch);
        }
        if !v.blocked.is_empty() {
            println!("\nKept local (not synced):");
            for b in &v.blocked {
                println!("  {:<40} {}", b.path, b.reason);
            }
        }
        if v.entries.iter().any(|e| e.entry.needs_approval) {
            println!(
                "\nApprove a script from another machine with: agonso workshop approve <path>"
            );
        }
        Ok(())
    }

    pub fn agents(&self, v: &AgentsView) -> Result<()> {
        if self.json {
            return self.value(v, String::new);
        }
        for m in &v.machines {
            let remote = if m.machine.is_self || m.accepts_remote_agents {
                ""
            } else {
                " — does not accept remote sessions"
            };
            println!(
                "{}{}{}",
                m.machine.name,
                if m.machine.online { "" } else { " (offline)" },
                remote
            );
            let installed: Vec<String> = m
                .adapters
                .iter()
                .filter(|a| !a.runtimes.is_empty())
                .map(|a| format!("{} [{}]", a.id, a.runtimes.join(",")))
                .collect();
            println!(
                "  agents:   {}",
                if installed.is_empty() {
                    "none detected".into()
                } else {
                    installed.join("  ")
                }
            );
            for s in &m.sessions {
                let state = match &s.status {
                    agonso_core::agents::SessionStatus::Running => {
                        format!("running, {} viewer(s)", s.viewers)
                    }
                    agonso_core::agents::SessionStatus::Exited { code } => {
                        format!(
                            "exited ({})",
                            code.map(|c| c.to_string()).unwrap_or_else(|| "?".into())
                        )
                    }
                };
                println!(
                    "  session  {}/{}  {}  {}  [{}]",
                    m.machine.slug, s.id, s.title, s.cwd, state
                );
            }
        }
        Ok(())
    }
}

impl Output {
    pub fn models(&self, v: &ModelsView) -> Result<()> {
        if self.json {
            return self.value(v, String::new);
        }
        match &v.gateway_url {
            Some(url) => {
                println!("OpenAI-compatible gateway: {url}  (any model below, from any machine)")
            }
            None => println!("Model gateway disabled (models_port = 0)"),
        }
        println!("\nModel servers on this machine:");
        if v.servers.is_empty() {
            println!(
                "  none detected (LM Studio :1234, Ollama :11434, MLX :8080, or add model_servers to config)"
            );
        }
        for s in &v.servers {
            let shared = if s.shared {
                "shared with the circle"
            } else {
                "not shared — agonso models share "
            };
            println!(
                "  {:<10} :{:<6} {} model(s)  {shared}{}",
                s.id,
                s.port,
                s.models.len(),
                if s.shared { "" } else { &s.id }
            );
            if let Some(access) = &s.access {
                println!("             {}", access_line(&s.id, &s.name, access));
            }
        }
        println!("\nModels:");
        if v.models.is_empty() {
            println!("  none reachable yet");
        }
        for m in &v.models {
            println!("  {:<40} {:<12} alias {}", m.id, m.machine, m.alias);
        }
        Ok(())
    }
}

impl Output {
    pub fn console(&self, v: &ConsoleView, is_controller: bool) -> Result<()> {
        if self.json {
            return self.value(v, String::new);
        }
        let waiting = v.sessions.iter().filter(|s| s.state == "waiting").count();
        println!(
            "{} machine(s) · {} session(s){}",
            v.machines.len(),
            v.sessions.len(),
            if waiting > 0 {
                format!(" · {waiting} waiting for you")
            } else {
                String::new()
            }
        );
        if !v.sessions.is_empty() {
            let shown: Vec<String> = v.sessions.iter().map(console_target).collect();
            let target_w = shown
                .iter()
                .map(|t| t.chars().count())
                .max()
                .unwrap_or(7)
                .max(7);
            let agent_w = v
                .sessions
                .iter()
                .map(|s| s.agent_name.chars().count())
                .max()
                .unwrap_or(5)
                .max(5);
            let source_w = v
                .sessions
                .iter()
                .map(|s| s.source.chars().count())
                .max()
                .unwrap_or(5)
                .max(5);
            println!(
                "\n  {:<8} {:<target_w$}  {:<agent_w$}  {:<source_w$}  FOLDER / TITLE",
                "STATE", "SESSION", "AGENT", "WHERE"
            );
            for (s, target) in v.sessions.iter().zip(&shown) {
                let when = s
                    .updated_at
                    .map(|t| format!(" ({})", ago(t)))
                    .unwrap_or_default();
                println!(
                    "  {:<8} {:<target_w$}  {:<agent_w$}  {:<source_w$}  {}  {}{when}",
                    s.state.to_uppercase(),
                    target,
                    s.agent_name,
                    s.source,
                    tilde(&s.cwd),
                    truncate(&s.title, 50),
                );
                if let Some(q) = &s.question {
                    println!("  {:<8} ↳ {}", "", truncate(q, 100));
                }
            }
        }
        println!("\nMachines:");
        let slug_w = v
            .machines
            .iter()
            .map(|m| m.machine.slug.chars().count())
            .max()
            .unwrap_or(4);
        let mut closed = 0;
        for m in &v.machines {
            let control = if m.machine.is_self {
                "this machine".to_string()
            } else if !m.machine.online {
                "offline".to_string()
            } else {
                let mut parts = vec![if m.accepts_remote_agents {
                    "sessions controllable from here"
                } else {
                    "sessions view-only (no remote control)"
                }];
                parts.push(if m.shows_outside {
                    "outside sessions shown"
                } else {
                    "outside sessions hidden"
                });
                if !m.accepts_remote_agents || !m.shows_outside {
                    closed += 1;
                }
                parts.join(", ")
            };
            println!(
                "  {:<slug_w$}  {}  — {}",
                m.machine.slug, m.machine.name, control
            );
        }
        println!(
            "\nAttach: agonso agent attach <session> · peek: agonso agent peek <session> · \
             send: agonso agent send <session> \"text\" · stop: agonso agent stop <session>"
        );
        println!(
            "Start: agonso agent start <agent> --on <slug> --cwd <folder> · \
             outside sessions continue in Agonso when attached"
        );
        if closed > 0 {
            if is_controller {
                println!(
                    "\nSee and control every machine's sessions from every machine: agonso console open"
                );
            } else {
                println!(
                    "\nTo see and control every machine's sessions from every machine, run \
                     `agonso console open` on the circle's controller."
                );
            }
        }
        Ok(())
    }

    pub fn external(&self, v: &ExternalView) -> Result<()> {
        use agonso_core::agents::external::ExternalState;
        if self.json {
            return self.value(v, String::new);
        }
        if !v.enabled {
            println!(
                "This Mac does not look for outside sessions (agonso config set external-sessions on)."
            );
        }
        for m in &v.machines {
            println!("{}", m.machine.name);
            if m.sessions.is_empty() {
                println!("  no agent sessions outside Agonso in the last 24 hours");
            }
            for s in &m.sessions {
                let state = match s.state {
                    ExternalState::Working => "working",
                    ExternalState::Ready => "open",
                    ExternalState::Closed => "closed",
                };
                println!(
                    "  {}  {:<11} {:<9} {:<7} {}  {}  ({})",
                    short(&s.id),
                    s.agent_name,
                    s.source_name,
                    state,
                    s.title,
                    s.cwd,
                    ago(s.updated_at)
                );
            }
        }
        Ok(())
    }

    pub fn transcript(&self, t: &agonso_core::agents::external::ExternalTranscript) -> Result<()> {
        if self.json {
            return self.value(t, String::new);
        }
        let s = &t.session;
        println!(
            "{} — {} in {} ({})",
            s.title, s.agent_name, s.source_name, s.cwd
        );
        if t.truncated {
            println!("(earlier messages left out)");
        }
        for m in &t.messages {
            let label = match m.role.as_str() {
                "user" => "you",
                "assistant" => "agent",
                "tool" => "  ·",
                _ => "  ~",
            };
            let text = if matches!(m.role.as_str(), "tool" | "event") {
                m.text.lines().next().unwrap_or("").to_string()
            } else {
                m.text.clone()
            };
            println!("\n{label}: {text}");
        }
        Ok(())
    }
}

/// `<slug>/<id>`, with outside conversation ids shortened to 10 characters
/// (any unique start works).
pub fn console_target(s: &ConsoleSession) -> String {
    if s.origin == "outside" {
        format!("{}/{}", s.machine.slug, short(&s.id))
    } else {
        s.target.clone()
    }
}

/// `[██████░░░░]` for a fraction (capped at full).
fn bar(fraction: f64, width: usize) -> String {
    let filled = ((fraction.clamp(0.0, 1.0) * width as f64).round() as usize).min(width);
    format!("[{}{}]", "█".repeat(filled), "░".repeat(width - filled))
}

fn truncate(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= max {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(max - 1).collect::<String>())
    }
}

fn tilde(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path.starts_with(&home) => {
            format!("~{}", &path[home.len()..])
        }
        _ => path.to_string(),
    }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(10)]
}

fn ago(ts: u64) -> String {
    let now = agonso_core::util::now_secs();
    let secs = now.saturating_sub(ts);
    match secs {
        0..=59 => format!("{secs}s ago"),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

/// One line about Agonso's key for a model server (DeepFellow Local MLX).
fn access_line(id: &str, name: &str, access: &agonso_core::models::ServerAccess) -> String {
    let note = access
        .message
        .as_deref()
        .map(|m| format!(" ({m})"))
        .unwrap_or_default();
    let needs = if access.key_required {
        " The server needs a key: its models are not reachable until then."
    } else {
        ""
    };
    // DeepFellow Infra: the key comes from its installation, or is given by hand.
    if id == agonso_core::models::deepfellow::ID {
        return match access.state.as_str() {
            "approved" => format!("{name}: Agonso has its API key{note}"),
            _ => format!(
                "{name}: no key that works{note}.{needs}",
                note = access
                    .message
                    .as_deref()
                    .map(|m| format!(": {m}"))
                    .unwrap_or_default()
            ),
        };
    }
    match access.state.as_str() {
        "approved" => format!("{name}: Agonso has its own key"),
        "pending" => {
            format!("{name}: waiting for you to approve \"Agonso\" in the menu bar app.{needs}")
        }
        "denied" => {
            format!("{name}: access denied{note}.{needs} agonso models register {id} asks again")
        }
        "revoked" => format!(
            "{name}: Agonso's key was revoked.{needs} agonso models register {id} asks again"
        ),
        "expired" => format!(
            "{name}: nobody answered the access request.{needs} agonso models register {id} asks again"
        ),
        _ => format!("{name}: no key{note}.{needs} agonso models register {id} asks for one"),
    }
}

/// `agonso activity`: one line per session, grouped by machine.
pub fn activity(view: &ActivityView) -> String {
    let mut lines = Vec::new();
    for m in &view.machines {
        let state = if !m.machine.online {
            "offline"
        } else if m.reported {
            "online"
        } else {
            "online, older version (Agonso sessions only)"
        };
        lines.push(format!("{} ({state})", m.machine.name));
        let Some(activity) = &m.activity else {
            continue;
        };
        if activity.sessions.is_empty() {
            lines.push("  no agent sessions".into());
        }
        for s in &activity.sessions {
            let word = |v: &dyn erased::Word| v.word();
            let mut line = format!(
                "  {:<12} {:<10} {:<20} {:<8} {}",
                s.agent,
                s.origin,
                s.project,
                word(&s.state),
                word(&s.doing)
            );
            if s.helpers > 0 {
                line.push_str(&format!(" +{} helpers", s.helpers));
            }
            lines.push(line);
        }
    }
    lines.join("\n")
}

mod erased {
    /// The serde name of a unit enum value.
    pub trait Word {
        fn word(&self) -> String;
    }
    impl<T: serde::Serialize> Word for T {
        fn word(&self) -> String {
            serde_json::to_value(self)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default()
        }
    }
}
