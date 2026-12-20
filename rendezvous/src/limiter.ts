/**
 * Limiter Durable Object: request limits for the endpoints anyone can call
 * without credentials (pairing mailbox, usage reports, licenses, App Store
 * notifications).
 *
 * Counting is in memory only. A limiter has to be cheap above all: the Workers
 * free plan allows few Durable Object writes a day, and a limiter that wrote on
 * every request would let anyone use them all up (and with them pairing, usage
 * reports and relay access for everybody) with junk requests. Counts are lost
 * when the object is evicted, which only means a fresh window; an object under
 * load stays in memory.
 *
 * One object per coarse client key (an IPv4 address, or an IPv6 /32): it keeps
 * the windows of the fine key (the IPv4 address or the IPv6 /48) and of the
 * coarse key, so one request costs one Durable Object call and no storage.
 *
 * In front of it each Worker isolate remembers, until the window ends, which
 * keys the limiter already refused: their further requests are refused without
 * calling the object at all.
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

/** One limit to check: `bucket` is already scoped to the key it counts for. */
export interface LimitCheck {
  bucket: string;
  limit: number;
}

export interface LimitVerdict {
  ok: boolean;
  /** When refused: the bucket that was full, and when its window ends (ms). */
  bucket?: string;
  until?: number;
}

/** Windows kept per object before expired ones are dropped. */
const MAX_WINDOWS = 20_000;

/** An IPv6 /32 may make this many times the requests of one /48 (it is often a whole provider). */
export const COARSE_FACTOR = 16;

export class Limiter extends DurableObject {
  private windows = new Map<string, Window>();

  /**
   * Counts one request against every check, all or nothing: a request refused by one
   * check is not counted by the others, so a single full /48 does not use up its /32.
   * Never touches storage.
   */
  hit(checks: LimitCheck[], windowMs: number, nowMs: number): LimitVerdict {
    if (this.windows.size > MAX_WINDOWS) this.prune(windowMs, nowMs);
    const current: Window[] = [];
    for (const c of checks) {
      let w = this.windows.get(c.bucket);
      if (!w || nowMs - w.start >= windowMs || nowMs < w.start) {
        w = { start: nowMs, count: 0 };
        this.windows.set(c.bucket, w);
      }
      if (w.count >= c.limit) return { ok: false, bucket: c.bucket, until: w.start + windowMs };
      current.push(w);
    }
    for (const w of current) w.count += 1;
    return { ok: true };
  }

  /** Earlier versions kept counters in storage and set an alarm to wipe them: let it. */
  async alarm(): Promise<void> {
    await this.ctx.storage.deleteAll();
  }

  private prune(windowMs: number, nowMs: number): void {
    for (const [k, w] of this.windows) if (nowMs - w.start >= windowMs) this.windows.delete(k);
    if (this.windows.size > MAX_WINDOWS) this.windows.clear();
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

/** The eight 16-bit groups of an IPv6 address (an embedded IPv4 tail included), or null. */
export function ipv6Groups(address: string): number[] | null {
  let a = address.toLowerCase();
  const zone = a.indexOf("%");
  if (zone >= 0) a = a.slice(0, zone);
  if (!/^[0-9a-f:.]+$/.test(a) || a.split("::").length > 2) return null;
  // An IPv4 tail (::ffff:192.0.2.1) is two groups.
  const v4 = a.match(/(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (v4) {
    const o = v4.slice(1).map(Number);
    if (o.some((x) => x > 255)) return null;
    a = a.slice(0, a.length - v4[0].length) + ((o[0] << 8) | o[1]).toString(16) + ":" + ((o[2] << 8) | o[3]).toString(16);
  }
  const [head, tail] = a.split("::");
  const parse = (s: string | undefined) => (s ? s.split(":") : []);
  const left = parse(head);
  const right = parse(tail);
  if (tail === undefined && left.length !== 8) return null;
  if (tail !== undefined && left.length + right.length > 7) return null;
  const parts = tail === undefined ? left : [...left, ...Array(8 - left.length - right.length).fill("0"), ...right];
  if (parts.some((g) => !/^[0-9a-f]{1,4}$/.test(g))) return null;
  return parts.map((g) => parseInt(g, 16));
}

/**
 * What limits are counted for. `fine`: an IPv4 address, or an IPv6 /48 (the
 * smallest block a subscriber usually gets is a /64, but a /48 is common and
 * cheap, and per /64 one /48 could hold 65,536 times the limit). `coarse`: the
 * IPv4 address again, or the IPv6 /32. An IPv4-mapped IPv6 address
 * (::ffff:192.0.2.1) counts as its IPv4 address.
 */
export function limitKeys(address: string): { fine: string; coarse: string } {
  if (!address.includes(":")) return { fine: address, coarse: address };
  const g = ipv6Groups(address);
  if (!g) return { fine: address, coarse: address };
  if (g.slice(0, 5).every((x) => x === 0) && g[5] === 0xffff) {
    const v4 = `${g[6] >> 8}.${g[6] & 255}.${g[7] >> 8}.${g[7] & 255}`;
    return { fine: v4, coarse: v4 };
  }
  const hex = g.map((x) => x.toString(16));
  return { fine: `${hex.slice(0, 3).join(":")}::/48`, coarse: `${hex.slice(0, 2).join(":")}::/32` };
}

/** The key a single limit is counted for (see [`limitKeys`]). */
export function limitKey(address: string): string {
  return limitKeys(address).fine;
}

/** Keys this isolate saw refused, until their window ends (ms). */
const refused = new Map<string, number>();
const MAX_REFUSED = 50_000;

/** True when `request` may proceed (always, when no limiter is bound). */
export async function allow(
  env: LimiterEnv,
  request: Request,
  bucket: string,
  limit: number,
  windowMs: number,
): Promise<boolean> {
  if (!env.LIMITER) return true;
  const { fine, coarse } = limitKeys(await clientAddress(request, env));
  const checks: LimitCheck[] = [{ bucket: `${bucket}|${fine}`, limit }];
  if (coarse !== fine) checks.push({ bucket: `${bucket}|${coarse}`, limit: limit * COARSE_FACTOR });
  const now = Date.now();
  for (const c of checks) {
    const until = refused.get(c.bucket);
    if (until === undefined) continue;
    if (until > now) return false;
    refused.delete(c.bucket);
  }
  const verdict = await env.LIMITER.get(env.LIMITER.idFromName(`addr:${coarse}`)).hit(checks, windowMs, now);
  if (!verdict.ok && verdict.bucket && verdict.until) {
    if (refused.size >= MAX_REFUSED) refused.clear();
    refused.set(verdict.bucket, verdict.until);
  }
  return verdict.ok;
}
