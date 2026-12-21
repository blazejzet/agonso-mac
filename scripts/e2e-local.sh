#!/usr/bin/env bash
# End-to-end test with two daemons ("laptop" and "studio") on one machine.
#
#   1. pair studio into laptop's circle with a one-time code
#   2. expose an HTTP service on studio, reach it from laptop by name and via a forward
#   3. sync a workshop script from laptop to studio (arrives unapproved, then approved)
#   4. start an agent session on studio from laptop, type into it, read its output
#   5. projects: share, mount and edit studio's folder from laptop; a dev server
#      started by a session on studio appears on laptop by itself; move a
#      session (files, git state, conversation) to studio and back
#
# Requires a rendezvous: by default a local `wrangler dev` of rendezvous/ on :8787.
#   RENDEZVOUS=https://rendezvous.example.com scripts/e2e-local.sh   # against a deployed one
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${AGONSO_BIN:-$ROOT/core/target/debug/agonso}"
RENDEZVOUS="${RENDEZVOUS:-http://127.0.0.1:8787}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/agonso-e2e.XXXXXX")"
LAPTOP="$WORK/laptop"
STUDIO="$WORK/studio"
PIDS=()

cleanup() {
  for pid in "${PIDS[@]}"; do kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  # Never leave NFS mounts behind.
  mount | awk -v w="$WORK" '$0 ~ w {print $3}' | while read -r m; do /sbin/umount -f "$m" 2>/dev/null || true; done
  if [[ "${KEEP:-0}" != 1 ]]; then rm -rf "$WORK"; else echo "kept $WORK"; fi
}
trap cleanup EXIT

step() { printf '\n\033[1m▶ %s\033[0m\n' "$*"; }
fail() { printf '\033[31m✗ %s\033[0m\n' "$*"; echo "--- laptop log"; tail -30 "$LAPTOP/daemon.log"; echo "--- studio log"; tail -30 "$STUDIO/daemon.log"; exit 1; }
ok() { printf '\033[32m✓ %s\033[0m\n' "$*"; }

laptop() { AGONSO_HOME="$LAPTOP" "$BIN" "$@"; }
studio() { AGONSO_HOME="$STUDIO" "$BIN" "$@"; }

wait_for() { # wait_for <seconds> <description> <command...>
  local secs=$1 what=$2; shift 2
  for _ in $(seq 1 $((secs * 2))); do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 0.5
  done
  fail "timed out waiting for: $what"
}

start_daemon() { # start_daemon <home> <name> <control port> <proxy port> <models port>
  mkdir -p "$1" "$1/home"
  # A fake "agent" so the session test needs no real CLI: `cat` echoes input.
  cat > "$1/config.json" <<EOF
{
  "machine_name": "$2",
  "rendezvous_url": "$RENDEZVOUS",
  "control_port": $3,
  "proxy_port": $4,
  "models_port": $5,
  "model_servers": [{ "id": "fakellm", "name": "Fake LLM", "port": 18234 }],
  "builtin_model_servers": false,
  "workshop_dir": "$1/Workshop",
  "mounts_dir": "$1/Mounts",
  "allow_remote_agents": true,
  "gossip_interval_secs": 1,
  "ssh_port": $(( $3 + 5 )),
  "workshop_scan_secs": 1,
  "agent_programs": { "claude-code": "$WORK/fake-claude.sh", "codex": "$WORK/fake-agent.sh", "opencode": "$WORK/fake-dev.sh" }
}
EOF
  # Each machine gets its own home folder (projects, agent conversations,
  # agent configs the daemon connects to Agonso).
  mkdir -p "$1/home/.claude" "$1/home/.codex"
  HOME="$1/home" AGONSO_HOME="$1" AGONSO_TEST_CONFIRM=allow AGONSO_INTEGRATIONS=1 AGONSO_SSH_HOST_KEYS="$WORK/sshd" "$BIN" daemon >"$1/daemon.log" 2>&1 &
  PIDS+=($!)
}

# A fake agent that asks for permission like Claude Code does.
cat > "$WORK/fake-agent.sh" <<'EOF2'
#!/bin/sh
echo "Bash command: npm test"
echo "Do you want to proceed?"
echo "❯ 1. Yes"
echo "  2. No"
read answer
echo "answered: $answer"
sleep 60
EOF2
chmod +x "$WORK/fake-agent.sh"
# "Claude Code": prints its arguments (to check --resume), then echoes input.
printf '#!/bin/sh\necho "agent args: $*"\nexec cat\n' > "$WORK/fake-claude.sh"
# An agent that starts a dev server, like `npm run dev`.
printf '#!/bin/sh\nmkdir -p dev && echo "dev server on studio" > dev/index.html\nexec python3 -m http.server 18555 --bind 127.0.0.1 --directory dev\n' > "$WORK/fake-dev.sh"
chmod +x "$WORK/fake-claude.sh" "$WORK/fake-dev.sh"

# laptop's "Remote Login": a private sshd (same user, own host key) on
# laptop's ssh_port, reading the authorized_keys of laptop's home.
mkdir -p "$WORK/sshd"
ssh-keygen -q -t ed25519 -N "" -f "$WORK/sshd/ssh_host_ed25519_key"
cat > "$WORK/sshd/sshd_config" <<EOF
Port 17775
ListenAddress 127.0.0.1
HostKey $WORK/sshd/ssh_host_ed25519_key
AuthorizedKeysFile $LAPTOP/home/.ssh/authorized_keys
PidFile $WORK/sshd/sshd.pid
UsePAM no
StrictModes no
PasswordAuthentication no
KbdInteractiveAuthentication no
EOF
/usr/sbin/sshd -D -f "$WORK/sshd/sshd_config" -E "$WORK/sshd/sshd.log" &
PIDS+=($!)

