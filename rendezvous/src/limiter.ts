/**
 * Limiter Durable Object: one instance per client address, counting requests
 * per named bucket in a fixed window. Used for the endpoints anyone can call
 * without credentials (pairing mailbox, usage reports).
 *
 * The binding is optional: without it (tests of single handlers, self-hosted
 * copies that leave it out) nothing is limited.
 */

import { DurableObject } from "cloudflare:workers";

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
}

/** The address Cloudflare saw the request come from. */
export function clientAddress(request: Request): string {
  return request.headers.get("cf-connecting-ip") ?? "unknown";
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
  const id = env.LIMITER.idFromName(`addr:${limitKey(clientAddress(request))}`);
  return env.LIMITER.get(id).hit(bucket, limit, windowMs, Date.now());
}
