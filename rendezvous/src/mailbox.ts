/**
 * Mailbox Durable Object: one instance per nameplate.
 *
 * Lifecycle of a nameplate:
 *   1. The *host* (the machine being added, which displays the code) connects
 *      with side=host. A nameplate can be claimed by a host exactly once.
 *   2. The *guest* (the controller laptop, where the code is typed in) connects
 *      with side=guest. Exactly one guest attempt is allowed per nameplate, so
 *      an attacker gets a single online guess against the PAKE password.
 *   3. Messages are relayed verbatim between the two sides. Messages sent
 *      before the other side is connected are queued in storage.
 *   4. When either side disconnects after both have joined, or the TTL alarm
 *      fires, the mailbox is closed and its storage wiped. The nameplate stays
 *      "burned" until the alarm clears it.
 *
 * Uses the WebSocket Hibernation API so idle mailboxes cost nothing.
 */

import { DurableObject } from "cloudflare:workers";
import { json } from "./util";

type Side = "host" | "guest";

interface MailboxState {
  hostJoined: boolean;
  guestJoined: boolean;
  burned: boolean;
  createdAt: number;
}

/** How long a nameplate lives, whatever happens. */
const TTL_MS = 10 * 60 * 1000;
/** Maximum size of a single relayed message. Pairing messages are tiny. */
const MAX_MESSAGE_BYTES = 64 * 1024;
/** Maximum number of queued messages per side (with the size cap, well under a storage value's limit). */
const MAX_QUEUE = 16;

export class Mailbox extends DurableObject {
  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const side = url.searchParams.get("side") as Side;

    let state = await this.loadState();

    if (state.burned) {
      // A burned nameplate is cleared by its alarm. One without an alarm is a
      // leftover (older versions could write "burned" after the wipe): free it.
      if ((await this.ctx.storage.getAlarm()) !== null) {
        return json({ error: "code expired or already used" }, 410);
      }
      await this.ctx.storage.deleteAll();
      state = await this.loadState();
    }
    if (side === "host") {
      if (state.hostJoined) return json({ error: "nameplate in use" }, 409);
      state.hostJoined = true;
      state.createdAt = Date.now();
      await this.ctx.storage.setAlarm(Date.now() + TTL_MS);
    } else {
      if (!state.hostJoined) return json({ error: "unknown code" }, 404);
      if (state.guestJoined) return json({ error: "code already used" }, 410);
      state.guestJoined = true;
    }
    await this.saveState(state);

    const pair = new WebSocketPair();
    const [client, server] = [pair[0], pair[1]];
    this.ctx.acceptWebSocket(server, [side]);

    // Deliver anything the other side sent before we arrived.
    const queued = (await this.ctx.storage.get<string[]>(queueKey(side))) ?? [];
    for (const message of queued) server.send(message);
    await this.ctx.storage.delete(queueKey(side));

    // Tell both sides who is present, which lets clients show progress.
    this.broadcast(JSON.stringify({ type: "peer", host: state.hostJoined, guest: state.guestJoined }));

    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    // Bytes, not UTF-16 units: a string of 3-byte characters is three times its length.
    const size = typeof message === "string" ? new TextEncoder().encode(message).byteLength : message.byteLength;
    if (size > MAX_MESSAGE_BYTES) {
      ws.close(1009, "message too large");
      return;
    }
    if (typeof message !== "string") {
      ws.close(1003, "text frames only");
      return;
    }
    const side = this.sideOf(ws);
    if (!side) return;
    const other: Side = side === "host" ? "guest" : "host";
    const peers = this.ctx.getWebSockets(other);
    if (peers.length > 0) {
      for (const peer of peers) peer.send(message);
      return;
    }
    const queue = (await this.ctx.storage.get<string[]>(queueKey(other))) ?? [];
    if (queue.length >= MAX_QUEUE) {
      ws.close(1008, "queue full");
      return;
    }
    queue.push(message);
    await this.ctx.storage.put(queueKey(other), queue);
  }

  async webSocketClose(ws: WebSocket, code: number, reason: string): Promise<void> {
    await this.onDisconnect(ws, code, reason);
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    await this.onDisconnect(ws, 1011, "error");
  }

  async alarm(): Promise<void> {
    // Wipe first, so the close handlers triggered below find nothing to burn.
    await this.ctx.storage.deleteAll();
    for (const ws of this.ctx.getWebSockets()) {
      try {
        ws.close(4000, "mailbox expired");
      } catch {
        /* already closed */
      }
    }
  }

  private async onDisconnect(ws: WebSocket, code: number, reason: string): Promise<void> {
    // Nothing stored: the alarm already wiped this mailbox and closed the
    // sockets itself. Writing "burned" now would have no alarm to clear it,
    // and the nameplate would be lost for good.
    const state = await this.ctx.storage.get<MailboxState>("state");
    if (!state) return;
    // Any disconnect ends the mailbox: pairing is a single, short exchange.
    state.burned = true;
    await this.saveState(state);
    await this.ctx.storage.delete(queueKey("host"));
    await this.ctx.storage.delete(queueKey("guest"));
    for (const peer of this.ctx.getWebSockets()) {
      if (peer === ws) continue;
      try {
        peer.close(code === 1000 ? 1000 : 4001, reason || "peer left");
      } catch {
        /* already closed */
      }
    }
  }

  private broadcast(message: string): void {
    for (const ws of this.ctx.getWebSockets()) {
      try {
        ws.send(message);
      } catch {
        /* ignore closed sockets */
      }
    }
  }

  private sideOf(ws: WebSocket): Side | null {
    const tags = this.ctx.getTags(ws);
    if (tags.includes("host")) return "host";
    if (tags.includes("guest")) return "guest";
    return null;
  }

  private async loadState(): Promise<MailboxState> {
    return (
      (await this.ctx.storage.get<MailboxState>("state")) ?? {
        hostJoined: false,
        guestJoined: false,
        burned: false,
        createdAt: 0,
      }
    );
  }

  private async saveState(state: MailboxState): Promise<void> {
    await this.ctx.storage.put("state", state);
  }
}

function queueKey(recipient: Side): string {
  return `queue:${recipient}`;
}