step "starting two daemons in $WORK"
start_daemon "$LAPTOP" "Laptop" 17770 17780 17781
start_daemon "$STUDIO" "Studio" 27770 27780 27781
wait_for 15 "laptop daemon" test -f "$LAPTOP/control.json"
wait_for 15 "studio daemon" test -f "$STUDIO/control.json"
ok "daemons running"

step "pairing studio into laptop's circle"
studio pair --json > "$WORK/pair.out" 2>&1 &
PAIR_PID=$!
wait_for 20 "pairing code" grep -q '"code"' "$WORK/pair.out"
CODE=$(head -1 "$WORK/pair.out" | sed -E 's/.*"code":"([^"]+)".*/\1/')
echo "studio shows code: $CODE"
laptop add "$CODE" --yes
wait "$PAIR_PID" || fail "studio pairing failed: $(cat "$WORK/pair.out")"
ok "paired"

members() { "$@" status --json | python3 -c 'import json,sys; s=json.load(sys.stdin); print(len(s["circle"]["members"]))'; }
[[ "$(members laptop)" == 2 && "$(members studio)" == 2 ]] || fail "both machines should see 2 members"
online() { "$@" status --json | python3 -c 'import json,sys; s=json.load(sys.stdin); sys.exit(0 if all(m["online"] for m in s["circle"]["members"]) else 1)'; }
wait_for 30 "peers online" online laptop
wait_for 30 "peers online" online studio
ok "both machines see each other online"

EDITION=$(laptop status --json | python3 -c 'import json,sys; print(json.load(sys.stdin).get("edition") or "official")')
if [[ "$EDITION" == public ]]; then
  step "relay usage: skipped (the public edition has no relay plans)"
else
  step "relay usage: circle id known, a report that fails is not fatal"
  # The Worker may not have the usage endpoints yet: the report may fail, but
  # the answer must still carry the circle id and this machine's counters.
  laptop usage --refresh --json > "$WORK/usage.out" || fail "agonso usage --refresh failed: $(cat "$WORK/usage.out")"
  python3 - "$WORK/usage.out" <<'PY' || fail "unexpected /v1/usage: $(cat "$WORK/usage.out")"
import json, re, sys
u = json.load(open(sys.argv[1]))
assert re.fullmatch(r"[0-9a-f]{32}", u["circle"] or ""), u["circle"]
assert u["this_machine"]["month"] and isinstance(u["throttled"], bool)
print("usage:", "status " + u["status"]["state"] if u["status"] else "no status yet", "| error:", u["error"])
PY
  ok "usage endpoint answers"
fi

