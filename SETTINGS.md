# Settings

apill uses [KDL](https://kdl.dev) (same syntax as niri). Everything lives in one file under `~/.config/apill/` (or `$XDG_CONFIG_HOME/apill/`):

| file | who writes it | what it holds |
|---|---|---|
| `config.kdl` | **you** (never rewritten) | all settings (see [config-examples/config.kdl](config-examples/config.kdl)) |
| anything you `include` | **you** | optional split files if you want them |
| `state.kdl` | **apill** | mouse changes (position, monitor, menu toggles); overrides config |

Saved changes apply live without restarting. A file with a syntax error is ignored (the last good settings stay active). Validate anytime:

```bash
apill check
```

## Merge Rule (`include`)
Included files load top to bottom; **settings written in `config.kdl` win** over included modules. Blocks merge key by key (so `font { size 12; }` in `config.kdl` changes only the size), and custom `item`s merge by id. Paths are relative to the file containing `include` (`~/` works too).

## KDL in 20 seconds
```kdl
items "ram" "cpu" "psi" "net" "time"   // list of values
glow                                   // bare flag = true (write /-glow for false)
behavior { hold-ms 2000; }             // block (one-line or multi-line)
/-hot-corners { ... }                  // /- comments out a whole node or block
```
Palette numbers are `1`–`6` (pywal `color1`..`color6`). Colors are `"#rrggbb"`. Unknown keys warn and are ignored; out-of-range numbers clamp.

## Bar Items
| setting | default | meaning |
|---|---|---|
| `items` | `"ram" "time" "battery"` | ordered list. Built-in: `ram` `cpu` `psi` `net` `time` `battery`, plus custom `item` ids |
| `clock { format }` | `"%H:%M"` | any `strftime` format (formats with seconds tick every 1 s, otherwise every 60 s via wall-clock `timerfd`) |
| `ram { unit }` | `"Gi"` | `"Gi"`, `"Mi"`, or `"percent"` (alias: `"%"`) |
| `ram { every }` | 60 | seconds between memory reads (1-3600; `interval` alias works) |
| `cpu { every }` | 3 | seconds between CPU utilization % reads (2-600; `interval` alias works) |
| `psi { every }` | 10 | seconds between `/proc/pressure/cpu` `avg10` reads (2-600; `interval` alias works) |
| `psi { digits }` | true | show rounded `avg10` % (updates every 1%) next to the icon |
| `psi { threshold }` | 10 | `avg10` % threshold (1-100) for the `psi` 3-bar meter icon (red at 2.5×) |
| `net { every }` | 2 | seconds between `/proc/net/dev` reads (1-600; `interval` alias works) |
| `net { interface }` | auto | interface name (e.g. `"wlan0"`); omit to sum physical interfaces (or all non-`lo` if none) |
| `ram / cpu / psi / net / battery { adaptive }` | inherit | override `behavior { adaptive-refresh }` per element |
| `battery { low-percent }` | 15 | battery icon turns red at or below this; shows bolt while charging |

Built-in icons can be overridden with `item-icons` (see [Theme & Look](#theme--look)).

### Custom elements
```kdl
item "vpn" {
    icon "dot"         // built-in icon name, or 1-3 characters (e.g. Nerd Font glyph)
    command "nmcli -t -f TYPE,STATE con show --active | grep -q vpn && echo up || echo off"
    interval 10        // seconds (0-86400); 0 = only refresh on `apill update vpn`
    listen false       // true: keep command running and show each printed line (no polling)
    adaptive true      // optional override for behavior.adaptive-refresh
}
```
One-shot commands run via `sh -c` (killed after 5 s); the first line of output is displayed (cut at 24 chars). `listen true` commands run continuously and are killed as a process group on reload/exit. Push updates from scripts with `apill update ID` (re-run command) or `apill update ID "text"` (set text directly).

Built-in icon names: `chip`, `triangles`, `none`, `dot`, `bolt`, `disk`, `temp`, `bar`, `ram`, `cpu`, `psi`, `clock`, `gauge`, `pulse`, `arrows`, `chevrons`.

## Behavior & Internal OSD
| setting | default | meaning |
|---|---|---|
| `pos side="bottom" t=1.0` | empty spot | edge `top\|bottom\|left\|right` and offset `0..1` (saved in `state.kdl`) |
| `monitor "DP-1"` | first | output name (`apill monitor`) |
| `behavior { auto-hide }` | false | keep bar off screen and click-through; slide out only for popups/menu/drag (`apill hide [on\|off\|toggle]`) |
| `behavior { slide-ms }` | 200 | auto-hide slide animation duration in ms (0-2000; 0 = instant) |
| `behavior { contract-on-hover }` | true | shrink to a thin strip on hover so clicks pass through |
| `behavior { hover-delay-ms }` | 80 | dwell before contracting (0-3000) |
| `behavior { hold-ms }` | 2000 | stay contracted after pointer leaves (300-30000) |
| `behavior { popup-seconds }` | 2.5 | duration of OSD popups (0.5-30) |
| `behavior { show-over-fullscreen }` | false | keep bar above fullscreen windows |
| `behavior { adaptive-refresh }` | true | back off refresh intervals (up to 4×) when readings stay unchanged; resets on change |
| `osd { volume brightness music mic caps charging }` | all true | toggle internal OSD popups |

`hold-ms` is also accepted as a legacy top-level key.

## Notifications Daemon
Replaces `mako`, `dunst`, and `swaync`. **Enabled by default.** Set `enabled false` (or `notifications false`) to disable the D-Bus `org.freedesktop.Notifications` server. Cards follow your pywal/fixed theme automatically.

**History:** Only real desktop notifications received over D-Bus are saved to `~/.local/state/apill/notifications.json` (`$XDG_STATE_HOME/apill/notifications.json`, or `APILL_NOTIFY_HISTORY`). Internal OSD popups (volume, brightness, song, mic, caps lock, charging, battery warnings) are **not** saved there.

| setting | default | meaning |
|---|---|---|
| `enabled` | true | run the `org.freedesktop.Notifications` D-Bus daemon |
| `dnd` | false | do-not-disturb: still saves history, hides popups (`apill notifications dnd toggle`) |
| `position` | `"top-right"` | `top-right` `top-left` `bottom-right` `bottom-left` `top-center` `bottom-center` `center-left` `center-right` `center` |
| `layer` | `"top"` | `overlay` `top` `bottom` `background` (critical notifications and `show-over-fullscreen` use `overlay`) |
| `output` | bar's monitor | output name override for notification stack |
| `sort` | `"newest"` | `newest` (`desc`) or `oldest` (`asc`) |
| `width` | 340 | card width in pixels (200-800) |
| `max-visible` | 4 | max stacked cards on screen (1-12) |
| `timeout-ms` | 5000 | default auto-dismiss in ms; `0` = stay until clicked (alias: `default-timeout`, 0-60000) |
| `ignore-timeout` | false | ignore sender timeout hints and always use `timeout-ms` |
| `margin` | 12 | sets both `margin-x` and `margin-y` (0-200) |
| `margin-x` / `margin-y` | `margin` | horizontal / vertical edge margin in pixels (0-200) |
| `gap` | 8 | space between stacked cards in pixels (0-40) |
| `padding` | 12 | inner card padding in pixels (4-32) |
| `border-size` | 1 | border width in pixels (0-8) |
| `border-radius` | `shape.radius` | card corner radius override (0-32) |
| `accent-bar` | true | SwayNC-style left urgency/accent bar |
| `show-app-name` | true | show sender app name header |
| `show-time` | true | show arrival time (`HH:MM`) header |
| `markup` | true | strip Pango/HTML markup tags |
| `actions` | true | show clickable action buttons |
| `images` | true | show notification image (`image-data` / `image-path`) or app-icon PNG thumbnail |
| `image-size` | 48 | thumbnail size in pixels (16-128) |
| `on-button-left` | `"invoke-default"` | `invoke-default` `dismiss` `dismiss-all` `none` |
| `on-button-middle` | `"dismiss-all"` | `invoke-default` `dismiss` `dismiss-all` `none` |
| `on-button-right` | `"dismiss"` | `invoke-default` `dismiss` `dismiss-all` `none` |
| `background-color` | theme | optional hex override (`"#rrggbb"`) |
| `text-color` | theme | optional hex override |
| `border-color` | theme | optional hex override |
| `critical-color` | theme | optional hex override for urgency=2 |
| `opacity` | `colors.opacity` | card background opacity (0.0-1.0) |
| `border-opacity` | theme | card border opacity (0.0-1.0) |
| `blur` | false | ask compositor to blur behind notification cards (`ext-background-effect-v1`) |
| `history-max` | 100 | max saved entries in `notifications.json` (1-1000) |

IPC commands:
- `apill notifications` — print saved history (plain text)
- `apill notifications json` — print saved history (JSON array)
- `apill notifications clear` — clear saved history
- `apill notifications dnd [on|off|toggle]` — inspect or change do-not-disturb

## Hot Corners
Invisible corner surfaces with zero idle polling. Default layer is **`overlay`** so corners keep registering pointer events even while `rofi`, `wofi`, or fullscreen windows are open.

| setting | default | meaning |
|---|---|---|
| `size` | 2 | corner size in pixels (1-20) |
| `layer` | `"overlay"` | `overlay` `top` `bottom` `background` |
| `dwell-ms` | 150 | default rest time before `enter` fires (0-5000) |
| `hold-ms` | 400 | default hold duration for `left-hold` / `right-hold` (100-5000) |
| `cooldown-ms` | 800 | minimum delay before `enter` can re-fire (0-10000) |
| `scroll-steps` | 1 | wheel notches (~15 touchpad units each) before a scroll command fires again (1-50) |
| `scroll-reset-ms` | 1000 | pause after which a scroll gesture starts over (100-5000) |

Each corner (`top-left`, `top-right`, `bottom-left`, `bottom-right`) accepts either a simple string (`top-left "hyprlock"`) or a full action block:
```kdl
top-left {
    enter "rofi -show drun"                 // alias: dwell
    left-click "hyprctl dispatch togglespecialworkspace"
    right-click "apill clipboard"
    middle-click "apill refresh"
    left-hold "hyprctl dispatch killactive"
    right-hold "hyprlock"
    scroll-up "hyprctl dispatch workspace e-1"
    scroll-down "hyprctl dispatch workspace e+1"
    scroll-steps 3                          // optional per-corner override (1-50)
    dwell-ms 150                            // optional per-corner override (0-5000)
    hold-ms 400                             // optional per-corner override (100-5000)
}
```
When `scroll-steps` is `1`, long scrolls are paced at 80 ms (wheel) / 150 ms (touchpad). Pressing or scrolling cancels a pending `enter` dwell timer; holding a button cancels its matching click release action.

## Idle, Battery Alerts & Clipboard
Hyprland-first examples:
```kdl
idle {
    after 300 "hyprlock"
    after 600 "hyprctl dispatch dpms off" resume="hyprctl dispatch dpms on"
}
battery {
    alert 20
    alert 10 "hyprlock"
    alert 5 "systemctl hibernate"
}
clipboard {
    max-entries 50              // 1-1000
    max-bytes 65536             // 256-4000000
    images true                 // keep copied pictures (png jpeg webp gif bmp)
    max-image-bytes 10485760    // 0-67108864 (0 disables images)
    rows 12                     // picker rows (3-30)
    persist false               // true: ~/.local/state/apill/clipboard/
                                // false: ~/.cache/apill/clipboard/ (wiped on start & quit)
    // picker window look
    blur false
    width 440                   // 320-1200
    row-height 32               // 22-64
    opacity 0.97                // 0.0-1.0
    radius 16                   // 0-40
    border-width 1              // 0-8
    border-opacity 0.45         // 0.0-1.0
    // background "#1c1c1f"
}
```
- `idle` uses `ext-idle-notify-v1` (no timer in apill).
- `clipboard` uses `wlr-data-control`, skips password-manager secret offers, and streams each entry straight to a private file (folder `0700`, files `0600`) so history stays off RAM. Open with `apill clipboard` (also: `list`, `select N`, `clear`). An old `clipboard.json` is imported once when `persist true`. `memory-entries` is accepted and ignored.

## Theme & Look
| setting | default | meaning |
|---|---|---|
| `colors { source }` | `"pywal"` | `"pywal"` watches `~/.cache/wal/colors.json` live; `"fixed"` uses colors below |
| `colors { background foreground green red palette accent opacity }` | see example | fallback/fixed theme colors (`opacity` default `0.94`, `accent` default `4`) |
| `item-colors { ram cpu psi net time battery <ids> }` | 4 3 6 3 5 2 (custom: 4) | palette index (1-6) per item |
| `item-icons { ram cpu psi net time battery }` | `ram` `cpu` `chip` `arrows` `clock` (built-in battery icon) | built-in icon name, or 1-3 characters (e.g. Nerd Font glyph via `fc-list`/`fc-match`) |
| `popup-colors { volume brightness music }` | 4 3 5 | palette index (1-6) per OSD popup |
| `font { family size }` | `"Sans"` 9 | fontconfig family & size in pt (5-40) |
| `shape { radius strip edge-margin }` | 12 6 10 | corner radius (0-40), contracted strip thickness (2-40), edge margin (0-200) |
| `glow` | on | soft rim glow (`/-glow` to disable) |
| `popup { slider-length song-max-width song-max-height opacity }` | 84 260 190 theme | OSD popup sizing and bar opacity while a popup is up |

### `pill { ... }` (bar style)
| key | default | meaning |
|---|---|---|
| `style` | `"tab"` | `"tab"` (attached to screen edge) or `"floating"` |
| `margin` | 6 | gap to screen edge when floating (0-200) |
| `padding-x` | `shape.end-padding` (16) | end padding in px (0-80) |
| `padding-y` | 6 | vertical/cross-axis padding in px (0-40) |
| `spacing` | `shape.separator` (22) | space between items in px (2-80) |
| `icon-gap` | `shape.gap` (7) | space between icon and text in px (0-40) |
| `icon-size` | `shape.icon-size` (13) | icon size in px (8-40) |
| `separator-style` | `"line"` | `"line"`, `"dot"`, or `"none"` |
| `separator-opacity` | 0.32 | separator opacity (0.0-1.0) |
| `bold` | true | bold item text |
| `gradient` | true | subtle gradient fill |
| `border-width` | 1 | rim thickness in px (0-8; `0` = none) |
| `border-opacity` | 0.5 | rim opacity (0.0-1.0) |
| `radius` / `opacity` | `shape.radius` / `colors.opacity` | overrides (0-40 / 0.0-1.0) |
| `background` / `text-color` / `border-color` | theme | optional `"#rrggbb"` overrides |
| `blur` | false | ask compositor to blur behind the bar (`ext-background-effect-v1`) |

`pill` spacing keys (`padding-x`, `spacing`, `icon-gap`, `icon-size`) win over the older `shape` keys (`end-padding`, `separator`, `gap`, `icon-size`), which are still accepted.

### `menu { ... }` (right-click menu style)
| key | default | meaning |
|---|---|---|
| `blur` | false | blur behind menu (`ext-background-effect-v1`) |
| `opacity` | 0.97 | background opacity (0.0-1.0) |
| `radius` | 9 | corner radius in px (0-40) |
| `border-width` | 1 | border width in px (0-8) |
| `border-opacity` | 0.45 | border opacity (0.0-1.0) |
| `background` | theme | optional `"#rrggbb"` override |

### Blur (`ext-background-effect-v1`)
`blur true` (in `pill`, `menu`, `notifications`, or `clipboard`; off by default) asks the compositor to blur behind that window (e.g. Hyprland 0.56+ with `decoration.blur` enabled). Set opacity below `1.0` to see it. On compositors without `ext-background-effect-v1`, use their own layer rules with namespaces `apill`, `apill-notify`, and `apill-clipboard`.

## Events (no polling)
| what | how apill hears of it |
|---|---|
| charger, battery status | kernel `power_supply` uevents (the % also keeps a slow timer since not every driver reports each step) |
| brightness | inotify and `backlight` uevents |
| clock | wall-clock `timerfd`, accurate again right after suspend or a time change |
| keyboards plugged in later (Caps Lock) | `input` uevents |
| custom items | `listen true`, or `interval 0` with `apill update ID` / `apill update ID "text"` |
