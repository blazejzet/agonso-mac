#!/usr/bin/env bash
# Install (or upgrade) your own iroh relay for Agonso on a Debian/Ubuntu server.
#
#   scp -r packaging/relay root@SERVER:
#   ssh root@SERVER 'cd relay && RELAY_HOSTNAME=relay.example.com RELAY_CONTACT=you@example.com ./install.sh'
#
# Before running: point RELAY_HOSTNAME (A/AAAA, not proxied) at the server and open TCP 80,
# 443 and UDP 7842 in the provider's firewall (ufw is handled here).
set -euo pipefail
IROH_VERSION="${IROH_VERSION:-1.5.0}"   # matches iroh in core/Cargo.lock
: "${RELAY_HOSTNAME:?set RELAY_HOSTNAME to the relay's DNS name}"
: "${RELAY_CONTACT:?set RELAY_CONTACT to an e-mail address for Let's Encrypt}"

case "$(uname -m)" in
  x86_64) ARCH=x86_64 ;;
  aarch64|arm64) ARCH=aarch64 ;;
  *) echo "unsupported architecture $(uname -m)" >&2; exit 1 ;;
esac

# Prebuilt binary from the iroh release (no compiler needed on small servers).
URL="https://github.com/n0-computer/iroh/releases/download/v$IROH_VERSION/iroh-relay-v$IROH_VERSION-$ARCH-unknown-linux-musl.tar.gz"
TMP="$(mktemp -d)"
curl -fsSL "$URL" -o "$TMP/relay.tar.gz"
# The binary runs as a network-facing service and this script runs as root: it is
# installed only when it is the file that was published. Checksums of the releases this
# package was written for are below; for another IROH_VERSION give IROH_SHA256 yourself
# (the "digest" GitHub shows next to the file on the release page).
case "$IROH_VERSION-$ARCH" in
  1.5.0-x86_64)  KNOWN=935892e4ad570d694f7ad2780f800077b99fd72d9a56ac982792fdd04ef631b4 ;;
  1.5.0-aarch64) KNOWN=99a14d2ff541711f1b175a15e0c1571a45f46c171d655cda29849d91d90a5c9c ;;
  *) KNOWN="" ;;
esac
WANT="${IROH_SHA256:-$KNOWN}"
if [[ -z "$WANT" ]]; then
  echo "no checksum known for iroh-relay $IROH_VERSION ($ARCH); set IROH_SHA256" >&2; rm -rf "$TMP"; exit 1
fi
GOT="$(sha256sum "$TMP/relay.tar.gz" | cut -d' ' -f1)"
if [[ "$GOT" != "$WANT" ]]; then
  echo "checksum mismatch for $URL" >&2; echo "  expected $WANT" >&2; echo "  got      $GOT" >&2
  rm -rf "$TMP"; exit 1
fi
tar -xzf "$TMP/relay.tar.gz" -C "$TMP"
install -m 0755 "$(find "$TMP" -type f -name iroh-relay | head -1)" /usr/local/bin/iroh-relay
rm -rf "$TMP"
/usr/local/bin/iroh-relay --version || true

id iroh-relay >/dev/null 2>&1 || useradd --system --home /var/lib/iroh-relay --shell /usr/sbin/nologin iroh-relay
install -d -o iroh-relay -g iroh-relay /var/lib/iroh-relay/certs
sed -e "s|@RELAY_HOSTNAME@|$RELAY_HOSTNAME|g" -e "s|@RELAY_CONTACT@|$RELAY_CONTACT|g" \
  -e "s|1.5.0|$IROH_VERSION|g" iroh-relay.toml.in > /etc/iroh-relay.toml
chmod 0644 /etc/iroh-relay.toml
install -m 0644 iroh-relay.service /etc/systemd/system/iroh-relay.service

if command -v ufw >/dev/null && ufw status | grep -q "Status: active"; then
  ufw allow 80/tcp >/dev/null
  ufw allow 443/tcp >/dev/null
  ufw allow 7842/udp >/dev/null
fi

systemctl daemon-reload
systemctl enable iroh-relay >/dev/null 2>&1
systemctl restart iroh-relay
sleep 3
systemctl --no-pager status iroh-relay | head -15
echo "Check: curl -sI https://$RELAY_HOSTNAME/ping   (expect 200)"