step "services: expose studio's HTTP server, reach it from laptop"
mkdir -p "$WORK/site" && echo "hello from studio" > "$WORK/site/index.html"
python3 -m http.server 18099 --bind 127.0.0.1 --directory "$WORK/site" >/dev/null 2>&1 &
PIDS+=($!)
wait_for 10 "studio's web server" curl -sf http://127.0.0.1:18099/
studio expose web 18099 --protocol http
wait_for 20 "service visible on laptop" sh -c "AGONSO_HOME='$LAPTOP' '$BIN' services --json | grep -q '\"web\"'"
BODY=$(curl -s --max-time 10 -H 'Host: web.studio.localhost:17780' http://127.0.0.1:17780/)
[[ "$BODY" == "hello from studio" ]] || fail "proxy returned: $BODY"
ok "http://web.studio.localhost:17780 → studio:18099"
laptop forward web.studio --port 17799 >/dev/null
BODY=$(curl -s --max-time 10 http://127.0.0.1:17799/)
[[ "$BODY" == "hello from studio" ]] || fail "forward returned: $BODY"
ok "127.0.0.1:17799 → web.studio"
studio expose secret 18099 --to laptop-does-not-exist 2>/dev/null && fail "expose to unknown machine should fail" || ok "visibility rules validate machine names"

step "workshop: laptop writes a script, studio receives it unapproved"
mkdir -p "$LAPTOP/Workshop/tools"
printf '#!/bin/sh\necho workshop works\n' > "$LAPTOP/Workshop/tools/hello.sh"
chmod +x "$LAPTOP/Workshop/tools/hello.sh"
echo 'export AWS_KEY=AKIAABCDEFGHIJKLMNOP' > "$LAPTOP/Workshop/leak.sh"
wait_for 30 "script synced" test -f "$STUDIO/Workshop/tools/hello.sh"
[[ -x "$STUDIO/Workshop/tools/hello.sh" ]] && fail "foreign script must not be executable before approval"
[[ -e "$STUDIO/Workshop/leak.sh" ]] && fail "file with a secret must not sync"
studio workshop | grep -q "needs approval" || { studio workshop; fail "studio should list the script as needing approval"; }
ok "synced without exec bit; secret file blocked"
studio workshop approve tools/hello.sh >/dev/null
[[ "$("$STUDIO/Workshop/tools/hello.sh")" == "workshop works" ]] || fail "approved script should run"
ok "approved script runs"
rm "$LAPTOP/Workshop/tools/hello.sh"
wait_for 30 "deletion synced" sh -c "! test -e '$STUDIO/Workshop/tools/hello.sh'"
ok "deletion synced (previous version kept in history)"

step "workshop: every version on every machine, auto-approve set by the controller, git storage"
printf '#!/bin/sh\necho one\n' > "$LAPTOP/Workshop/tools/ver.sh"
chmod +x "$LAPTOP/Workshop/tools/ver.sh"
wait_for 30 "v1 synced" test -f "$STUDIO/Workshop/tools/ver.sh"
sleep 1
printf '#!/bin/sh\necho two\n' > "$LAPTOP/Workshop/tools/ver.sh"
wait_for 30 "v2 synced" grep -q two "$STUDIO/Workshop/tools/ver.sh"
grep -q one "$STUDIO/Workshop/.versions/tools/ver@v1.sh" || fail "studio should keep v1 at .versions/tools/ver@v1.sh"
[[ -x "$STUDIO/Workshop/.versions/tools/ver@v1.sh" ]] && fail "an unapproved version must not be executable"
studio workshop versions tools/ver.sh | grep -q "v2 .*current" || fail "studio should list v2 as current"
laptop config --machine studio set workshop-auto-approve on >/dev/null
[[ "$("$STUDIO/Workshop/tools/ver.sh")" == "two" ]] || fail "auto-approve should make the current version runnable"
[[ "$("$STUDIO/Workshop/.versions/tools/ver@v1.sh")" == "one" ]] || fail "v1 should stay runnable"
printf '#!/bin/sh\necho three\n' > "$LAPTOP/Workshop/tools/new.sh"
chmod +x "$LAPTOP/Workshop/tools/new.sh"
wait_for 30 "new script runnable on studio" test -x "$STUDIO/Workshop/tools/new.sh"
laptop config --machine studio set workshop-auto-approve off >/dev/null
[[ -x "$STUDIO/Workshop/tools/new.sh" ]] || fail "files approved automatically stay approved"
ok "v1 and v2 kept on studio; the controller turned on auto-approve there; new scripts run right away"
git init -q --bare -b main "$WORK/ws.git"
laptop workshop git "$WORK/ws.git" | grep -q "in sync" || { laptop workshop git; fail "laptop should push the workshop"; }
TREE=$(git --git-dir="$WORK/ws.git" ls-tree -r --name-only main)
grep -q "tools/ver.sh" <<<"$TREE" || fail "the repository should hold tools/ver.sh"
grep -q ".versions" <<<"$TREE" && fail ".versions must stay out of git"
git clone -q "$WORK/ws.git" "$WORK/ws-clone"
mkdir -p "$WORK/ws-clone/notes" && echo "edited in the repository" > "$WORK/ws-clone/notes/external.md"
git -C "$WORK/ws-clone" add -A && git -C "$WORK/ws-clone" -c user.name=t -c user.email=t@t commit -qm external && git -C "$WORK/ws-clone" push -q origin main
laptop workshop git --branch main >/dev/null
wait_for 30 "repository edit reached studio" test -f "$STUDIO/Workshop/notes/external.md"
laptop workshop git --off | grep -q "No git repository" || fail "disconnecting should work"
ok "laptop stores the workshop in git (without .versions); an edit made in the repository reached studio"

step "agents: start a session on studio from laptop, type, read output"
STARTED=$(laptop --json agent start claude-code --on studio --cwd "$WORK" --detach)
SID=$(echo "$STARTED" | python3 -c 'import json,sys; print(json.load(sys.stdin)["session"]["id"])')
laptop agent send "studio/$SID" "ping from laptop"
cat > "$WORK/attach.py" <<'EOF'
import json, sys, urllib.request
# Read the session scrollback through laptop's control API WebSocket (minimal client).
import socket, base64, os, struct
info = json.load(open(sys.argv[1]))
path = f"/v1/agents/studio/{sys.argv[2]}/attach?cols=80&rows=24&token={info['token']}"
s = socket.create_connection(("127.0.0.1", info["port"]), timeout=10)
key = base64.b64encode(os.urandom(16)).decode()
s.sendall(f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode())
buf = b""
while b"\r\n\r\n" not in buf: buf += s.recv(4096)
head, buf = buf.split(b"\r\n\r\n", 1)
assert b" 101 " in head.split(b"\r\n")[0], head
def recv_exact(n):
    global buf
    while len(buf) < n: buf += s.recv(65536)
    out, buf = buf[:n], buf[n:]; return out
out = b""
try:
    while b"ping from laptop" not in out:
        b0, b1 = recv_exact(2)
        ln = b1 & 0x7f
        if ln == 126: ln = struct.unpack(">H", recv_exact(2))[0]
        elif ln == 127: ln = struct.unpack(">Q", recv_exact(8))[0]
        payload = recv_exact(ln)
        if payload[:1] == b"\x01": out += payload[1:]
except socket.timeout:
    pass
print(out.decode(errors="replace"))
EOF
OUT=$(python3 "$WORK/attach.py" "$LAPTOP/control.json" "$SID")
echo "$OUT" | grep -q "ping from laptop" || fail "session output did not contain our input: $OUT"
ok "remote session $SID echoed our input"
laptop agent stop "studio/$SID" >/dev/null
ok "session stopped"

step "external: sessions from VS Code on studio show on laptop (controller), which reads and continues them"
# Three Claude Code conversations "from VS Code" in studio's home: one closed,
# one open and busy, one open and idle (a live process named claude, listed
# in the registry like Claude Code does).
EXT_DIR="$WORK/extproj"; mkdir -p "$EXT_DIR" "$WORK/bin"
EXT_ESCAPED="$(echo "$EXT_DIR" | sed 's/[^A-Za-z0-9]/-/g')"
mkdir -p "$STUDIO/home/.claude/projects/$EXT_ESCAPED" "$STUDIO/home/.claude/sessions"
ext_conversation() { # ext_conversation <home> <id> <prompt>
  local file="$1/.claude/projects/$EXT_ESCAPED/$2.jsonl"
  mkdir -p "$(dirname "$file")"
  {
    printf '{"type":"user","sessionId":"%s","cwd":"%s","entrypoint":"claude-vscode","timestamp":"2026-11-28T10:00:00Z","message":{"role":"user","content":[{"type":"text","text":"%s"}]}}\n' "$2" "$EXT_DIR" "$3"
    printf '{"type":"assistant","sessionId":"%s","cwd":"%s","timestamp":"2026-11-28T10:00:05Z","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","name":"Bash","input":{"command":"npm test"}}]}}\n' "$2" "$EXT_DIR"
    printf '{"type":"assistant","sessionId":"%s","cwd":"%s","timestamp":"2026-11-28T10:00:09Z","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"All tests pass."}]}}\n' "$2" "$EXT_DIR"
  } > "$file"
}
ext_conversation "$STUDIO/home" ext-closed "Fix the flaky login test"
ext_conversation "$STUDIO/home" ext-busy "Refactor the parser"
ext_conversation "$STUDIO/home" ext-idle "Write the changelog"
ln -s /bin/sleep "$WORK/bin/claude"  # a copy of a system binary would be killed
"$WORK/bin/claude" 300 & BUSY_PID=$!; PIDS+=($BUSY_PID)
"$WORK/bin/claude" 300 & IDLE_PID=$!; PIDS+=($IDLE_PID)
printf '{"pid":%s,"sessionId":"ext-busy","cwd":"%s","entrypoint":"claude-vscode","status":"busy"}' "$BUSY_PID" "$EXT_DIR" > "$STUDIO/home/.claude/sessions/$BUSY_PID.json"
printf '{"pid":%s,"sessionId":"ext-idle","cwd":"%s","entrypoint":"claude-vscode","status":"idle"}' "$IDLE_PID" "$EXT_DIR" > "$STUDIO/home/.claude/sessions/$IDLE_PID.json"
ext_state() { # ext_state <laptop|studio> <machine name> <id> → "state source open", or "missing"
  "$1" external --json | python3 -c '
import json,sys
v=json.load(sys.stdin); m,i=sys.argv[1],sys.argv[2]
for mm in v["machines"]:
    if mm["machine"]["name"]==m:
        for s in mm["sessions"]:
            if s["id"]==i: print(s["state"], s["source"], s["open"]); sys.exit()
print("missing")' "$2" "$3"
}
[[ "$(ext_state laptop Studio ext-closed)" == "closed vscode False" ]] || fail "laptop should see studio's closed session: $(ext_state laptop Studio ext-closed)"
[[ "$(ext_state laptop Studio ext-busy)" == "working vscode True" ]] || fail "busy session: $(ext_state laptop Studio ext-busy)"
[[ "$(ext_state laptop Studio ext-idle)" == "ready vscode True" ]] || fail "idle session: $(ext_state laptop Studio ext-idle)"
ok "laptop sees studio's VS Code sessions: closed, working, open"
SHOW=$(laptop external show ext-closed)
echo "$SHOW" | grep -q "Fix the flaky login test" && echo "$SHOW" | grep -q "Bash: npm test" && echo "$SHOW" | grep -q "All tests pass." \
  || fail "transcript should have the prompt, the tool call and the reply: $SHOW"
ok "laptop reads the conversation"
laptop external resume ext-busy --detach >/dev/null 2>&1 && fail "a session in the middle of a turn must not be taken over"
XSID=$(laptop --json external resume ext-closed --detach | python3 -c 'import json,sys; print(json.load(sys.stdin)["session"]["id"])')
wait_for 15 "closed session resumed" sh -c "AGONSO_HOME='$LAPTOP' '$BIN' agent peek 'studio/$XSID' | grep -q -- '--resume ext-closed'"
laptop agent peek "studio/$XSID" | grep -q -- "--fork-session" && fail "a closed session should be resumed, not forked"
[[ "$(ext_state laptop Studio ext-closed)" == missing ]] || fail "a resumed session is Agonso's now"
FSID=$(laptop --json external resume ext-idle --detach | python3 -c 'import json,sys; print(json.load(sys.stdin)["session"]["id"])')
wait_for 15 "open session forked" sh -c "AGONSO_HOME='$LAPTOP' '$BIN' agent peek 'studio/$FSID' | grep -q -- '--resume ext-idle --fork-session'"
laptop agent stop "studio/$XSID" >/dev/null; laptop agent stop "studio/$FSID" >/dev/null
kill "$BUSY_PID" "$IDLE_PID" 2>/dev/null || true
ok "a closed session resumed on studio, an open one continued as a copy, a working one refused"
# laptop's own outside session: studio (a member) sees it only once laptop shares with the circle.
ext_conversation "$LAPTOP/home" lap-1 "Laptop work"
[[ "$(ext_state studio Laptop lap-1)" == missing ]] || fail "members must not see others' sessions by default"
laptop config set share-external-with-circle on >/dev/null
[[ "$(ext_state studio Laptop lap-1)" == "closed vscode False" ]] || fail "studio should see laptop's session once shared with the circle"
laptop config set share-external-with-circle off >/dev/null
laptop config --machine studio set share-external-with-controller off >/dev/null
[[ "$(ext_state laptop Studio ext-idle)" == missing ]] || fail "studio stopped sharing with the controller"
laptop config --machine studio set share-external-with-controller on >/dev/null
ok "sharing: with the controller by default, with the circle only when turned on, both can be turned off"

step "models: studio shares its model server by itself, laptop uses it through its gateway"
cat > "$WORK/fakellm.py" <<'EOF2'
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def _send(self, obj):
        body = json.dumps(obj).encode()
        self.send_response(200); self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def do_GET(self):
        self._send({"object": "list", "data": [{"id": "fake-model", "object": "model"}]})
    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["content-length"])))
        self._send({"choices": [{"message": {"role": "assistant", "content": "studio says hi to " + req["model"]}}]})
