# Local control API

The daemon listens on `127.0.0.1` (port `control_port`, default 7770, random if
taken). `control.json` in the Agonso home holds `{port, token, pid, version}`
and is readable only by the user. Send `Authorization: Bearer <token>` (or
`?token=` for WebSockets). Errors: HTTP 400 with `{"error": "..."}`.

Types are defined in `core/crates/agonso-core/src/control/types.rs`. Machines
can be referred to by name, slug, full id, id prefix (≥ 6 chars) or `self`.

| Method | Path | Body → Response |
|---|---|---|
| GET | `/v1/status` | → `StatusView` (this machine, circle members with online/connection) |
| POST | `/v1/circle/pair/host` | → `PairingView` (`showing_code`) — this machine joins a circle |
| POST | `/v1/circle/pair/guest` | `{code}` → `PairingView` (`connecting`) — this machine adds another |
| GET | `/v1/circle/pair/{job}` | → `PairingView` (`awaiting_confirmation` / `confirming_join` / `done` / `failed` / `cancelled`); `confirming_join` (iPhone only, `{circle_name, controller_name, check}`): the app asks its user, Macs ask in a dialog |
| DELETE | `/v1/circle/pair/{job}` | cancel |
| POST | `/v1/circle/pair/{job}/confirm` | `{accept}` → `PairingView` (answers `awaiting_confirmation` on the controller, `confirming_join` on the iPhone) |
| DELETE | `/v1/circle/members/{machine}` | remove a member (controller only) |
| PATCH | `/v1/circle/members/{machine}` | `{name}` rename a member (controller only) |
| POST | `/v1/circle/leave` | leave: ask the controller to remove this machine, forget the circle, restart with a new machine key → `{ok, controller_told, new_identity}` |
| GET | `/v1/services` | → `ServicesView` (local, remote per machine, forwards, proxy port) |
| POST | `/v1/services` | `ExposeRequest {name, port, protocol?, allow[]}` → `ServiceInfo`. `protocol`: `http`, `https`, `tcp`, `openai`; an `http` port that answers TLS is kept as `https` (0.6.23) |
| DELETE | `/v1/services/{name}` | stop exposing |
| GET | `/v1/services/candidates` | → `[ServiceInfo]` suggestions (Docker, model servers) |
| POST | `/v1/forwards` | `{machine, service, local_port?}` → `ForwardView` |
| DELETE | `/v1/forwards/{port}` | stop a forward |
| GET | `/v1/projects` | → `ProjectsView` (shared here, shared by others, mounts, `mounts_supported`) |
| POST | `/v1/projects/share` | `ShareProjectRequest {path, name?, allow[], read_only}` → `ProjectInfo` |
| POST | `/v1/projects/unshare` | `{name}` → `{removed}` |
| POST | `/v1/projects/mount` | `{machine, project}` → `MountView {machine, project, path, read_only}` (macOS) |
| POST | `/v1/projects/unmount` | `{machine, project}` → `{removed}` |
| POST | `/v1/projects/move` | `MoveRequest {machine?, session? \| path?, to, adapter?, prompt?, mount?}` → `MoveView` — can take minutes |
| GET | `/v1/integrations` | → `[IntegrationView {id, name, detected, enabled, state, reason?, config_path, instructions_file?}]` |
| POST | `/v1/integrations` | `{id?, connect}` — connect/disconnect one agent (`id`) or all (no id / `all`). `{"id":"vscode-extension","connect":true}` installs the VS Code extension now whatever `vscode_extension_auto` says; `connect:false` uninstalls it and sets `vscode_extension_auto` to `false` |
| POST | `/v1/vscode/open` | `{machine, path}` → `{url, local_port?, machine, path}` — VS Code on that machine (web), forwarded here; can take a minute the first time |
| GET | `/v1/models` | → `ModelsView` (gateway URL, local servers, all routes) |
| POST | `/v1/models/share` | `{server, allow[]}` → `ServiceInfo` |
| DELETE | `/v1/models/share/{server}` | stop sharing |
| GET | `/v1/desktop` | → `DesktopShareView` |
| POST / DELETE | `/v1/desktop/share` | `{allow[]}` → `DesktopShareView` |
| POST | `/v1/desktop/open` | `{machine}` → `DesktopOpened` (opens Screen Sharing) |
| GET / PATCH | `/v1/machines/{machine}/config` | another member's settings (controller only); body `ConfigPatch` |
| PATCH | `/v1/circle/config` | `ConfigPatch` on every machine → `[MachineConfigResult]` (controller only) |
| GET | `/v1/ssh` | → `SshView` (Remote Login, sharing, reachable hosts, authorized machines) |
| POST | `/v1/ssh/share` | `{on}` → `SshView` (share SSH automatically, or stop) |
| GET (WebSocket) | `/v1/tunnel/{machine}/{service}` | raw bytes to a service as binary frames (`agonso pipe`) |
| GET | `/v1/workshop` | → `WorkshopView` (entries with trust/approval, blocked files) |
| POST | `/v1/workshop/approve` | `{path, hash?}` → `WorkshopView` |
| POST | `/v1/workshop/sync` | scan + sync now → `WorkshopView` |
| GET | `/v1/workshop/history?path=` | → `[HistoryEntry {id, saved_at, label, size}]` |
| POST | `/v1/workshop/restore` | `{path, id}` — put an earlier version back (syncs as a new version) |
| POST | `/v1/workshop/git` | `{remote?, branch?}` → `WorkshopView` — store the workshop in a git repository too (sync runs right away); no `remote` disconnects. `WorkshopView.git` = `{remote, branch, synced_at?, commit?, error?}`, `auto_approve`; entries have `versions[] {version, author, updated, file, current}` |
| POST | `/v1/workshop/link` | `{project_dir?, global}` → `{files[], mcp_hint}` — add workshop instructions to CLAUDE.md / AGENTS.md |
| GET | `/v1/doctor` | → `DoctorReport {checks: [{name, status: ok|warn|fail, detail}]}` |
| GET | `/v1/console` | → `ConsoleView {machines[] {machine, accepts_remote_agents, shows_outside, agents[]}, sessions[]}` — every agent session on every machine, Agonso's own and the ones started outside it, waiting ones first. Session: `{target ("<slug>/<id>"), machine, id, origin (agonso/outside), agent, agent_name, source, cwd, title, state (waiting/working/idle/exited/closed), question?, updated_at?, controllable}` |
| GET | `/v1/context` | → `{text}`: what agents are told about the circle right now (machines, sessions, services, models); Claude Code's `SessionStart` hook prints it (`agonso context --hook`) |
| GET | `/v1/credentials` | → `CredentialsView {keychain_service, credentials[] {name, agents[], stored}}` — credentials for agents in containers (names only) |
| POST | `/v1/credentials` | `SetCredentialRequest {name, value, agents?}` → `CredentialsView` — the value goes to this Mac's Keychain, never to config or other machines |
| DELETE | `/v1/credentials/{name}` | → `CredentialsView` |
| GET | `/v1/agents` | → `AgentsView` (per machine: adapters, runtimes, sessions) |
| POST | `/v1/agents` | `StartAgentRequest {machine?, adapter, runtime?, cwd?, args[], cols?, rows?}` → `StartedAgent` |
| POST | `/v1/agents/{machine}/{id}/input` | `{text, enter}` |
| POST | `/v1/agents/{machine}/{id}/stop` | |
| GET | `/v1/agents/{machine}/{id}/peek?bytes=` | → `SessionPeek {text, exited}` (recent output, escape codes removed) |
| GET (WS) | `/v1/agents/{machine}/{id}/attach?cols&rows` | attach frames (see below) |
| GET | `/v1/external` | → `ExternalView {enabled, machines[] {machine, sessions[]}}` — Claude Code / Codex sessions started outside Agonso, here and on machines showing theirs to us. Session: `{id, agent, agent_name, source, source_name, cwd, title, state (working/ready/closed), open, started_at?, updated_at, last_message?, pid?, waiting, question?}`; `question` (`{id, kind (permission/choice/plan), tool, title, detail?, items[] {question, multi, options[]}, asked_at}`) only for phones that may answer it |
| GET | `/v1/external/{machine}/{id}?agent=&limit=` | → `ExternalTranscript {session, messages[] {role (user/assistant/tool/event), text, at?}, truncated}` |
| POST | `/v1/external/resume` | `ExternalResumeRequest {machine?, id, agent?, fork?, cols?, rows?, prompt?}` → `StartedAgent` — continue it in an Agonso session on its machine (`fork` default: while the original is still open) |
| POST | `/v1/questions` | a Claude Code `PermissionRequest` hook event (`agonso ask --hook`) → what the hook prints, or `null` (Claude Code's own dialog decides); stays open until a phone answers, the dialog is answered on the Mac or the session ends |
| POST | `/v1/questions/answer` | `{machine, id, allow, message?, answers[]}` → `{ok}` — answer a session's `question` on another machine. Only phones confirmed on the controller's screen are heard (`phones_answer_external`), never the machine's own API: agents can read its token |
| POST | `/v1/steer` | `{machine, id, text}` → `{ok}` — write to a Claude Code session outside Agonso on another machine while it works (`can_steer`); it reads the text after its current step, or before it ends its turn. Same senders as `/v1/questions/answer`. The session lists it under `messages[] {id, text, at, state (waiting/read/missed), read_at?}` |
| POST | `/v1/steer/take` | a Claude Code `PostToolUse` or `Stop` hook event (`agonso steer --hook`) → what the hook prints, or `null`. The hook starts `agonso` only while `<home>/steer-waiting` exists |
| GET | `/v1/update` | → `UpdateView` (also embedded in `/v1/status` as `update`) |
| POST | `/v1/update/check` | fetch the signed feed now → `UpdateView` (feed timeout 10 s) |
| POST | `/v1/update/install` | download + install in the background → `UpdateView` (poll `state`) |
| POST | `/v1/update/restart` | `{force}` — restart into the installed version; refuses while sessions run unless `force` |
| GET / PATCH | `/v1/config` | `ConfigPatch {machine_name?, allow_remote_agents?, rendezvous_url?, remote_approvers?, auto_update?, update_channel?, auto_forward_session_ports?, auto_expose_docker?, auto_mount_projects?, auto_share_screen?, auto_share_session_folders?, auto_share_ssh?, ssh_client_config?, auto_share_models?, keep_awake?, workshop_auto_approve?, external_sessions?, share_external_with_controller?, share_external_with_circle?, phones_answer_external?, session_mcp?, integrate_agents?, integrations_disabled?, vscode_extension_auto?, relay?, other?}` (status also reports `kept_awake` and `vscode_extension_auto`). `relay`: `default`, `n0`, `off` or `https://host` of your own iroh-relay; a new address must answer `/ping` from the machine or the patch is refused; the daemon then restarts by itself once no agent session runs (`relay_restart_pending` in the status until then) |
| GET | `/v1/usage` | → `UsageView` — relay usage this month and the circle's plan (see [Relay usage and plans](#relay-usage-and-plans)) |
| POST | `/v1/usage/refresh` | report to the Worker now → `UsageView` (a failed report is in `error`, still HTTP 200) |
| POST | `/v1/license/appstore` | `{signed_transaction}` → `UsageView`; errors: `422` (the Worker refused the transaction), `400` (empty, not in a circle), `502` (Worker failed or unreachable), all `{"error"}` |
| POST | `/v1/shutdown` | stop the daemon |

## Confirmation on screen

The token is readable by every program of the user, AI agents with a shell
included. A few requests decide who controls this machine or what may run on
it, so the daemon first asks the person at the Mac, in its own dialog, and
answers only after Allow (it waits up to 90 seconds, so use a request timeout
of about two minutes; a refusal or no answer is an error):

- `POST /v1/circle/pair/host` (joining a circle) and
  `POST /v1/circle/pair/{job}/confirm` with `accept: true` (adding a machine);
- `POST /v1/workshop/approve` and `POST /v1/approvals`;
- `POST /v1/workshop/git` with a new repository;
- `PATCH` of `/v1/config`, `/v1/machines/{machine}/config` or
  `/v1/circle/config` when it turns on `allow_remote_agents` or
  `workshop_auto_approve`, adds `remote_approvers`, or changes
  `agent_programs`, `workshop_git_remote`, `update_url`, `update_channel`,
  `rendezvous_url` or `relay_url`. When the controller changes such a setting
  on another machine, that machine asks on its own screen as well.

After a refusal further questions are declined for 30 seconds. On a Mac
nobody sits at, set `"confirm_on_screen": false` in `config.json` by hand; no
request can change that setting. It counts only while nobody is logged in at
the screen (Linux: no desktop session): any program of the user can edit
`config.json`, so where a dialog can be shown, it is.

An approval is for one content, not for a path: `POST /v1/workshop/approve`
and `POST /v1/approvals` take `hash` (from `EntryView`, `ApprovalItem` or
the `FileContent` that was read) and fail when the file has changed since.
Without `hash` the daemon uses the content it knows when the request arrives,
before it asks on screen. Between machines the hash is required.
`remote_approvers` is stored as machine ids: names and slugs are accepted
when it is set and resolved once.

`POST /v1/projects/share` refuses folders that are not projects: the home
folder and what is above it, its hidden folders and `Library`, system folders
and Agonso's own. `POST /v1/services` refuses Agonso's own ports.

## Attach frames (WebSocket binary messages)

First byte is the kind:

- server → client: `0x01` + output bytes; `0x02` + exit code as ASCII (may be empty)
- client → server: `0x01` + input bytes; `0x02` + cols `u16` BE + rows `u16` BE; `0x03` detach

On attach the server first sends the session's scrollback.

## Updates

`UpdateView`:

```json
{
  "current_version": "0.3.0", "channel": "stable", "enabled": true, "auto_update": true,
  "feed_url": "https://updates.example.com/stable.json", "download_page": "https://example.com/download",
  "install": {"kind": "app", "path": "/Applications/Agonso.app", "can_install": true, "reason": null},
  "state": {"state": "downloading", "received": 1048576, "total": 11000000},
  "latest": {"version": "0.3.1", "released_at": 1764000000, "notes": "...", "notes_url": null},
  "last_checked": 1764000000, "restart_pending": false, "running_sessions": 0
}
```

- `install.kind`: `app` (bundle swap), `binary` (standalone CLI), `homebrew` (left to `brew upgrade`), `unsupported` (dev builds, phones).
- `state.state`: `idle`, `checking`, `up_to_date`, `available`, `downloading {received, total}`, `installing`, `installed {version}`, `failed {error}`.
- `restart_pending`: a newer version is on disk (installed by us, or the app/binary was replaced by hand); the daemon restarts into it once `running_sessions` is 0.
- While restarting, the daemon writes `<AGONSO_HOME>/restart.marker` (unix seconds); the new daemon removes it once its control API is up. Clients seeing a marker younger than 30 s wait instead of starting another daemon.


## Projects, mounts and moving work

- `ProjectInfo.visibility` is `{"type":"circle"}` or `{"type":"machines","ids":[...]}`;
  an entry visible to no machine is only a record of work that moved away
  (`moved_to`). Copies created by a move carry `origin`.
- `MoveRequest`: `machine` is where the work is now (default: this machine);
  give `session` (its folder moves with it) or `path` (a folder or a shared
  project's name, plus `adapter` to start an agent on the target). Moving a
  copy back to the machine in its `origin` mirrors it into the original folder.
  `MoveView.result` has the target `path`, `project` name there, `files`,
  `bytes`, the new `session` and `resumed` (conversation resumed vs. started
  fresh); `mount` is set when the moved project was mounted on this machine.
  Asked by another machine, the source checks that it may: a session only by
  whoever may type into it, a folder only if it is a project shared with the
  asker for writing (and with the target, unless that is the asker); the
  controller may name any folder. Key and settings folders never move.
- Sessions report `ports` (TCP ports their processes listen on). Forwards
  created for remote sessions' dev servers have `auto: true`; their services
  have provider `session` and names `port-<n>`; automatically exposed Docker
  containers have provider `docker-auto`.

## Relay usage and plans

Contract with the Worker: [USAGE_AND_LICENSES.md](USAGE_AND_LICENSES.md).
The daemon meters the bytes it sends and receives over Agonso's relay and over
direct paths (iroh's endpoint-wide socket counters), keeps monthly totals (UTC)
in `<AGONSO_HOME>/usage.json`, and reports them to `{rendezvous_url}/v1/usage/report`
every 10 minutes, at start, on `/v1/usage/refresh` and at shutdown. With
another relay (`relay_url`) or `disable_relay`, relay traffic is not metered.

`UsageView` (`GET /v1/usage`, `POST /v1/usage/refresh`, `POST /v1/license/appstore`):

```json
{
  "circle": "3f0c…(32 hex)",
  "status": {
    "circle": "3f0c…", "month": "2026-12",
    "plan": {"id": "tier1", "name": "Tier 1", "limit_bytes": 100000000000, "expires_at": 1799500000,
             "source": "appstore", "product_id": "pl.zyglarski.agonso.tier1.monthly", "will_renew": true},
    "used_bytes": 81234567890, "limit_bytes": 100000000000, "ratio": 0.8123,
    "state": "warning", "policy": "throttle", "throttle_bps": null, "warning_ratio": 0.8,
    "reset_at": 1798761600,
    "machines": [{"machine": "a1b2…", "name": "Mac Studio", "platform": "macos", "relay_tx": 81000000000, "last_seen": 1796907528}]
  },
  "this_machine": {"relay_tx": 1, "relay_rx": 2, "direct_tx": 3, "direct_rx": 4, "month": "2026-12"},
  "throttled": false,
  "updated_at": 1796907528,
  "error": null,
  "notice": {"key": "2026-12:warning", "threshold": "warning", "month": "2026-12",
             "used_bytes": 81234567890, "limit_bytes": 100000000000, "ratio": 0.8123, "at": 1796907528}
}
```

- `circle`: the circle id (null when not in a circle), available before any
  report succeeded; the iPhone app uses it as the App Store `appAccountToken`
  (formatted `8-4-4-4-12`).
- `status`: the Worker's last circle status, passed through (fields the
  daemon does not know are kept); null before the first successful report and
  after the month changed until the next one.
- `throttled`: this daemon limits what it sends over relayed connections to
  `status.throttle_bps` (state `over` with a throttling policy). Direct
  connections are never limited.
- `error`: the last report's error (null after a success); `updated_at`: the
  last successful report.
- `notice`: the latest threshold (`warning` at `warning_ratio`, `over` at
  100 %) the circle crossed this month, announced once per threshold per month
  (recorded in `usage.json`). Apps notify when `key` differs from the last one
  they showed, and show a banner while it is set. Null until one is crossed
  and after the month changes.

## Settings: `vscode_extension_auto`

`GET /v1/config` and `/v1/status` include `"vscode_extension_auto": null | true | false`
for the Agonso extension for VS Code (integration `vscode-extension`):

- `null`: not decided yet; the extension is not installed automatically and
  the Mac app asks the user (when `/v1/integrations` reports it `detected`).
- `true`: installed right away and kept updated (every hourly integrations
  sync and after updates, while `integrate_agents` is on).
- `false`: never installed automatically; `POST /v1/integrations
  {"id":"vscode-extension","connect":true}` still installs it by hand.

Change it with `PATCH /v1/config {"vscode_extension_auto": true|false}`; back
to `null` with `{"other": {"vscode_extension_auto": null}}`.

## Push notifications (0.6.22)

Macs tell the circle's phones by push when something waits for the user: a
session waiting for an answer, a workshop file or board note to approve, a
request for a secret. Each Mac pushes only its own items, through the push
service (`push_url`, default `https://notify.example.com`, Simplito Notify),
which holds the Apple key. See core `push.rs`.

| Route | Purpose |
|---|---|
| `GET /v1/push` | `{sends, url, device, phones: [{machine, name, app, state, approvals}], last_error, last_sent_at}` |
| `POST /v1/push/device` | phone app: `{app: "agonso" \| "agonso-dev", token: "<APNs hex>"}`; without `token`, clears it |
| `POST /v1/push/test` | send a test push to every phone → `{sent}` |

Settings: `push_notifications` (default on), `push_url` (asks on screen when changed).
A push carries the agent's, machine's and project folder's names only; its
`data` is `{kind: session|approval|note|secret|test, machine, session?, id}`.

## Vault (0.6.22)

Secrets sealed to the phones' Secure Enclave keys, kept in the workshop
(`vault/<name>.json`). A secret reaches one caller, once, after the user
approves on a phone. See core `vault.rs`.

| Route | Purpose |
|---|---|
| `GET /v1/vault` | `{unavailable?, own_key_id, phones: [{machine, name, key_id, exports}], secrets: [{name, note, created_at, created_by, readable_by}], requests: [{id, export, name, reason, agent, state, …}]}` |
| `POST /v1/vault/put` | `{name, value \| value_b64, note?}`: seal to every phone's key |
| `POST /v1/vault/request` | `{name, reason, agent?}` → `{id, state: "waiting", expires_at}` (10 minutes) |
| `GET /v1/vault/request/{id}?wait=60` | `{state: waiting \| answered \| declined, value \| value_b64, by}`; an answer is given once |
| `POST /v1/vault/export` (0.6.23) | every secret at once, after one approval on a phone → a request like the above (`name: "*"`); its `value` is `{secrets: [{name, value_b64}], missing: [names]}` |
| `POST /v1/vault/key` | phone app: `{public_key: "<base64 X9.63 P-256>"}` |
| `POST /v1/vault/answer` | phone app: `{machine, id, approve, sealed?}` (sealed to the request's `reply_key`, named by its id) |

`GET /v1/approvals` lists requests the phone can answer as `secrets` (an
export carries `bundle`, every sealed secret; phones before 0.6.23 drop it,
`phones[].exports` says which can answer).

Plans (0.6.23, official edition): storing secrets (`put`) and handing them to
agents (`request`) need a paid plan of the circle; on the free plan they fail
and `unavailable` says why. Listing and exporting stay open, so the user can
always take their secrets out. The public edition has no plans.
CLI: `agonso vault`, `agonso vault put NAME --file F`, `agonso vault get NAME --reason R`,
`agonso vault export NEW_FOLDER`.
MCP: `vault_list`, `vault_put`, `vault_get`.
