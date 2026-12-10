// Integration test for the rendezvous mailbox.
// Run `npm run dev` in one terminal, then `npm test` (or set RENDEZVOUS_URL).
import assert from "node:assert/strict";
import WebSocket from "ws";

const BASE = (process.env.RENDEZVOUS_URL ?? "http://127.0.0.1:8787").replace(/\/$/, "");
const WS_BASE = BASE.replace(/^http/, "ws");

function open(nameplate, side) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(`${WS_BASE}/v1/mailbox/${nameplate}?side=${side}`);
    const inbox = [];
    const waiters = [];
    ws.on("message", (data) => {
      const msg = JSON.parse(data.toString());
      if (msg.type === "peer") return; // presence notifications
      const waiter = waiters.shift();
      if (waiter) waiter(msg);
      else inbox.push(msg);
    });
    ws.next = () =>
      new Promise((res) => {
        const msg = inbox.shift();
        if (msg) res(msg);
        else waiters.push(res);
      });
    ws.once("open", () => resolve(ws));
    ws.once("unexpected-response", (_req, res) => reject(new Error(`HTTP ${res.statusCode}`)));
    ws.once("error", reject);
  });
}

const closed = (ws) => new Promise((res) => ws.once("close", res));

async function main() {
  const info = await (await fetch(`${BASE}/`)).json();
  assert.equal(info.service, "agonso-rendezvous");

  const nameplate = String(10000 + Math.floor(Math.random() * 89999));

  // A guest cannot open a nameplate nobody hosts.
  await assert.rejects(open(nameplate, "guest"), /HTTP 404/);

  const host = await open(nameplate, "host");
  // Messages sent before the guest arrives are queued.
  host.send(JSON.stringify({ type: "pake", body: "from-host" }));

  // A second host is refused.
  await assert.rejects(open(nameplate, "host"), /HTTP 409/);

  const guest = await open(nameplate, "guest");
  assert.deepEqual(await guest.next(), { type: "pake", body: "from-host" });
  guest.send(JSON.stringify({ type: "pake", body: "from-guest" }));
  assert.deepEqual(await host.next(), { type: "pake", body: "from-guest" });

  // Only one guest attempt per nameplate.
  await assert.rejects(open(nameplate, "guest"), /HTTP 410/);

  // When one side leaves, the other is disconnected and the nameplate is burned.
  const hostClosed = closed(host);
  guest.close(1000, "done");
  await hostClosed;
  await assert.rejects(open(nameplate, "host"), /HTTP 410/);

  console.log("mailbox tests passed");
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
