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

On every machine of the circle, add to `config.json`
(`~/Library/Application Support/Agonso/config.json`):

```json
"relay_url": "https://relay.example.com"
```

then restart the daemon (`agonso stop && agonso status`; the menu bar app
starts it again). `agonso doctor` shows the home relay in use. The
`AGONSO_RELAY_URL` environment variable overrides the setting.

## Operate

- Upgrade iroh: re-run the install command with `IROH_VERSION=<version>`
  matching `core/Cargo.lock` (it replaces the binary and restarts).
- Logs: `journalctl -u iroh-relay -f`; metrics: `curl -s 127.0.0.1:9090/metrics`
  on the server. Let's Encrypt certificates renew automatically.
