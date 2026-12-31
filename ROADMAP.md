# Roadmap

## Completed
All core daemons apill aims to replace are implemented inside one small binary (with zero idle polling):

| replaces | apill feature |
|---|---|
| swayosd, wob, avizo | volume, brightness, song, mic, caps lock, and charger plug/unplug OSD popups |
| mako, dunst, swaync | `notifications { ... }` D-Bus `org.freedesktop.Notifications` daemon (SwayNC cards + mako options + pywal + images + blur + JSON history) |
| batsignal, poweralertd | `battery { alert ... }` + kernel `power_supply` uevents |
| swayidle, hypridle | `idle { after ... }` (`ext-idle-notify-v1`) |
| cliphist + wl-paste --watch | `clipboard { ... }` (text + images, disk-backed private files, thumbnails) and `apill clipboard` |
| hot-corner helpers | `hot-corners { ... }` (overlay layer + click/hold/scroll-steps gestures) |

Also implemented: `net` speed item, custom `item-icons` & Nerd Font glyphs, `pill`/`menu`/`clipboard` styling, `auto-hide` slide animation, `ext-background-effect-v1` blur, `listen` / `apill update` custom items, wall-clock `timerfd`, and `input` hotplug for Caps Lock.

## Future Plan
- **Per-app notification rules & grouping**: filter/restyle/override timeout or silence specific `app_name`s (mako-style criteria blocks).
- **Optional cargo feature flags**: gate `dbus_notify` / `clipboard` behind cargo features for users who want an even smaller bar-only binary.
- **Notification history picker UI**: browse and dismiss/copy entries from `notifications.json` using the existing picker surface (same UI as `apill clipboard`).
- **Logind suspend hook**: lock before suspend (`PrepareForSleep`) by reusing the existing minimal D-Bus client in `src/dbus_notify.rs`.
- **Mic-in-use indicator**: optional bar item when a capture stream is active.

## Out of Scope
- System tray (`StatusNotifierWatcher`) — heavy UI and protocol surface.
- Wallpaper daemon — memory cost is dominated by decoded images.
- Polkit agent.
