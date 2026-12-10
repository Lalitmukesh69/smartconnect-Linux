#!/usr/bin/env bash
# Installs the prebuilt bundle created by packaging/make-release.sh for the current user.
# It never runs sudo and refuses to run as root.
#
#   ./install.sh [--prefix DIR] [--enable] [--no-plugin]
#
# --prefix DIR  install under DIR instead of $PREFIX or ~/.local
# --enable      enable and start (or restart) the smartconnectd systemd user service
# --no-plugin   leave the Noctalia plugin out
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"
ENABLE=0 PLUGIN=1

usage() {
  sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) [ $# -ge 2 ] || { echo "--prefix needs a directory" >&2; exit 2; }; PREFIX="$2"; shift 2 ;;
    --prefix=*) PREFIX="${1#--prefix=}"; shift ;;
    --enable) ENABLE=1; shift ;;
    --no-plugin) PLUGIN=0; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

if [ "$(id -u)" -eq 0 ]; then
  echo "run this as your normal user, not as root" >&2
  exit 1
fi

case "$PREFIX" in /*) ;; *) PREFIX="$PWD/$PREFIX" ;; esac
PREFIX="${PREFIX%/}"
CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"
BIN_DIR="$PREFIX/bin"
SHARE_DIR="$PREFIX/share"
APPS_DIR="$SHARE_DIR/applications"
ICON_DIR="$SHARE_DIR/icons/hicolor"
DOC_DIR="$SHARE_DIR/doc/smartconnect-linux"
PLUGIN_SRC="$ROOT/share/smartconnect-linux/noctalia-plugin/smart-connect"
if [ "$PREFIX" = "$HOME/.local" ]; then
  UNIT_DIR="$CONFIG_HOME/systemd/user"
else
  UNIT_DIR="$PREFIX/lib/systemd/user"
fi

sed_escape() { printf '%s' "$1" | sed -e 's/[\\&|]/\\&/g'; }
say() { printf '==> %s\n' "$*"; }

[ -x "$ROOT/bin/smartconnectd" ] || { echo "bundle is incomplete: bin/smartconnectd is missing" >&2; exit 1; }

say "Installing binaries to $BIN_DIR"
mkdir -p "$BIN_DIR"
install -m755 "$ROOT"/bin/* "$BIN_DIR/"

say "Installing the systemd user unit to $UNIT_DIR"
mkdir -p "$UNIT_DIR"
tmp="$(mktemp)"
sed -e "s|%h/\\.local/|$(sed_escape "$PREFIX")/|g" \
  "$ROOT/share/systemd/user/smartconnectd.service" >"$tmp"
install -m644 "$tmp" "$UNIT_DIR/smartconnectd.service"
rm -f "$tmp"

say "Installing the launchers and icons"
mkdir -p "$APPS_DIR" "$ICON_DIR/scalable/apps"
sed -e "s|^Exec=smartconnect-gui|Exec=$(sed_escape "$BIN_DIR")/smartconnect-gui|" \
  "$ROOT/share/applications/dev.smartconnect.Linux.desktop" >"$APPS_DIR/dev.smartconnect.Linux.desktop"
sed -e "s|^Exec=smartconnect-display|Exec=$(sed_escape "$BIN_DIR")/smartconnect-display|" \
  "$ROOT/share/applications/dev.smartconnect.Display.desktop" >"$APPS_DIR/dev.smartconnect.Display.desktop"
chmod 644 "$APPS_DIR/dev.smartconnect.Linux.desktop" "$APPS_DIR/dev.smartconnect.Display.desktop"
install -m644 "$ROOT/share/icons/hicolor/scalable/apps/dev.smartconnect.Linux.svg" \
  "$ICON_DIR/scalable/apps/dev.smartconnect.Linux.svg"
for s in 16 24 32 48 64 128 256 512; do
  src="$ROOT/share/icons/hicolor/${s}x${s}/apps/dev.smartconnect.Linux.png"
  [ -f "$src" ] || continue
  mkdir -p "$ICON_DIR/${s}x${s}/apps"
  install -m644 "$src" "$ICON_DIR/${s}x${s}/apps/dev.smartconnect.Linux.png"
done
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$APPS_DIR" || true
if [ -f "$ICON_DIR/icon-theme.cache" ] && command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f "$ICON_DIR" || true
fi

if [ "$PLUGIN" = 1 ] && [ -d "$CONFIG_HOME/noctalia" ]; then
  say "Installing the Noctalia plugin"
  PLUGIN_DST="$CONFIG_HOME/noctalia/plugins/smart-connect"
  mkdir -p "$PLUGIN_DST"
  find "$PLUGIN_SRC" -mindepth 1 -maxdepth 1 ! -name settings.json -exec cp -R {} "$PLUGIN_DST/" ';'
  find "$PLUGIN_DST" -type f -exec chmod 644 {} +
fi

install -d "$DOC_DIR"
install -m644 "$ROOT/share/doc/smartconnect-linux/README.md" "$DOC_DIR/README.md"
install -m644 "$ROOT/share/doc/smartconnect-linux/LICENSE" "$DOC_DIR/LICENSE"
[ -f "$ROOT/share/doc/smartconnect-linux/packaging.md" ] \
  && install -m644 "$ROOT/share/doc/smartconnect-linux/packaging.md" "$DOC_DIR/packaging.md" || true

if [ "$ENABLE" = 1 ]; then
  say "Enabling and starting smartconnectd"
  if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then
    systemctl --user daemon-reload
    systemctl --user enable --now smartconnectd.service
  else
    echo "systemctl --user is unavailable; run 'smartconnectd' in your session instead" >&2
  fi
fi

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) echo "note: add $BIN_DIR to PATH so the app and Noctalia can find the helpers" ;;
esac

say "Installed Smart Connect for Linux in $PREFIX"
echo "    Open 'Smart Connect' from your application launcher, or run $BIN_DIR/smartconnect-gui"
echo "    Firewall (if needed): sudo firewall-cmd --permanent --add-port=52020/tcp --add-service=mdns && sudo firewall-cmd --reload"