HTTPServer(("127.0.0.1", 18234), H).serve_forever()
EOF2
python3 "$WORK/fakellm.py" &
PIDS+=($!)
wait_for 10 "fake model server" curl -sf http://127.0.0.1:18234/v1/models
# No `models share`: running model servers are shared automatically.
wait_for 40 "model visible through laptop gateway" sh -c "curl -s http://127.0.0.1:17781/v1/models | grep -q 'studio/fake-model'"
REPLY=$(curl -s --max-time 10 http://127.0.0.1:17781/v1/chat/completions -H 'content-type: application/json' \
  -d '{"model":"studio/fake-model","messages":[{"role":"user","content":"hi"}]}')
echo "$REPLY" | grep -q "studio says hi to fake-model" || fail "gateway reply: $REPLY"
ok "laptop's gateway routed studio/fake-model to studio (shared automatically; alias rewritten)"
studio models unshare fakellm >/dev/null
grep -q '"fakellm"' "$STUDIO/config.json" || fail "unsharing should be remembered in models_not_shared"
sleep 17 # one automation round (15 s) later it must still be unshared
grep -q '"fakellm"' "$STUDIO/services.json" && fail "an unshared model server came back"
studio models share fakellm >/dev/null
ok "unsharing a model server is remembered; sharing it again works"

