# Rendezvous protocol (`agonso-pair-v1`)

## Roles

- **host** — the machine being added. It shows the code.
- **guest** — the circle's controller (usually a laptop). The user types the code there.

## Code

`<nameplate>-<word>-<word>-<word>`, e.g. `482193-amber-tiger-maple`.

- The **nameplate** (digits) picks a mailbox and is visible to the rendezvous.
- The **whole code** (normalized: lowercase, `-` separated) is the SPAKE2 password.
  The rendezvous never sees the words.

## Mailbox API

`GET /v1/mailbox/{nameplate}?side=host|guest` with `Upgrade: websocket`.

| Status | Meaning |
|---|---|
| 101 | connected |
| 400 | malformed nameplate or side |
| 426 | not a WebSocket upgrade |
| 404 | guest: nobody is hosting this nameplate |
| 409 | host: nameplate already claimed (pick another) |
| 410 | code already used or expired |
| 429 | too many attempts from this address (a server may limit them, e.g. 30 codes and 12 tries per 10 minutes) |

This server counts limits per IPv4 address and per IPv6 /48 (an IPv4-mapped
IPv6 address counts as its IPv4 address), and each IPv6 /32 gets 16 times the
limit of a /48. Malformed requests (400 / 426) are refused before any Durable
Object is asked.

Rules enforced by the `Mailbox` Durable Object:

1. A nameplate can be claimed by a host **once**.
2. A guest can connect **once**. This limits an attacker to a single online
   guess per code, which is what makes three words (~24 bits) plenty.
3. Text frames are relayed verbatim to the other side, and queued (up to 32)
   while the other side is not connected. Max 64 KiB per frame.
4. When either side disconnects, the other is disconnected and the nameplate is burned.
5. Everything is wiped 10 minutes after the host connects. The nameplate is free again from then on, also when the code was never used.

The mailbox also sends `{"type":"peer","host":bool,"guest":bool}` presence
notifications; clients ignore them.

## Messages (JSON text frames)

```json
{"type": "pake",   "body": "<hex SPAKE2 message>"}
{"type": "sealed", "body": "<hex ChaCha20-Poly1305 ciphertext>"}
```

## Exchange

```
host                                         guest
 ── pake(Mh) ───────────────────────────────▶      (queued until guest arrives)
 ◀────────────────────────────────── pake(Mg) ──
    K = SPAKE2-Ed25519(code, identity "agonso-pair-v1")
    HKDF-SHA256(K): key host→guest, key guest→host, transcript T
 ── sealed HostHello {addr, name, platform, version, proof_h} ──▶
                                                    verify proof_h = Sign(host_key, "agonso/pair-proof/host/v1" ‖ T)
                                                    ask the user to confirm
 ◀── sealed Welcome {circle_log, addr, name, proof_g} ──   (or Rejected {reason})
 verify proof_g, verify the whole signed circle log,
 check: log controller == guest id, host ∈ members,
 ask the user (circle, controller, check words)
 ── sealed HostAck {ok, error} ─────────────▶
```

- **Check words**: both sides derive two words from `T`
  (`SHA-256("agonso/pair-check/v1\0" ‖ T)`, two 16-bit indexes into the code's
  word list). The guest shows them when its user confirms the new machine; the
  host shows them, with the circle's and controller's names, and asks its own
  user before it stores anything. Whoever types a code first becomes the
  host's controller, so this is where a code typed by someone else is caught:
  the user's real controller was refused ("code already used") and showed no
  words. The guest waits up to 150 s for `HostAck`.
- Nonces are 96-bit counters per direction; a wrong code yields a different
  `K`, so the first `sealed` message fails to decrypt ("code does not match").
- `addr` is the machine's iroh endpoint address (its ed25519 public key plus
  current relay URL and direct addresses). After pairing, machines talk to each
  other directly over iroh; the rendezvous is no longer involved.
- `circle_log` is the controller's signed, hash-chained membership log with
  the new `AddMember` entry already appended.

