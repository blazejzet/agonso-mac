# Agonso for Mac: public edition

**One workshop for all your agents and machines.** Agonso links your Macs into a
*circle* with a one-time code (no account, no open ports, no VPN) and gives
coding agents from any vendor a shared workshop, services by name, every model
in the circle under one OpenAI-compatible address, and remote agent sessions.

This is the **public edition**, licensed under the
[GNU LGPL v3 or later](COPYING.LESSER). It runs entirely on infrastructure
you control:

- **No Agonso servers.** It has no default pairing rendezvous and no default
  relay, and it refuses Agonso's servers (`*.agonso.com`), even when a config
  file names them. You run a rendezvous yourself ([rendezvous/](rendezvous/),
  a small Cloudflare Worker) and optionally a relay
  ([packaging/relay/](packaging/relay/), one `iroh-relay`).
- **No relay plans, usage reports or App Store licenses.**
- **No automatic updates** (no default update feed). Build new versions yourself.
- **Mac only.** The iPhone app and the VS Code extension are not part of this edition.

> Status: **prototype**. Expect breaking changes.

## What's here

| Path | What |
|---|---|
| `core/crates/agonso-core` | Rust library: circle, pairing, tunnels, services, models, projects (mounts, handoff), workshop, agents, control API, MCP |
| `core/crates/agonso-cli` | `agonso` binary: CLI and daemon (`agonso daemon`) |
| `macos/` | SwiftUI menu bar app (drives the daemon over the control API) |
| `rendezvous/` | Pairing rendezvous: a mailbox used only while two machines pair (Cloudflare Worker) |
| `packaging/relay/` | Your own iroh relay, for machines that can't connect directly |
| `scripts/build-app.sh` | Builds `build/Agonso.app` (Swift app + bundled `agonso`) |
| `scripts/e2e-local.sh` | End-to-end test: two daemons on one Mac |
| `docs/` | [Architecture](docs/ARCHITECTURE.md), [control API](docs/CONTROL_API.md) |

## Build

Requirements: Rust (stable, via rustup), a Swift 6 toolchain (the Command Line
Tools are enough), macOS 14+.

```sh
cd core && cargo build --release        # → core/target/release/agonso
cargo test                              # unit tests
../scripts/build-app.sh                 # → build/Agonso.app (ad-hoc signed)
```

`SIGN_IDENTITY="Developer ID Application: …" scripts/build-app.sh` signs with
your own identity. The end-to-end test needs a local rendezvous:
`cd rendezvous && npm install && npm run dev`, then `scripts/e2e-local.sh`.

Don't run this edition next to the official Agonso app on the same Mac: both
use `~/Library/Application Support/Agonso` and the same local ports.

## Set up a circle

1. **Rendezvous.** Deploy [rendezvous/](rendezvous/README.md) (free Cloudflare
   plan is enough), then on every Mac:
   ```sh
   agonso config set rendezvous-url https://agonso-rendezvous.<account>.workers.dev
   ```
   Or set it in the app: Settings → Pairing server.
2. **Relay (optional).** Without one, machines connect directly only (same
   network, or NAT hole punching). For Macs on different networks, deploy
   [packaging/relay/](packaging/relay/README.md), then once the Macs are
   paired run `agonso config set relay-url https://relay.example.com --all`
   on the controller (or Settings → Relay in the app).
3. **Pair.** On the Mac being added run `agonso pair` (shows e.g.
   `482193-amber-tiger-maple`); on your laptop run `agonso add 482193-amber-tiger-maple`.
4. `agonso doctor` checks the rendezvous, the relay and the peers.

## Use

```sh
agonso status                                   # starts the daemon in the background if needed

# Services: nothing is shared until you say so
agonso expose web 3000 --protocol http          # on studio
open http://web.studio.localhost:7780/          # on the laptop
agonso forward postgres.studio --port 5432      # any TCP service as a local port

# Models: one OpenAI-compatible address on every machine
agonso models share lmstudio                    # on studio
curl http://127.0.0.1:7781/v1/models            # on the laptop: models from the whole circle

# Workshop: ~/Agonso/Workshop syncs to every machine
agonso workshop                                 # scripts from other machines need approval
agonso workshop approve tools/deploy.sh

# Agents: natively on the Mac (default) or in a container
agonso config set allow-remote-agents true      # on studio, to allow sessions started elsewhere
agonso agent start claude-code --on studio --cwd ~/code/app
agonso console                                  # every agent session on every machine

# Projects: mount another Mac's folder like a local one; move work between Macs
agonso project share ~/code/shop                # on studio
agonso project mount shop.studio                # on the laptop → ~/Agonso/Mounts/studio/shop
agonso agent move 1a2b3c4d --to studio

# Desktops: native Screen Sharing through the tunnel
agonso desktop share                            # on studio (Screen Sharing must be on)
agonso desktop open studio                      # on the laptop

agonso autostart on                             # start the daemon at login
```

## Configuration

`~/Library/Application Support/Agonso/config.json` (or `$AGONSO_HOME/config.json`).
The keys that differ from the official edition:

| Key | Default | Meaning |
|---|---|---|
| `rendezvous_url` | — | Your pairing rendezvous (needed only while pairing) |
| `relay_url` | — | Your own `iroh-relay`; unset = direct connections only (`agonso config set relay-url <url\|off> [--all]`) |
| `disable_relay` | `false` | Direct connections only, also when `relay_url` is set |
| `updates_enabled` | `false` | Check `update_url` for new versions |
| `update_url` | — | Feed of your own signed builds |

Environment overrides: `AGONSO_HOME`, `AGONSO_NAME`, `AGONSO_RENDEZVOUS`,
`AGONSO_RELAY_URL`, `AGONSO_CONTROL_PORT`, `AGONSO_PROXY_PORT`,
`AGONSO_MODELS_PORT`, `AGONSO_WORKSHOP`, `AGONSO_LOG` (tracing filter).

## Security model (short)

Trust comes only from the pairing code: membership is a controller-signed,
hash-chained log, and daemons refuse connections from non-members. The
rendezvous never sees the code and can't read the pairing messages; a relay
only forwards end-to-end encrypted QUIC. Nothing is shared by default. Agents
get narrower rights than their machine. Scripts from another machine need
approval before they can run. Secrets are blocked from the workshop. See
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## About this repository

This repository is generated from Agonso's main repository on every change
(see `SYNCED_FROM`). Issues and pull requests are welcome; accepted changes are
applied upstream and come back here with the next sync.

## License

Copyright © Błażej Zyglarski.

Agonso (public edition) is free software: you can redistribute it and/or
modify it under the terms of the GNU Lesser General Public License as published
by the Free Software Foundation, either version 3 of the License, or (at your
option) any later version. See [COPYING.LESSER](COPYING.LESSER) and
[COPYING](COPYING) (the GNU GPL v3, which the LGPL builds on).