step "settings: the controller changes members' settings, members can't change the controller's"
laptop config --machine studio set auto-mount off >/dev/null
grep -q '"auto_mount_projects": false' "$STUDIO/config.json" || fail "studio's auto-mount should be off"
laptop config --machine studio set gossip_interval_secs 2 >/dev/null
grep -q '"gossip_interval_secs": 2' "$STUDIO/config.json" || fail "any setting should be changeable"
laptop config --machine studio show | grep -q '"auto_mount_projects": false' || fail "controller should read studio's settings"
laptop config --all set auto-mount on | grep -q "✓ Studio" || fail "--all should reach studio"
grep -q '"auto_mount_projects": true' "$STUDIO/config.json" || fail "studio's auto-mount should be on again"
studio config --machine laptop set auto-mount off >/dev/null 2>&1 && fail "a member must not change the controller's settings"
ok "laptop (controller) changed studio's settings one by one and circle-wide; studio was refused"

step "sleep: a daemon in a circle keeps its Mac awake on AC power; keep-awake off releases it"
kept() { "$@" status --json | python3 -c 'import json,sys; sys.exit(0 if json.load(sys.stdin).get("kept_awake") else 1)'; }
if pmset -g ps | grep -q "AC Power"; then
  wait_for 30 "studio keeping the Mac awake" kept studio
  laptop config --machine studio set keep-awake off >/dev/null
  kept studio && fail "keep-awake off should release the assertion"
  laptop config --machine studio set keep-awake on >/dev/null
  kept studio || fail "keep-awake on should hold the assertion again"
  ok "studio holds PreventUserIdleSystemSleep; the controller turned it off and on"
else
  echo "(on battery: skipped)"
fi

step "MCP: an agent on laptop lists the circle and writes to the workshop"
MCP_OUT=$(printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"e2e","version":"0"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
  '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"circle_status","arguments":{}}}' \
  '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"workshop_write","arguments":{"path":"skills/notes.md","content":"# shared note\n"}}}' \
  '{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"workshop_write","arguments":{"path":"bad.sh","content":"TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789AB"}}}' \
  | laptop mcp)
[[ $(echo "$MCP_OUT" | wc -l) -eq 5 ]] || fail "expected 5 MCP responses, got: $MCP_OUT"
echo "$MCP_OUT" | grep -q '"workshop_run"' || fail "tools/list missing tools"
echo "$MCP_OUT" | grep '"id":3' | grep -q 'Studio' || fail "circle_status should mention Studio"
echo "$MCP_OUT" | grep '"id":5' | grep -q '"isError":true' || fail "secret write must be refused"
wait_for 30 "MCP-written note synced to studio" test -f "$STUDIO/Workshop/skills/notes.md"
ok "MCP tools work; note synced to studio; secret refused"

