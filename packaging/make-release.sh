#!/usr/bin/env bash
# Builds the release assets for one CPU architecture:
#
#   dist/smartconnect-gui-<arch>                    standalone GTK app for the in-app updater
#   dist/smartconnect-gui-<arch>.sha256
#   dist/smartconnect-linux-<version>-<arch>.tar.gz  complete workspace bundle (all 8 binaries,
#                                                     systemd unit, launchers, icons and plugin)
#   dist/smartconnect-linux-<version>-<arch>.tar.gz.sha256
#
# On x86_64 it also writes the legacy `smartconnect-gui` / `smartconnect-gui.sha256` names used by
# older updaters and the website's curl command.
#
# Usage: packaging/make-release.sh [--arch ARCH] [--no-build]
#
# `ARCH` defaults to the host architecture (`uname -m`). The GitHub release workflow runs this on
# GitHub's native x86_64 (`ubuntu-24.04`) and aarch64 (`ubuntu-24.04-arm`) runners.
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/common.sh"

ARCH="$(uname -m)"
BUILD=1
while [ $# -gt 0 ]; do
  case "$1" in
    --arch) [ $# -ge 2 ] || die "--arch needs a value"; ARCH="$2"; shift 2 ;;
    --arch=*) ARCH="${1#--arch=}"; shift ;;
    --no-build) BUILD=0; shift ;;
    -h|--help) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown option: $1" ;;
  esac
done

case "$ARCH" in
  amd64|x86_64) ARCH=x86_64 ;;
  arm64|aarch64) ARCH=aarch64 ;;
  *) die "unsupported architecture: $ARCH (expected x86_64 or aarch64)" ;;
esac

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n1)"
[ -n "$VERSION" ] || die "could not read the workspace version from Cargo.toml"
DIST="$ROOT/dist"
mkdir -p "$DIST"

if [ "$BUILD" = 1 ]; then
  command -v cargo >/dev/null 2>&1 || die "cargo not found"
  say "Building the workspace (release, host $ARCH)"
  (cd "$ROOT" && cargo build --release --workspace --locked)
fi

REL="${CARGO_TARGET_DIR:-$ROOT/target}/release"
for b in "${BINS[@]}"; do
  [ -x "$REL/$b" ] || die "missing $b in $REL (build first, or drop --no-build)"
done

say "Writing the standalone updater binary"
GUI_ASSET="smartconnect-gui-$ARCH"
install -m755 "$REL/smartconnect-gui" "$DIST/$GUI_ASSET"
(cd "$DIST" && sha256sum "$GUI_ASSET" > "$GUI_ASSET.sha256")
if [ "$ARCH" = x86_64 ]; then
  install -m755 "$REL/smartconnect-gui" "$DIST/smartconnect-gui"
  (cd "$DIST" && sha256sum smartconnect-gui > smartconnect-gui.sha256)
fi

say "Staging the full $ARCH bundle"
STAGE_ROOT="$DIST/.stage"
STAGE="$STAGE_ROOT/smartconnect-linux-$VERSION-$ARCH"
rm -rf "$STAGE_ROOT"
mkdir -p "$STAGE/bin" "$STAGE/share/applications" \
  "$STAGE/share/icons/hicolor/scalable/apps" "$STAGE/share/systemd/user" \
  "$STAGE/share/doc/smartconnect-linux" "$STAGE/share/smartconnect-linux/noctalia-plugin"

for b in "${BINS[@]}"; do
  install -m755 "$REL/$b" "$STAGE/bin/$b"
done
for s in 16 24 32 48 64 128 256 512; do
  src="$ROOT/packaging/icons/hicolor/${s}x${s}/apps/$APP_ID.png"
  [ -f "$src" ] || continue
  mkdir -p "$STAGE/share/icons/hicolor/${s}x${s}/apps"
  install -m644 "$src" "$STAGE/share/icons/hicolor/${s}x${s}/apps/$APP_ID.png"
done
install -m644 "$ROOT/packaging/$APP_ID.svg" "$STAGE/share/icons/hicolor/scalable/apps/$APP_ID.svg"
install -m644 "$ROOT/packaging/$APP_ID.desktop" "$STAGE/share/applications/$APP_ID.desktop"
install -m644 "$ROOT/packaging/dev.smartconnect.Display.desktop" \
  "$STAGE/share/applications/dev.smartconnect.Display.desktop"
install -m644 "$ROOT/packaging/systemd/smartconnectd.service" \
  "$STAGE/share/systemd/user/smartconnectd.service"
install -m644 "$ROOT/README.md" "$STAGE/share/doc/smartconnect-linux/README.md"
install -m644 "$ROOT/LICENSE" "$STAGE/share/doc/smartconnect-linux/LICENSE"
install -m644 "$ROOT/packaging/README.md" "$STAGE/share/doc/smartconnect-linux/packaging.md"

# Copy the Noctalia plugin without a per-user settings.json.
cp -R "$ROOT/noctalia-plugin/$PLUGIN_ID" "$STAGE/share/smartconnect-linux/noctalia-plugin/"
rm -f "$STAGE/share/smartconnect-linux/noctalia-plugin/$PLUGIN_ID/settings.json"

install -m755 "$ROOT/packaging/prebuilt-install.sh" "$STAGE/install.sh"
cat >"$STAGE/README.txt" <<EOF
Smart Connect for Linux $VERSION ($ARCH)

Install for the current user (no root):

  ./install.sh --enable

That copies the programs to ~/.local/bin, adds the desktop launcher and icons, installs the
smartconnectd systemd user unit, and copies the Noctalia plugin when ~/.config/noctalia exists.
Use --prefix DIR to install elsewhere, or --no-plugin to skip the Noctalia plugin.

The standalone GTK app is also attached separately as smartconnect-gui-$ARCH for the in-app
updater. See share/doc/smartconnect-linux/README.md for dependencies and first pairing.
EOF

say "Creating dist/smartconnect-linux-$VERSION-$ARCH.tar.gz"
tar -C "$STAGE_ROOT" -czf "$DIST/smartconnect-linux-$VERSION-$ARCH.tar.gz" \
  "smartconnect-linux-$VERSION-$ARCH"
(cd "$DIST" && sha256sum "smartconnect-linux-$VERSION-$ARCH.tar.gz" \
  > "smartconnect-linux-$VERSION-$ARCH.tar.gz.sha256")
rm -rf "$STAGE_ROOT"

ok "Release assets written to $DIST"
ls -1 "$DIST" | sed 's/^/    /'
