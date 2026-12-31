#!/usr/bin/env bash
# install.sh — Build and install apill + full Hyprland-first config.
#
# Usage:
#   ./install.sh                  # build release, install to /usr/local/bin, copy config if missing
#   ./install.sh --force-config   # also replace existing config (backing it up to *.bak)
#   ./install.sh --prefix "$HOME/.local"
#   ./install.sh --no-config      # install binary only
set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${PREFIX:-/usr/local}"
CONF_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/apill"
FORCE_CONFIG=0
COPY_CONFIG=1

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix)
            PREFIX="$2"
            shift 2
            ;;
        --force-config)
            FORCE_CONFIG=1
            shift
            ;;
        --no-config)
            COPY_CONFIG=0
            shift
            ;;
        -h|--help)
            sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 1
            ;;
    esac
done

# Under sudo the config would go to root's home and the build would be owned by root.
if [[ "$EUID" -eq 0 && -n "${SUDO_USER:-}" ]]; then
    echo "error: run this without sudo; it asks for sudo itself when $PREFIX/bin needs it." >&2
    exit 1
fi

BIN_DIR="$PREFIX/bin"
BIN_PATH="$BIN_DIR/apill"

echo "==> Building apill (release)..."
cargo build --release --manifest-path "$REPO_DIR/Cargo.toml"

echo "==> Installing binary to $BIN_PATH"
# sudo only if the nearest existing folder on the way to BIN_DIR is not ours to write
SUDO=""
probe="$BIN_DIR"
while [[ ! -e "$probe" ]]; do probe="$(dirname "$probe")"; done
[[ -w "$probe" ]] || SUDO="sudo"
$SUDO install -d "$BIN_DIR"
$SUDO install -m 755 "$REPO_DIR/target/release/apill" "$BIN_PATH"

# The earlier default location comes first in PATH on many systems and would win.
OLD_BIN="$HOME/.local/bin/apill"
if [[ "$BIN_PATH" != "$OLD_BIN" && -f "$OLD_BIN" && ! "$OLD_BIN" -ef "$BIN_PATH" ]]; then
    rm -f "$OLD_BIN"
    echo "    removed old copy: $OLD_BIN"
fi

# Warn if another apill exists earlier in PATH (e.g. from `cargo install`)
OTHER="$(command -v apill || true)"
if [[ -n "$OTHER" && "$OTHER" != "$BIN_PATH" ]]; then
    echo "note: another apill is in PATH at $OTHER (remove it if you want $BIN_PATH to take precedence)"
fi

if [[ "$COPY_CONFIG" -eq 1 ]]; then
    echo "==> Setting up config in $CONF_DIR"
    install -d "$CONF_DIR"

    dst="$CONF_DIR/config.kdl"
    if [[ -e "$dst" && "$FORCE_CONFIG" -eq 0 ]]; then
        echo "    kept existing: $dst"
    else
        if [[ -e "$dst" && "$FORCE_CONFIG" -eq 1 ]]; then
            cp -f "$dst" "$dst.bak"
            echo "    backed up:     $dst -> $dst.bak"
        fi
        install -m 644 "$REPO_DIR/config-examples/config.kdl" "$dst"
        echo "    installed:     $dst"
    fi
fi

echo "==> Validating config..."
"$BIN_PATH" check || true

cat <<EOF

Done! Quick Hyprland setup:
  Add to ~/.config/hypr/hyprland.conf:
    exec-once = apill
    bind = SUPER, V, exec, apill clipboard
    bind = SUPER SHIFT, N, exec, apill notifications dnd toggle

  If mako/swaync/dunst is running, stop it so apill can own org.freedesktop.Notifications.
  Restart apill after updating: apill quit; apill &
  (in a terminal that already ran apill, run  hash -r  first)
EOF