step "attention: laptop sees studio's agent waiting and answers it"
STARTED=$(laptop --json agent start codex --on studio --cwd "$WORK" --detach)
SID=$(echo "$STARTED" | python3 -c 'import json,sys; print(json.load(sys.stdin)["session"]["id"])')
needs_you() { laptop agents --json | python3 -c '
import json,sys
v=json.load(sys.stdin)
for m in v["machines"]:
    for s in m["sessions"]:
        a=s.get("attention")
        if s["id"]==sys.argv[1] and a and a["prompt"]=="Do you want to proceed?" and [c["key"] for c in a["choices"]]==["1","2"]:
            sys.exit(0)
sys.exit(1)' "$SID"; }
wait_for 30 "attention reported through gossip" needs_you
laptop agent send "studio/$SID" "1"
wait_for 15 "answer reached the agent" sh -c "AGONSO_HOME='$LAPTOP' '$BIN' agent peek 'studio/$SID' | grep -q 'answered: 1'"
laptop agent stop "studio/$SID" >/dev/null
ok "prompt + choices surfaced on laptop; answer delivered"

step "permissions: studio (a plain member) can't drive or move laptop's own session"
MINE="$LAPTOP/home/code/mine"
mkdir -p "$MINE" && echo "laptop's own" > "$MINE/private.txt"
STARTED=$(laptop --json agent start codex --cwd "$MINE" --detach)
SID=$(echo "$STARTED" | python3 -c 'import json,sys; print(json.load(sys.stdin)["session"]["id"])')
running() { laptop agents --json | python3 -c 'import json,sys; v=json.load(sys.stdin); sys.exit(0 if any(s["id"]==sys.argv[1] and s["status"]["state"]=="running" for m in v["machines"] for s in m["sessions"]) else 1)' "$SID"; }
wait_for 15 "laptop's session runs" running
studio agent send "laptop/$SID" "1" 2>"$WORK/refused.err" && fail "studio must not type into laptop's session"
grep -q "was not started by" "$WORK/refused.err" || fail "unexpected refusal: $(cat "$WORK/refused.err")"
api_studio() { python3 - "$STUDIO/control.json" "$@" <<'PY'
import json, sys, urllib.request, urllib.error
c = json.load(open(sys.argv[1]))
r = urllib.request.Request(f"http://127.0.0.1:{c['port']}{sys.argv[3]}", method=sys.argv[2], data=sys.argv[4].encode(),
    headers={"Authorization": f"Bearer {c['token']}", "Content-Type": "application/json"})
try: print(urllib.request.urlopen(r, timeout=60).read().decode())
except urllib.error.HTTPError as e: print("refused:", e.read().decode())
PY
}
OUT=$(api_studio POST /v1/projects/move "{\"machine\":\"laptop\",\"session\":\"$SID\",\"to\":\"studio\"}")
[[ "$OUT" == refused:*"was not started by"* ]] || fail "studio must not move laptop's session: $OUT"
OUT=$(api_studio POST /v1/projects/move "{\"machine\":\"laptop\",\"path\":\"$MINE\",\"to\":\"studio\"}")
[[ "$OUT" == refused:*"does not let"* ]] || fail "studio must not move a folder laptop doesn't share: $OUT"
running || fail "the refused move must leave the session running"
[[ -e "$STUDIO/home/code/mine" ]] && fail "nothing of laptop's folder may reach studio"
ok "refused; the session runs on and the folder stayed"
# A phone the controller confirmed (its vault key is on the signed list) may type.
KEY=$(openssl ecparam -name prime256v1 -genkey -noout | openssl ec -pubout -outform DER 2>/dev/null | tail -c 65 | base64)
api_studio POST /v1/vault/key "{\"public_key\":\"$KEY\"}" >/dev/null
wait_for 20 "laptop confirms studio as a phone" studio agent send "laptop/$SID" "1"
ok "once confirmed on the controller's screen, it may type"
api_studio POST /v1/vault/key '{"public_key":null}' >/dev/null
laptop agent stop "$SID" >/dev/null

step "settings: a change that is refused changes nothing"
OUT=$(api_studio PATCH /v1/config '{"workshop_auto_approve":true,"other":{"no_such_setting":1}}')
[[ "$OUT" == refused:* ]] || fail "an unknown setting must be refused: $OUT"
studio config --json 2>/dev/null | grep -q '"workshop_auto_approve": *true' && fail "the refused change took effect"
ok "refused as a whole"

step "approvals: laptop (controller) approves a script waiting on studio"
printf '#!/bin/sh\necho remote approval works\n' > "$LAPTOP/Workshop/tools/remote.sh"
chmod +x "$LAPTOP/Workshop/tools/remote.sh"
wait_for 30 "script waiting on studio" sh -c "AGONSO_HOME='$LAPTOP' '$BIN' approvals --json | grep -q 'tools/remote.sh'"
laptop approvals --approve tools/remote.sh --on studio >/dev/null
[[ -x "$STUDIO/Workshop/tools/remote.sh" ]] || fail "remote approval should restore the exec bit on studio"
ok "approved on studio from laptop"

step "projects: studio shares a folder, laptop mounts and edits it"
PROJ="$STUDIO/home/code/site"
mkdir -p "$PROJ/src" && echo "studio file" > "$PROJ/src/readme.txt"
git -C "$PROJ" init -q && git -C "$PROJ" add . && git -C "$PROJ" -c user.name=t -c user.email=t@t commit -qm init
studio project share "$PROJ" --name site >/dev/null
wait_for 20 "project visible on laptop" sh -c "AGONSO_HOME='$LAPTOP' '$BIN' project --json | grep -q '\"site\"'"
laptop project mount site.studio >/dev/null
MNT="$LAPTOP/Mounts/studio/site"
[[ "$(cat "$MNT/src/readme.txt")" == "studio file" ]] || fail "mounted file not readable"
echo "written on laptop" > "$MNT/src/new.txt"
mkdir "$MNT/docs" && mv "$MNT/src/new.txt" "$MNT/docs/new.txt"
[[ "$(cat "$PROJ/docs/new.txt")" == "written on laptop" ]] || fail "write through the mount did not reach studio"
git -C "$MNT" status --porcelain | grep -q "docs/" || fail "git should work inside the mount"
xattr -w com.agonso.test yes "$MNT/docs/new.txt" 2>/dev/null || true
cp -p "$MNT/docs/new.txt" "$MNT/docs/copy.txt"
ls -a "$PROJ/docs" | grep -q '^\._' && fail "Finder metadata (._ files) must stay on laptop"
rm "$MNT/docs/new.txt" "$MNT/docs/copy.txt" && rmdir "$MNT/docs"
[[ -e "$PROJ/docs" ]] && fail "delete through the mount did not reach studio"
laptop project unmount site.studio >/dev/null
mount | grep -q "$MNT" && fail "unmount left the mount behind"
ok "mounted studio:site at $MNT; read, write, rename, git, delete; no ._ litter"

step "automation: a dev server started by a session on studio appears on laptop"
STARTED=$(laptop --json agent start opencode --on studio --cwd "$PROJ" --detach)
DEV_SID=$(echo "$STARTED" | python3 -c 'import json,sys; print(json.load(sys.stdin)["session"]["id"])')
auto_port() { laptop services --json | python3 -c '
import json,sys
v=json.load(sys.stdin)
ports=[f["local_port"] for f in v["forwards"] if f.get("auto") and f["service"]=="port-18555"]
print(ports[0]) if ports else sys.exit(1)'; }
wait_for 40 "auto forward of port 18555" auto_port
PORT=$(auto_port)
BODY=$(curl -s --max-time 10 "http://127.0.0.1:$PORT/")
[[ "$BODY" == "dev server on studio" ]] || fail "auto forward returned: $BODY"
ok "studio's dev server :18555 reachable on laptop at 127.0.0.1:$PORT (18555 is taken here by studio itself)"
laptop agent stop "studio/$DEV_SID" >/dev/null
wait_for 40 "auto forward removed" sh -c "! AGONSO_HOME='$LAPTOP' '$BIN' services --json | grep -q 'port-18555'"
ok "forward closed when the dev server stopped"

step "automation: a session started from laptop shares its folder; laptop mounts it by itself"
AUTO="$STUDIO/home/code/notes"
mkdir -p "$AUTO" && echo "made on studio" > "$AUTO/todo.md"
STARTED=$(laptop --json agent start claude-code --on studio --cwd "$AUTO" --detach)
AUTO_SID=$(echo "$STARTED" | python3 -c 'import json,sys; print(json.load(sys.stdin)["session"]["id"])')
wait_for 40 "session folder auto-mounted on laptop" test -f "$LAPTOP/Mounts/studio/notes/todo.md"
ok "studio shared the session folder with laptop only; mounted at $LAPTOP/Mounts/studio/notes"
laptop agent stop "studio/$AUTO_SID" >/dev/null

step "MCP: an agent on studio shares a port with the circle"
MCP_OUT=$(printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"e2e","version":"0"}}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"service_expose","arguments":{"port":18099,"name":"agent-web"}}}' \
  | studio mcp)
