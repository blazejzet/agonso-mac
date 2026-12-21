# Architecture

Agonso links a person's Macs into a **circle**. Every machine runs one daemon
(`agonso daemon`); user interfaces (the CLI, the menu bar app, MCP for agents)
are thin clients of the daemon's local control API.

```
 ┌───────────── Mac A (controller) ─────────────┐         ┌──────────── Mac B ────────────┐
 │ Agonso.app   agonso CLI   agent ─ agonso mcp │         │ Agonso.app   agonso CLI  ...  │
 │      └────────────┬──────────────┘           │         │      └──────┬──────┘          │
 │          control API 127.0.0.1:7770          │         │      control API              │
 │  ┌────────────── agonso daemon ────────────┐ │  iroh   │  ┌──── agonso daemon ───────┐ │
 │  │ circle · workshop · services · models · │◀┼─QUIC───▶┼─▶│  (same subsystems)       │ │
 │  │ agents (PTYs) · proxy :7780 · gw :7781  │ │ by key  │  └──────────────────────────┘ │
 │  └─────────────────────────────────────────┘ │         └───────────────────────────────┘
 └──────────────────────────────────────────────┘
                 │ pairing only (once per machine)
                 ▼
     your rendezvous (Cloudflare Worker): a dumb PAKE mailbox
```

## Crates and modules

`core/crates/agonso-core` is the library; `core/crates/agonso-cli` builds the
`agonso` binary (CLI + daemon). The macOS app lives in `macos/`.

| Module | Responsibility | Extension point |
|---|---|---|
| `config` | Home dir layout (`~/Library/Application Support/Agonso`, `AGONSO_HOME`), `config.json`, `control.json` | — |
| `identity` | One ed25519 key per machine = iroh endpoint id; domain-separated signatures | — |
| `circle` | Signed, hash-chained membership log; only the controller can append | `Op` variants |
| `isolation` | The controller's signed list of isolated machines; which requests pass to and from them | — |
| `board` | A machine's board of notes (tasks, questions, threads, answers), its text-free summary | — |
| `pairing` | Code format, SPAKE2 + ChaCha20-Poly1305 channel, rendezvous client, host/guest flows | — |
| `net` | iroh endpoint, connection cache, peer wire protocol (`Request`/`Response`, framing) | new `Request` kinds |
| `services` | Exposed services registry, tunnels, local forwards, by-name HTTP proxy, Docker discovery | `ServiceProvider` |
| `models` | Model server detection, OpenAI-compatible gateway routing by `model` | `ModelProvider`, `ModelDirectory` |
| `projects` | Shared folders, the peer file protocol, NFS mounts (macOS), moving work between machines | `mount::FsTransport` |
| `workshop` | Signed per-file versions, sync planning, history, approvals, secret scanning | `SecretScanner` |
| `agents` | Agent adapters, runtimes (native PTY / container), sessions, attach protocol, conversation stores | `AgentAdapter`, `AgentRuntime`, `ConversationStore` |
| `control` | Local HTTP + WebSocket API (axum), typed client, JSON types | — |
| `mcp` | MCP stdio server for agents (client of the control API) | tools list |
| `integrations` | Registering Agonso (MCP + instructions, VS Code extension) with installed agents | `Integration` |
| `launcher` | Starting `agonso daemon` detached and as its own responsible process (macOS) | — |
| `updates` | Signed update feed, download + verification, in-place install (app bundle / binary), restart | `InstallTarget` variants |
| `daemon` | Wires everything: peer server, gossip, scanners, gateway, pairing jobs, update loop | — |

`core/crates/agonso-release` is maintainer tooling (release key, signed feed); it never ships.

## Identity and trust

- Each machine has a long-term ed25519 key (`machine.key`, 0600). Its public key
  is the iroh endpoint id, so transport authentication and signatures share one identity.
- The **circle log** starts with a `Genesis` entry naming the controller. Every
  later entry (`AddMember`, `RemoveMember`, `RenameMember`) is signed by the
  controller and chained by hash. Every machine verifies the full chain.
- The peer server **accepts connections only from current members**, and
  re-checks membership on every stream.
- Logs replicate by gossip: a peer reporting a longer log is asked for it, and
  we adopt it only if it is a valid extension of ours from the same genesis.

## Pairing

See `rendezvous/PROTOCOL.md`. In short: the new machine claims a
nameplate and shows `482193-amber-tiger-maple`; the controller types it; both run
SPAKE2 through the rendezvous mailbox; over the resulting encrypted channel they
exchange iroh addresses plus signatures over the session transcript; the
controller appends `AddMember` and sends the signed log. The rendezvous allows
one guess per code and forgets everything after 10 minutes.

