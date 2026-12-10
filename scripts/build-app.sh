#!/usr/bin/env bash
# Build build/Agonso.app: the SwiftUI menu bar app with the Rust `agonso` CLI/daemon bundled.
#
#   scripts/build-app.sh                                   # arm64 (host), ad-hoc signed
#   VERSION=0.2.0 scripts/build-app.sh                     # set the bundle version
#   UNIVERSAL=1 scripts/build-app.sh                       # arm64 + x86_64
#   SIGN_IDENTITY="Developer ID Application: …" scripts/build-app.sh   # hardened runtime, timestamped
#
# Layout:
#   Agonso.app/Contents/MacOS/Agonso      the menu bar app (Swift)
#   Agonso.app/Contents/Helpers/agonso    the CLI + daemon (Rust), Apple's place for nested helpers
#   Agonso.app/Contents/Info.plist        LSUIElement (no Dock icon), bundle id com.simplito.agonso
#
# Universal builds need the Rust targets aarch64-apple-darwin and x86_64-apple-darwin
# (`rustup target add …`); the script stops with a clear message if one is missing.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/build/Agonso.app"
VERSION="${VERSION:-$(sed -nE 's/^version = "([^"]+)"/\1/p' "$ROOT/core/Cargo.toml" | head -1)}"
BUNDLE_ID="com.simplito.agonso"
HELPER_ID="com.simplito.agonso.cli"
ENTITLEMENTS="$ROOT/macos/Agonso.entitlements"
UNIVERSAL="${UNIVERSAL:-0}"
SIGN_IDENTITY="${SIGN_IDENTITY:-}"

export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

die() { echo "error: $*" >&2; exit 1; }

# Separate folders: on a case-insensitive volume "agonso" and "Agonso" are the same file.
STAGE="$ROOT/build/stage"
CLI_STAGE="$STAGE/cli"
APP_STAGE="$STAGE/app"
rm -rf "$STAGE"
mkdir -p "$CLI_STAGE" "$APP_STAGE"

# --- Rust CLI -------------------------------------------------------------------------------
if [[ "$UNIVERSAL" == 1 ]]; then
  echo "==> Building the Rust CLI (release, arm64 + x86_64)"
  INSTALLED="$(rustup target list --installed 2>/dev/null || true)"
  for target in aarch64-apple-darwin x86_64-apple-darwin; do
    grep -qx "$target" <<<"$INSTALLED" || die "Rust target $target is not installed (run: rustup target add $target)"
    (cd "$ROOT/core" && cargo build --release -p agonso-cli --target "$target")
  done
  lipo -create -output "$CLI_STAGE/agonso" \
    "$ROOT/core/target/aarch64-apple-darwin/release/agonso" \
    "$ROOT/core/target/x86_64-apple-darwin/release/agonso"
else
  echo "==> Building the Rust CLI (release)"
  (cd "$ROOT/core" && cargo build --release -p agonso-cli)
  cp "$ROOT/core/target/release/agonso" "$CLI_STAGE/agonso"
fi

# --- Swift app ------------------------------------------------------------------------------
if [[ "$UNIVERSAL" == 1 ]]; then
  echo "==> Building the Swift app (release, arm64 + x86_64)"
  SLICES=()
  for triple in arm64-apple-macosx14.0 x86_64-apple-macosx14.0; do
    (cd "$ROOT/macos" && swift build -c release --triple "$triple") || die "swift build failed for $triple"
    # Copy the slice right away: newer toolchains use one output folder for every triple.
    slice="$APP_STAGE/Agonso-${triple%%-*}"
    cp "$(cd "$ROOT/macos" && swift build -c release --triple "$triple" --show-bin-path)/Agonso" "$slice"
    lipo -info "$slice" | grep -q "${triple%%-*}" || die "built $triple but got: $(lipo -info "$slice")"
    SLICES+=("$slice")
  done
  lipo -create -output "$APP_STAGE/Agonso" "${SLICES[@]}"
  rm -f "${SLICES[@]}"
else
  echo "==> Building the Swift app (release)"
  (cd "$ROOT/macos" && swift build -c release)
  cp "$(cd "$ROOT/macos" && swift build -c release --show-bin-path)/Agonso" "$APP_STAGE/Agonso"
fi

# --- Bundle ---------------------------------------------------------------------------------
echo "==> Assembling $APP (version $VERSION)"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Helpers" "$APP/Contents/Resources"
cp "$APP_STAGE/Agonso" "$APP/Contents/MacOS/Agonso"
cp "$CLI_STAGE/agonso" "$APP/Contents/Helpers/agonso"
# The helper must be the Rust CLI of this version, not a copy of the app.
HELPER_VERSION="$(perl -e 'alarm 10; exec @ARGV' "$APP/Contents/Helpers/agonso" --version 2>/dev/null | head -1 || true)"
[[ "$HELPER_VERSION" == "agonso $VERSION" ]] || die "bundled helper reports '$HELPER_VERSION', expected 'agonso $VERSION'"
chmod 755 "$APP/Contents/MacOS/Agonso" "$APP/Contents/Helpers/agonso"

# The VS Code extension (installed into VS Code by the daemon, see
# integrations::vscode_ext). Needs Node; skipped with a warning without it, and
# skipped in trees without the extension (the public edition).
if [[ ! -d "$ROOT/vscode-extension" ]]; then
  echo "==> No vscode-extension/ in this tree; the app won't include the VS Code extension"
elif command -v npm >/dev/null 2>&1; then
  echo "==> Building the VS Code extension ($VERSION)"
  (
    cd "$ROOT/vscode-extension"
    npm ci --silent --no-audit --no-fund >/dev/null
    npm version "$VERSION" --no-git-tag-version --allow-same-version >/dev/null
    npm run --silent package >/dev/null
  )
  cp "$ROOT/vscode-extension/agonso.vsix" "$APP/Contents/Resources/agonso.vsix"
else
  echo "warning: npm not found; the app won't include the VS Code extension" >&2
fi
rm -rf "$STAGE"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>Agonso</string>
    <key>CFBundleExecutable</key>
    <string>Agonso</string>
    <key>CFBundleIdentifier</key>
    <string>${BUNDLE_ID}</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>Agonso</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>LSMinimumSystemVersion</key>
    <string>14.0</string>
    <key>LSUIElement</key>
    <true/>
    <!-- No App Nap: the app keeps the daemon running while its panel is closed. -->
    <key>NSAppSleepDisabled</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSAppleEventsUsageDescription</key>
    <string>Agonso opens agent sessions in Terminal.</string>
    <key>NSLocalNetworkUsageDescription</key>
    <string>Agonso connects directly to your other Macs on this network, which is much faster and steadier than going through the internet.</string>
</dict>
</plist>
PLIST
printf 'APPL????' > "$APP/Contents/PkgInfo"

# --- Signing (inside out: helper first, then the app) ----------------------------------------
if [[ -n "$SIGN_IDENTITY" ]]; then
  echo "==> Signing with \"$SIGN_IDENTITY\" (hardened runtime)"
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" \
    --identifier "$HELPER_ID" "$APP/Contents/Helpers/agonso"
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" \
    --entitlements "$ENTITLEMENTS" "$APP"
else
  echo "==> Signing (ad-hoc)"
  codesign --force --sign - --identifier "$HELPER_ID" "$APP/Contents/Helpers/agonso"
  codesign --force --sign - --entitlements "$ENTITLEMENTS" "$APP"
fi
codesign --verify --strict --verbose=1 "$APP"
lipo -archs "$APP/Contents/MacOS/Agonso" | sed 's/^/    app: /'
lipo -archs "$APP/Contents/Helpers/agonso" | sed 's/^/    helper: /'

echo "==> Done: $APP"