echo "$MCP_OUT" | grep '"id":1' | grep -q 'service_expose' || fail "MCP instructions should explain service_expose"
echo "$MCP_OUT" | grep '"id":2' | grep -q 'agent-web.studio.localhost' || fail "service_expose failed: $MCP_OUT"
wait_for 20 "agent-shared service visible on laptop" sh -c "curl -s --max-time 5 -H 'Host: agent-web.studio.localhost:17780' http://127.0.0.1:17780/ | grep -q 'hello from studio'"
ok "agent exposed agent-web on studio; laptop reaches http://agent-web.studio.localhost:17780"

step "handoff: move a laptop session (files, git, conversation) to studio and back"
SHOP="$LAPTOP/home/code/shop"
mkdir -p "$SHOP/node_modules/dep"
printf 'node_modules/\n' > "$SHOP/.gitignore"
echo "v1" > "$SHOP/app.txt"
echo "installed" > "$SHOP/node_modules/dep/index.js"
git -C "$SHOP" init -q && git -C "$SHOP" add . && git -C "$SHOP" -c user.name=t -c user.email=t@t commit -qm "first commit"
echo "work in progress" > "$SHOP/wip.txt"
STARTED=$(laptop --json agent start claude-code --cwd "$SHOP" --detach)
SID=$(echo "$STARTED" | python3 -c 'import json,sys; print(json.load(sys.stdin)["session"]["id"])')
# The conversation Claude Code would have written for this folder.
CONV="$LAPTOP/home/.claude/projects/$(echo "$SHOP" | sed 's/[^A-Za-z0-9]/-/g')"
mkdir -p "$CONV" && echo '{"type":"user"}' > "$CONV/conv-123.jsonl"
MOVED=$(laptop --json agent move "$SID" --to studio --prompt "then run the tests")
TARGET=$(echo "$MOVED" | python3 -c 'import json,sys; print(json.load(sys.stdin)["result"]["path"])')
NEW_SID=$(echo "$MOVED" | python3 -c 'import json,sys; print(json.load(sys.stdin)["result"]["session"]["id"])')
[[ "$TARGET" == "$STUDIO/home/code/shop" ]] || fail "moved to unexpected folder $TARGET"
[[ "$(cat "$TARGET/wip.txt")" == "work in progress" ]] || fail "uncommitted file missing on studio"
git -C "$TARGET" log --oneline | grep -q "first commit" || fail "git history missing on studio"
[[ -e "$TARGET/node_modules" ]] && fail "ignored dependencies must not be copied"
NEW_CONV="$STUDIO/home/.claude/projects/$(echo "$TARGET" | sed 's/[^A-Za-z0-9]/-/g')/conv-123.jsonl"
[[ -f "$NEW_CONV" ]] || fail "conversation not placed at $NEW_CONV"
wait_for 15 "agent resumed with the conversation" sh -c "AGONSO_HOME='$LAPTOP' '$BIN' agent peek 'studio/$NEW_SID' | grep -q 'agent args: --resume conv-123 \[Agonso\] This work was moved'"
laptop agent peek "studio/$NEW_SID" | grep -q "then run the tests" || fail "the extra instruction should reach the agent"
[[ -f "$LAPTOP/Mounts/studio/shop/app.txt" ]] || fail "laptop should mount the moved project"
laptop agent peek "studio/$NEW_SID" | grep -q -- "--mcp-config" || fail "sessions should get the Agonso MCP server"
ok "moved to $TARGET: uncommitted work, history, conversation; agent resumed (with MCP); mounted on laptop"
# Work continues on studio, then comes back.
echo "v2 from studio" > "$TARGET/app.txt"
rm "$TARGET/wip.txt"
laptop agent stop "studio/$NEW_SID" >/dev/null
laptop project unmount shop.studio >/dev/null
laptop project move shop --from studio --to laptop >/dev/null
[[ "$(cat "$SHOP/app.txt")" == "v2 from studio" ]] || fail "changes did not come back"
[[ -e "$SHOP/wip.txt" ]] && fail "file deleted on studio should be deleted on laptop"
[[ -f "$SHOP/node_modules/dep/index.js" ]] || fail "laptop's ignored dependencies must stay"
ok "moved back: changes and deletions mirrored, local node_modules kept"
# The round trip is over: no record of it stays on either machine.
moved_left() { "$@" project --json | python3 -c 'import json,sys; v=json.load(sys.stdin); print(sum(1 for p in v["local"] if p.get("moved_to") or p.get("origin") or p["name"]=="shop"))'; }
[[ "$(moved_left laptop)" == 0 ]] || fail "laptop still lists the finished move"
[[ "$(moved_left studio)" == 0 ]] || fail "studio still lists the finished move"
ok "finished move is no longer listed on laptop or studio"

