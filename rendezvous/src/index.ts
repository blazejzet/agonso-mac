/**
 * Agonso rendezvous for the public edition: the pairing mailbox only.
 *
 * A *dumb, short-lived mailbox* used only while two machines pair with a
 * short code. Both machines run SPAKE2 over the mailbox and then exchange
 * end-to-end encrypted messages; the mailbox never sees the code and cannot
 * read, forge or extend anything. See ../PROTOCOL.md.
 *
 * Routes:
 *   GET  /                                          service info (JSON)
 *   GET  /healthz                                   liveness probe
 *   GET  /v1/mailbox/:nameplate?side=host|guest     WebSocket upgrade into the mailbox
 */

import { allow, Limiter, type LimiterEnv } from "./limiter";
import { Mailbox } from "./mailbox";
import { json } from "./util";

export { Limiter, Mailbox };

export interface Env extends LimiterEnv {
  MAILBOX: DurableObjectNamespace;
}

/** Pairing attempts per client address in WINDOW_MS: showing a code, and typing one in. */
const HOST_LIMIT = 30;
const GUEST_LIMIT = 12;
const WINDOW_MS = 10 * 60 * 1000;

const VERSION = "0.2.0";
const NAMEPLATE_RE = /^[0-9]{2,8}$/;

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    const path = url.pathname;

    if (path === "/" || path === "") {
      return json({ service: "agonso-rendezvous", version: VERSION, protocol: "agonso-pair-v1" });
    }
    if (path === "/healthz") {
      return new Response("ok", { headers: { "content-type": "text/plain" } });
    }

    const match = path.match(/^\/v1\/mailbox\/([^/]+)$/);
    if (match) {
      const nameplate = match[1];
      if (!NAMEPLATE_RE.test(nameplate)) return json({ error: "invalid nameplate" }, 400);
      const side = url.searchParams.get("side");
      if (side !== "host" && side !== "guest") {
        return json({ error: "side must be 'host' or 'guest'" }, 400);
      }
      if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
        return json({ error: "expected websocket upgrade" }, 426);
      }
      // Opening codes costs nothing and typing one in burns it: without a limit one
      // client could hold or burn every nameplate, or keep guessing.
      if (!(await allow(env, request, `mailbox:${side}`, side === "host" ? HOST_LIMIT : GUEST_LIMIT, WINDOW_MS))) {
        return json({ error: "too many pairing attempts; try again in a few minutes" }, 429, { "retry-after": "600" });
      }
      // One Durable Object per nameplate gives strong consistency for free.
      const id = env.MAILBOX.idFromName(`nameplate:${nameplate}`);
      return env.MAILBOX.get(id).fetch(request);
    }

    return json({ error: "not found" }, 404);
  },
} satisfies ExportedHandler<Env>;
