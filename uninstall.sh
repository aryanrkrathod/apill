#!/usr/bin/env bash
# uninstall.sh — Remove apill (the counterpart of install.sh).
#
# Usage:
#   ./uninstall.sh                  # stop apill and remove the binary; keep your config and data
#   ./uninstall.sh --purge          # also delete config, saved state and clipboard history (asks first)
#   ./uninstall.sh --purge --yes    # ...without asking
#   ./uninstall.sh --prefix "$HOME/.local"
#   ./uninstall.sh --dry-run        # show what would be removed, change nothing
set -euo pipefail

PREFIX="${PREFIX:-/usr/local}"
CONF_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/apill"
STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/apill"
CACHE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/apill"
RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp}"
PURGE=0
YES=0
DRY=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix)
            [[ $# -ge 2 ]] || { echo "--prefix needs a directory" >&2; exit 1; }
            PREFIX="$2"
            shift 2
            ;;
        --purge)
            PURGE=1
            shift
            ;;
        -y|--yes)
            YES=1
            shift
            ;;
        -n|--dry-run)
            DRY=1
            shift
            ;;
        -h|--help)
            sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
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

BIN_PATH="$PREFIX/bin/apill"

# Decide this before touching anything: a refused --purge must leave everything as it was.
if [[ "$PURGE" -eq 1 && "$YES" -eq 0 && "$DRY" -eq 0 && ! -t 0 ]]; then
    echo "error: --purge needs confirmation but this is not a terminal. Re-run with --yes to confirm." >&2
    exit 1
fi

if [[ "$DRY" -eq 1 ]]; then
    echo "(dry run: nothing will be changed)"
fi

# Only ever delete a directory that is really apill's own.
safe_dir() {
    local d="$1"
    case "$d" in
        ""|"/"|"$HOME"|"$HOME/"|"$HOME/.config"|"$HOME/.local"|"$HOME/.local/state") return 1 ;;
    esac
    [[ "$(basename "$d")" == "apill" ]]
}

running() {
    command -v pgrep >/dev/null 2>&1 && pgrep -u "$(id -u)" -x apill >/dev/null 2>&1
}

echo "==> Stopping apill..."
if running; then
    if [[ "$DRY" -eq 1 ]]; then
        echo "    would stop the running apill"
    else
        # ask it nicely (it removes its own socket), then insist
        if [[ -x "$BIN_PATH" ]]; then
            "$BIN_PATH" quit >/dev/null 2>&1 || true
        elif command -v apill >/dev/null 2>&1; then
            apill quit >/dev/null 2>&1 || true
        fi
        for _ in $(seq 1 20); do
            running || break
            sleep 0.1
        done
        if running; then
            pkill -u "$(id -u)" -x apill || true
            sleep 0.3
        fi
        if running; then
            echo "    warning: apill is still running; stop it by hand (pkill -x apill)" >&2
        else
            echo "    stopped"
        fi
    fi
else
    echo "    not running"
fi

echo "==> Removing binary $BIN_PATH"
if [[ -e "$BIN_PATH" || -L "$BIN_PATH" ]]; then
    if [[ "$DRY" -eq 1 ]]; then
        echo "    would remove: $BIN_PATH"
    else
        if [[ -w "$(dirname "$BIN_PATH")" ]]; then
            rm -f "$BIN_PATH"
        else
            sudo rm -f "$BIN_PATH"
        fi
        echo "    removed"
    fi
else
    echo "    not found (already removed?)"
fi

# a copy left in the earlier default location
OLD_BIN="$HOME/.local/bin/apill"
if [[ "$BIN_PATH" != "$OLD_BIN" && -f "$OLD_BIN" ]]; then
    if [[ "$DRY" -eq 1 ]]; then
        echo "    would remove: $OLD_BIN"
    else
        rm -f "$OLD_BIN"
        echo "    removed old copy: $OLD_BIN"
    fi
fi

# leftover control socket, if apill did not get to clean up
if [[ -S "$RUNTIME_DIR/apill.sock" ]]; then
    if [[ "$DRY" -eq 1 ]]; then
        echo "    would remove: $RUNTIME_DIR/apill.sock"
    else
        rm -f "$RUNTIME_DIR/apill.sock"
    fi
fi

if [[ "$PURGE" -eq 1 ]]; then
    echo "==> Removing your settings and data (--purge)"
    targets=()
    for d in "$CONF_DIR" "$STATE_DIR" "$CACHE_DIR"; do
        if [[ -e "$d" ]]; then
            if safe_dir "$d"; then
                targets+=("$d")
            else
                echo "    refusing to delete $d (not an apill folder)" >&2
            fi
        fi
    done

    if [[ ${#targets[@]} -eq 0 ]]; then
        echo "    nothing to remove"
    else
        for d in "${targets[@]}"; do
            echo "    $d"
        done
        echo "    (config.kdl, state.kdl, backups and saved clipboard history live there."
        echo "     Files your config includes from other folders are not touched.)"
        proceed=0
        if [[ "$DRY" -eq 1 ]]; then
            echo "    would delete the folders above"
        elif [[ "$YES" -eq 1 ]]; then
            proceed=1
        else
            read -r -p "    Delete these folders? [y/N] " answer
            [[ "$answer" == [yY] || "$answer" == [yY][eE][sS] ]] && proceed=1
        fi
        if [[ "$proceed" -eq 1 ]]; then
            for d in "${targets[@]}"; do
                rm -rf -- "$d"
            done
            echo "    deleted"
        elif [[ "$DRY" -eq 0 ]]; then
            echo "    kept"
        fi
    fi
else
    if [[ -e "$CONF_DIR" || -e "$STATE_DIR" ]]; then
        echo "==> Kept your settings and data:"
        [[ -e "$CONF_DIR" ]] && echo "    $CONF_DIR"
        [[ -e "$STATE_DIR" ]] && echo "    $STATE_DIR"
        echo "    (run again with --purge to delete them)"
    fi
fi

# another copy elsewhere in PATH (for example from `cargo install`)?
OTHER="$(command -v apill || true)"
if [[ -n "$OTHER" && "$OTHER" != "$BIN_PATH" ]]; then
    echo
    echo "note: another apill is still in PATH at $OTHER"
    echo "      remove it with: cargo uninstall apill    (or delete that file)"
fi

# the old project name, from before the rename
if [[ -d "${XDG_CONFIG_HOME:-$HOME/.config}/status-pill" ]]; then
    echo
    echo "note: the old settings folder ${XDG_CONFIG_HOME:-$HOME/.config}/status-pill still exists; this script never touches it."
fi

cat <<EOT

Done. Things to clean up by hand:
  Remove from ~/.config/hypr/hyprland.conf (or your compositor's config):
    exec-once = apill
    bind = SUPER, V, exec, apill clipboard
    bind = SUPER SHIFT, N, exec, apill notifications dnd toggle
  If you used apill for notifications, start mako / swaync / dunst again so something
  owns org.freedesktop.Notifications.
EOT