step "integrations: agents on laptop know about Agonso"
wait_for 30 "Claude Code config has the agonso server" sh -c "grep -q '\"agonso\"' '$LAPTOP/home/.claude.json'"
grep -q "mcp_servers.agonso" "$LAPTOP/home/.codex/config.toml" || fail "Codex config should have the agonso server"
grep -q "service_expose" "$LAPTOP/home/.claude/CLAUDE.md" || fail "CLAUDE.md should explain what agents can do"
laptop integrations disconnect codex >/dev/null
grep -q "mcp_servers.agonso" "$LAPTOP/home/.codex/config.toml" && fail "disconnect should remove the Codex entry"
ok "Claude Code and Codex connected automatically (MCP + instructions); disconnect works"

CODE_CLI="/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"
if [[ -x "$CODE_CLI" ]]; then
  step "VS Code: laptop opens studio's folder in VS Code running on studio"
  OPENED=$(laptop --json code "studio:$PROJ" --print)
  URL=$(echo "$OPENED" | python3 -c 'import json,sys; print(json.load(sys.stdin)["url"])')
  JAR="$WORK/vscode.cookies"
  CODE=$(curl -s -L -c "$JAR" -b "$JAR" -o "$WORK/vscode.html" -w '%{http_code}' --max-time 30 "$URL")
  [[ "$CODE" == 200 ]] || fail "VS Code web returned HTTP $CODE for $URL"
  grep -qi "workbench" "$WORK/vscode.html" || fail "not a VS Code page"
  ok "VS Code web from studio at $URL"
fi

step "ssh: studio logs in to laptop with keys Agonso exchanged"
# laptop shares its (private) sshd; studio's key lands in laptop's
# authorized_keys and studio's ~/.ssh gets a laptop.agonso entry.
wait_for 60 "studio's ssh config has laptop" grep -q "Host laptop.agonso" "$STUDIO/home/.ssh/agonso/config"
grep -q "^# >>> agonso" "$STUDIO/home/.ssh/config" || fail "studio's ~/.ssh/config should include Agonso's"
wait_for 60 "laptop authorized studio's key" grep -q 'from="127.0.0.1,::1" ssh-ed25519 .* agonso:' "$LAPTOP/home/.ssh/authorized_keys"
grep -q "agonso-laptop ssh-ed25519" "$STUDIO/home/.ssh/agonso/known_hosts" || fail "studio should know laptop's host key"
SSH_OUT=$(ssh -F "$STUDIO/home/.ssh/config" -o BatchMode=yes laptop.agonso 'echo "hello from $(hostname -s) as $(whoami)"' 2>"$WORK/ssh.err") \
  || { cat "$WORK/ssh.err"; tail -5 "$WORK/sshd/sshd.log"; fail "ssh laptop.agonso failed"; }
[[ "$SSH_OUT" == "hello from "* ]] || fail "unexpected ssh output: $SSH_OUT"
studio ssh | grep -q "ssh laptop.agonso" || fail "agonso ssh should list laptop"
ok "ssh laptop.agonso: $SSH_OUT (no password, no fingerprint question)"
laptop ssh --unshare >/dev/null
grep -q "agonso:" "$LAPTOP/home/.ssh/authorized_keys" && fail "unsharing should remove the circle's keys"
ok "laptop stopped sharing: keys removed"

step "membership: laptop removes studio; studio is refused afterwards"
laptop forward web.studio --port 17798 >/dev/null 2>&1 || true
pointing_at_studio() { # forwards and mounts on laptop that still point at studio
  laptop services --json | python3 -c 'import json,sys; print(len(json.load(sys.stdin)["forwards"]))'
  laptop project --json | python3 -c 'import json,sys; print(len(json.load(sys.stdin)["mounts"]))'
}
BEFORE=$(pointing_at_studio | paste -sd+ - | bc)
[[ "$BEFORE" -ge 1 ]] || fail "expected a forward or mount to studio before removing it"
laptop remove studio >/dev/null
[[ "$(members laptop)" == 1 ]] || fail "laptop should have 1 member after removal"
[[ "$(pointing_at_studio | paste -sd+ - | bc)" == 0 ]] || fail "forwards or mounts to studio survived its removal"
ok "studio removed; its forwards and mounts on laptop are gone ($BEFORE closed)"

# Studio is not told by a message it could miss: it asks, and laptop answers a removed
# machine with the signed circle log up to its removal.
out_of_circle() { "$@" status --json | python3 -c 'import json,sys; sys.exit(0 if not json.load(sys.stdin).get("circle") else 1)'; }
wait_for 120 "studio learns that it was removed" out_of_circle studio
grep -q "told .* that it was removed from the circle" "$LAPTOP/daemon.log" || fail "laptop should have answered studio with the circle log"
ok "studio learned from laptop that it was removed and no longer shows the circle"

printf '\n\033[32mAll end-to-end checks passed.\033[0m\n'
