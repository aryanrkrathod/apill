//! apill: always-on-top status tab for Wayland, no toolkit.
//! Same commands as the Python version:
//!   apill                 run the bar (daemon)
//!   apill move left 0.5   side top|bottom|left|right, then 0..1 (or start|center|end)
//!   apill stats | ping | quit
//!   apill snapshot [side] [out.png]   render once to a PNG (no Wayland needed)
mod blur;
mod capslock;
mod clip_store;
mod clipboard;
mod config;
mod dbus_notify;
mod events;
mod images;
mod idle;
mod kdlconf;
mod items;
mod notify_history;
mod placement;
mod render;
mod settings;
mod sources;

use placement::{origin_for, pick_position, start_margin_for};
use sources::*;

use config::{Config, Side};
use items::{Item, Kind};
use serde_json::Value;
use settings::Settings;
use render::{Entry, Fonts, Glyph, IconKind, MenuRow, Osd, OsdKind, Theme};
use wayland_client::{protocol::wl_keyboard, Dispatch, WEnum};
use smithay_client_toolkit::{
    compositor::{Region, CompositorHandler, CompositorState},
    compositor::Surface,
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry, delegate_seat,
    delegate_shm, delegate_xdg_popup, delegate_xdg_shell,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{
            channel::{channel, Event as ChEvent, Sender},
            generic::Generic,
            timer::{TimeoutAction, Timer},
            EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
        },
        calloop_wayland_source::WaylandSource,
        protocols::xdg::shell::client::xdg_positioner::{Anchor as PAnchor, Gravity as PGravity},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        pointer::{PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT},
        pointer::CursorIcon,
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        xdg::{
            popup::{Popup, PopupConfigure, PopupHandler},
            window::{Window, WindowConfigure, WindowHandler},
            XdgPositioner, XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    os::unix::net::{UnixListener, UnixStream},
    time::{Duration, Instant},
};
use tiny_skia::{Pixmap, PixmapMut};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_output, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

fn sock_path() -> String {
    std::env::var("APILL_SOCK")
        .unwrap_or_else(|_| format!("{}/apill.sock", std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into())))
}

fn wal_path() -> String {
    format!("{}/.cache/wal/colors.json", std::env::var("HOME").unwrap_or_default())
}

fn wal_mtime() -> Option<std::time::SystemTime> {
    std::fs::metadata(wal_path()).and_then(|m| m.modified()).ok()
}

