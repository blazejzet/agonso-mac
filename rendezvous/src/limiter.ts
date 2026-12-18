/**
 * Limiter Durable Object: one instance per client address, counting requests
 * per named bucket in a fixed window. Used for the endpoints anyone can call
 * without credentials (pairing mailbox, usage reports).
 *
 * The binding is optional: without it (tests of single handlers, self-hosted
 * copies that leave it out) nothing is limited.
 */

import { DurableObject } from "cloudflare:workers";
import { timingSafeEqualStr } from "./util";

interface Window {
  start: number;
  count: number;
}

export class Limiter extends DurableObject {
  /** Counts one request in `bucket`; false when the bucket is over `limit` for this window. */
  async hit(bucket: string, limit: number, windowMs: number, nowMs: number): Promise<boolean> {
    const key = `w:${bucket}`;
    let w = await this.ctx.storage.get<Window>(key);
    if (!w || nowMs - w.start >= windowMs || nowMs < w.start) w = { start: nowMs, count: 0 };
    w.count += 1;
    await this.ctx.storage.put(key, w);
    // Forget idle clients: wipe a while after the last request.
    await this.ctx.storage.setAlarm(nowMs + Math.max(windowMs, 60_000) * 2);
    return w.count <= limit;
  }

  async alarm(): Promise<void> {
    await this.ctx.storage.deleteAll();
  }
}

export interface LimiterEnv {
  LIMITER?: DurableObjectNamespace<Limiter>;
  /** Also proves requests passed on by Agonso's mirror (see [`clientAddress`]). */
  RELAY_ACCESS_TOKEN?: string;
}

/** Header with which Agonso's mirror (app.agonso.zyglarski.pl on the relay server) proves itself. */
export const MIRROR_HEADER = "x-agonso-mirror";

/**
 * The address a request comes from: the one Cloudflare saw, or, for a request Agonso's
 * mirror passed on (it sends the relay token in `X-Agonso-Mirror`), the one the mirror saw,
 * which it puts first in `X-Forwarded-For`. Without the token the header is ignored, so
 * nobody else can choose the address they are counted under.
 */
export async function clientAddress(request: Request, env: LimiterEnv = {}): Promise<string> {
  const seen = request.headers.get("cf-connecting-ip") ?? "unknown";
  const proof = request.headers.get(MIRROR_HEADER);
  if (!proof || !env.RELAY_ACCESS_TOKEN || !(await timingSafeEqualStr(proof, env.RELAY_ACCESS_TOKEN))) {
    return seen;
  }
  const first = request.headers.get("x-forwarded-for")?.split(",")[0]?.trim();
  return first && /^[0-9a-fA-F:.]+$/.test(first) ? first : seen;
}

/**
 * What a limit is counted for: an IPv4 address, or an IPv6 /64 (one subscriber usually
 * has a whole /64 and could otherwise use a new address for every request).
 */
export function limitKey(address: string): string {
  if (!address.includes(":")) return address;
  const [head, tail = ""] = address.toLowerCase().split("::");
  const left = head ? head.split(":") : [];
  const right = tail ? tail.split(":") : [];
  const groups = address.includes("::")
    ? [...left, ...Array(Math.max(0, 8 - left.length - right.length)).fill("0"), ...right]
    : left;
  if (groups.length !== 8) return address;
  return groups.slice(0, 4).map((g) => g.replace(/^0+(?=.)/, "")).join(":") + "::/64";
}

/** True when `request` may proceed (always, when no limiter is bound). */
export async function allow(
  env: LimiterEnv,
  request: Request,
  bucket: string,
  limit: number,
  windowMs: number,
): Promise<boolean> {
  if (!env.LIMITER) return true;
  const id = env.LIMITER.idFromName(`addr:${limitKey(await clientAddress(request, env))}`);
  return env.LIMITER.get(id).hit(bucket, limit, windowMs, Date.now());
}
