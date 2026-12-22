# Your own relay

Machines in a circle connect directly when they can (same network, or NAT hole
punching). A relay is the fallback for the rest: an `iroh-relay` that forwards
end-to-end encrypted QUIC between two machines. It never sees what they send.

The public edition has no default relay and won't use Agonso's. Without a
relay of your own it only makes direct connections, which is often enough at
home or in an office.

## Deploy

1. Create a small Debian/Ubuntu server (1 vCPU / 1 GB is plenty) and point a
   DNS name at it (A + AAAA, not proxied), e.g. `relay.example.com`.
2. Open TCP 80 (ACME + captive portal), TCP 443 (relay over HTTPS) and UDP 7842
   (QUIC address discovery).
3. Install:
   ```sh
   scp -r packaging/relay root@SERVER:
   ssh root@SERVER 'cd relay && RELAY_HOSTNAME=relay.example.com RELAY_CONTACT=you@example.com ./install.sh'
   ```
4. Check `curl -sI https://relay.example.com/ping` (expect 200).

## Use it

On the circle's controller, for every machine at once:

```sh
agonso config set relay-url https://relay.example.com --all
```

or in the menu bar app: Settings → Settings of: All Macs → Relay → My own
relay. Without `--all` (or with "This Mac") only this machine changes.

Each machine first checks that the relay answers `/ping` from its own
network and refuses the change otherwise, so a typo can't cut a machine off.
It then restarts by itself to switch, as soon as no agent session runs there
(`agonso status` says when a switch is waiting). `relay-url default` goes back
to the edition's relay and `relay-url off` allows direct connections only.
`agonso doctor` shows the home relay in use. The `AGONSO_RELAY_URL`
environment variable overrides the setting.

## Only your machines

By default anyone who knows the address can use your relay (what it carries
stays end-to-end encrypted). To admit only your machines, list their ids in
`/etc/iroh-relay.toml` and restart the relay (`systemctl restart iroh-relay`):

```toml
access.allowlist = ["<id of machine 1>", "<id of machine 2>"]
```

A machine's id is `me.id` in `agonso status --json`. iroh-relay can also ask
an HTTP service of yours per connection (`access.http.url`), see the iroh-relay
documentation.

## Operate

- Upgrade iroh: re-run the install command with `IROH_VERSION=<version>` and
  `IROH_SHA256=<sha256 of the release file>` (the installer checks the download and
  knows the checksums only of the version it was written for)
  matching `core/Cargo.lock` (it replaces the binary and restarts).
- Logs: `journalctl -u iroh-relay -f`; metrics: `curl -s 127.0.0.1:9090/metrics`
  on the server. Let's Encrypt certificates renew automatically.
