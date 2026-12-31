# apill (Rust)

A tiny, zero-toolkit status tab, OSD, notification daemon, idle helper, clipboard manager, and hot-corner daemon for Wayland — built Hyprland-first (works on any `wlr-layer-shell` compositor: Hyprland, Sway, niri, river…).

## Install & Uninstall
```bash
./install.sh                  # builds release, installs to /usr/local/bin, copies config if missing
./install.sh --force-config   # also replaces existing ~/.config/apill/config.kdl (creates .bak backup)
./install.sh --prefix "$HOME/.local"   # install under a custom prefix (auto-uses sudo only when needed)
./install.sh --no-config      # install binary only

./uninstall.sh                # stops apill and removes /usr/local/bin/apill (keeps config & data)
./uninstall.sh --purge        # also deletes config, saved state and clipboard cache/history (asks first)
./uninstall.sh --purge --yes  # ...without asking
./uninstall.sh --dry-run      # preview what would be removed without changing anything
```
Note: run both scripts **without** `sudo`; they prompt for `sudo` automatically only when the target bin directory is not writable.

## Hyprland Quick Start
Add to `~/.config/hypr/hyprland.conf`:
```ini
exec-once = apill
bind = SUPER, V, exec, apill clipboard
bind = SUPER SHIFT, N, exec, apill notifications dnd toggle
```
Validate your config anytime:
```bash
apill check
```

## Commands (talk to the running bar)
```bash
apill move left 0.5              # side: top|bottom|left|right, then 0..1 (or start|center|end)
apill hide [on|off|toggle]       # toggle auto-hide (override until restart)
apill monitor                    # list monitors (* = current)
apill monitor DP-1               # or an index, or "next"
apill refresh                    # smart placement: find the emptiest spot (starts apill if needed)
apill osd volume                 # show volume / brightness popup now (for keybinds)
apill osd brightness
apill update ID [text]           # refresh a custom item, or push text directly
apill notifications              # print saved desktop notification history (plain text)
apill notifications json         # print saved desktop notification history (JSON)
apill notifications clear        # clear saved notification history
apill notifications dnd [on|off|toggle]
apill clipboard                  # open clipboard picker (also: list | select N | clear)
apill stats                      # apill's own memory / CPU use
apill ping | quit
apill check                      # validate config.kdl and all included files
apill snapshot [side] [out.png]  # render once to a PNG (no Wayland needed)
```

## Features
- **Status bar**: diff-checked redraws (skips Wayland damage/commit when unchanged), coalesced `ram`/`cpu`/`psi`/`net` sampling, pause-while-contracted, adaptive interval scaling, live pywal colors (`~/.cache/wal/colors.json`), hover-to-contract, optional slide `auto-hide`, floating or attached `pill` style, custom icons / Nerd Font glyphs, drag-to-edge/monitor, right-click menu.
- **Notifications daemon (`org.freedesktop.Notifications`)**: SwayNC-style stacked cards following pywal, with mako-style placement/layer/timeout/button options, attached image and app-icon thumbnails, optional transparency and blur. Enabled by default (`notifications { enabled false; }` to disable). Logs **only real desktop notifications** (not internal OSD popups) to `~/.local/state/apill/notifications.json`.
- **Background blur (`blur true`)**: per-window (`pill`, `menu`, `notifications`, `clipboard`) via `ext-background-effect-v1` (Hyprland 0.56+); blur region follows rounded shapes, floating pills, contracted strips, and individual notification cards.
- **Hot corners (overlay layer)**: stay active above fullscreen windows and launchers like `rofi`/`wofi`. Supports `enter` (dwell), `left-click`, `right-click`, `middle-click`, `left-hold`, `right-hold`, `scroll-up`, and `scroll-down` (with `scroll-steps` / `scroll-reset-ms`) — zero polling while idle.
- **OSDs & alerts**: volume, brightness, song, mic mute, caps lock, charger plug/unplug (`charging`), low-battery alerts.
- **Event-driven inputs**: kernel uevents for power/backlight/input hotplug, wall-clock `timerfd` for clock (survives suspend/time jumps), and long-running `listen` custom items.
- **Idle actions**: `ext-idle-notify-v1` (e.g. `hyprlock`, `hyprctl dispatch dpms off/on`).
- **Clipboard history**: text and images (`png`/`jpeg`/`webp`/`gif`/`bmp`) streamed directly to private per-entry files on disk (`wlr-data-control`; optional `clipboard` block) with PNG thumbnails in the picker.

## Config (`~/.config/apill/`)
One self-contained KDL file ([config-examples/config.kdl](config-examples/config.kdl)) lists every option and default, reloads live on save, and is never rewritten by apill. Mouse changes (position, monitor, menu toggles) go to `state.kdl`. You can still split it with `include "file.kdl"` if you want.

Full reference: [SETTINGS.md](SETTINGS.md).

## Code Map
- `src/main.rs` — Wayland layer surfaces (bar, notifications, hot corners), auto-hide animation, input, menu, event loop, IPC socket
- `src/settings.rs` — config parsing, defaults, clamping, warnings, unit tests
- `src/config.rs` & `src/kdlconf.rs` — KDL reader/writer, `include` merging, live reload, `state.kdl`
- `src/render.rs` — tiny-skia + ab_glyph renderer for bar, icons/glyphs, OSDs, menu, clipboard picker, and notification cards
- `src/blur.rs` & `protocols/ext-background-effect-v1.xml` — compositor blur region management (`ext-background-effect-v1`)
- `src/items.rs` — built-in `ram`, `cpu`, `psi`, `net`, `time`, `battery`, custom command items, adaptive scaling
- `src/events.rs` — kernel uevents (`power_supply`, `backlight`, `input`), wall-clock `timerfd`, `listen` items, `apill update`
- `src/dbus_notify.rs` — minimal zero-dependency D-Bus `org.freedesktop.Notifications` server
- `src/notify_history.rs` — atomic JSON persistence for real desktop notifications
- `src/images.rs` — notification image/app-icon and clipboard PNG thumbnail downscaling
- `src/sources.rs` — background event sources (pactl, playerctl, backlight inotify, custom commands)
- `src/placement.rs` — edge geometry & smart placement (`grim`)
- `src/capslock.rs`, `src/idle.rs`, `src/clipboard.rs`, `src/clip_store.rs` — optional feature modules

## Optional Tools
- `grim` — smart placement (`apill refresh`)
- `pactl` — volume & mic OSD (PipeWire / PulseAudio)
- `playerctl` — song OSD
- `fontconfig` (`fc-match` / `fc-list`) — font and Nerd Font glyph lookup
- `hyprlock` — default screen locker used in the Hyprland-first example config