Both sides show two **check words** derived from the key exchange. The new
machine asks its user before it stores the circle ("Join *circle*, controlled
by *machine*?", with the words): whoever types a code first becomes its
controller, so a code read off a screen by someone else is caught there, since
the real controller was refused and showed no words.

**Leaving** (`agonso leave`, `POST /v1/circle/leave`): the machine asks the
controller to remove it (`LeaveCircle`, which appends `RemoveMember`), forgets
the circle and throws its machine key away; the daemon restarts with a new
key (phones and development builds make one at their next start). The old key
therefore can't reach the circle again or join another one. When the
controller can't be reached, the CLI says to remove the machine there too.

## Peer protocol

One QUIC connection per peer pair (ALPN `agonso/peer/1`), one bidirectional
stream per operation. First frame: JSON `Request` (`u32` length prefix);
response: JSON `Response`. Some requests then continue as raw bytes (`Tcp`,
`WorkshopFile`) or as attach frames (`AgentAttach`).

| Request | Purpose |
|---|---|
| `Status` | Presence + what the peer offers *to the requester* (services, agents, sessions, workshop digest, log head) |
| `Log` | Full circle log, for replication |
| `Tcp {service}` | Tunnel to an exposed service (visibility enforced by the owner) |
| `WorkshopManifest`, `WorkshopFile` | Workshop sync |
| `AgentStart/Stop/Input/Attach` | Agent sessions (refused unless the owner enabled remote agents) |
| `Fs {project, op}` | One file operation on a shared project (raw bytes follow writes and read replies) |
| `HandoffStart`, `HandoffReceive` | Moving work: ask the owner to move a project; the project archive itself |
| `Changed` | "Poll me now" (sent when a session's ports change) |
| `BoardPost {note}`, `BoardRead {since, thread}` | Leave a note on the peer's board or answer one; read its notes |

Gossip polls each member every few seconds with `Status`; when the workshop
digest differs it pulls the manifest and the files it lacks.

## Boards and isolated machines

Every machine has a **board** (`board.json`): notes that other machines and
their agents leave there, each a `task`, `question` or `thread`, and answers
to them (`reply_to`). Text is kept as written, cleaned of control and
invisible characters, at most 8000 characters; one machine may leave 30
notes a minute; a board keeps 1000 notes, dropping finished threads first.
Only the board's own machine marks a note `taken`, `done`, `closed` or
`open` again. Status answers carry a summary without text (who wrote what
kind of note when, its state, how many answers), which is what Agonso Hive
shows.

Agents use MCP `board_read` (with `wait`, a long poll on this machine's
board), `board_post` and `board_mark`; the agent's name comes from the MCP
client's `clientInfo`. People use `agonso board show|post|reply|mark`, and a
process that answers notes runs `agonso board watch` (one JSON note per line
as they arrive). Control API: `GET/POST /v1/board`, `POST /v1/board/mark`.

The controller can **isolate** a machine (`agonso isolate <machine>`,
`POST /v1/isolation`, confirmed on its screen, as is letting it back in). It
stays a member, but between it and every other machine only `Status`, `Log`,
`Changed`, `RenameSelf`, `BoardPost` and `BoardRead` pass, in both
directions: no services, models, folders, SSH keys, workshop, settings or
agent sessions. Its status to others, and theirs to it, leave out services,
sessions, projects, SSH, approvals and the workshop digest. The list is not
a circle log entry (older daemons would stop replicating the log): it is a
separate document, `{circle_id, seq, machines}` signed by the controller,
passed on in every status answer; a machine takes a valid one with a higher
`seq`. Both sides enforce it, so an isolated machine that ignores the list
still can't reach the others, and one that the others don't know about yet
still refuses them. Daemons from before 0.6.18 don't enforce it.

### Machines that take agent work only through their board

A machine can be set to take agent work **only through its board**
(`agent_work_via_board`, set by the controller with `agonso config --machine
<m> set agent-work-via-board true`). Other machines can no longer start or
steer agent sessions there (`check_remote_agents` refuses with a pointer to
the board, and the status says `accepts_remote_agents: false`,
`board_only: true`); everything else (services, folders, SSH, models) still
works. Agonso Hive draws such a machine behind a fence with its own board.

Its own **board agent** (`board_agent`, e.g. `claude-code`; a loosening
change, confirmed on that machine's screen) takes the tasks and questions
left there, one at a time (`daemon/board_agent.rs`). With `board_ask_first`
(on by default) a new note first waits for approval (`asking`): the
controller or a `remote_approvers` machine such as the user's iPhone sees it
in `GET /v1/approvals` (`notes`, with the text read from that board) and
answers with `POST /v1/board/approve` (`agonso board approve <machine> <id>
[--decline]`; approving is confirmed on screen), which reaches the board's
machine as `BoardApprove`; that machine checks the approver itself. An
approved note is marked `taken` and the agent starts in an ordinary Agonso
session in `board_agent_folder` (default `~/Agonso Board`), with the note as
its prompt and the instruction to answer with `board_post` and mark the note
with `board_mark`. When its session ends and the note is still `taken`, the
loop marks it done if the agent answered, otherwise closes it with a short
answer saying so. A declined note is `closed` and the agent never sees it.
Only the loop puts a note into `asking`.

### Agents starting sessions on other machines

An agent may start a new session, of any agent kind, on **another** machine
without asking the user: MCP `session_start` (machine, agent, prompt,
optional folder) posts `/v1/agents` like `agonso agent start --on`. The
target's own `allow_remote_agents` is still the consent, and sessions the
new agent starts get the same MCP server. For a machine that takes agent
work only through its board, or an isolated one, `session_start` leaves the
prompt as a `task` note on its board instead (prefixed with the agent asked
for) and returns the note id: the board agent sees it at once and, with
`board_ask_first`, starts only after it was approved on a phone. Agonso Hive
shows that question flying from the board to the phone and the yes back.

## Services and names

- A service is a local TCP port the user explicitly exposed, to the whole circle
  or chosen machines. Docker containers and model servers are only *suggested*.
- `web.studio` = service `web` on machine `studio` (machine slug from its name);
  Compose containers become `web.shop.studio` (service `web` of project `shop`).
- Reach services by name in a browser: `http://web.studio.localhost:7780/`
  (all `*.localhost` names resolve to 127.0.0.1; the proxy routes by `Host`),
  or as a local port: `agonso forward web.studio --port 3000`.
- HTTPS services (0.6.23): a dev server started with `--https` is an `https`
  service (detected for session ports; an `http` expose that answers TLS is
  kept as `https`). The proxy still serves it as `http://web.studio.localhost`
  (a secure context in browsers) and speaks TLS to it through the tunnel
  (`services/tls.rs`), without checking its development certificate: the
  tunnel between the machines is what is authenticated. A plain forward
  passes the TLS through unchanged, so apps open HTTPS session ports through
  the proxy, where the browser sees no certificate of another machine.
  `scripts/e2e-https.sh` checks it.

## Models

Each daemon detects running OpenAI-compatible servers: DeepFellow Infra
first (:8086), then LM Studio :1234, Ollama :11434, MLX :8080, plus
`model_servers` from config (`builtin_model_servers: false` probes only
those). Sharing one makes it an `openai` service. The gateway at
`http://127.0.0.1:7781/v1` lists every reachable model as `id` and
`<machine>/<id>` and routes requests by the `model` field, streaming responses
through; for a model several servers of one machine have, the first listed
wins. Agonso never launches models.

**DeepFellow Infra** (`models/deepfellow.rs`) is the base inference server:
it runs models on the machine's GPUs (vLLM, SGLang, Ollama, MLX…) behind one
OpenAI-compatible API, and wants its API key on every request. Agonso
recognizes it without the key (`GET /health` is `"OK"` and its OpenAPI
document lists its own endpoints), reads the installation the `deepfellow`
CLI made (`~/.deepfellow/infra/.env`: `DF_INFRA_PORT`, `DF_INFRA_API_KEY`;
newer Infras keep the key in `<storage>/config.json`, which wins), and adds
the key to requests on this machine (`services::keyed`), for local callers
and for the circle alike, so it never leaves the machine. A key the user
gives (`agonso models key deepfellow`, read from standard input; `POST
/v1/models/key/<server>`) is stored in `model-access.json` (0600) and wins
over the installation's. When the Infra refuses the key, `agonso models`
says so and how to set one.

## Workshop

A plain folder (`~/Agonso/Workshop`) synced across the circle:

- Each file version is signed by its author, versioned per file; highest
  `(version, author)` wins; deletions are signed tombstones.
- Every version is kept and synced: `Manifest.versions` lists the signed
  entries of the versions a machine keeps (sent as a list per path), peers
  fetch the ones they lack (`SyncAction::FetchVersion`, served by hash), and
  version N of `tools/run.sh` is `.versions/tools/run@vN.sh` in the workshop
  (hidden, so never indexed as a file of its own). A new version therefore
  never takes the previous ones away; deleting a file keeps its versions.
  Files indexed before this existed are copied in on start when they still
  match their hash.
- Replaced/deleted content is also kept in `workshop-history/` (restore).
- Files are scanned for secrets before being advertised and again on arrival;
  hits stay local ("kept local" list).
- Executables authored elsewhere arrive without the executable bit until the
  user approves that exact content hash, or right away with
  `workshop_auto_approve` (still members only, still secret-scanned; what it
  approved stays approved when it is turned off). Kept versions get the
  executable bit on the same terms.
- Optional external storage (`workshop::git`): with `workshop_git_remote`
  the workshop folder is also a git work tree; every `workshop_git_secs` the
  machine commits, merges the remote branch (`-X ours`, unrelated histories
  allowed; an empty workshop adopts the repository) and pushes, with the
  user's own credentials and no prompts (`GIT_TERMINAL_PROMPT=0`, ssh
  `BatchMode`, `protocol.ext.allow=never`). `.versions/` is excluded. Edits
  made in the repository land in the folder and sync like local edits.
- Agents reach it as a folder, through `agonso workshop instructions` (snippet
  for `CLAUDE.md` / `AGENTS.md`), and through the MCP server.

## Agents

- **Adapter** = which CLI (`claude-code` → `claude`, `codex`, `opencode`,
  `antigravity` → `agy`, `stewart` → `stewart chat` for DF Stewart, whose
  daemon runs under launchd; program paths overridable in config).
- **Runtime** = where it runs: `native` (default — directly on the Mac in the
  user's login shell, with their tools and credentials) or `container`
  (Docker-compatible engine, only the working directory mounted, CLI installed on first run).
- Sessions are PTYs owned by the daemon with 512 KiB of scrollback; any number
  of local or remote viewers can attach. Starting/attaching from another machine
  requires the owner to enable `allow_remote_agents`. Typing into, attaching
  to or stopping a session from another machine is for the machine that
  started it, the controller, the machine's `remote_approvers` and the phones
  on the controller's signed list (a status saying "mobile" counts for nothing), so
  other members can't drive sessions the user started there. Command-line
  `args` for a remotely started agent are taken only from the controller (from
  others they could switch the agent's safeguards off).

## Projects

A project is a folder on one machine. Sharing it (`agonso project share`,
visibility like services) lets other machines use the `Fs` file protocol on
it; the owner confines every operation to the folder (no `..`, parents
resolved and checked, files opened with `O_NOFOLLOW`; symlinks are served as
symlinks and resolved by the client's kernel).

**Mounting (macOS).** Each mount is an NFSv3 server on `127.0.0.1:<random>`
inside the daemon (`nfsserve`) whose file system forwards operations to the
owner; `mount_nfs` mounts it as the user under `~/Agonso/Mounts/<machine>/<project>`
(no kernel extension, no admin rights). Options: `soft` (a vanished peer
returns errors instead of hanging programs), `locallocks` (flock/fcntl work
locally), 1 s attribute cache plus a 1–2 s daemon-side cache. Finder metadata
(`._*`, `.DS_Store`) is kept in memory on the mounting machine and never
written to the project. Mounts are restored at start; stale ones from a crash
are force-unmounted first; SIGTERM unmounts cleanly. Like forwards, the local
NFS port is reachable by other local processes of the same Mac.

**Moving work.** `agonso agent move <session> --to studio` (or `project move`):
the machine with the work stops the session (Ctrl-C, then kill), finds the
agent's conversation through the adapter's `ConversationStore` (Claude Code:
`~/.claude/projects/<folder>/<id>.jsonl` + `<id>/` + `memory/`; Codex:
`~/.codex/sessions/…/rollout-…-<id>.jsonl`), and streams one archive to the
target: for a git repository root, `git ls-files -co --exclude-standard` plus
all of `.git` (history, branches, uncommitted and untracked work; ignored
dependencies stay behind); otherwise everything except well-known build and
dependency folders. The target (which must allow remote agents) unpacks into
a staging folder and *mirrors* it into place — same path relative to home,
else `~/Agonso/Projects/<name>` — replacing files, deleting what the source
no longer has, never touching ignored files. It places the conversation where
its agent looks for it (Claude's folder name re-derived from the new path),
shares the project with the source and the requesting machine, and starts the
agent with its resume arguments (`claude --resume <id>`, `codex resume <id>`)
and a note explaining the move; agents without a store start fresh with the
old session's last output. The requesting machine then mounts the moved
project. Moving it back to the machine in its `origin` mirrors into the
original folder, so dependencies installed on either side survive round trips.

## Automation

The daemon keeps these in sync every 3 s, so ports rarely need manual work:

- **Session ports**: listening sockets of each native session's process tree
  (`lsof` + `ps`) become `port-<n>` services (HTTP detected by a probe),
  visible only to the machine that started the session, which is nudged to
  poll at once. Sessions report them as `ports`.
- **Auto forwards** (`auto_forward_session_ports`, default on): on that
  machine they appear at `127.0.0.1:<same port>` (another port if taken) and
  go away when the dev server stops. They are not saved; manual forwards are.
- **Docker** (`auto_expose_docker`, default off): published container ports
  are exposed to the circle while the containers run.
- **Session folders** (`auto_share_session_folders`, on): a native session
  started from another machine shares its folder (never a whole home folder)
  with that machine; the share goes away when the session is gone.
- **Mounts** (`auto_mount_projects`, on): every project shared with this
  machine is mounted; automatic mounts go away with the project; a project the
  user unmounted is remembered (`mounts-excluded.json`) and left alone.
- **Screen** (`auto_share_screen`, on): while macOS Screen Sharing is on, the
  `screen` service is exposed to the circle; turning screen sharing off in
  Agonso turns this off.
- **Agents** (`session_mcp`, on): native sessions get the Agonso MCP server
  (`agonso mcp`, the daemon's own binary) for that run only — Claude Code
  `--mcp-config` (last, it takes several values), Codex `-c mcp_servers.agonso.*`,
  OpenCode `OPENCODE_CONFIG_CONTENT` — plus instructions on sharing ports,
  using other machines' services and folders, models and the workshop.
  Agents may expose/unexpose services, forward ports, share and mount projects.

### Rendered terminals

Every session's output also goes through a VT100 emulator (`agents::screen`,
the `vt100` crate, 3000 lines of scrollback, resized with the PTY). Peeks
(`/peek`, the phone's chat, MCP `session_peek`, handoff summaries) and
attention detection read its text rather than raw output with escape codes
removed, which would glue a full-screen program's redraws together. Peers ask
for it with `AgentPeek`; a peek attachment (`AgentAttach` with `tail`) gets the
rendered text too, so older machines that strip escape codes themselves still
show it. Input ending in Enter is written in two steps (text, 250 ms, Enter):
agent CLIs treat text and Enter arriving together as a paste and don't submit.

## Agents outside Agonso

`integrations` registers the `agonso` MCP server (the daemon's own binary,
`agonso mcp`) in every installed agent's user-level configuration and adds a
marked "Agonso" block (the MCP instructions) to its global instruction file:
Claude Code `~/.claude.json` + `~/.claude/CLAUDE.md` (also used by its VS
Code extension), Codex `~/.codex/config.toml` (marked TOML block) +
`~/.codex/AGENTS.md` (CLI, VS Code extension, app), OpenCode, Gemini CLI,
Antigravity, Cursor, Windsurf, VS Code Copilot (`Code/User/mcp.json`),
Claude Desktop, and the Agonso VS Code extension (bundled `.vsix`, installed
with `code --install-extension`). The daemon re-checks hourly; a backup of
each file is kept the first time; entries the user wrote are left alone;
JSONC files with comments are reported, not rewritten. Development builds
(in `target/`) never register themselves unless `AGONSO_INTEGRATIONS=1`.

### Sessions started outside Agonso

`agents::external` finds Claude Code and Codex sessions the user started in
VS Code, Xcode, Cursor, a terminal or the agents' own apps, from what the
agents write anyway; nothing attaches to their processes:

- Claude Code: `~/.claude/sessions/<pid>.json` lists running processes
  (conversation id, folder, entrypoint such as `claude-vscode`, `busy` or
  idle); conversations are `~/.claude/projects/<folder>/<id>.jsonl` (the
  entrypoint is recorded there too). Xcode runs its own Claude Code with a
  configuration folder under `~/Library/Developer/Xcode/CodingAssistant`,
  searched the same way. The `<pid>.*.key` files beside the registry hold
  secrets and are never read.
- Codex: `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`, whose first line has
  the id, folder and originator (`codex_vscode`, `codex-tui`, ...). Codex has
  no process registry: "working" is an unfinished turn written to in the last
  10 minutes, "open" a conversation active within 2 hours while Codex runs.

Conversations written within 24 hours are listed (at most 50 per machine,
summaries cached by file size and time). Sessions of Agonso's own processes
(descendants of the daemon) are left out, and their ids are remembered in
`external-own.json` so they stay out after they end. A transcript is the
last 8 MB of the conversation turned into `user`, `assistant`, `tool` (one
line per call) and `event` messages; thinking and tool output are left out.

Continuing a session starts an Agonso session in its folder with the agent's
own resume (`claude --resume <id>`, `codex resume <id>`). While the original
app still has it open, the default is a copy (`--resume <id> --fork-session`,
`codex fork <id>`), so two writers never share one conversation; a session in
the middle of a turn can't be continued. The started session is an ordinary
Agonso session (viewer, move to another Mac, MCP).

Visibility: `external_sessions` (on) turns the feature on;
`share_external_with_controller` (on) lets the circle's controller list,
read and continue them; `share_external_with_circle` (off) does the same for
every member. Peers ask with `ExternalList` (answered with `shared: false`
when not allowed), `ExternalTranscript` and `ExternalResume` (which also needs
`allow_remote_agents`).

## VS Code on another Mac

`agonso code <project>.<machine>` (app: "VS Code" buttons) asks the folder's
machine (`CodeServer` request, remote agents required) to run VS Code's
official web server (`code serve-web`, no account) on a free loopback port
with a random connection token, exposed as the `vscode` service only to the
asking machines. The asker forwards it and opens
`http://127.0.0.1:<port>/?tkn=…&folder=…`: files, terminals and builds run on
the remote Mac at full speed, only the UI travels. The server runs in its own
process group and is stopped with the daemon (or at the next start).
The Agonso extension for VS Code (`vscode-extension/`) is a client of the
control API: a tree of Macs → sessions (attached as VS Code terminals),
projects, services; start/move sessions; open projects remotely or mounted.

## Settings across the circle

The controller reads and changes any member's configuration with the peer
requests `GetConfig` / `PatchConfig` (members answer only the controller
recorded in the circle log; no confirmation on the member). Control API:
`GET/PATCH /v1/machines/{machine}/config`, `PATCH /v1/circle/config` (every
member, this one included; per-machine results). Besides the typed fields,
`ConfigPatch.other` sets any `config.json` key, validated by deserializing the
merged configuration (`machine_name` and `control_port` are protected; ports
and the relay take effect after a restart).

Model servers running on a machine are shared automatically
(`auto_share_models`, provider `models-auto`); unsharing one records it in
`models_not_shared`, sharing it by hand removes it again.

## Staying awake

A Mac that sleeps drops out of the circle: macOS wakes it for maintenance or
an incoming packet, it reconnects, and it sleeps again a minute later (peer
traffic is not user activity, and iroh's UDP port is no Bonjour service the
sleep proxy would wake it for). With `keep_awake` (default on) the automation
loop holds a `PreventUserIdleSystemSleep` power assertion (`power` module,
IOKit; what `caffeinate -i` does) while the Mac is on AC power and its circle
has other members: no idle system sleep, the display still sleeps, lid close
and Sleep still work. `StatusView.kept_awake` tells whether it is held;
`agonso doctor` shows it as "Sleep".

## SSH

`ssh` module + `daemon::ssh_ext`. Every machine has an Agonso client key
(`~/.ssh/agonso_ed25519`) and reports its public half, its user and its
SSH host keys in `PeerStatus.ssh` (members only). With `auto_share_ssh` and
macOS Remote Login on, the SSH server is the `ssh` service (circle-wide); the
automation loop keeps a marked block in `~/.ssh/authorized_keys` with the client
keys of the machines the service is visible to, each restricted with
`from="127.0.0.1,::1"` (tunnel connections arrive from the local daemon, so
the keys are useless elsewhere). With `ssh_client_config`, machines sharing
SSH get `Host <slug>.agonso` entries in `~/.ssh/agonso/config` (user, key,
`ProxyCommand agonso pipe <machine> ssh`, `HostKeyAlias` +
`~/.ssh/agonso/known_hosts` from the exchanged host keys, so
`StrictHostKeyChecking yes` without a first-use question), included from a
marked block at the top of `~/.ssh/config`. Peers' details are cached in
`ssh-peers.json` so offline machines keep their entries; machines leaving the
circle lose them. `agonso pipe` bridges stdin/stdout over
`GET /v1/tunnel/{machine}/{service}` (WebSocket, binary frames). Development
builds leave `~/.ssh` alone unless `AGONSO_INTEGRATIONS=1`.

## Desktops

`agonso desktop share` exposes macOS Screen Sharing (VNC :5900) as the `screen`
service (Screen Sharing must be turned on in System Settings).
`agonso desktop open studio` forwards it and opens `vnc://127.0.0.1:<port>`.

## Operations

- `agonso doctor` / `GET /v1/doctor`: rendezvous reachability, home relay,
  direct addresses, per-peer connection kind and latency, workshop state,
  agent CLIs, model servers, Screen Sharing.
- Names are recorded in the circle log; a member renaming itself asks the
  controller (`RenameSelf`) to append the change.
- Hardening: the by-name proxy accepts only `*.localhost` hosts (not
  `*.agonso`, which a network's DNS server could answer and rebind; the SSH
  names `x.agonso` are aliases in `~/.ssh/config`, never looked up) and the
  model gateway only loopback hosts, so DNS-rebinding web pages can't reach
  circle services through the browser. A link from another site opens a
  service as a page of its own; framed in another site's page it is refused.
- Starting the daemon (`launcher`): the CLI, the app and a daemon restarting
  into an update all start it with `posix_spawn`, in its own process group and
  with macOS "responsibility" disclaimed. macOS attributes privacy decisions to
  a program's responsible process, so otherwise the daemon would be judged as
  Terminal, Agonso.app or the previous daemon depending on who started it, and
  its Local Network access (needed for direct LAN connections; without it
  connections fail with "No route to host" and fall back to the relay) would
  come and go. Disclaimed, it is always judged as the signed `agonso` binary,
  whose embedded Info.plist carries `NSLocalNetworkUsageDescription`, so one
  "Allow" lasts. A daemon that finds itself attributed to another process
  (started by an older version) restarts itself once that way. `agonso doctor`
  tests access by connecting to a neighbor from the ARP table (the router is
  always allowed).
- One daemon per home (`daemon.lock`, flock): only a successor started by an
  update restart (`AGONSO_SUCCESSOR`) waits long (120 s) for the old daemon to
  release the lock; any other daemon gives up after 10 s and exits (under
  launchd it keeps waiting, since launchd would restart it). Clients don't
  start a daemon while the lock is held or a restart marker is fresh; they
  wait for the control API instead.
- App relaunch watchdog (`updates::app_watchdog`): the app announces in
  `daemon.log` that it quits to relaunch into an updated bundle. If an app
  process started before that line still runs 30 s later (apps up to 0.5.5
  could deadlock in `terminate`), the daemon kills it and opens the bundle.
- Daemons started by launchd or the app resolve the user's login shell via the
  directory service and look for `docker` in the usual install locations.

## Updates

The daemon updates the installation it runs from, so the app, a standalone CLI
on a headless Mac and every circle member behave the same:

1. Every hour by the wall clock (first check a minute after start), and as soon as a peer reports a newer version, it fetches
   `https://updates.example.com/<channel>.json`: a `SignedManifest` whose payload
   is signed (ed25519, context `agonso/update-manifest/1`) by a release key
   compiled into the binary (`updates::manifest::TRUSTED_KEYS`). The website and
   download host are not trusted.
2. The artifact for this install kind (`macos-app` zip, `macos-cli`,
   `linux-arm64-cli` or `linux-x64-cli` tarball) is downloaded and must match
   the manifest's size and SHA-256.
3. On macOS the new app/binary must pass `codesign --verify --deep --strict`,
   report the expected version and bundle id, and — when the installed copy
   has a developer team — be signed by the same team. Linux has no code
   signatures: the signed manifest and its SHA-256 are the check, and the
   binary must report the expected version. The swap is a rename in the same
   folder (two for the app, rolled back if the second fails).
4. The daemon restarts once no agent session runs on this machine: under
   launchd or the systemd user unit it exits with 75 and `KeepAlive` /
   `Restart=on-failure` restarts it; otherwise it starts the new binary (see
   `launcher`), which waits for the old process to exit. The app compares its
   running version with the bundle on disk and relaunches itself.

Releases are published with `scripts/release.sh` + `scripts/publish-release.sh`
(artifacts on agonso.com under `/releases/<version>/`, stable links
`/download/mac`, `/download/cli`, `/download/linux-arm64`,
`/download/linux-x64`, and the Linux installer `/install.sh`). Phones never
self-update (App Store).

## Mirrors of Agonso's servers

Some networks block agonso.com (a firewall filtering "unrated" sites, or one
inspecting TLS). The official edition knows a second name for each server
(`edition::MIRRORS`): `agonso.zyglarski.pl` (website: feed, downloads,
installer), `app.agonso.zyglarski.pl` (the Worker) and
`relay.agonso.zyglarski.pl` (the same iroh relay). The first two are a proxy on
the relay server (packaging/relay/README.md). Module `mirrors` gives every
address with its twin (a mirror's twin is the main address, so a machine
configured with the mirror still tries the main one):

- update feed and downloads: the next address on any failure (a filter's block
  page answers too; the feed's signature and the SHA-256 decide what's valid);
- pairing mailbox, usage reports, licenses: the next address only when the
  Worker was not reached; its answers are final. Host and guest may pair
  through different names: both reach the same Worker;
- relay: the endpoint's relay map lists both names, so iroh homes on the one
  this network reaches; a peer's relay address is dialled under both names (and
  a peer with no relay known yet gets ours). Since both names are one relay,
  either path reaches the peer, and older daemons reach a machine homed on the
  mirror name because iroh connects to any relay a peer names;
- `agonso doctor` says which address answered.

The public edition has no mirrors.

## Push notifications

A phone gives its daemon its APNs token (`POST /v1/push/device`, only while
notifications are allowed) and sends it with its status to the members
(`PeerStatus.push`, also across an isolation fence, so a board's question
reaches the phone). Each Mac pushes only what waits on it (module `push`,
`daemon/push_ext.rs`): sessions in the `waiting` state (from the activity
summary), workshop files and board notes to approve (to phones that may
approve here), requests for secrets (to phones that can open them). Every
item is pushed once; one gone for a minute counts as new when it returns.

The push service is Simplito Notify at notify.example.com (on the relay server,
next to the mirror; `edition::DEFAULT_PUSH_URL`, none in the public edition). It
holds the Apple key. Every Mac registers as an instance of the push app
(`agonso`, or `agonso-dev` for debug builds with sandbox tokens), keeps the
secret in `push.json` (0600), and adds each phone as a subscription (user
reference = the phone's machine id). Pushes carry names only (agent, machine,
project folder) and `data` for the app to open the right screen. The phone
skips its own local notification for items a Mac of 0.6.22+ pushes while the
app is in the background, and hides pushes while it is open.

## Vault

Secrets sealed to keys that stay on the user's phones (module `vault`,
`daemon/vault_ext.rs`, the app's `Vault/`). A phone makes a P-256 key in its
Secure Enclave (each use needs Face ID or the passcode) and sends the public
half with its status (`PeerStatus.vault_key`).

A key in a status is only an offer: any member (or a modified build on one)
could call itself a phone. The **controller** asks on its screen once per new
key ("Let *iPhone* open the vault's secrets?") and signs the list of phones
and their keys (`vault_recipients`, `{circle_id, seq, ts, keys}`, context
`agonso/vault-recipients/v1`), passed on in every status like the isolation
list; machines take a valid one with a higher `seq` and seal only to the keys
on it (`vault_keys.json`). The controller's first list holds the keys it
already used, without asking; until a machine has a list it keeps the keys it
knew before (0.6.25).

- **Sealing**: random content key, AES-256-GCM with the name as associated
  data; per phone, the content key wrapped under HKDF-SHA256 of an ECDH with a
  fresh ephemeral key. The file goes to the workshop as `vault/<name>.json`
  (data, so no approval; it syncs everywhere and opens nowhere).
- **Asking**: `vault_get` makes a request with a one-time key (in memory, 10
  minutes) and shows it in its status to the phones that can open it
  (`PeerStatus.vault_requests`), and pushes it. The phone lists it among its
  approvals; on "Share once" it opens the secret (Face ID) and seals it again
  to the request's key, named by the request id (`Request::VaultAnswer`).
- **Delivery**: the Mac opens the answer and gives it to the one caller
  waiting on `GET /v1/vault/request/{id}`, once; the request is then gone. The
  secret is never written to disk in the clear on either side.
- **Export** (0.6.23): one request (`name` `*`) carries every sealed secret
  (`bundle`) and a marker sealed to the phones (who may answer). The phone
  opens what it can after one Face ID and seals a single JSON answer
  (`vault::Export`) to the request's key; the Mac checks it holds only what
  was asked and writes a new folder of owner-only files (Mac app: Workshop →
  Vault → Export All; CLI `agonso vault export`). Phones before 0.6.23 drop
  such requests (the name is not a valid secret name).
- **Plans**: in the official edition storing and asking need a paid plan of
  the circle (the last usage status from the Worker); listing and exporting
  do not, so secrets never get stuck.

`scripts/e2e-vault.sh` checks the format against the app's own
`VaultCrypto.swift` (built into `scripts/vault-phone`).

## Linux

The daemon and CLI build for Linux (arm64 and x86_64, glibc 2.28 or newer)
with `scripts/build-linux.sh` (cargo-zigbuild on a Mac). The same code runs;
what differs:

- **Home**: `$XDG_DATA_HOME/agonso` (`~/.local/share/agonso`).
- **Autostart**: `agonso autostart on` writes a systemd user unit
  (`~/.config/systemd/user/agonso.service`, `AGONSO_SUPERVISED=1`,
  `Restart=on-failure`). A server nobody logs in to needs `loginctl
  enable-linger`. `packaging/linux/install.sh` (also
  `https://agonso.com/install.sh`) puts the binary in `~/.local/bin` and turns
  autostart on; nothing needs root.
- **Confirmations**: a `zenity` or `kdialog` dialog on the desktop session
  (`DISPLAY` / `WAYLAND_DISPLAY`). Without one the request is refused, as on
  an SSH-only Mac, unless `confirm_on_screen` is turned off by hand (it counts
  only while there is no desktop session).
- **Processes and ports** come from `/proc` (`procs.rs`): `ps` and `lsof`
  differ or are missing.
- Not on Linux yet: mounting other machines' projects (NFS, macOS only),
  keeping awake, sharing the screen, agent credentials in the Keychain.

## Security principles → mechanisms

| Principle | Mechanism |
|---|---|
| Trust comes from the pairing code | PAKE pairing; membership only via controller-signed log; non-members refused at connect |
| Nothing shared by default | Services/models/screen/projects shared explicitly with visibility; remote agents off by default; session ports go only to the machine that started the session (which can already drive it); a moved project is shared only with the two machines involved |
| Agents get narrower rights than machines | MCP can read/write the workshop and run only trusted scripts; on the user's behalf it can share/forward services and share/mount projects (and is told to report what it shared), but cannot change membership, approve scripts, allow remote agents or move work; model access is not shell access |
| Scripts from other machines need approval | Exec bit withheld until the content hash is approved; MCP `workshop_run` refuses untrusted files |
| The workshop carries no secrets | Secret scanner on scan, on receive, and on MCP writes |
| Security is never paid | No feature flags on any of the above |
| An isolated machine is reached only through notes | Controller-signed isolation list, enforced by every peer on every stream, both directions; connections open when a machine is isolated are closed |