// --------------------------------------------------------------- client side
fn send(cmd: &str) -> Option<String> {
    let mut s = UnixStream::connect(sock_path()).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(cmd.as_bytes()).ok()?;
    let mut buf = String::new();
    s.read_to_string(&mut buf).ok()?;
    Some(buf.trim().to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Full,
    /// contracted to a thin strip: clicks pass through to whatever is behind the bar
    Strip,
    /// briefly full-size (still drawn as a strip) to find out whether the pointer is still there
    Probe,
}

#[derive(Clone, Copy)]
enum Step {
    Contract,
    Probe,
    Expand,
}

enum Act {
    Item(String),
    Osd(&'static str),
    Fullscreen,
    Clipboard,
    Monitor(String),
    Refresh,
    Quit,
}

struct Menu {
    popup: Popup,
    rows: Vec<MenuRow>,
    acts: Vec<Option<Act>>,
    size: (u32, u32),
    hover: Option<usize>,
}

struct Corner {
    layer: LayerSurface,
    idx: usize,
    /// each corner needs its own buffer: a buffer can only be attached to one surface at a time
    buf: smithay_client_toolkit::shm::slot::Buffer,
}

struct OutInfo {
    output: wl_output::WlOutput,
    name: String,
    pos: (i32, i32),
    size: (i32, i32),
    scale: i32,
}

struct ActiveNotify {
    card: render::NotifyCard,
    timer: Option<RegistrationToken>,
}

#[derive(Clone, PartialEq)]
struct RenderKey {
    entries: Vec<Entry>,
    osd: Option<Osd>,
    offset: u32,
    click_through: bool,
    strip: Option<f32>,
    side: Side,
    size: (u32, u32),
    scale: i32,
    dragging: bool,
    refreshing: bool,
    theme: Theme,
}

// --------------------------------------------------------------- the bar
struct App {
    qh: QueueHandle<App>,
    tx: Sender<Msg>,
    kbd: Option<wl_keyboard::WlKeyboard>,
    scale: i32,
    refreshing: bool,
    wal_pending: bool,
    layer_shell: LayerShell,
    xdg: XdgShell,
    seat: Option<wl_seat::WlSeat>,
    layer_out: Option<String>,
    shape: Shape,
    shape_timer: Option<RegistrationToken>,
    tick_timer: Option<RegistrationToken>,
    backoff: u64,
    settings: Settings,
    wl_seat: Option<wl_seat::WlSeat>,
    dc_manager: Option<wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1>,
    clip: clipboard::Clip,
    idle_notifier: Option<smithay_client_toolkit::reexports::protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::ExtIdleNotifierV1>,
    idle_notes: Vec<smithay_client_toolkit::reexports::protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::ExtIdleNotificationV1>,
    idle_rules: Vec<settings::IdleRule>,
    last_mic: Option<bool>,
    mic_pending: bool,
    caps_last: Option<bool>,
    alert_timer: Option<RegistrationToken>,
    alert_fired: Vec<bool>,
    corners: Vec<Corner>,
    corner_key: Vec<(String, usize, u32, u8)>,
    corner_pool: Option<SlotPool>,
    corner_timer: [Option<RegistrationToken>; 4],
    corner_hold_timer: [Option<RegistrationToken>; 4],
    corner_hold_fired: [bool; 4],
    corner_last: [Option<Instant>; 4],
    corner_scroll_last: [Option<Instant>; 4],
    corner_scroll_acc: [Option<ScrollRun>; 4],
    watch_fd: i32,
    watched: std::collections::HashSet<std::path::PathBuf>,
    conf_pending: bool,
    hover: bool,
    menu: Option<Menu>,

    compositor: CompositorState,
    seat_state: SeatState,
    pointer: Option<ThemedPointer>,
    lh: LoopHandle<'static, App>,
    children: Vec<Child>,

    drag: Option<(f64, f64)>,
    dragging: bool,
    /// `apill hide on|off` overrides `behavior { auto-hide }` until restart.
    hide_override: Option<bool>,
    /// 0 = fully off screen, 1 = fully out.
    reveal: f32,
    leaving: bool,
    anim_timer: Option<RegistrationToken>,
    osd: Option<Osd>,
    osd_timer: Option<RegistrationToken>,
    ev: events::Events,
    blur: blur::Blur,
    notify_history: notify_history::NotifyHistory,
    dbus_notify: Option<dbus_notify::DbusHandle>,
    notify_layer: Option<LayerSurface>,
    notify_configured: bool,
    notify_size: (u32, u32),
    notify_cards: Vec<ActiveNotify>,
    notify_hover: Option<u32>,
    last_vol: Option<(i32, bool)>,
    last_bri: Option<i32>,
    last_song: Option<(String, String)>,
    vol_pending: bool,
    bri_pending: bool,

    registry_state: RegistryState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    layer: Option<LayerSurface>,

    conf: Config,
    registry: Vec<Item>,
    theme: Theme,
    wal_seen: Option<std::time::SystemTime>,
    fonts: Fonts,

    side: Side,
    t: f64,
    entries: Vec<Entry>,
    last_render: Option<RenderKey>,
    size: (u32, u32),
    configured: bool,
    exit: bool,
    started: Instant,
    ticks: u64,
}

impl App {
    /// All monitors, left-to-right then top-to-bottom (so "monitor 0, 1, 2" is stable).
    fn outputs(&self) -> Vec<OutInfo> {
        let mut v: Vec<OutInfo> = self
            .output_state
            .outputs()
            .filter_map(|o| {
                let i = self.output_state.info(&o)?;
                let size = i.logical_size.filter(|s| s.0 > 0 && s.1 > 0).or_else(|| i.modes.iter().find(|m| m.current).map(|m| m.dimensions))?;
                let pos = i.logical_position.unwrap_or(i.location);
                let name = i.name.clone().unwrap_or_else(|| format!("{} {}", i.make, i.model).trim().to_string());
                Some(OutInfo { output: o, name, pos, size, scale: i.scale_factor.max(1) })
            })
            .collect();
        v.sort_by(|a, b| (a.pos, &a.name).cmp(&(b.pos, &b.name)));
        v
    }

    fn chosen(&self) -> Option<OutInfo> {
        let mut v = self.outputs();
        let want = self.conf.monitor();
        let i = want.and_then(|n| v.iter().position(|o| o.name == n)).unwrap_or(0);
        (i < v.len()).then(|| v.swap_remove(i))
    }

    fn monitor(&self) -> (i32, i32) {
        self.chosen().map_or((1920, 1080), |o| o.size)
    }

    /// Overlay stays visible above fullscreen windows; Top is hidden by them (compositor behaviour).
    fn layer_kind(&self) -> Layer {
        if self.settings.behavior.over_fullscreen {
            Layer::Overlay
        } else {
            Layer::Top
        }
    }

    fn apply_layer(&self) {
        if let Some(l) = &self.layer {
            l.set_layer(self.layer_kind());
            l.commit();
        }
    }

    fn make_layer(&mut self) {
        let out = self.chosen();
        let surface = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, self.layer_kind(), Some("apill"), out.as_ref().map(|o| &o.output));
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        self.layer_out = out.map(|o| o.name);
        self.layer = Some(layer);
        self.configured = false;
        self.last_render = None;
        self.size = (0, 0);
        self.drag = None;
        self.dragging = false;
        self.hover = false;
        self.shape = Shape::Full;
        self.disarm();
        self.menu = None;
        self.reveal = self.reveal_target();
    }

    /// The monitor we should be on changed (plugged, unplugged, chosen): move the bar there.
    fn check_output(&mut self) {
        if self.layer.is_none() {
            return;
        }
        let want = self.chosen().map(|o| o.name);
        if want.is_some() && want != self.layer_out {
            self.make_layer();
        }
        if self.layer.is_some() {
            self.place();
        }
        self.rebuild_corners();
    }

    /// Watch the folder of every config file (included files may live in subfolders).
    fn watch_config_dirs(&mut self) {
        if self.watch_fd < 0 {
            return;
        }
        for f in self.conf.files() {
            let Some(dir) = f.parent().map(|d| d.to_path_buf()) else { continue };
            if self.watched.insert(dir.clone()) {
                if let Ok(c) = std::ffi::CString::new(dir.to_string_lossy().as_bytes()) {
                    unsafe {
                        libc::inotify_add_watch(self.watch_fd, c.as_ptr(), libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE);
                    }
                }
            }
        }
    }

    // ---- hot corners: invisible corner surfaces (default `overlay` layer so they keep
    // receiving pointer events even while rofi, launchers, or fullscreen windows are open).
    // Supports enter/dwell, left/right/middle click, left/right hold, and scroll up/down.
    fn shell_layer(l: settings::ShellLayer) -> Layer {
        match l {
            settings::ShellLayer::Overlay => Layer::Overlay,
            settings::ShellLayer::Top => Layer::Top,
            settings::ShellLayer::Bottom => Layer::Bottom,
            settings::ShellLayer::Background => Layer::Background,
        }
    }

    fn rebuild_corners(&mut self) {
        let size = self.settings.corners.size;
        let layer_kind = self.settings.corners.layer;
        let layer_tag = layer_kind as u8;
        let outs = self.outputs();
        let mut want = vec![];
        for o in &outs {
            for idx in 0..4 {
                if self.settings.corners.corners[idx].active() && corner_free(&outs, o, idx) {
                    want.push((o.name.clone(), idx, size, layer_tag));
                }
            }
        }
        if want == self.corner_key {
            return;
        }
        for i in 0..4 {
            self.corner_leave(i);
        }
        self.corners.clear();
        self.corner_pool = None;
        self.corner_key = want.clone();
        if want.is_empty() {
            return;
        }
        let Ok(mut pool) = SlotPool::new((size * size * 4 * 4).max(256) as usize, &self.shm) else { return };
        let mut made = vec![];
        for (name, idx, _, _) in want {
            let Some(o) = outs.iter().find(|o| o.name == name) else { continue };
            let Ok((buf, canvas)) = pool.create_buffer(size as i32, size as i32, (size * 4) as i32, wl_shm::Format::Argb8888) else { continue };
            canvas.fill(0); // fully transparent
            if std::env::var_os("APILL_DEBUG_CORNERS").is_some() {
                for px in canvas.chunks_exact_mut(4) {
                    px.copy_from_slice(&[0, 0, 255, 255]); // opaque red, to see where the corners are
                }
            }
            made.push((o.output.clone(), idx, buf));
        }
        self.corner_pool = Some(pool);
        for (output, idx, buf) in made {
            let o = &output;
            let surface = self.compositor.create_surface(&self.qh);
            let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Self::shell_layer(layer_kind), Some("apill-corner"), Some(o));
            layer.set_anchor(match idx {
                0 => Anchor::TOP | Anchor::LEFT,
                1 => Anchor::TOP | Anchor::RIGHT,
                2 => Anchor::BOTTOM | Anchor::LEFT,
                _ => Anchor::BOTTOM | Anchor::RIGHT,
            });
            layer.set_size(size, size);
            layer.set_exclusive_zone(-1); // sit in the very corner, ignore other bars' reserved space
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            layer.commit();
            self.corners.push(Corner { layer, idx, buf });
        }
    }

    fn corner_enter(&mut self, idx: usize) {
        let hc = &self.settings.corners;
        if hc.corners[idx].enter.is_none() {
            return;
        }
        if let Some(t) = self.corner_last[idx] {
            if t.elapsed() < Duration::from_millis(hc.cooldown_ms) {
                return;
            }
        }
        let dwell_ms = hc.corners[idx].dwell_ms.unwrap_or(hc.dwell_ms);
        if dwell_ms == 0 {
            self.fire_corner(idx);
            return;
        }
        if let Some(tok) = self.corner_timer[idx].take() {
            self.lh.remove(tok);
        }
        self.corner_timer[idx] = self
            .lh
            .insert_source(Timer::from_duration(Duration::from_millis(dwell_ms)), move |_, _, app| {
                app.corner_timer[idx] = None;
                app.fire_corner(idx);
                TimeoutAction::Drop
            })
            .ok();
    }

    fn corner_leave(&mut self, idx: usize) {
        self.corner_scroll_acc[idx] = None;
        if let Some(tok) = self.corner_timer[idx].take() {
            self.lh.remove(tok);
        }
        if let Some(tok) = self.corner_hold_timer[idx].take() {
            self.lh.remove(tok);
        }
        self.corner_hold_fired[idx] = false;
    }

    /// Run the corner's enter/dwell command detached from apill.
    fn fire_corner(&mut self, idx: usize) {
        let Some(cmd) = self.settings.corners.corners[idx].enter.clone() else { return };
        self.corner_last[idx] = Some(Instant::now());
        spawn_detached(&cmd);
    }

    /// Handle pointer press on a corner (starts hold timer if `left-hold` / `right-hold` is set).
    fn corner_press(&mut self, idx: usize, button: u32) {
        if let Some(tok) = self.corner_timer[idx].take() {
            self.lh.remove(tok); // acting on the corner cancels the pending `enter`
        }
        let cfg = &self.settings.corners.corners[idx];
        let hold_ms = cfg.hold_ms.unwrap_or(self.settings.corners.hold_ms);
        if let Some(tok) = self.corner_hold_timer[idx].take() {
            self.lh.remove(tok);
        }
        self.corner_hold_fired[idx] = false;
        match button {
            BTN_MIDDLE => {
                if let Some(cmd) = cfg.middle_click.clone() {
                    spawn_detached(&cmd);
                }
            }
            BTN_LEFT if cfg.left_hold.is_some() => {
                let cmd = cfg.left_hold.clone().unwrap();
                self.corner_hold_timer[idx] = self
                    .lh
                    .insert_source(Timer::from_duration(Duration::from_millis(hold_ms)), move |_, _, app| {
                        app.corner_hold_timer[idx] = None;
                        app.corner_hold_fired[idx] = true;
                        spawn_detached(&cmd);
                        TimeoutAction::Drop
                    })
                    .ok();
            }
            BTN_RIGHT if cfg.right_hold.is_some() => {
                let cmd = cfg.right_hold.clone().unwrap();
                self.corner_hold_timer[idx] = self
                    .lh
                    .insert_source(Timer::from_duration(Duration::from_millis(hold_ms)), move |_, _, app| {
                        app.corner_hold_timer[idx] = None;
                        app.corner_hold_fired[idx] = true;
                        spawn_detached(&cmd);
                        TimeoutAction::Drop
                    })
                    .ok();
            }
            _ => {}
        }
    }

    /// Handle pointer release on a corner (fires `left-click` / `right-click` unless a hold fired).
    fn corner_release(&mut self, idx: usize, button: u32) {
        if let Some(tok) = self.corner_hold_timer[idx].take() {
            self.lh.remove(tok);
        }
        if self.corner_hold_fired[idx] {
            self.corner_hold_fired[idx] = false;
            return;
        }
        let cfg = &self.settings.corners.corners[idx];
        let cmd = match button {
            BTN_LEFT => cfg.left_click.clone(),
            BTN_RIGHT => cfg.right_click.clone(),
            _ => None,
        };
        if let Some(cmd) = cmd {
            spawn_detached(&cmd);
        }
    }

    /// Handle vertical scroll on a corner (a long touchpad swipe steps every 150 ms).
    fn corner_scroll(&mut self, idx: usize, delta: f64, wheel: bool) {
        if delta == 0.0 {
            return;
        }
        if let Some(tok) = self.corner_timer[idx].take() {
            self.lh.remove(tok); // acting on the corner cancels the pending `enter`
        }
        let cfg = &self.settings.corners;
        let steps = cfg.corners[idx].scroll_steps.unwrap_or(cfg.scroll_steps);
        if steps > 1 {
            // count distance instead of time: one wheel notch is about 15 touchpad units
            let notches = if wheel { delta.abs() } else { delta.abs() / 15.0 };
            let reset = Duration::from_millis(cfg.scroll_reset_ms);
            let corner = &cfg.corners[idx];
            let cmd = if delta < 0.0 { &corner.scroll_up } else { &corner.scroll_down };
            if scroll_due(&mut self.corner_scroll_acc[idx], delta < 0.0, notches, steps, reset, Instant::now()) {
                if let Some(cmd) = cmd {
                    spawn_detached(cmd);
                }
            }
            return;
        }
        // a long swipe keeps stepping, at a readable pace
        let gap = Duration::from_millis(if wheel { 80 } else { 150 });
        if self.corner_scroll_last[idx].is_some_and(|t| t.elapsed() < gap) {
            return;
        }
        let cfg = &self.settings.corners.corners[idx];
        let cmd = if delta < 0.0 { cfg.scroll_up.clone() } else { cfg.scroll_down.clone() };
        if let Some(cmd) = cmd {
            self.corner_scroll_last[idx] = Some(Instant::now());
            spawn_detached(&cmd);
        }
    }

    fn set_monitor(&mut self, name: &str) {
        self.conf.set_monitor(Some(name));
        self.conf.save();
        self.make_layer();
        self.place();
    }

    fn monitor_cmd(&mut self, arg: Option<&str>) -> String {
        let outs = self.outputs();
        let cur = self.chosen().map(|o| o.name);
        match arg {
            None => outs
                .iter()
                .enumerate()
                .map(|(i, o)| format!("{} {} {}x{}{}", i, o.name, o.size.0, o.size.1, if Some(&o.name) == cur.as_ref() { " *" } else { "" }))
                .collect::<Vec<_>>()
                .join("\n"),
            Some(a) => {
                let target = if a == "next" {
                    let i = outs.iter().position(|o| Some(&o.name) == cur.as_ref()).unwrap_or(0);
                    outs.get((i + 1) % outs.len().max(1)).map(|o| o.name.clone())
                } else if let Ok(i) = a.parse::<usize>() {
                    outs.get(i).map(|o| o.name.clone())
                } else {
                    outs.iter().find(|o| o.name == a).map(|o| o.name.clone())
                };
                match target {
                    Some(n) => {
                        self.set_monitor(&n);
                        "ok".into()
                    }
                    None => "no such monitor".into(),
                }
            }
        }
    }

    fn is_paused(&self) -> bool {
        self.osd.is_none() && (self.shape != Shape::Full || self.auto_hide())
    }

    // ---- auto-hide
    fn auto_hide(&self) -> bool {
        self.hide_override.unwrap_or(self.settings.behavior.auto_hide)
    }

    fn reveal_target(&self) -> f32 {
        let wanted = !self.auto_hide() || (self.osd.is_some() && !self.leaving) || self.busy();
        if wanted { 1.0 } else { 0.0 }
    }

    /// Slide towards the target, one frame at a time.
    fn animate(&mut self) {
        if let Some(t) = self.anim_timer.take() {
            self.lh.remove(t);
        }
        if self.slide_step() {
            return;
        }
        self.anim_timer = self
            .lh
            .insert_source(Timer::from_duration(Duration::from_millis(16)), |_, _, app| {
                if app.slide_step() {
                    app.anim_timer = None;
                    TimeoutAction::Drop
                } else {
                    TimeoutAction::ToDuration(Duration::from_millis(16))
                }
            })
            .ok();
    }

    /// Advance one frame; true once the target is reached.
    fn slide_step(&mut self) -> bool {
        let target = self.reveal_target();
        let ms = self.settings.behavior.slide_ms;
        let step = if ms == 0 { 1.0 } else { 16.0 / ms as f32 };
        self.reveal = if target > self.reveal { (self.reveal + step).min(target) } else { (self.reveal - step).max(target) };
        let done = self.reveal == target;
        if done && self.leaving {
            // The popup has left the screen: now it can be forgotten.
            self.leaving = false;
            self.osd = None;
            self.tick();
        }
        self.draw();
        done
    }

    /// Re-apply hiding after the setting or the override changed.
    fn sync_hide(&mut self) {
        if self.auto_hide() {
            self.disarm();
            self.shape = Shape::Full;
        } else {
            self.leaving = false;
            for it in &mut self.registry {
                it.due = None;
            }
            self.tick();
        }
        self.reschedule();
        self.animate();
    }

    fn hide_cmd(&mut self, mode: &str) -> String {
        let on = match mode {
            "on" => true,
            "off" => false,
            "toggle" => !self.auto_hide(),
            _ => return "usage: apill hide [on|off|toggle]".into(),
        };
        self.hide_override = Some(on);
        self.sync_hide();
        if on { "on".into() } else { "off".into() }
    }

    /// Re-read whatever is due and rebuild the entry list.
    fn tick(&mut self) {
        self.ticks += 1;
        let now = Instant::now();
        if self.settings.pywal && wal_mtime() != self.wal_seen {
            self.reload_wal();
        }
        let paused = self.is_paused();
        let active_ids = self.conf.items();
        // Coalesce RAM, CPU, and PSI sampling on the same wake-up when one of them is due
        // and another is due within 1.5 s.
        let coalesce_window = Duration::from_millis(1500);
        let fast_due = !paused
            && active_ids.iter().any(|id| {
                matches!(id.as_str(), "ram" | "cpu" | "psi" | "net")
                    && self
                        .registry
                        .iter()
                        .find(|i| i.id == *id && i.available())
                        .is_some_and(|it| it.due.map_or(true, |d| now >= d))
            });

        let tx = self.tx.clone();
        let clock_driven = self.clock_driven();
        self.entries.clear();
        for id in active_ids {
            let Some(it) = self.registry.iter_mut().find(|i| i.id == id) else { continue };
            if !it.available() {
                continue;
            }
            let is_fast_sys = matches!(it.kind, Kind::Ram | Kind::Cpu | Kind::Psi | Kind::Net);
            let due_now = it.due.map_or(true, |d| now >= d || (fast_due && is_fast_sys && d <= now + coalesce_window));
            if !paused && due_now {
                if it.kind == Kind::Custom {
                    // custom items run their command on a helper thread and report back
                    if let Some(c) = it.custom.clone().filter(|c| !c.listen) {
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(Msg::Custom(c.id.clone(), run_command(&c.command, items::CUSTOM_MAX_CHARS)));
                        });
                    }
                } else {
                    let (old_level, old_charging, old_pre) = (it.level, it.charging, it.pre.clone());
                    let new_txt = it.read();
                    let changed = new_txt != it.txt || it.level != old_level || it.charging != old_charging || it.pre != old_pre;
                    it.txt = new_txt;
                    it.record_sample(changed);
                }
                let slack = if it.kind == Kind::Clock && it.cur_interval >= 60 {
                    (60 - items::localtime().tm_sec as i64).max(1) as f64 - 0.5
                } else {
                    it.cur_interval as f64 - 0.25
                };
                // the wall-clock timer and kernel events refresh these; no timer of our own
                let on_demand = it.custom.as_ref().is_some_and(|c| c.listen || c.interval == 0);
                let slack = if on_demand || (it.kind == Kind::Clock && clock_driven) { 86400.0 } else { slack };
                it.due = Some(now + Duration::from_secs_f64(slack.max(0.5)));
            }
            self.entries.push(entry_of(it));
        }
        let sz = self.cur_size();
        if sz != self.size {
            self.place();
        } else {
            self.draw();
        }
    }

    /// Duration until the next active item is due.
    fn next_delay(&self) -> Duration {
        let now = Instant::now();
        let active = self.conf.items();
        let mut min_d: Option<Duration> = None;
        for id in &active {
            let Some(it) = self.registry.iter().find(|i| i.id == *id && i.available()) else { continue };
            let d = if it.kind == Kind::Clock && it.cur_interval >= 60 && it.due.is_none() {
                Duration::from_secs((60 - items::localtime().tm_sec as u64).max(1))
            } else {
                match it.due {
                    Some(due) => due.saturating_duration_since(now),
                    None => Duration::from_secs(it.cur_interval),
                }
            };
            min_d = Some(min_d.map_or(d, |m| m.min(d)));
        }
        min_d.unwrap_or_else(|| Duration::from_secs(60)).max(Duration::from_millis(200))
    }

    fn reload_wal(&mut self) {
        self.wal_seen = wal_mtime();
        self.apply_theme();
    }

    /// Colors: pywal when enabled and available, otherwise the fixed palette from theme.kdl.
    fn apply_theme(&mut self) {
        let s = &self.settings;
        self.theme = if s.pywal {
            Theme::from_wal(&wal_path(), s.opacity, s.accent).unwrap_or_else(|| s.fixed.clone())
        } else {
            s.fixed.clone()
        };
    }

    /// config.kdl or theme.kdl changed on disk: apply it without a restart.
    fn reload_settings(&mut self) {
        let mut changed = false;
        match self.conf.reload() {
            Ok(c) => changed |= c,
            Err(e) => eprintln!("[apill] {e} - keeping the previous settings"),
        }
        if !changed {
            return;
        }
        let (new, warns) = settings::load(self.conf.raw());
        for w in warns {
            eprintln!("[apill] {w}");
        }
        if new.font != self.settings.font {
            self.fonts = Fonts::load(&new.font);
            self.last_render = None;
        }
        if new.look != self.settings.look {
            self.last_render = None;
        }
        let restyled = new.look != self.settings.look;
        render::set_look(new.look);
        self.settings = new;
        if restyled {
            self.size = (0, 0); // tick() then re-places the bar
        }
        self.apply_layer();
        self.registry = items::registry(&self.settings);
        self.apply_theme();
        if !self.settings.behavior.contract {
            self.disarm();
            self.shape = Shape::Full;
        }
        if let Some((side, t)) = self.conf.pos() {
            self.side = side;
            self.t = t;
        }
        self.tick();
        self.reschedule();
        self.sync_hide();
        self.reschedule_alerts();
        self.sync_idle();
        self.sync_clipboard();
        self.sync_notify_daemon();
        self.sync_listeners();
        self.open_keyboards();
        self.check_output();
        self.watch_config_dirs();
        if !self.notify_cards.is_empty() {
            self.sync_notify_surface();
        }
    }

    fn start_margin(&self, w: u32, h: u32) -> i32 {
        start_margin_for(self.side, self.t, w, h, self.monitor(), render::look().edge_margin as f64)
    }

    fn cur_size(&self) -> (u32, u32) {
        let (w, h) = render::metrics(&self.fonts, &self.entries, self.side, self.osd.as_ref());
        if self.osd.is_none() && self.shape == Shape::Strip {
            let s = render::look().strip as u32;
            return if self.side.horizontal() { (w, s) } else { (s, h) };
        }
        (w, h)
    }

    fn strip(&self) -> Option<f32> {
        (self.osd.is_none() && self.shape != Shape::Full).then_some(render::look().strip)
    }

    // ---- contract / expand
    fn arm(&mut self, ms: u64, step: Step) {
        self.disarm();
        self.shape_timer = self
            .lh
            .insert_source(Timer::from_duration(Duration::from_millis(ms)), move |_, _, app| {
                app.shape_timer = None;
                app.on_step(step);
                TimeoutAction::Drop
            })
            .ok();
    }

    fn disarm(&mut self) {
        if let Some(t) = self.shape_timer.take() {
            self.lh.remove(t);
        }
    }

    fn busy(&self) -> bool {
        self.dragging || self.drag.is_some() || self.menu.is_some()
    }

    fn set_shape(&mut self, s: Shape) {
        if self.shape != s {
            let was_paused = self.is_paused();
            self.shape = s;
            let now_paused = self.is_paused();
            if was_paused && !now_paused {
                for it in &mut self.registry {
                    it.due = None;
                    it.reset_adaptive();
                }
                self.tick();
                self.reschedule();
                return;
            } else if !was_paused && now_paused {
                if let Some(t) = self.tick_timer.take() {
                    self.lh.remove(t);
                }
                self.arm_clock();
            }
            if self.cur_size() != self.size {
                self.place();
            } else {
                self.draw();
            }
        }
    }

    fn on_step(&mut self, st: Step) {
        if self.busy() {
            return;
        }
        match st {
            Step::Contract => {
                if self.shape == Shape::Full && self.hover {
                    self.set_shape(Shape::Strip);
                    self.arm(self.settings.behavior.hold_ms, Step::Probe);
                }
            }
            Step::Probe => {
                if self.shape == Shape::Strip {
                    self.set_shape(Shape::Probe);
                    self.arm(150, Step::Expand);
                }
            }
            Step::Expand => {
                if self.shape == Shape::Probe {
                    self.backoff = self.settings.behavior.hold_ms;
                    self.set_shape(Shape::Full);
                }
            }
        }
    }

    fn pointer_enter(&mut self) {
        self.hover = true;
        if self.busy() {
            return;
        }
        match self.shape {
            Shape::Full => {
                if self.settings.behavior.contract && !self.auto_hide() {
                    self.arm(self.settings.behavior.hover_delay_ms, Step::Contract);
                }
            }
            Shape::Probe => {
                // still under the bar's full area: stay contracted, and look again later
                self.set_shape(Shape::Strip);
                self.backoff = (self.backoff * 2).min(8000);
                self.arm(self.backoff, Step::Probe);
            }
            Shape::Strip => self.disarm(),
        }
    }

    fn pointer_leave(&mut self) {
        self.hover = false;
        if self.busy() {
            return;
        }
        match self.shape {
            Shape::Full => self.disarm(),
            Shape::Strip => self.arm(self.settings.behavior.hold_ms, Step::Probe),
            Shape::Probe => {}
        }
    }

    /// After a drag or the menu: carry on with the normal contract / expand cycle.
    fn settle(&mut self) {
        match self.shape {
            Shape::Strip => self.arm(self.settings.behavior.hold_ms, Step::Probe),
            Shape::Full if self.hover && self.settings.behavior.contract && !self.auto_hide() => self.arm(300, Step::Contract),
            _ => {}
        }
    }

    // ---- tick timer
    fn reschedule(&mut self) {
        if let Some(t) = self.tick_timer.take() {
            self.lh.remove(t);
        }
        self.arm_clock();
        if self.is_paused() {
            return;
        }
        let d = self.next_delay();
        self.tick_timer = self
            .lh
            .insert_source(Timer::from_duration(d), |_, _, app| {
                if app.is_paused() {
                    app.tick_timer = None;
                    return TimeoutAction::Drop;
                }
                app.tick();
                TimeoutAction::ToDuration(app.next_delay())
            })
            .ok();
    }

    fn place(&mut self) {
        self.scale = self.chosen().map_or(1, |o| o.scale);
        let (w, h) = self.cur_size();
        let m = self.start_margin(w, h);
        let Some(layer) = &self.layer else { return };
        let edge = match self.side {
            Side::Top => Anchor::TOP,
            Side::Bottom => Anchor::BOTTOM,
            Side::Left => Anchor::LEFT,
            Side::Right => Anchor::RIGHT,
        };
        let gap = self.pill_gap() as i32;
        let (top, right, bottom, left) = match self.side {
            Side::Top => (gap, 0, 0, m),
            Side::Bottom => (0, 0, gap, m),
            Side::Left => (m, 0, 0, gap),
            Side::Right => (m, gap, 0, 0),
        };
        layer.set_anchor(edge | if self.side.horizontal() { Anchor::LEFT } else { Anchor::TOP });
        layer.set_margin(top, right, bottom, left);
        layer.set_size(w, h);
        self.size = (w, h);
        layer.commit();
        if self.configured {
            self.draw();
        }
    }

    /// Distance between the bar and its screen edge.
    fn pill_gap(&self) -> f32 {
        let p = render::look().pill;
        if p.floating { p.margin } else { 0.0 }
    }

    fn set_pos(&mut self, side: Side, t: f64) {
        self.side = side;
        self.t = (t.clamp(0.0, 1.0) * 10000.0).round() / 10000.0;
        self.conf.set_pos(self.side, self.t);
        self.conf.save();
        self.place();
    }

    fn draw(&mut self) {
        let (w, h) = self.size;
        let strip = self.strip();
        let Some(layer) = &self.layer else { return };
        if w == 0 || h == 0 {
            return;
        }
        let depth = if self.side.horizontal() { h } else { w };
        let offset = ((1.0 - self.reveal) * (depth * self.scale.max(1) as u32) as f32).round() as u32;
        let click_through = self.auto_hide() && self.osd.is_none() && !self.busy();
        let key = RenderKey {
            offset,
            click_through,
            entries: self.entries.clone(),
            osd: self.osd.clone(),
            strip,
            side: self.side,
            size: self.size,
            scale: self.scale,
            dragging: self.dragging,
            refreshing: self.refreshing,
            theme: self.theme.clone(),
        };
        if self.last_render.as_ref() == Some(&key) {
            return;
        }
        let sc = self.scale.max(1) as u32;
        let (bw, bh) = (w * sc, h * sc);
        let Ok((buffer, canvas)) = self.pool.create_buffer(bw as i32, bh as i32, (bw * 4) as i32, wl_shm::Format::Argb8888) else {
            return;
        };
        self.last_render = Some(key);
        canvas.fill(0);
        if !self.refreshing {
            if let Some(mut pm) = PixmapMut::from_bytes(canvas, bw, bh) {
                render::render(&mut pm, &self.theme, &self.fonts, self.side, &self.entries, self.osd.as_ref(), strip, sc as f32);
            }
        }
        slide_off(canvas, bw as usize, bh as usize, self.side, offset as usize);
        let dim = if self.dragging { 0.45 } else { 1.0 };
        for px in canvas.chunks_exact_mut(4) {
            px.swap(0, 2); // RGBA -> BGRA (wl_shm Argb8888, little endian)
            if dim < 1.0 {
                for b in px.iter_mut() {
                    *b = (*b as f32 * dim) as u8; // premultiplied, so scaling all four dims the whole bar
                }
            }
        }
        let surf = layer.wl_surface();
        {
            let p = render::look().pill;
            let opacity = if self.osd.is_some() { p.popup_opacity.or(p.opacity) } else { p.opacity }.unwrap_or(self.theme.bg_a);
            self.blur.apply(&self.compositor, &self.qh, surf, p.blur, opacity * dim, canvas, bw, sc);
        }
        surf.set_buffer_scale(sc as i32);
        surf.damage_buffer(0, 0, bw as i32, bh as i32);
        // While hidden, clicks go to whatever is underneath.
        if click_through {
            if let Ok(empty) = Region::new(&self.compositor) {
                surf.set_input_region(Some(empty.wl_region()));
            }
        } else {
            surf.set_input_region(None);
        }
        let _ = buffer.attach_to(surf);
        layer.commit();
    }

    // ---- popups
    fn sync_notify_daemon(&mut self) {
        if self.settings.notifications.enabled {
            if self.dbus_notify.is_none() {
                self.dbus_notify = dbus_notify::start(self.tx.clone());
            }
        } else {
            self.dbus_notify = None;
            for mut n in self.notify_cards.drain(..) {
                if let Some(t) = n.timer.take() {
                    self.lh.remove(t);
                }
            }
            self.notify_layer = None;
            self.notify_configured = false;
            self.notify_size = (0, 0);
        }
    }

    fn on_notify(&mut self, inc: dbus_notify::IncomingNotify) {
        let cfg = &self.settings.notifications;
        self.notify_history
            .push_desktop(&inc.app_name, &inc.summary, &inc.body, inc.urgency, cfg.history_max);
        if cfg.dnd {
            return;
        }
        let id = inc.id;
        if let Some(pos) = self.notify_cards.iter().position(|n| n.card.id == id) {
            let mut old = self.notify_cards.remove(pos);
            if let Some(t) = old.timer.take() {
                self.lh.remove(t);
            }
        }
        let timeout_ms = if cfg.ignore_timeout {
            (cfg.timeout_ms > 0).then_some(cfg.timeout_ms)
        } else if inc.timeout_ms == 0 {
            None
        } else if inc.timeout_ms > 0 {
            Some(inc.timeout_ms as u64)
        } else if cfg.timeout_ms == 0 {
            None
        } else {
            Some(cfg.timeout_ms)
        };
        let timer = timeout_ms.and_then(|ms| {
            self.lh
                .insert_source(Timer::from_duration(Duration::from_millis(ms)), move |_, _, app| {
                    app.dismiss_notify(id, 1);
                    TimeoutAction::Drop
                })
                .ok()
        });
        let image = cfg.images
            .then(|| crate::images::thumbnail(inc.image_data.as_ref(), &inc.image_path, &inc.app_icon, cfg.image_size * 2))
            .flatten()
            .map(std::sync::Arc::new);
        let card = render::NotifyCard {
            image,
            id,
            app: inc.app_name,
            summary: inc.summary,
            body: inc.body,
            time: items::strftime("%H:%M"),
            urgency: inc.urgency,
            actions: inc.actions,
        };
        match cfg.sort {
            settings::NotifySort::Newest => self.notify_cards.insert(0, ActiveNotify { card, timer }),
            settings::NotifySort::Oldest => self.notify_cards.push(ActiveNotify { card, timer }),
        }
        while self.notify_cards.len() > cfg.max_visible {
            let evicted = match cfg.sort {
                settings::NotifySort::Newest => self.notify_cards.pop(),
                settings::NotifySort::Oldest => (!self.notify_cards.is_empty()).then(|| self.notify_cards.remove(0)),
            };
            if let Some(mut old) = evicted {
                if let Some(t) = old.timer.take() {
                    self.lh.remove(t);
                }
                if let Some(h) = &self.dbus_notify {
                    h.emit_closed(old.card.id, 1);
                }
            }
        }
        self.sync_notify_surface();
    }

    fn dismiss_notify(&mut self, id: u32, reason: u32) {
        if let Some(pos) = self.notify_cards.iter().position(|n| n.card.id == id) {
            let mut old = self.notify_cards.remove(pos);
            if let Some(t) = old.timer.take() {
                self.lh.remove(t);
            }
            if let Some(h) = &self.dbus_notify {
                h.emit_closed(id, reason);
            }
            if self.notify_hover == Some(id) {
                self.notify_hover = None;
            }
            self.sync_notify_surface();
        }
    }

    fn dismiss_all_notify(&mut self, reason: u32) {
        for mut old in self.notify_cards.drain(..) {
            if let Some(t) = old.timer.take() {
                self.lh.remove(t);
            }
            if let Some(h) = &self.dbus_notify {
                h.emit_closed(old.card.id, reason);
            }
        }
        self.notify_hover = None;
        self.sync_notify_surface();
    }

    fn sync_notify_surface(&mut self) {
        if self.notify_cards.is_empty() {
            self.notify_layer = None;
            self.notify_configured = false;
            self.notify_size = (0, 0);
            return;
        }
        let cfg = &self.settings.notifications;
        let cards: Vec<render::NotifyCard> = self.notify_cards.iter().map(|n| n.card.clone()).collect();
        let (size, _) = render::notify_layout(&self.fonts, &cards, cfg);
        let anchor = match cfg.position {
            settings::NotifyPos::TopRight => Anchor::TOP | Anchor::RIGHT,
            settings::NotifyPos::TopLeft => Anchor::TOP | Anchor::LEFT,
            settings::NotifyPos::BottomRight => Anchor::BOTTOM | Anchor::RIGHT,
            settings::NotifyPos::BottomLeft => Anchor::BOTTOM | Anchor::LEFT,
            settings::NotifyPos::TopCenter => Anchor::TOP,
            settings::NotifyPos::BottomCenter => Anchor::BOTTOM,
            settings::NotifyPos::CenterLeft => Anchor::LEFT,
            settings::NotifyPos::CenterRight => Anchor::RIGHT,
            settings::NotifyPos::Center => Anchor::empty(),
        };
        let (mx, my) = (cfg.margin_x, cfg.margin_y);
        let layer_kind = if self.settings.behavior.over_fullscreen || cards.iter().any(|c| c.urgency >= 2) {
            Layer::Overlay
        } else {
            Self::shell_layer(cfg.layer)
        };
        if self.notify_layer.is_none() {
            let outs = self.outputs();
            let out = cfg
                .output
                .as_ref()
                .and_then(|name| outs.into_iter().find(|o| &o.name == name))
                .or_else(|| self.chosen());
            let surface = self.compositor.create_surface(&self.qh);
            let layer = self
                .layer_shell
                .create_layer_surface(&self.qh, surface, layer_kind, Some("apill-notify"), out.as_ref().map(|o| &o.output));
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            layer.set_exclusive_zone(-1);
            layer.set_anchor(anchor);
            layer.set_margin(my, mx, my, mx);
            layer.set_size(size.0, size.1);
            layer.commit();
            self.notify_layer = Some(layer);
            self.notify_configured = false;
            self.notify_size = size;
        } else if let Some(layer) = &self.notify_layer {
            layer.set_layer(layer_kind);
            layer.set_anchor(anchor);
            layer.set_margin(my, mx, my, mx);
            if size != self.notify_size {
                layer.set_size(size.0, size.1);
                self.notify_size = size;
            }
            layer.commit();
            if self.notify_configured {
                self.draw_notifications();
            }
        }
    }

    fn draw_notifications(&mut self) {
        let Some(layer) = &self.notify_layer else { return };
        let (w, h) = self.notify_size;
        if w == 0 || h == 0 || self.notify_cards.is_empty() {
            return;
        }
        let sc = self.scale.max(1) as u32;
        let (bw, bh) = (w * sc, h * sc);
        let Ok((buffer, canvas)) = self.pool.create_buffer(bw as i32, bh as i32, (bw * 4) as i32, wl_shm::Format::Argb8888) else {
            return;
        };
        let cfg = &self.settings.notifications;
        let cards: Vec<render::NotifyCard> = self.notify_cards.iter().map(|n| n.card.clone()).collect();
        if let Some(mut pm) = PixmapMut::from_bytes(canvas, bw, bh) {
            render::render_notifications(&mut pm, &self.theme, &self.fonts, &cards, cfg, self.notify_hover, sc as f32);
        }
        for px in canvas.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let surf = layer.wl_surface();
        self.blur.apply(&self.compositor, &self.qh, surf, cfg.blur, cfg.opacity.unwrap_or(self.theme.bg_a), canvas, bw, sc);
        surf.set_buffer_scale(sc as i32);
        surf.damage_buffer(0, 0, bw as i32, bh as i32);
        let _ = buffer.attach_to(surf);
        layer.commit();
    }

    fn osd_on(&self, kind: &str) -> bool {
        self.conf.osd_on(kind)
    }

    /// Show an internal bar OSD popup (volume, brightness, song, mic, caps, battery warning).
    /// Intentionally NOT written to `notifications.json` — only real D-Bus notifications are logged.
    fn show_osd(&mut self, o: Osd) {
        if !self.configured {
            return;
        }
        self.osd = Some(o);
        self.leaving = false;
        if let Some(t) = self.osd_timer.take() {
            self.lh.remove(t);
        }
        self.osd_timer = self
            .lh
            .insert_source(Timer::from_duration(Duration::from_millis(self.settings.behavior.popup_ms)), |_, _, app| {
                app.osd_timer = None;
                app.hide_osd();
                TimeoutAction::Drop
            })
            .ok();
        if self.cur_size() != self.size {
            self.place();
        } else {
            self.draw();
        }
        self.animate();
    }

    fn hide_osd(&mut self) {
        if self.auto_hide() {
            self.leaving = true;
            self.animate();
            return;
        }
        self.osd = None;
        self.tick();
    }

    fn probe_volume(&mut self, force: bool) {
        self.vol_pending = false;
        let Some(cur) = read_volume() else { return };
        let first = self.last_vol.is_none();
        let changed = Some(cur) != self.last_vol;
        self.last_vol = Some(cur);
        if ((changed && !first) || force) && self.osd_on("volume") {
            let (pct, mute) = cur;
            self.show_osd(Osd {
                kind: OsdKind::Volume,
                ci: self.settings.popup_ci[0],
                frac: pct.min(100) as f32 / 100.0,
                mute,
                text: if mute { "mute".into() } else { pct.to_string() },
                glyph: Glyph::None,
            });
        }
    }

    fn probe_mic(&mut self, force: bool) {
        self.mic_pending = false;
        let Some(muted) = read_mic_muted() else { return };
        let first = self.last_mic.is_none();
        let changed = Some(muted) != self.last_mic;
        self.last_mic = Some(muted);
        if ((changed && !first) || force) && self.osd_on("mic") {
            let (g, t) = if muted { (Glyph::MicOff, "Mic muted") } else { (Glyph::Mic, "Mic on") };
            self.show_osd(Osd::notice(g, self.settings.popup_ci[0], t));
        }
    }

    fn on_caps(&mut self, on: bool) {
        let first = self.caps_last.is_none();
        if self.caps_last == Some(on) {
            return;
        }
        self.caps_last = Some(on);
        if !first && self.osd_on("caps") {
            let (g, t) = if on { (Glyph::CapsOn, "Caps Lock on") } else { (Glyph::CapsOff, "Caps Lock off") };
            self.show_osd(Osd::notice(g, self.settings.popup_ci[1], t));
        }
    }

    // ---- low-battery alerts: one check a minute, and only if alerts are configured
    fn reschedule_alerts(&mut self) {
        if let Some(t) = self.alert_timer.take() {
            self.lh.remove(t);
        }
        if self.settings.alerts.is_empty() || items::battery_now().is_none() {
            return;
        }
        self.alert_fired = vec![false; self.settings.alerts.len()];
        // once a minute (APILL_ALERT_SECS only exists so tests do not have to wait)
        let every = Duration::from_secs(std::env::var("APILL_ALERT_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(60));
        self.alert_timer = self
            .lh
            .insert_source(Timer::from_duration(Duration::from_secs(3).min(every)), move |_, _, app| {
                app.check_alerts();
                TimeoutAction::ToDuration(every)
            })
            .ok();
    }

    fn check_alerts(&mut self) {
        let alerts = self.settings.alerts.clone();
        let Some((level, discharging)) = items::battery_now() else { return };
        if self.alert_fired.len() != alerts.len() {
            self.alert_fired = vec![false; alerts.len()];
        }
        if !discharging {
            self.alert_fired.iter_mut().for_each(|f| *f = false);
            return;
        }
        for (i, a) in alerts.iter().enumerate() {
            if level > a.percent + 2 {
                self.alert_fired[i] = false; // climbed back above it: arm again
            }
        }
        // alerts are sorted high to low: fire the lowest threshold that is crossed and not yet fired
        let crossed: Vec<usize> = (0..alerts.len()).filter(|&i| level <= alerts[i].percent).collect();
        if let Some(&worst) = crossed.iter().rev().find(|&&i| !self.alert_fired[i]) {
            for &i in &crossed {
                self.alert_fired[i] = true;
            }
            self.show_osd(Osd::notice(Glyph::Battery, 0, format!("Battery low: {level}%")));
            if let Some(cmd) = &alerts[worst].command {
                spawn_detached(cmd);
            }
        }
    }

    fn probe_brightness(&mut self, force: bool) {
        self.bri_pending = false;
        let Some(cur) = read_brightness() else { return };
        let first = self.last_bri.is_none();
        let changed = Some(cur) != self.last_bri;
        self.last_bri = Some(cur);
        if ((changed && !first) || force) && self.osd_on("brightness") {
            self.show_osd(Osd { kind: OsdKind::Brightness, ci: self.settings.popup_ci[1], frac: cur as f32 / 100.0, mute: false, text: cur.to_string(), glyph: Glyph::None });
        }
    }

    fn on_msg(&mut self, m: Msg) {
        match m {
            Msg::Placed(r) => self.finish_refresh(r),
            Msg::Clip(t) => self.clip_push(t),
            Msg::Notify(inc) => self.on_notify(inc),
            Msg::CloseNotify(id) => self.dismiss_notify(id, 3),
            Msg::Custom(id, text) => {
                if let Some(it) = self.registry.iter_mut().find(|i| i.id == id) {
                    let changed = it.txt != text;
                    it.record_sample(changed);
                    if changed {
                        it.txt = text;
                        self.tick();
                    }
                }
            }
            Msg::ServerPoke => {
                self.on_msg(Msg::VolPoke);
                self.on_msg(Msg::MicPoke);
            }
            Msg::MicPoke => {
                if !self.mic_pending {
                    self.mic_pending = true;
                    let _ = self.lh.insert_source(Timer::from_duration(Duration::from_millis(70)), |_, _, app| {
                        app.probe_mic(false);
                        TimeoutAction::Drop
                    });
                }
            }
            Msg::VolPoke => {
                if !self.vol_pending {
                    self.vol_pending = true;
                    let _ = self.lh.insert_source(Timer::from_duration(Duration::from_millis(70)), |_, _, app| {
                        app.probe_volume(false);
                        TimeoutAction::Drop
                    });
                }
            }
            Msg::Song(artist, title) => {
                let key = (artist.clone(), title.clone());
                if title.is_empty() || self.last_song.as_ref() == Some(&key) {
                    return;
                }
                self.last_song = Some(key);
                if self.osd_on("music") {
                    let text = if artist.is_empty() { title } else { format!("{artist} \u{2013} {title}") };
                    self.show_osd(Osd { kind: OsdKind::Music, ci: self.settings.popup_ci[2], frac: 0.0, mute: false, text, glyph: Glyph::None });
                }
            }
        }
    }

    fn on_bri_event(&mut self) {
        if !self.bri_pending {
            self.bri_pending = true;
            let _ = self.lh.insert_source(Timer::from_duration(Duration::from_millis(60)), |_, _, app| {
                app.probe_brightness(false);
                TimeoutAction::Drop
            });
        }
    }

    // ---- dragging
    fn origin(&self) -> (f64, f64) {
        let (x, y) = origin_for(self.side, self.t, self.size.0, self.size.1, self.monitor(), render::look().edge_margin as f64);
        let gap = self.pill_gap() as f64;
        match self.side {
            Side::Top => (x, y + gap),
            Side::Bottom => (x, y - gap),
            Side::Left => (x + gap, y),
            Side::Right => (x - gap, y),
        }
    }

    /// Drop anywhere: the nearest screen edge wins, the bar is centred on the drop point along it
    /// (with a small magnet to the middle of the edge).
    fn snap(&self, px: f64, py: f64, size: (i32, i32)) -> (Side, f64) {
        let (gw, gh) = (size.0 as f64, size.1 as f64);
        let d = [(Side::Left, px), (Side::Right, gw - px), (Side::Top, py), (Side::Bottom, gh - py)];
        let side = d.iter().min_by(|a, b| a.1.partial_cmp(&b.1).unwrap()).unwrap().0;
        let mut t = if side.horizontal() { px / gw } else { py / gh };
        if (t - 0.5).abs() < 0.03 {
            t = 0.5;
        }
        (side, t.clamp(0.0, 1.0))
    }

    fn set_cursor(&self, conn: &Connection, icon: CursorIcon) {
        if let Some(p) = &self.pointer {
            let _ = p.set_cursor(conn, icon);
        }
    }

    // ---- smart placement
    /// The seat comes straight from the registry: relying on capability events fails on a seat with
    /// no input devices yet, and idle rules and clipboard history only need the seat itself.
    fn ensure_seat(&mut self) {
        if self.wl_seat.is_none() {
            self.wl_seat = self.seat_state.seats().next();
        }
        if self.wl_seat.is_some() {
            self.sync_idle();
            self.sync_clipboard();
        }
    }

    fn start_refresh(&mut self) {
        if self.refreshing || !self.configured || self.busy() {
            return;
        }
        self.refreshing = true;
        self.disarm();
        self.draw(); // fully transparent: keeps the bar out of the screenshot
        let _ = self.lh.insert_source(Timer::from_duration(Duration::from_millis(250)), |_, _, app| {
            app.run_shot();
            TimeoutAction::Drop
        });
    }

    fn run_shot(&mut self) {
        let Some(o) = self.chosen() else {
            self.refreshing = false;
            self.draw();
            return;
        };
        let wh = render::metrics(&self.fonts, &self.entries, Side::Bottom, None);
        let vh = render::metrics(&self.fonts, &self.entries, Side::Left, None);
        let (cur, tx, margin) = ((self.side, self.t), self.tx.clone(), render::look().edge_margin as f64);
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Placed(pick_position(o.pos, o.size, wh, vh, cur, margin)));
        });
    }

    fn finish_refresh(&mut self, res: Option<(Side, f64)>) {
        self.refreshing = false;
        match res {
            Some((side, t)) => self.set_pos(side, t),
            None => {
                eprintln!("refresh failed (is grim installed?) - keeping the old spot");
                self.draw();
            }
        }
        self.settle();
    }

    // ---- context menu
    fn open_menu(&mut self, x: f64, y: f64, serial: u32) {
        if self.menu.is_some() {
            return;
        }
        let mut rows: Vec<MenuRow> = vec![];
        let mut acts: Vec<Option<Act>> = vec![];
        let push = |rows: &mut Vec<MenuRow>, acts: &mut Vec<Option<Act>>, label: &str, checked: Option<bool>, radio: bool, act: Option<Act>| {
            rows.push(MenuRow { label: label.into(), checked, radio, sep: act.is_none() && label.is_empty() });
            acts.push(act);
        };
        let on = self.conf.items();
        for it in self.registry.iter().filter(|i| i.available()) {
            push(&mut rows, &mut acts, &it.label, Some(on.iter().any(|i| *i == it.id)), false, Some(Act::Item(it.id.clone())));
        }
        push(&mut rows, &mut acts, "", None, false, None);
        for (k, label) in [("volume", "Volume popup"), ("brightness", "Brightness popup"), ("music", "Song popup")] {
            push(&mut rows, &mut acts, label, Some(self.osd_on(k)), false, Some(Act::Osd(k)));
        }
        push(&mut rows, &mut acts, "Show over fullscreen", Some(self.settings.behavior.over_fullscreen), false, Some(Act::Fullscreen));
        let outs = self.outputs();
        if outs.len() > 1 {
            push(&mut rows, &mut acts, "", None, false, None);
            for o in &outs {
                push(&mut rows, &mut acts, &format!("Monitor: {}", o.name), Some(Some(&o.name) == self.layer_out.as_ref()), true, Some(Act::Monitor(o.name.clone())));
            }
        }
        if self.settings.clipboard.is_some() {
            push(&mut rows, &mut acts, "Clipboard history", None, false, Some(Act::Clipboard));
        }
        push(&mut rows, &mut acts, "", None, false, None);
        push(&mut rows, &mut acts, "Refresh position", None, false, Some(Act::Refresh));
        push(&mut rows, &mut acts, "Quit", None, false, Some(Act::Quit));

        let size = render::menu_size(&self.fonts, &rows);
        let (Some(layer), Some(seat)) = (&self.layer, &self.seat) else { return };
        let Ok(pos) = XdgPositioner::new(&self.xdg) else { return };
        pos.set_size(size.0 as i32, size.1 as i32);
        let (sw, sh) = (self.size.0 as i32, self.size.1 as i32);
        let (ax, ay) = (x as i32, y as i32);
        // open away from the screen edge the bar sits on, at the pointer
        let (rect, anchor, grav) = match self.side {
            Side::Bottom => ((ax, 0, 1, sh), PAnchor::Top, PGravity::TopRight),
            Side::Top => ((ax, 0, 1, sh), PAnchor::Bottom, PGravity::BottomRight),
            Side::Left => ((0, ay, sw, 1), PAnchor::Right, PGravity::BottomRight),
            Side::Right => ((0, ay, sw, 1), PAnchor::Left, PGravity::BottomLeft),
        };
        pos.set_anchor_rect(rect.0, rect.1, rect.2, rect.3);
        pos.set_anchor(anchor);
        pos.set_gravity(grav);
        pos.set_constraint_adjustment(15); // slide + flip so it always fits on screen
        let surface = Surface::new(&self.compositor, &self.qh).ok();
        let Some(surface) = surface else { return };
        let Ok(popup) = Popup::from_surface(None, &pos, &self.qh, surface, &self.xdg) else { return };
        layer.get_popup(popup.xdg_popup());
        popup.xdg_popup().grab(seat, serial);
        popup.wl_surface().commit();
        self.menu = Some(Menu { popup, rows, acts, size, hover: None });
    }

    fn draw_menu(&mut self) {
        let Some(m) = &self.menu else { return };
        let (w, h) = m.size;
        let sc = self.scale.max(1) as u32;
        let (bw, bh) = (w * sc, h * sc);
        let Ok((buffer, canvas)) = self.pool.create_buffer(bw as i32, bh as i32, (bw * 4) as i32, wl_shm::Format::Argb8888) else { return };
        if let Some(mut pm) = PixmapMut::from_bytes(canvas, bw, bh) {
            render::render_menu(&mut pm, &self.theme, &self.fonts, &m.rows, m.hover, sc as f32);
        }
        for px in canvas.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let surf = m.popup.wl_surface();
        let win = render::look().menu;
        self.blur.apply(&self.compositor, &self.qh, surf, win.blur, win.opacity, canvas, bw, sc);
        surf.set_buffer_scale(sc as i32);
        surf.damage_buffer(0, 0, bw as i32, bh as i32);
        let _ = buffer.attach_to(surf);
        surf.commit();
    }

    fn menu_hover(&mut self, hit: Option<usize>) {
        if let Some(m) = &mut self.menu {
            if m.hover != hit {
                m.hover = hit;
                self.draw_menu();
            }
        }
    }

    fn close_menu(&mut self) {
        if self.menu.take().is_some() {
            self.settle();
        }
    }

    fn menu_activate(&mut self, i: usize) {
        let act = self.menu.as_mut().and_then(|m| m.acts.get_mut(i).and_then(|a| a.take()));
        self.close_menu();
        match act {
            Some(Act::Item(id)) => {
                let mut items = self.conf.items();
                if let Some(p) = items.iter().position(|x| *x == id) {
                    items.remove(p);
                } else {
                    items.push(id);
                    let order: Vec<&str> = self.registry.iter().map(|i| i.id.as_str()).collect();
                    items.sort_by_key(|i| order.iter().position(|o| o == i));
                }
                self.conf.set_items(&items);
                self.conf.save();
                self.sync_listeners();
                self.tick();
                self.reschedule();
            }
            Some(Act::Osd(k)) => {
                let on = !self.osd_on(k);
                self.conf.set_osd(k, on);
                self.conf.save();
            }
            Some(Act::Fullscreen) => {
                let on = !self.settings.behavior.over_fullscreen;
                self.settings.behavior.over_fullscreen = on;
                self.conf.set_behavior("show_over_fullscreen", on);
                self.conf.save();
                self.apply_layer();
            }
            Some(Act::Monitor(n)) => self.set_monitor(&n),
            Some(Act::Refresh) => self.start_refresh(),
            Some(Act::Clipboard) => self.clip_open(),
            Some(Act::Quit) => self.exit = true,
            None => {}
        }
    }

    fn stats(&self) -> String {
        let pages: f64 = std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse().ok())
            .unwrap_or(0.0);
        let rss = pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as f64 / 1048576.0;
        let cpu = unsafe {
            let mut ts: libc::timespec = std::mem::zeroed();
            libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts);
            ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
        };
        let up = self.started.elapsed().as_secs_f64().max(1e-6);
        let (h, rem) = ((up as u64) / 3600, (up as u64) % 3600);
        format!(
            "memory {rss:.1} MiB | cpu {cpu:.2}s used in {h}h{:02}m = {:.3}% of one core | refreshes {}",
            rem / 60,
            100.0 * cpu / up,
            self.ticks
        )
    }

    fn handle(&mut self, cmd: &str) -> String {
        let p: Vec<&str> = cmd.split_whitespace().collect();
        match p.as_slice() {
            ["ping"] => return "pong".into(),
            ["stats"] => return self.stats(),
            ["quit"] => self.exit = true,
            ["hide"] => return self.hide_cmd("toggle"),
            ["hide", mode] => return self.hide_cmd(mode),
            ["move", side, rest @ ..] => {
                if let ([c, o], false) = (p[1..].to_vec().as_slice(), rest.is_empty()) {
                    // old syntax: move tl|tr|bl|br h|v
                    if ["tl", "tr", "bl", "br"].contains(c) && ["h", "v"].contains(o) {
                        let (sd, t) = config::legacy_pos(c, o);
                        self.set_pos(sd, t);
                        return "ok".into();
                    }
                }
                if let Some(side) = Side::parse(side) {
                    let t = match rest.first() {
                        Some(&"start") => Some(0.0),
                        Some(&"center") | None => Some(0.5),
                        Some(&"end") => Some(1.0),
                        Some(v) => v.parse::<f64>().ok(),
                    };
                    if let Some(t) = t {
                        self.set_pos(side, t);
                    }
                }
            }
            ["update", id, text @ ..] => return self.update_cmd(id, text),
            ["osd", "volume"] => self.probe_volume(true),
            ["osd", "brightness"] => self.probe_brightness(true),
            ["clipboard", rest @ ..] => return self.clip_ipc(rest),
            ["notifications"] => return self.notify_history.format_lines(),
            ["notifications", "json"] => return self.notify_history.to_json(),
            ["notifications", "clear"] => {
                self.notify_history.clear();
                return "ok".into();
            }
            ["notifications", "dnd"] => {
                return if self.settings.notifications.dnd { "on" } else { "off" }.into();
            }
            ["notifications", "dnd", mode] => {
                let dnd = match *mode {
                    "on" | "true" => true,
                    "off" | "false" => false,
                    "toggle" => !self.settings.notifications.dnd,
                    _ => return "usage: apill notifications dnd [on|off|toggle]".into(),
                };
                self.settings.notifications.dnd = dnd;
                return if dnd { "on" } else { "off" }.into();
            }
            ["monitor"] => return self.monitor_cmd(None),
            ["monitor", a] => return self.monitor_cmd(Some(a)),
            ["refresh"] => self.start_refresh(),
            _ => {}
        }
        "ok".into()
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.check_output();
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.check_output(); // size or name may have changed
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.check_output();
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.clip.ui.as_ref().is_some_and(|u| u.layer.wl_surface() == layer.wl_surface()) {
            self.clip_close();
            return;
        }
        if self.notify_layer.as_ref().is_some_and(|l| l.wl_surface() == layer.wl_surface()) {
            for mut n in self.notify_cards.drain(..) {
                if let Some(t) = n.timer.take() {
                    self.lh.remove(t);
                }
            }
            self.notify_layer = None;
            self.notify_configured = false;
            return;
        }
        if let Some(i) = self.corners.iter().position(|k| k.layer.wl_surface() == layer.wl_surface()) {
            self.corners.remove(i); // its monitor went away; rebuilt on the next output event
            self.corner_key.clear();
            return;
        }
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, c: LayerSurfaceConfigure, _: u32) {
        if self.clip.ui.as_ref().is_some_and(|u| u.layer.wl_surface() == layer.wl_surface()) {
            self.clip_draw();
            return;
        }
        if self.notify_layer.as_ref().is_some_and(|l| l.wl_surface() == layer.wl_surface()) {
            if c.new_size.0 > 0 && c.new_size.1 > 0 {
                self.notify_size = c.new_size;
            }
            self.notify_configured = true;
            self.draw_notifications();
            return;
        }
        if let Some(k) = self.corners.iter().find(|k| k.layer.wl_surface() == layer.wl_surface()) {
            let sz = self.settings.corners.size as i32;
            let s = k.layer.wl_surface();
            let _ = k.buf.attach_to(s);
            s.damage_buffer(0, 0, sz, sz);
            k.layer.commit();
            return;
        }
        if c.new_size.0 > 0 && c.new_size.1 > 0 {
            self.size = c.new_size;
        }
        self.configured = true;
        self.draw();
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        self.wl_seat = Some(seat);
        self.sync_idle();
    }
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if std::env::var_os("APILL_DEBUG").is_some() {
            eprintln!("[apill] seat capability: {cap:?}");
        }
        if self.wl_seat.is_none() {
            // `new_seat` is not called for a seat that already existed at startup, so take it here
            self.wl_seat = Some(seat.clone());
            self.sync_idle();
            self.sync_clipboard();
        }
        if cap == Capability::Keyboard && self.kbd.is_none() {
            self.kbd = Some(seat.get_keyboard(qh, ())); // raw key events only: we just need Escape
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.seat = Some(seat.clone());
            let surf = self.compositor.create_surface(qh);
            self.pointer = self.seat_state.get_pointer_with_theme(qh, &seat, self.shm.wl_shm(), surf, ThemeSpec::System).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer {
            self.pointer = None;
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, conn: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            let (x, y) = e.position;
            // events for the clipboard picker
            if self.clip.ui.as_ref().is_some_and(|u| u.layer.wl_surface() == &e.surface) {
                let hit = self.clip.ui.as_ref().and_then(|u| render::clip_hit(u.rows.len(), y));
                match e.kind {
                    PointerEventKind::Enter { .. } => self.set_cursor(conn, CursorIcon::Default),
                    PointerEventKind::Leave { .. } => self.clip_hover(None),
                    PointerEventKind::Motion { .. } => self.clip_hover(hit),
                    PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                        if let Some(i) = hit {
                            self.clip_pick(i);
                        }
                    }
                    _ => {}
                }
                continue;
            }
            // events for the notification stack
            if self.notify_layer.as_ref().is_some_and(|l| l.wl_surface() == &e.surface) {
                let cfg = &self.settings.notifications;
                let cards: Vec<render::NotifyCard> = self.notify_cards.iter().map(|n| n.card.clone()).collect();
                let (_, layouts) = render::notify_layout(&self.fonts, &cards, cfg);
                let hit_card = layouts.iter().find(|l| y >= l.y as f64 && y <= (l.y + l.h) as f64);
                match e.kind {
                    PointerEventKind::Enter { .. } => self.set_cursor(conn, CursorIcon::Default),
                    PointerEventKind::Leave { .. } => {
                        if self.notify_hover.take().is_some() {
                            self.draw_notifications();
                        }
                    }
                    PointerEventKind::Motion { .. } => {
                        let hov = hit_card.map(|l| l.id);
                        if self.notify_hover != hov {
                            self.notify_hover = hov;
                            self.draw_notifications();
                        }
                    }
                    PointerEventKind::Press { button, .. } => {
                        let action = match button {
                            BTN_LEFT => Some(cfg.on_button_left),
                            BTN_MIDDLE => Some(cfg.on_button_middle),
                            BTN_RIGHT => Some(cfg.on_button_right),
                            _ => None,
                        };
                        if let (Some(btn_act), Some(l)) = (action, hit_card) {
                            let explicit_hit = if button == BTN_LEFT && cfg.actions {
                                l.action_hits
                                    .iter()
                                    .find(|a| x >= a.x as f64 && x <= (a.x + a.w) as f64 && y >= a.y as f64 && y <= (a.y + a.h) as f64)
                                    .map(|a| a.key.clone())
                            } else {
                                None
                            };
                            if let Some(key) = explicit_hit {
                                if let Some(h) = &self.dbus_notify {
                                    h.emit_action(l.id, &key);
                                }
                                self.dismiss_notify(l.id, 2);
                            } else {
                                match btn_act {
                                    settings::NotifyBtnAct::InvokeDefault => {
                                        let key = cards
                                            .iter()
                                            .find(|c| c.id == l.id)
                                            .and_then(|c| c.actions.iter().find(|(k, _)| k == "default").map(|(k, _)| k.clone()));
                                        if let (Some(k), Some(h)) = (key, &self.dbus_notify) {
                                            h.emit_action(l.id, &k);
                                        }
                                        self.dismiss_notify(l.id, 2);
                                    }
                                    settings::NotifyBtnAct::Dismiss => self.dismiss_notify(l.id, 2),
                                    settings::NotifyBtnAct::DismissAll => self.dismiss_all_notify(2),
                                    settings::NotifyBtnAct::None => {}
                                }
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }
            // events for a hot corner (enter/dwell, left/right/middle click, left/right hold, scroll)
            if let Some(idx) = self.corners.iter().find(|k| k.layer.wl_surface() == &e.surface).map(|k| k.idx) {
                match e.kind {
                    PointerEventKind::Enter { .. } => {
                        self.set_cursor(conn, CursorIcon::Default);
                        self.corner_enter(idx);
                    }
                    // only cancel `enter`: a hold survives pointer jitter and ends on release
                    PointerEventKind::Leave { .. } => {
                        if let Some(tok) = self.corner_timer[idx].take() {
                            self.lh.remove(tok);
                        }
                    }
                    PointerEventKind::Press { button, .. } => self.corner_press(idx, button),
                    PointerEventKind::Release { button, .. } => self.corner_release(idx, button),
                    PointerEventKind::Axis { vertical, .. } => {
                        let d = if vertical.discrete != 0 { vertical.discrete as f64 } else { vertical.absolute };
                        self.corner_scroll(idx, d, vertical.discrete != 0);
                        if vertical.stop {
                            self.corner_scroll_last[idx] = None; // fingers lifted: ready for the next swipe
                            self.corner_scroll_acc[idx] = None;
                        }
                    }
                    _ => {}
                }
                continue;
            }
            // events for the menu popup
            if self.menu.as_ref().map_or(false, |m| m.popup.wl_surface() == &e.surface) {
                match e.kind {
                    PointerEventKind::Enter { .. } => self.set_cursor(conn, CursorIcon::Default),
                    PointerEventKind::Leave { .. } => self.menu_hover(None),
                    PointerEventKind::Motion { .. } => {
                        let hit = self.menu.as_ref().and_then(|m| render::menu_hit(&m.rows, y));
                        self.menu_hover(hit);
                    }
                    PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                        if let Some(i) = self.menu.as_ref().and_then(|m| render::menu_hit(&m.rows, y)) {
                            self.menu_activate(i);
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if self.layer.as_ref().map_or(true, |l| l.wl_surface() != &e.surface) {
                continue;
            }
            match e.kind {
                PointerEventKind::Enter { .. } => {
                    self.set_cursor(conn, CursorIcon::Default);
                    self.pointer_enter();
                }
                PointerEventKind::Leave { .. } => self.pointer_leave(),
                PointerEventKind::Press { button, serial, .. } if button == BTN_LEFT => {
                    let _ = serial;
                    self.disarm();
                    self.drag = Some((x, y));
                }
                PointerEventKind::Press { button, serial, .. } if button == BTN_RIGHT => {
                    self.disarm();
                    self.open_menu(x, y, serial);
                }
                PointerEventKind::Motion { .. } => {
                    if let Some((dx, dy)) = self.drag {
                        if !self.dragging && (x - dx).abs() + (y - dy).abs() > 6.0 {
                            self.dragging = true;
                            self.set_cursor(conn, CursorIcon::Grabbing);
                            self.draw();
                        }
                    }
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    let moved = self.drag.take().is_some() && self.dragging;
                    if moved {
                        self.dragging = false;
                        self.set_cursor(conn, CursorIcon::Default);
                        // the surface does not move during the drag: origin + pointer = screen position
                        let (ox, oy) = self.origin();
                        let cur = self.chosen();
                        let (px, py) = (ox + x, oy + y);
                        let base = cur.as_ref().map_or((0, 0), |o| o.pos);
                        let (gx, gy) = (base.0 as f64 + px, base.1 as f64 + py);
                        // dropped on another monitor? then move there
                        let target = self.outputs().into_iter().find(|o| {
                            gx >= o.pos.0 as f64 && gy >= o.pos.1 as f64 && gx < (o.pos.0 + o.size.0) as f64 && gy < (o.pos.1 + o.size.1) as f64
                        });
                        let (lx, ly, size) = match &target {
                            Some(o) => (gx - o.pos.0 as f64, gy - o.pos.1 as f64, o.size),
                            None => (px, py, self.monitor()),
                        };
                        let (side, t) = self.snap(lx, ly, size);
                        if let Some(o) = target {
                            if Some(&o.name) != self.layer_out.as_ref() {
                                self.conf.set_monitor(Some(&o.name));
                                self.make_layer();
                            }
                        }
                        self.set_pos(side, t);
                        self.settle();
                    } else {
                        self.settle();
                    }
                }
                _ => {}
            }
        }
    }
}

// required by the xdg-shell delegate; this program has no toplevel windows
impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {}
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, _: WindowConfigure, _: u32) {}
}

impl PopupHandler for App {
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Popup, _: PopupConfigure) {
        self.draw_menu();
    }
    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Popup) {
        self.close_menu();
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for App {
    fn event(app: &mut Self, _: &wl_keyboard::WlKeyboard, ev: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_keyboard::Event::Key { key, state, .. } = &ev {
            if std::env::var_os("APILL_DEBUG").is_some() {
                eprintln!("[apill] key event: code {key} {state:?}, menu open: {}", app.menu.is_some());
            }
        }
        if let wl_keyboard::Event::Key { key, state: WEnum::Value(wl_keyboard::KeyState::Pressed), .. } = ev {
            if app.clip.ui.is_some() {
                app.clip_key(key);
                return;
            }
        }
        // evdev key 1 = Escape
        if let wl_keyboard::Event::Key { key: 1, state: WEnum::Value(wl_keyboard::KeyState::Pressed), .. } = ev {
            if app.menu.is_some() {
                app.close_menu();
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_pointer!(App);
delegate_xdg_shell!(App);
delegate_xdg_popup!(App);
delegate_layer!(App);
delegate_registry!(App);

// --------------------------------------------------------------- entry points
/// A corner counts only if no other monitor touches it (crossing between monitors must not trigger).
/// Shift the finished picture towards its screen edge, leaving the rest transparent.
fn slide_off(px: &mut [u8], w: usize, h: usize, side: Side, off: usize) {
    if off == 0 {
        return;
    }
    let src = px.to_vec();
    px.fill(0);
    for y in 0..h {
        for x in 0..w {
            let to = match side {
                Side::Top => y.checked_sub(off).map(|ny| (x, ny)),
                Side::Bottom => (y + off < h).then(|| (x, y + off)),
                Side::Left => x.checked_sub(off).map(|nx| (nx, y)),
                Side::Right => (x + off < w).then(|| (x + off, y)),
            };
            if let Some((nx, ny)) = to {
                let (a, b) = ((y * w + x) * 4, (ny * w + nx) * 4);
                px[b..b + 4].copy_from_slice(&src[a..a + 4]);
            }
        }
    }
}

/// One continuous scroll on a corner.
#[derive(Clone, Copy)]
struct ScrollRun {
    up: bool,
    travelled: f64,
    last: Instant,
}

/// The first notch of a scroll fires at once, then once per `steps` further notches.
fn scroll_due(run: &mut Option<ScrollRun>, up: bool, notches: f64, steps: u32, reset: Duration, now: Instant) -> bool {
    match run {
        Some(r) if r.up == up && now.duration_since(r.last) <= reset => {
            r.last = now;
            r.travelled += notches;
            if r.travelled + 1e-6 < steps as f64 {
                return false;
            }
            r.travelled %= steps as f64;
            true
        }
        _ => {
            *run = Some(ScrollRun { up, travelled: 0.0, last: now });
            true
        }
    }
}

#[cfg(test)]
mod scroll_tests {
    use super::*;

    #[test]
    fn fires_every_n_notches_and_restarts_on_turn_or_pause() {
        let (mut run, t, reset) = (None, Instant::now(), Duration::from_millis(1000));
        let fired: Vec<bool> = (0..7).map(|_| scroll_due(&mut run, true, 1.0, 3, reset, t)).collect();
        assert_eq!(fired, [true, false, false, true, false, false, true]);
        assert!(scroll_due(&mut run, false, 1.0, 3, reset, t));
        assert!(!scroll_due(&mut run, false, 1.0, 3, reset, t));
        assert!(scroll_due(&mut run, false, 1.0, 3, reset, t + Duration::from_secs(2)));
    }
}

fn corner_free(outs: &[OutInfo], o: &OutInfo, idx: usize) -> bool {
    let (x, y, w, h) = (o.pos.0, o.pos.1, o.size.0, o.size.1);
    let probes = match idx {
        0 => [(x - 1, y), (x, y - 1)],
        1 => [(x + w, y), (x + w - 1, y - 1)],
        2 => [(x - 1, y + h - 1), (x, y + h)],
        _ => [(x + w, y + h - 1), (x + w - 1, y + h)],
    };
    !outs.iter().any(|b| b.name != o.name && probes.iter().any(|&(px, py)| px >= b.pos.0 && px < b.pos.0 + b.size.0 && py >= b.pos.1 && py < b.pos.1 + b.size.1))
}

fn entry_of(it: &Item) -> Entry {
    Entry {
        id: it.id.clone(),
        icon: it.icon,
        ci: it.ci,
        text: it.txt.clone(),
        pre: it.pre.clone(),
        level: it.level,
        charging: it.charging,
        low_pct: it.low_pct,
    }
}

/// Load config.kdl (with its includes and state.kdl) into effective settings (no window needed).
fn load_settings() -> (Config, Settings, Vec<String>) {
    let conf = Config::load();
    let (st, warns) = settings::load(conf.raw());
    (conf, st, warns)
}

fn build_entries(reg: &mut [Item], conf: &Config) -> Vec<Entry> {
    let mut v = vec![];
    for id in conf.items() {
        if let Some(it) = reg.iter_mut().find(|i| i.id == id) {
            if it.available() {
                it.txt = match (&it.kind, &it.custom) {
                    (Kind::Custom, Some(c)) if c.listen => String::new(),
                    (Kind::Custom, Some(c)) => run_command(&c.command, items::CUSTOM_MAX_CHARS),
                    _ => it.read(),
                };
                v.push(entry_of(it));
            }
        }
    }
    v
}

/// `apill check`: validate config.kdl, everything it includes, and state.kdl, without starting the bar.
fn check() -> i32 {
    let conf = match Config::try_load() {
        Ok(c) => c,
        Err(e) => {
            println!("INVALID: {e}");
            return 1;
        }
    };
    let files = conf.files();
    for f in &files {
        let what = if f == &config::state_path() { "state (written by apill)" } else { "config" };
        println!("{}: {}", f.display(), if f.exists() { format!("valid {what}") } else { "not found (defaults used)".into() });
    }
    for n in &conf.notices {
        println!("note: {n}");
    }
    if let Some(Value::Object(m)) = std::fs::read_to_string(config::state_path()).ok().and_then(|t| kdlconf::parse(&t).ok()) {
        if !m.is_empty() {
            let keys: Vec<&str> = m.keys().map(|k| k.as_str()).collect();
            println!("note: state.kdl (changes made with the mouse) overrides the config for: {}", keys.join(", "));
        }
    }
    let (st, warns) = settings::load(conf.raw());
    for w in &warns {
        println!("warning: {w}");
    }
    println!("{}", st.summary());
    println!("{}", if warns.is_empty() { "all good" } else { "usable, but see the warnings above" });
    0
}

fn snapshot(args: &[String]) {
    let side = args.first().and_then(|s| Side::parse(s)).unwrap_or(Side::Bottom);
    let out = args.get(1).cloned().unwrap_or_else(|| "snapshot.png".into());
    let (mut conf, st, _) = load_settings();
    render::set_look(st.look);
    let fonts = Fonts::load(&st.font);
    let theme = if st.pywal { Theme::from_wal(&wal_path(), st.opacity, st.accent).unwrap_or_else(|| st.fixed.clone()) } else { st.fixed.clone() };
    let mut reg = items::registry(&st);
    if std::env::var("SNAP_ALL").is_ok() {
        conf.set_items(&["ram".into(), "cpu".into(), "time".into(), "battery".into()]);
    }
    let mut entries = build_entries(&mut reg, &conf);
    if entries.iter().all(|e| e.id != "battery") && std::env::var("SNAP_ALL").is_ok() {
        entries.push(Entry { id: "battery".into(), pre: String::new(), icon: IconKind::Battery, ci: st.item_colors["battery"], text: "82%".into(), level: 82, charging: std::env::var("SNAP_CHARGE").is_ok(), low_pct: st.opts.low_pct });
    }
    let osd = std::env::var("SNAP_OSD").ok().map(|k| match k.as_str() {
        "battery" => Osd::notice(Glyph::Battery, 0, "Battery low: 15%"),
        "mic" => Osd::notice(Glyph::Mic, st.popup_ci[0], "Mic on"),
        "micoff" => Osd::notice(Glyph::MicOff, st.popup_ci[0], "Mic muted"),
        "caps" => Osd::notice(Glyph::CapsOn, st.popup_ci[1], "Caps Lock on"),
        "capsoff" => Osd::notice(Glyph::CapsOff, st.popup_ci[1], "Caps Lock off"),
        "brightness" => Osd { kind: OsdKind::Brightness, ci: st.popup_ci[1], frac: 0.6, mute: false, text: "60".into(), glyph: Glyph::None },
        "music" => Osd { kind: OsdKind::Music, ci: st.popup_ci[2], frac: 0.0, mute: false, text: "Some Artist \u{2013} A fairly long song title that has to be cut somewhere".into(), glyph: Glyph::None },
        "mute" => Osd { kind: OsdKind::Volume, ci: st.popup_ci[0], frac: 0.4, mute: true, text: "mute".into(), glyph: Glyph::None },
        _ => Osd { kind: OsdKind::Volume, ci: st.popup_ci[0], frac: 0.72, mute: false, text: "72".into(), glyph: Glyph::None },
    });
    let (w, h) = render::metrics(&fonts, &entries, side, osd.as_ref());
    let sc: f32 = std::env::var("SNAP_SCALE").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let mut pm = Pixmap::new((w as f32 * sc) as u32, (h as f32 * sc) as u32).unwrap();
    render::render(&mut pm.as_mut(), &theme, &fonts, side, &entries, osd.as_ref(), if std::env::var("SNAP_STRIP").is_ok() { Some(render::look().strip) } else { None }, sc);
    pm.save_png(&out).expect("save png");
    println!("{out}: {w}x{h}");
}

fn main() {
    settings::migrate_old_config();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("snapshot") => return snapshot(&args[1..]),
        Some("check") => std::process::exit(check()),
        Some(c @ ("move" | "quit" | "hide" | "ping" | "stats" | "refresh" | "osd" | "update" | "monitor" | "clipboard" | "notifications")) => {
            match send(&args.join(" ")) {
                Some(r) => println!("{r}"),
                None if c == "refresh" => {
                    let mut cmd = Command::new(std::env::current_exe().unwrap_or_else(|_| "apill".into()));
                    cmd.arg("--refresh").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
                    match cmd.spawn() {
                        Ok(_) => println!("bar was not running - started it"),
                        Err(e) => println!("could not start the bar: {e}"),
                    }
                }
                None => println!("bar is not running"),
            }
            return;
        }
        _ => {}
    }
    if send("ping").is_some() {
        println!("already running");
        return;
    }

    let conn = Connection::connect_to_env().expect("no Wayland compositor found");
    let (globals, event_queue) = registry_queue_init(&conn).expect("registry");
    let qh = event_queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("compositor does not support wlr-layer-shell (needs Hyprland, Sway, niri...)");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");

    let pool = SlotPool::new(4096, &shm).expect("shm pool");
    let (conf, settings, warns) = load_settings();
    for w in &warns {
        eprintln!("[apill] {w}");
    }
    render::set_look(settings.look);
    let _ = std::fs::create_dir_all(settings::config_dir()); // so we can watch it for edits
    let (side, t, first_run) = match conf.pos() {
        Some((s, t)) => (s, t, false),
        None => (Side::Bottom, 1.0, true),
    };
    let mut event_loop: EventLoop<'static, App> = EventLoop::try_new().expect("event loop");
    let lh = event_loop.handle();
    let xdg = XdgShell::bind(&globals, &qh).expect("xdg_wm_base (needed for the menu)");
    let (tx, rx) = channel::<Msg>();
    let mut app = App {
        qh: qh.clone(),
        tx: tx.clone(),
        kbd: None,
        scale: 1,
        refreshing: false,
        wal_pending: false,
        layer_shell,
        xdg,
        seat: None,
        layer_out: None,
        shape: Shape::Full,
        shape_timer: None,
        tick_timer: None,
        backoff: settings.behavior.hold_ms,
        settings: settings.clone(),
        wl_seat: None,
        dc_manager: globals.bind(&qh, 1..=2, ()).ok(),
        clip: Default::default(),
        idle_notifier: globals.bind(&qh, 1..=1, ()).ok(),
        idle_notes: vec![],
        idle_rules: vec![],
        last_mic: None,
        mic_pending: false,
        caps_last: None,
        alert_timer: None,
        alert_fired: vec![],
        corners: vec![],
        corner_key: vec![],
        corner_pool: None,
        corner_timer: [None, None, None, None],
        corner_hold_timer: [None, None, None, None],
        corner_hold_fired: [false; 4],
        corner_last: [None; 4],
        corner_scroll_last: [None; 4],
        corner_scroll_acc: [None; 4],
        watch_fd: -1,
        watched: Default::default(),
        conf_pending: false,
        hover: false,
        menu: None,
        compositor,
        seat_state: SeatState::new(&globals, &qh),
        pointer: None,
        lh: lh.clone(),
        children: vec![],
        drag: None,
        dragging: false,
        hide_override: None,
        reveal: 1.0,
        leaving: false,
        anim_timer: None,
        osd: None,
        osd_timer: None,
        ev: Default::default(),
        blur: blur::Blur::new(&globals, &qh),
        notify_history: notify_history::NotifyHistory::load(settings.notifications.history_max),
        dbus_notify: None,
        notify_layer: None,
        notify_configured: false,
        notify_size: (0, 0),
        notify_cards: vec![],
        notify_hover: None,
        last_vol: None,
        last_bri: None,
        last_song: None,
        vol_pending: false,
        bri_pending: false,
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        shm,
        pool,
        layer: None,
        conf,
        registry: items::registry(&settings),
        theme: settings.fixed.clone(),
        wal_seen: None,
        fonts: Fonts::load(&settings.font),
        side,
        t,
        entries: vec![],
        last_render: None,
        size: (0, 0),
        configured: false,
        exit: false,
        started: Instant::now(),
        ticks: 0,
    };
    app.reload_wal();

    WaylandSource::new(conn.clone(), event_queue).insert(event_loop.handle()).expect("wayland source");

    // let the outputs report their size before the first placement
    let _ = (|| -> Result<(), Box<dyn std::error::Error>> {
        event_loop.dispatch(Some(Duration::from_millis(100)), &mut app)?;
        event_loop.dispatch(Some(Duration::from_millis(100)), &mut app)?;
        Ok(())
    })();

    app.ensure_seat();
    app.make_layer();
    app.rebuild_corners();
    app.tick();
    if first_run || args.iter().any(|a| a == "--refresh") {
        lh.insert_source(Timer::from_duration(Duration::from_millis(700)), |_, _, app| {
            app.start_refresh();
            TimeoutAction::Drop
        })
        .ok();
    }
    // config.kdl and every file it includes, edited by hand: apply live
    if let Some(fd) = inotify_watch(&settings::config_dir().to_string_lossy(), libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE) {
        app.watch_fd = fd.as_raw_fd();
        app.watched.insert(settings::config_dir());
        lh.insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, f, app| {
            let names = inotify_drain(f.as_raw_fd());
            let ours: Vec<Vec<u8>> = app.conf.files().iter().filter_map(|p| p.file_name().map(|n| n.as_encoded_bytes().to_vec())).collect();
            let hit = names.iter().any(|n| ours.contains(n));
            if hit && !app.conf_pending {
                app.conf_pending = true; // editors save in bursts: wait for it to settle
                let _ = app.lh.insert_source(Timer::from_duration(Duration::from_millis(250)), |_, _, app| {
                    app.conf_pending = false;
                    app.reload_settings();
                    TimeoutAction::Drop
                });
            }
            Ok(PostAction::Continue)
        })
        .ok();
        app.watch_config_dirs();
    }
    // pywal: recolor the moment colors.json is rewritten
    if let Some(fd) = inotify_watch(&format!("{}/.cache/wal", std::env::var("HOME").unwrap_or_default()), libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE) {
        lh.insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, f, app| {
            let hit = inotify_drain(f.as_raw_fd()).iter().any(|n| n == b"colors.json");
            if hit && !app.wal_pending {
                app.wal_pending = true; // wal writes in bursts: wait for it to finish
                let _ = app.lh.insert_source(Timer::from_duration(Duration::from_millis(300)), |_, _, app| {
                    app.wal_pending = false;
                    app.reload_wal();
                    app.draw();
                    if !app.notify_cards.is_empty() {
                        app.draw_notifications();
                    }
                    TimeoutAction::Drop
                });
            }
            Ok(PostAction::Continue)
        })
        .ok();
    }

    // popup sources: volume (pactl events), songs (playerctl), brightness (inotify on sysfs)
    lh.insert_source(rx, |ev, _, app| {
        if let ChEvent::Msg(m) = ev {
            app.on_msg(m);
        }
    })
    .expect("channel");
    app.children.extend(spawn_lines("pactl", &["subscribe"], tx.clone(), |l| {
        if l.contains("on server") {
            Some(Msg::ServerPoke)
        } else if l.contains("on sink #") {
            Some(Msg::VolPoke)
        } else if l.contains("on source #") {
            Some(Msg::MicPoke)
        } else {
            None
        }
    }));
    app.children.extend(spawn_lines("playerctl", &["--follow", "metadata", "--format", "{{artist}}\u{1f}{{title}}"], tx, |l| {
        let (a, t) = l.split_once('\u{1f}')?;
        Some(Msg::Song(a.to_string(), t.to_string()))
    }));
    app.probe_volume(false); // remember the starting level, show nothing
    app.probe_mic(false);
    app.reschedule_alerts();
    app.sync_notify_daemon();
    // caps lock: the keyboard LED events (needs read access to /dev/input/event*)
    app.open_keyboards();
    app.start_events();
    app.sync_listeners();
    if let Some(d) = backlight_dir() {
        unsafe {
            let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            let path = std::ffi::CString::new(format!("{d}/brightness")).unwrap();
            if fd >= 0 && libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_MODIFY) >= 0 {
                let fd = OwnedFd::from_raw_fd(fd);
                lh.insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, f, app| {
                    let mut buf = [0u8; 512];
                    while libc::read(f.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) > 0 {}
                    app.on_bri_event();
                    Ok(PostAction::Continue)
                })
                .ok();
            }
        }
        app.probe_brightness(false);
    }

    // timers
    let handle = lh.clone();
    app.reschedule();

    // control socket
    let path = sock_path();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).expect("bind socket");
    listener.set_nonblocking(true).ok();
    handle
        .insert_source(Generic::new(listener, Interest::READ, Mode::Level), |_, l, app| {
            while let Ok((mut c, _)) = l.accept() {
                c.set_read_timeout(Some(Duration::from_millis(500))).ok();
                let mut buf = [0u8; 1024];
                if let Ok(n) = c.read(&mut buf) {
                    let reply = app.handle(String::from_utf8_lossy(&buf[..n]).trim());
                    let _ = c.write_all(reply.as_bytes());
                }
            }
            Ok(PostAction::Continue)
        })
        .expect("socket source");

    while !app.exit {
        if event_loop.dispatch(None, &mut app).is_err() {
            break;
        }
    }
    app.stop_listeners();
    app.clip.shutdown();
    for c in app.children.iter_mut() {
        let _ = c.kill();
    }
    let _ = std::fs::remove_file(&path);
}
