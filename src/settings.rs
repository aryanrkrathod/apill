//! FEATURES: everything a user may customise. Reads the merged `config.kdl` tree (content,
//! behaviour, look), fills in defaults, clamps bad values and reports mistakes as warnings.
//! Nothing in here touches Wayland: the core only consumes the resulting `Settings`.
use crate::render::Theme;
use serde_json::{json, Value};
use std::{collections::HashMap, fs, path::PathBuf};

pub type Rgb = [f32; 3];

/// Sizes of the drawn bar (all in logical pixels). `Copy` so the renderer can read it cheaply.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Look {
    pub radius: f32,
    pub strip: f32,
    pub icon: f32,
    pub gap: f32,
    pub sep: f32,
    pub end_pad: f32,
    pub edge_margin: f32,
    pub font_pt: f32,
    pub slider_len: f32,
    pub song_max_h: f32,
    pub song_max_v: f32,
    pub glow: bool,
    pub pill: PillStyle,
    pub menu: WinStyle,
    pub clip: ClipStyle,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SepStyle {
    Line,
    Dot,
    None,
}

/// `pill { ... }`: how the bar itself looks. `None` means "follow colors{} / shape{}".
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PillStyle {
    /// detached from the screen edge, rounded on all corners
    pub floating: bool,
    /// ask the compositor to blur behind the bar
    pub blur: bool,
    /// gap to the screen edge when floating
    pub margin: f32,
    /// space above and below the content
    pub pad_y: f32,
    pub radius: Option<f32>,
    pub opacity: Option<f32>,
    pub popup_opacity: Option<f32>,
    pub bg: Option<Rgb>,
    pub fg: Option<Rgb>,
    pub border_width: f32,
    pub border_opacity: f32,
    pub border_color: Option<Rgb>,
    pub gradient: bool,
    pub bold: bool,
    pub sep_style: SepStyle,
    pub sep_opacity: f32,
}

/// Look of a popup window (right-click menu, clipboard picker).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct WinStyle {
    pub blur: bool,
    pub opacity: f32,
    pub radius: f32,
    pub border_width: f32,
    pub border_opacity: f32,
    pub bg: Option<Rgb>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ClipStyle {
    pub win: WinStyle,
    pub width: f32,
    pub row_h: f32,
}

impl Look {
    pub const DEFAULT: Look = Look {
        radius: 12.0,
        strip: 6.0,
        icon: 13.0,
        gap: 7.0,
        sep: 22.0,
        end_pad: 16.0,
        edge_margin: 10.0,
        font_pt: 9.0,
        slider_len: 84.0,
        song_max_h: 260.0,
        song_max_v: 190.0,
        glow: true,
        pill: PillStyle {
            floating: false,
            blur: false,
            margin: 6.0,
            pad_y: 6.0,
            radius: None,
            opacity: None,
            popup_opacity: None,
            bg: None,
            fg: None,
            border_width: 1.0,
            border_opacity: 0.5,
            border_color: None,
            gradient: true,
            bold: true,
            sep_style: SepStyle::Line,
            sep_opacity: 0.32,
        },
        menu: WinStyle { blur: false, opacity: 0.97, radius: 9.0, border_width: 1.0, border_opacity: 0.45, bg: None },
        clip: ClipStyle { win: WinStyle { blur: false, opacity: 0.97, radius: 16.0, border_width: 1.0, border_opacity: 0.45, bg: None }, width: 440.0, row_h: 32.0 },
    };
}

#[derive(Clone, Debug)]
pub struct Behavior {
    /// Keep the bar off screen; it slides out only for popups.
    pub auto_hide: bool,
    pub slide_ms: u64,
    pub contract: bool,
    pub hover_delay_ms: u64,
    pub hold_ms: u64,
    pub popup_ms: u64,
    /// draw above fullscreen windows (overlay layer) instead of hiding under them (top layer)
    pub over_fullscreen: bool,
    /// scale refresh intervals when readings remain unchanged
    pub adaptive_refresh: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum RamUnit {
    Gi,
    Mi,
    Percent,
}

#[derive(Clone, Debug)]
pub struct Opts {
    pub clock_fmt: String,
    pub ram_unit: RamUnit,
    pub ram_interval: u64,
    pub ram_adaptive: Option<bool>,
    pub cpu_interval: u64,
    pub cpu_adaptive: Option<bool>,
    pub psi_interval: u64,
    pub psi_digits: bool,
    pub net_interval: u64,
    pub net_adaptive: Option<bool>,
    pub net_interface: String,
    pub psi_threshold: u32,
    pub psi_adaptive: Option<bool>,
    pub low_pct: i32,
    pub battery_adaptive: Option<bool>,
}

/// A user-defined element: an icon and the first line printed by a command.
#[derive(Clone, Debug)]
pub struct CustomDef {
    pub id: String,
    pub command: String,
    pub interval: u64,
    pub icon: String,
    pub adaptive: Option<bool>,
    /// the command keeps running and every line it prints is the new text
    pub listen: bool,
}

/// Battery alert: when the charge drops to `percent` while discharging, show a popup (and run `command`).
#[derive(Clone, Debug)]
pub struct Alert {
    pub percent: i32,
    pub command: Option<String>,
}

/// Run `command` after `seconds` without input, and `resume` when activity returns.
#[derive(Clone, Debug, PartialEq)]
pub struct IdleRule {
    pub seconds: u64,
    pub command: String,
    pub resume: Option<String>,
}

/// Screen-edge / center anchor position for notification stacks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotifyPos {
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
    TopCenter,
    BottomCenter,
    CenterLeft,
    CenterRight,
    Center,
}

/// Wayland layer-shell layer for surfaces (notifications, hot corners).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShellLayer {
    Overlay,
    Top,
    Bottom,
    Background,
}

/// Stacking order for visible notification cards.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotifySort {
    Newest,
    Oldest,
}

/// Action executed when clicking a notification card (`on-button-*`, mako-style).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotifyBtnAct {
    InvokeDefault,
    Dismiss,
    DismissAll,
    None,
}

/// Notification daemon settings (`notifications { ... }`).
/// Combines SwayNC-style cards with mako-style layout, timeout, layer, and button controls.
#[derive(Clone, Debug)]
pub struct NotifyCfg {
    pub enabled: bool,
    pub position: NotifyPos,
    pub layer: ShellLayer,
    pub output: Option<String>,
    pub sort: NotifySort,
    pub width: u32,
    pub max_visible: usize,
    pub timeout_ms: u64,
    pub ignore_timeout: bool,
    pub margin_x: i32,
    pub margin_y: i32,
    pub gap: u32,
    pub padding: f32,
    pub border_size: f32,
    pub border_radius: Option<f32>,
    pub accent_bar: bool,
    pub show_app_name: bool,
    pub show_time: bool,
    pub markup: bool,
    pub actions: bool,
    pub on_button_left: NotifyBtnAct,
    pub on_button_middle: NotifyBtnAct,
    pub on_button_right: NotifyBtnAct,
    pub bg_color: Option<Rgb>,
    pub text_color: Option<Rgb>,
    pub border_color: Option<Rgb>,
    pub critical_color: Option<Rgb>,
    pub history_max: usize,
    pub images: bool,
    pub image_size: u32,
    pub dnd: bool,
    /// card background opacity (None: colors.opacity)
    pub opacity: Option<f32>,
    pub border_opacity: Option<f32>,
    pub blur: bool,
}

impl Default for NotifyCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            position: NotifyPos::TopRight,
            layer: ShellLayer::Top,
            output: None,
            sort: NotifySort::Newest,
            width: 340,
            max_visible: 4,
            timeout_ms: 5000,
            ignore_timeout: false,
            margin_x: 12,
            margin_y: 12,
            gap: 8,
            padding: 12.0,
            border_size: 1.0,
            border_radius: None,
            accent_bar: true,
            show_app_name: true,
            show_time: true,
            markup: true,
            actions: true,
            on_button_left: NotifyBtnAct::InvokeDefault,
            on_button_middle: NotifyBtnAct::DismissAll,
            on_button_right: NotifyBtnAct::Dismiss,
            bg_color: None,
            text_color: None,
            border_color: None,
            critical_color: None,
            history_max: 100,
            images: true,
            image_size: 48,
            dnd: false,
            opacity: None,
            border_opacity: None,
            blur: false,
        }
    }
}

/// Clipboard history (only exists when a `clipboard` block is present).
#[derive(Clone, Debug)]
pub struct ClipCfg {
    /// largest picture to keep; 0 = no pictures
    pub max_image_bytes: usize,
    pub max_entries: usize,
    pub max_bytes: usize,
    pub persist: bool,
    pub rows: usize,
}

/// Actions bound to one hot corner.
/// Can be written as a simple string (`top-left "cmd"` -> sets `enter`)
/// or as a block with pointer actions (`left-click`, `right-hold`, `scroll-up`, etc.).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CornerCfg {
    pub enter: Option<String>,
    pub left_click: Option<String>,
    pub right_click: Option<String>,
    pub middle_click: Option<String>,
    pub left_hold: Option<String>,
    pub right_hold: Option<String>,
    pub scroll_up: Option<String>,
    pub scroll_down: Option<String>,
    pub scroll_steps: Option<u32>,
    pub dwell_ms: Option<u64>,
    pub hold_ms: Option<u64>,
}

impl CornerCfg {
    /// True if at least one action is configured on this corner.
    pub fn active(&self) -> bool {
        self.enter.is_some()
            || self.left_click.is_some()
            || self.right_click.is_some()
            || self.middle_click.is_some()
            || self.left_hold.is_some()
            || self.right_hold.is_some()
            || self.scroll_up.is_some()
            || self.scroll_down.is_some()
    }
}

/// Hot corners: invisible corner surfaces (default `overlay` layer so they keep
/// receiving pointer events even while rofi, launchers, or fullscreen apps are open).
/// Order of `corners`: top-left, top-right, bottom-left, bottom-right.
#[derive(Clone, Debug)]
pub struct HotCorners {
    /// Wheel notches needed before a scroll command runs again.
    pub scroll_steps: u32,
    /// A pause this long starts a new scroll.
    pub scroll_reset_ms: u64,
    pub size: u32,
    pub layer: ShellLayer,
    pub dwell_ms: u64,
    pub hold_ms: u64,
    pub cooldown_ms: u64,
    pub corners: [CornerCfg; 4],
}

#[derive(Clone)]
pub struct Settings {
    pub behavior: Behavior,
    pub opts: Opts,
    pub customs: Vec<CustomDef>,
    pub look: Look,
    pub font: String,
    /// follow pywal (falling back to `fixed` when its file is missing)
    pub pywal: bool,
    pub fixed: Theme,
    pub opacity: f32,
    pub accent: usize,
    /// palette index (0-based) per item id
    pub item_colors: HashMap<String, usize>,
    /// icon name per built-in item, where the config overrides it
    pub item_icons: HashMap<String, String>,
    /// palette index for the volume / brightness / song popups
    pub popup_ci: [usize; 3],
    pub corners: HotCorners,
    pub alerts: Vec<Alert>,
    pub idle: Vec<IdleRule>,
    pub clipboard: Option<ClipCfg>,
    pub notifications: NotifyCfg,
}

// --------------------------------------------------------------- files
pub fn config_dir() -> PathBuf {
    crate::config::conf_dir()
}

/// First runs after the renames: copy the old `status-pill` folder, then turn JSON files into KDL.
/// Never overwrites anything; old files are left in place.
pub fn migrate_old_config() {
    let new = config_dir();
    let old = new.with_file_name("status-pill");
    if !new.exists() && old.is_dir() && fs::create_dir_all(&new).is_ok() {
        for f in ["config.json", "theme.json"] {
            if old.join(f).is_file() && fs::copy(old.join(f), new.join(f)).is_ok() {
                eprintln!("[apill] copied {f} from the old status-pill settings folder");
            }
        }
    }
    let header = |from: &str| format!("// Converted from {from} by apill. This file is yours: apill never rewrites it.\n");
    // config.json -> config.kdl (+ state.kdl for position and monitor)
    let (cj, ck, sk) = (new.join("config.json"), new.join("config.kdl"), new.join("state.kdl"));
    if !ck.exists() && cj.is_file() {
        match fs::read_to_string(&cj).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            Some(Value::Object(mut m)) => {
                let mut state = serde_json::Map::new();
                if let Some(pos) = m.remove("pos").filter(|v| v.is_object()) {
                    let pos = match (pos.get("corner").and_then(|c| c.as_str()), pos.get("orient").and_then(|o| o.as_str())) {
                        (Some(c), o) if c.len() == 2 => {
                            let (side, t) = crate::config::legacy_pos(c, o.unwrap_or("h"));
                            json!({"side": side.name(), "t": t})
                        }
                        _ => pos,
                    };
                    state.insert("pos".into(), pos);
                }
                if let Some(mon) = m.remove("monitor").filter(|v| v.is_string()) {
                    state.insert("monitor".into(), mon);
                }
                if let Some(h) = m.remove("hold_ms") {
                    let b = m.entry("behavior").or_insert_with(|| json!({}));
                    if b.get("hold_ms").is_none() {
                        b["hold_ms"] = h;
                    }
                }
                m.retain(|_, v| !v.is_null());
                // the old separate theme.json is folded into the one config
                if let Some(Value::Object(t)) = fs::read_to_string(new.join("theme.json")).ok().and_then(|x| serde_json::from_str(&x).ok()) {
                    for (k, mut v) in t {
                        if let Some(f) = v.as_object_mut().filter(|_| k == "font") {
                            f.remove("badge_size");
                        }
                        m.entry(k).or_insert(v);
                    }
                }
                let ok = fs::write(&ck, header("config.json") + &crate::kdlconf::to_kdl(&Value::Object(m))).is_ok();
                if ok && !state.is_empty() && !sk.exists() {
                    let _ = fs::write(&sk, "// Written by apill: what you changed with the mouse. Overrides config.kdl.\n".to_string() + &crate::kdlconf::to_kdl(&Value::Object(state)));
                }
                if ok {
                    eprintln!("[apill] converted config.json to config.kdl (the old file was left in place)");
                }
            }
            _ => eprintln!("[apill] config.json is not valid JSON, so it was not converted"),
        }
    }
}

/// Warnings are written with the file's spelling: kebab-case keys, `item[n]` for custom items.
fn pretty(w: &str) -> String {
    match w.split_once(": ") {
        Some((path, rest)) => format!("{}: {rest}", path.replace('_', "-").replace("custom[", "item[")),
        None => w.to_string(),
    }
}

// --------------------------------------------------------------- tiny validating getters
struct P<'a> {
    w: &'a mut Vec<String>,
}

impl P<'_> {
    fn warn(&mut self, s: String) {
        self.w.push(s);
    }

    fn keys(&mut self, v: &Value, known: &[&str], path: &str) {
        if let Some(o) = v.as_object() {
            for k in o.keys() {
                if !known.contains(&k.as_str()) {
                    self.warn(format!("{path}{k}: unknown setting (ignored)"));
                }
            }
        } else if !v.is_null() {
            self.warn(format!("{}: expected an object", path.trim_end_matches('.')));
        }
    }

    fn num(&mut self, v: &Value, key: &str, def: f64, lo: f64, hi: f64, path: &str) -> f64 {
        match v.get(key) {
            None | Some(Value::Null) => def,
            Some(x) => match x.as_f64() {
                Some(n) if n >= lo && n <= hi => n,
                Some(n) => {
                    self.warn(format!("{path}{key}: {n} is outside {lo}..{hi}, using {}", n.clamp(lo, hi)));
                    n.clamp(lo, hi)
                }
                None => {
                    self.warn(format!("{path}{key}: expected a number, using {def}"));
                    def
                }
            },
        }
    }

    fn opt_num(&mut self, v: &Value, key: &str, lo: f64, hi: f64, path: &str) -> Option<f32> {
        match v.get(key) {
            None | Some(Value::Null) => None,
            Some(_) => Some(self.num(v, key, lo, lo, hi, path) as f32),
        }
    }

    fn opt_rgb(&mut self, v: &Value, key: &str, path: &str) -> Option<Rgb> {
        match v.get(key) {
            None | Some(Value::Null) => None,
            Some(x) => {
                let c = x.as_str().and_then(parse_hex);
                if c.is_none() {
                    self.warn(format!("{path}{key}: expected a color like \"#aabbcc\" (ignored)"));
                }
                c
            }
        }
    }

    /// opacity / radius / border / background of a popup window
    fn window(&mut self, v: &Value, d: WinStyle, path: &str) -> WinStyle {
        WinStyle {
            blur: self.boolean(v, "blur", false, path),
            opacity: self.num(v, "opacity", d.opacity as f64, 0.0, 1.0, path) as f32,
            radius: self.num(v, "radius", d.radius as f64, 0.0, 40.0, path) as f32,
            border_width: self.num(v, "border_width", d.border_width as f64, 0.0, 8.0, path) as f32,
            border_opacity: self.num(v, "border_opacity", d.border_opacity as f64, 0.0, 1.0, path) as f32,
            bg: self.opt_rgb(v, "background", path),
        }
    }

    fn boolean(&mut self, v: &Value, key: &str, def: bool, path: &str) -> bool {
        match v.get(key) {
            None | Some(Value::Null) => def,
            Some(x) => x.as_bool().unwrap_or_else(|| {
                self.warn(format!("{path}{key}: expected true or false, using {def}"));
                def
            }),
        }
    }

    fn opt_bool(&mut self, v: &Value, key: &str, path: &str) -> Option<bool> {
        match v.get(key) {
            None | Some(Value::Null) => None,
            Some(x) => match x.as_bool() {
                Some(b) => Some(b),
                None => {
                    self.warn(format!("{path}{key}: expected true or false (ignored)"));
                    None
                }
            },
        }
    }

    fn every_or_interval(&mut self, v: &Value, def: f64, lo: f64, hi: f64, path: &str) -> u64 {
        let key = match v.get("every") {
            Some(x) if !x.is_null() => "every",
            _ => "interval",
        };
        self.num(v, key, def, lo, hi, path) as u64
    }

    fn string(&mut self, v: &Value, key: &str, def: &str, path: &str) -> String {
        match v.get(key) {
            None | Some(Value::Null) => def.to_string(),
            Some(x) => x.as_str().map(String::from).unwrap_or_else(|| {
                self.warn(format!("{path}{key}: expected text, using \"{def}\""));
                def.to_string()
            }),
        }
    }

    fn color(&mut self, x: &Value, def: Rgb, what: &str) -> Rgb {
        match x.as_str().and_then(parse_hex) {
            Some(c) => c,
            None => {
                if !x.is_null() {
                    self.warn(format!("{what}: expected a color like \"#aabbcc\""));
                }
                def
            }
        }
    }
}

pub fn parse_hex(h: &str) -> Option<Rgb> {
    let h = h.trim().trim_start_matches('#');
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(|v| v as f32 / 255.0);
    Some([c(0)?, c(2)?, c(4)?])
}

const ITEM_IDS: [&str; 6] = ["ram", "cpu", "psi", "net", "time", "battery"];
const ICONS: [&str; 16] = ["chip", "triangles", "none", "dot", "bolt", "disk", "temp", "bar", "ram", "cpu", "psi", "clock", "gauge", "pulse", "arrows", "chevrons"];

/// Build the effective settings. Never fails: problems become warnings and defaults.
pub fn load(cfg: &Value) -> (Settings, Vec<String>) {
    let theme = cfg; // one tree: colors, font and shape are ordinary sections of the same config
    let mut warns = vec![];
    let mut p = P { w: &mut warns };
    let d = Look::DEFAULT;

    // ---- behaviour
    p.keys(
        cfg,
        &[
            "items", "pos", "monitor", "osd", "hold_ms", "behavior", "clock", "ram", "cpu", "psi", "net", "item_icons", "battery", "custom", "hot_corners", "colors", "item_colors",
            "popup_colors", "font", "shape", "glow", "popup", "idle", "clipboard", "notifications", "pill", "menu",
        ],
        "",
    );
    let b = cfg.get("behavior").cloned().unwrap_or(Value::Null);
    p.keys(&b, &["contract_on_hover", "hover_delay_ms", "hold_ms", "popup_seconds", "show_over_fullscreen", "adaptive_refresh", "auto_hide", "slide_ms"], "behavior.");
    let legacy_hold = cfg.get("hold_ms").and_then(|x| x.as_f64()).unwrap_or(2000.0);
    let behavior = Behavior {
        auto_hide: p.boolean(&b, "auto_hide", false, "behavior."),
        slide_ms: p.num(&b, "slide_ms", 200.0, 0.0, 2000.0, "behavior.") as u64,
        contract: p.boolean(&b, "contract_on_hover", true, "behavior."),
        over_fullscreen: p.boolean(&b, "show_over_fullscreen", false, "behavior."),
        adaptive_refresh: p.boolean(&b, "adaptive_refresh", true, "behavior."),
        hover_delay_ms: p.num(&b, "hover_delay_ms", 80.0, 0.0, 3000.0, "behavior.") as u64,
        hold_ms: p.num(&b, "hold_ms", legacy_hold, 300.0, 30000.0, "behavior.") as u64,
        popup_ms: (p.num(&b, "popup_seconds", 2.5, 0.5, 30.0, "behavior.") * 1000.0) as u64,
    };

    // ---- config.kdl: built-in item options
    let sub = |k: &str| cfg.get(k).cloned().unwrap_or(Value::Null);
    let (clock, ram, cpu, psi, bat) = (sub("clock"), sub("ram"), sub("cpu"), sub("psi"), sub("battery"));
    p.keys(&clock, &["format"], "clock.");
    p.keys(&ram, &["unit", "every", "interval", "adaptive"], "ram.");
    p.keys(&cpu, &["every", "interval", "adaptive"], "cpu.");
    p.keys(&psi, &["every", "interval", "digits", "threshold", "adaptive"], "psi.");
    let net = sub("net");
    p.keys(&net, &["every", "interval", "adaptive", "interface"], "net.");
    p.keys(&bat, &["low_percent", "alert", "adaptive"], "battery.");
    p.keys(cfg.get("osd").unwrap_or(&Value::Null), &["volume", "brightness", "music", "mic", "caps", "charging"], "osd.");
    let ram_unit = match p.string(&ram, "unit", "Gi", "ram.").to_lowercase().as_str() {
        "gi" => RamUnit::Gi,
        "mi" => RamUnit::Mi,
        "percent" | "%" => RamUnit::Percent,
        other => {
            p.warn(format!("ram.unit: \"{other}\" is not Gi, Mi or percent, using Gi"));
            RamUnit::Gi
        }
    };
    let opts = Opts {
        clock_fmt: p.string(&clock, "format", "%H:%M", "clock."),
        ram_unit,
        ram_interval: p.every_or_interval(&ram, 60.0, 1.0, 3600.0, "ram."),
        ram_adaptive: p.opt_bool(&ram, "adaptive", "ram."),
        cpu_interval: p.every_or_interval(&cpu, 3.0, 2.0, 600.0, "cpu."),
        cpu_adaptive: p.opt_bool(&cpu, "adaptive", "cpu."),
        psi_interval: p.every_or_interval(&psi, 10.0, 2.0, 600.0, "psi."),
        psi_digits: p.boolean(&psi, "digits", true, "psi."),
        net_interval: p.every_or_interval(&net, 2.0, 1.0, 600.0, "net."),
        net_adaptive: p.opt_bool(&net, "adaptive", "net."),
        net_interface: p.string(&net, "interface", "", "net."),
        psi_threshold: p.num(&psi, "threshold", 10.0, 1.0, 100.0, "psi.") as u32,
        psi_adaptive: p.opt_bool(&psi, "adaptive", "psi."),
        low_pct: p.num(&bat, "low_percent", 15.0, 0.0, 100.0, "battery.") as i32,
        battery_adaptive: p.opt_bool(&bat, "adaptive", "battery."),
    };

    // ---- config.kdl: custom items
    let mut customs: Vec<CustomDef> = vec![];
    match cfg.get("custom") {
        None | Some(Value::Null) => {}
        Some(Value::Array(list)) => {
            for (i, c) in list.iter().enumerate() {
                let path = format!("custom[{i}].");
                p.keys(c, &["id", "command", "interval", "icon", "adaptive", "listen"], &path);
                let id = p.string(c, "id", "", &path);
                let command = p.string(c, "command", "", &path);
                if id.is_empty() || command.is_empty() {
                    p.warn(format!("custom[{i}]: needs both \"id\" and \"command\" (skipped)"));
                    continue;
                }
                if ITEM_IDS.contains(&id.as_str()) || customs.iter().any(|x| x.id == id) {
                    p.warn(format!("custom[{i}]: id \"{id}\" is already used (skipped)"));
                    continue;
                }
                let mut icon = p.string(c, "icon", "dot", &path);
                if !ICONS.contains(&icon.as_str()) {
                    p.warn(format!("{path}icon: \"{icon}\" is not one of {} - using dot", ICONS.join(", ")));
                    icon = "dot".into();
                }
                customs.push(CustomDef {
                    interval: p.num(c, "interval", 10.0, 0.0, 86400.0, &path) as u64,
                    listen: p.boolean(c, "listen", false, &path),
                    id,
                    command,
                    icon,
                    adaptive: p.opt_bool(c, "adaptive", &path),
                });
            }
        }
        Some(_) => p.warn("custom: expected a list".into()),
    }

    // ---- battery alerts: `alert 20` or `alert 10 "command"`, repeatable
    let mut alerts: Vec<Alert> = vec![];
    for (i, a) in bat.get("alert").and_then(|a| a.as_array()).into_iter().flatten().enumerate() {
        let args = a.get("args").and_then(|x| x.as_array()).cloned().unwrap_or_default();
        match args.first().and_then(|x| x.as_f64()) {
            Some(n) if (1.0..=99.0).contains(&n) => {
                let command = args.get(1).and_then(|c| c.as_str()).filter(|c| !c.trim().is_empty()).map(String::from);
                alerts.push(Alert { percent: n as i32, command });
            }
            _ => p.warn(format!("battery.alert[{i}]: needs a percentage between 1 and 99, e.g. `alert 20` (skipped)")),
        }
    }
    alerts.sort_by(|a, b| b.percent.cmp(&a.percent));
    alerts.dedup_by_key(|a| a.percent);

    // ---- idle rules: `after 300 "command" resume="command"`, repeatable
    let idle_cfg = cfg.get("idle").cloned().unwrap_or(Value::Null);
    p.keys(&idle_cfg, &["after"], "idle.");
    let mut idle: Vec<IdleRule> = vec![];
    for (i, a) in idle_cfg.get("after").and_then(|a| a.as_array()).into_iter().flatten().enumerate() {
        let args = a.get("args").and_then(|x| x.as_array()).cloned().unwrap_or_default();
        let secs = args.first().and_then(|x| x.as_f64()).filter(|n| (1.0..=86400.0).contains(n));
        let cmd = args.get(1).and_then(|c| c.as_str()).filter(|c| !c.trim().is_empty());
        match (secs, cmd) {
            (Some(s), Some(c)) => idle.push(IdleRule {
                seconds: s as u64,
                command: c.to_string(),
                resume: a.get("resume").and_then(|r| r.as_str()).filter(|r| !r.trim().is_empty()).map(String::from),
            }),
            _ => p.warn(format!("idle.after[{i}]: needs seconds and a command, e.g. `after 300 \"swaylock -f\"` (skipped)")),
        }
    }

    // ---- clipboard history: only active when the block (or a bare `clipboard` flag) exists
    let clipboard = match cfg.get("clipboard") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => None,
        Some(c) => {
            p.keys(
                c,
                &["max_entries", "max_bytes", "persist", "rows", "memory_entries", "images", "max_image_bytes", "width", "row_height", "blur", "opacity", "radius", "border_width", "border_opacity", "background"],
                "clipboard.",
            );
            let empty = Value::Null;
            let c = if c.is_object() { c } else { &empty };
            Some(ClipCfg {
                max_image_bytes: if p.boolean(c, "images", true, "clipboard.") { p.num(c, "max_image_bytes", 10_485_760.0, 0.0, 67_108_864.0, "clipboard.") as usize } else { 0 },
                max_entries: p.num(c, "max_entries", 50.0, 1.0, 1000.0, "clipboard.") as usize,
                max_bytes: p.num(c, "max_bytes", 65536.0, 256.0, 4_000_000.0, "clipboard.") as usize,
                persist: p.boolean(c, "persist", false, "clipboard."),
                rows: p.num(c, "rows", 12.0, 3.0, 30.0, "clipboard.") as usize,
            })
        }
    };

    // ---- notifications daemon (enabled by default; set `notifications { enabled false; }` or `notifications false` to disable)
    let parse_layer = |p: &mut P, v: &Value, key: &str, def: ShellLayer, path: &str| -> ShellLayer {
        let def_s = match def {
            ShellLayer::Overlay => "overlay",
            ShellLayer::Top => "top",
            ShellLayer::Bottom => "bottom",
            ShellLayer::Background => "background",
        };
        match p.string(v, key, def_s, path).to_lowercase().as_str() {
            "overlay" => ShellLayer::Overlay,
            "top" => ShellLayer::Top,
            "bottom" => ShellLayer::Bottom,
            "background" => ShellLayer::Background,
            other => {
                p.warn(format!("{path}{key}: \"{other}\" is not overlay, top, bottom or background, using {def_s}"));
                def
            }
        }
    };
    let parse_btn = |p: &mut P, v: &Value, key: &str, def: NotifyBtnAct, path: &str| -> NotifyBtnAct {
        let def_s = match def {
            NotifyBtnAct::InvokeDefault => "invoke-default",
            NotifyBtnAct::Dismiss => "dismiss",
            NotifyBtnAct::DismissAll => "dismiss-all",
            NotifyBtnAct::None => "none",
        };
        match p.string(v, key, def_s, path).to_lowercase().as_str() {
            "invoke-default" | "invoke" => NotifyBtnAct::InvokeDefault,
            "dismiss" | "close" => NotifyBtnAct::Dismiss,
            "dismiss-all" | "close-all" => NotifyBtnAct::DismissAll,
            "none" | "" => NotifyBtnAct::None,
            other => {
                p.warn(format!("{path}{key}: \"{other}\" is invalid, using {def_s}"));
                def
            }
        }
    };
    let opt_color = |p: &mut P, v: &Value, key: &str, path: &str| -> Option<Rgb> {
        match v.get(key) {
            None | Some(Value::Null) => None,
            Some(x) => match x.as_str().and_then(parse_hex) {
                Some(c) => Some(c),
                None => {
                    p.warn(format!("{path}{key}: expected a color like \"#aabbcc\" (ignored)"));
                    None
                }
            },
        }
    };
    let notifications = match cfg.get("notifications") {
        Some(Value::Bool(false)) => NotifyCfg {
            enabled: false,
            ..NotifyCfg::default()
        },
        None | Some(Value::Null) | Some(Value::Bool(true)) => NotifyCfg::default(),
        Some(n) => {
            p.keys(
                n,
                &[
                    "enabled",
                    "position",
                    "layer",
                    "output",
                    "sort",
                    "width",
                    "max_visible",
                    "timeout_ms",
                    "default_timeout",
                    "ignore_timeout",
                    "margin",
                    "margin_x",
                    "margin_y",
                    "gap",
                    "padding",
                    "border_size",
                    "border_radius",
                    "accent_bar",
                    "show_app_name",
                    "show_time",
                    "markup",
                    "actions",
                    "on_button_left",
                    "on_button_middle",
                    "on_button_right",
                    "background_color",
                    "text_color",
                    "border_color",
                    "critical_color",
                    "history_max",
                    "images",
                    "image_size",
                    "dnd",
                    "opacity",
                    "border_opacity",
                    "blur",
                ],
                "notifications.",
            );
            let pos = match p.string(n, "position", "top-right", "notifications.").to_lowercase().as_str() {
                "top-right" => NotifyPos::TopRight,
                "top-left" => NotifyPos::TopLeft,
                "bottom-right" => NotifyPos::BottomRight,
                "bottom-left" => NotifyPos::BottomLeft,
                "top-center" => NotifyPos::TopCenter,
                "bottom-center" => NotifyPos::BottomCenter,
                "center-left" => NotifyPos::CenterLeft,
                "center-right" => NotifyPos::CenterRight,
                "center" => NotifyPos::Center,
                other => {
                    p.warn(format!("notifications.position: \"{other}\" is invalid, using top-right"));
                    NotifyPos::TopRight
                }
            };
            let sort = match p.string(n, "sort", "newest", "notifications.").to_lowercase().as_str() {
                "newest" | "desc" => NotifySort::Newest,
                "oldest" | "asc" => NotifySort::Oldest,
                other => {
                    p.warn(format!("notifications.sort: \"{other}\" is not newest or oldest, using newest"));
                    NotifySort::Newest
                }
            };
            let timeout_key = match n.get("timeout_ms") {
                Some(x) if !x.is_null() => "timeout_ms",
                _ => "default_timeout",
            };
            let base_margin = p.num(n, "margin", 12.0, 0.0, 200.0, "notifications.") as i32;
            let margin_x = if n.get("margin_x").is_some_and(|x| !x.is_null()) {
                p.num(n, "margin_x", base_margin as f64, 0.0, 200.0, "notifications.") as i32
            } else {
                base_margin
            };
            let margin_y = if n.get("margin_y").is_some_and(|x| !x.is_null()) {
                p.num(n, "margin_y", base_margin as f64, 0.0, 200.0, "notifications.") as i32
            } else {
                base_margin
            };
            let border_radius = if n.get("border_radius").is_some_and(|x| !x.is_null()) {
                Some(p.num(n, "border_radius", 10.0, 0.0, 32.0, "notifications.") as f32)
            } else {
                None
            };
            let output_raw = p.string(n, "output", "", "notifications.");
            let output = (!output_raw.trim().is_empty()).then_some(output_raw);
            NotifyCfg {
                enabled: p.boolean(n, "enabled", true, "notifications."),
                position: pos,
                layer: parse_layer(&mut p, n, "layer", ShellLayer::Top, "notifications."),
                output,
                sort,
                width: p.num(n, "width", 340.0, 200.0, 800.0, "notifications.") as u32,
                max_visible: p.num(n, "max_visible", 4.0, 1.0, 12.0, "notifications.") as usize,
                timeout_ms: p.num(n, timeout_key, 5000.0, 0.0, 60000.0, "notifications.") as u64,
                ignore_timeout: p.boolean(n, "ignore_timeout", false, "notifications."),
                margin_x,
                margin_y,
                gap: p.num(n, "gap", 8.0, 0.0, 40.0, "notifications.") as u32,
                padding: p.num(n, "padding", 12.0, 4.0, 32.0, "notifications.") as f32,
                border_size: p.num(n, "border_size", 1.0, 0.0, 8.0, "notifications.") as f32,
                border_radius,
                accent_bar: p.boolean(n, "accent_bar", true, "notifications."),
                show_app_name: p.boolean(n, "show_app_name", true, "notifications."),
                show_time: p.boolean(n, "show_time", true, "notifications."),
                markup: p.boolean(n, "markup", true, "notifications."),
                actions: p.boolean(n, "actions", true, "notifications."),
                on_button_left: parse_btn(&mut p, n, "on_button_left", NotifyBtnAct::InvokeDefault, "notifications."),
                on_button_middle: parse_btn(&mut p, n, "on_button_middle", NotifyBtnAct::DismissAll, "notifications."),
                on_button_right: parse_btn(&mut p, n, "on_button_right", NotifyBtnAct::Dismiss, "notifications."),
                bg_color: opt_color(&mut p, n, "background_color", "notifications."),
                text_color: opt_color(&mut p, n, "text_color", "notifications."),
                border_color: opt_color(&mut p, n, "border_color", "notifications."),
                critical_color: opt_color(&mut p, n, "critical_color", "notifications."),
                images: p.boolean(n, "images", true, "notifications."),
                image_size: p.num(n, "image_size", 48.0, 16.0, 128.0, "notifications.") as u32,
                history_max: p.num(n, "history_max", 100.0, 1.0, 1000.0, "notifications.") as usize,
                dnd: p.boolean(n, "dnd", false, "notifications."),
                opacity: p.opt_num(n, "opacity", 0.0, 1.0, "notifications."),
                border_opacity: p.opt_num(n, "border_opacity", 0.0, 1.0, "notifications."),
                blur: p.boolean(n, "blur", false, "notifications."),
            }
        }
    };

    // ---- hot corners (default layer: overlay so corners stay active above rofi/fullscreen apps)
    let hc = cfg.get("hot_corners").cloned().unwrap_or(Value::Null);
    p.keys(
        &hc,
        &["size", "layer", "dwell_ms", "hold_ms", "cooldown_ms", "scroll_steps", "scroll_reset_ms", "top_left", "top_right", "bottom_left", "bottom_right"],
        "hot_corners.",
    );
    let parse_corner = |p: &mut P, k: &str| -> CornerCfg {
        let path = format!("hot_corners.{k}.");
        let opt_cmd = |p: &mut P, obj: &Value, key: &str| -> Option<String> {
            let s = p.string(obj, key, "", &path);
            (!s.trim().is_empty()).then_some(s)
        };
        match hc.get(k) {
            None | Some(Value::Null) => CornerCfg::default(),
            Some(Value::String(s)) => CornerCfg {
                enter: (!s.trim().is_empty()).then(|| s.clone()),
                ..CornerCfg::default()
            },
            Some(obj @ Value::Object(_)) => {
                p.keys(
                    obj,
                    &["enter", "dwell", "left_click", "right_click", "middle_click", "left_hold", "right_hold", "scroll_up", "scroll_down", "scroll_steps", "dwell_ms", "hold_ms"],
                    &path,
                );
                let enter = opt_cmd(p, obj, "enter").or_else(|| opt_cmd(p, obj, "dwell"));
                let dwell_ms = obj.get("dwell_ms").filter(|x| !x.is_null()).map(|_| p.num(obj, "dwell_ms", 150.0, 0.0, 5000.0, &path) as u64);
                let hold_ms = obj.get("hold_ms").filter(|x| !x.is_null()).map(|_| p.num(obj, "hold_ms", 400.0, 100.0, 5000.0, &path) as u64);
                let scroll_steps = obj.get("scroll_steps").filter(|x| !x.is_null()).map(|_| p.num(obj, "scroll_steps", 1.0, 1.0, 50.0, &path) as u32);
                CornerCfg {
                    scroll_steps,
                    enter,
                    left_click: opt_cmd(p, obj, "left_click"),
                    right_click: opt_cmd(p, obj, "right_click"),
                    middle_click: opt_cmd(p, obj, "middle_click"),
                    left_hold: opt_cmd(p, obj, "left_hold"),
                    right_hold: opt_cmd(p, obj, "right_hold"),
                    scroll_up: opt_cmd(p, obj, "scroll_up"),
                    scroll_down: opt_cmd(p, obj, "scroll_down"),
                    dwell_ms,
                    hold_ms,
                }
            }
            Some(_) => {
                p.warn(format!("hot_corners.{k}: expected a command string or block (ignored)"));
                CornerCfg::default()
            }
        }
    };
    let corner_cfgs = [
        parse_corner(&mut p, "top_left"),
        parse_corner(&mut p, "top_right"),
        parse_corner(&mut p, "bottom_left"),
        parse_corner(&mut p, "bottom_right"),
    ];
    let corners = HotCorners {
        scroll_steps: p.num(&hc, "scroll_steps", 1.0, 1.0, 50.0, "hot_corners.") as u32,
        scroll_reset_ms: p.num(&hc, "scroll_reset_ms", 1000.0, 100.0, 5000.0, "hot_corners.") as u64,
        size: p.num(&hc, "size", 2.0, 1.0, 20.0, "hot_corners.") as u32,
        layer: parse_layer(&mut p, &hc, "layer", ShellLayer::Overlay, "hot_corners."),
        dwell_ms: p.num(&hc, "dwell_ms", 150.0, 0.0, 5000.0, "hot_corners.") as u64,
        hold_ms: p.num(&hc, "hold_ms", 400.0, 100.0, 5000.0, "hot_corners.") as u64,
        cooldown_ms: p.num(&hc, "cooldown_ms", 800.0, 0.0, 10000.0, "hot_corners.") as u64,
        corners: corner_cfgs,
    };

    // ---- theme.kdl
    let colors = theme.get("colors").cloned().unwrap_or(Value::Null);
    p.keys(&colors, &["source", "background", "foreground", "green", "red", "palette", "accent", "opacity"], "colors.");
    let pywal = match p.string(&colors, "source", "pywal", "colors.").as_str() {
        "pywal" => true,
        "fixed" => false,
        other => {
            p.warn(format!("colors.source: \"{other}\" is not pywal or fixed, using pywal"));
            true
        }
    };
    let base = Theme::default();
    let mut pal = base.pal;
    if let Some(list) = colors.get("palette") {
        match list.as_array() {
            Some(a) if a.len() == 6 => {
                for (i, x) in a.iter().enumerate() {
                    pal[i] = p.color(x, base.pal[i], &format!("colors.palette[{i}]"));
                }
            }
            _ => p.warn("colors.palette: expected a list of exactly 6 colors".into()),
        }
    }
    let opacity = p.num(&colors, "opacity", 0.94, 0.0, 1.0, "colors.") as f32;
    let accent = p.num(&colors, "accent", 4.0, 1.0, 6.0, "colors.") as usize - 1;
    let fixed = Theme::build(
        p.color(colors.get("background").unwrap_or(&Value::Null), base.bg, "colors.background"),
        p.color(colors.get("foreground").unwrap_or(&Value::Null), base.fg, "colors.foreground"),
        p.color(colors.get("green").unwrap_or(&Value::Null), base.green, "colors.green"),
        p.color(colors.get("red").unwrap_or(&Value::Null), base.red, "colors.red"),
        pal,
        accent,
        opacity,
    );

    let mut item_colors: HashMap<String, usize> =
        [("ram", 3), ("cpu", 2), ("psi", 5), ("net", 2), ("time", 4), ("battery", 1)].iter().map(|(k, v)| (k.to_string(), *v)).collect();
    let ic = theme.get("item_colors").cloned().unwrap_or(Value::Null);
    let mut ic_keys: Vec<&str> = ITEM_IDS.to_vec();
    ic_keys.extend(customs.iter().map(|c| c.id.as_str()));
    p.keys(&ic, &ic_keys, "item_colors.");
    for id in ITEM_IDS {
        let cur = item_colors[id] as f64 + 1.0;
        item_colors.insert(id.into(), p.num(&ic, id, cur, 1.0, 6.0, "item_colors.") as usize - 1);
    }
    for c in &customs {
        let cur = 4.0; // custom elements default to palette colour 4
        item_colors.insert(c.id.clone(), p.num(&ic, &c.id, cur, 1.0, 6.0, "item_colors.") as usize - 1);
    }
    let ii = theme.get("item_icons").cloned().unwrap_or(Value::Null);
    p.keys(&ii, &ITEM_IDS, "item_icons.");
    let mut item_icons = HashMap::new();
    for id in ITEM_IDS {
        let name = p.string(&ii, id, "", "item_icons.");
        if ICONS.contains(&name.as_str()) || crate::items::glyph_from(&name).is_some() {
            item_icons.insert(id.to_string(), name);
        } else if !name.is_empty() {
            p.warn(format!("item_icons.{id}: unknown icon \"{name}\" (type up to 3 characters, or one of: {})", ICONS.join(", ")));
        }
    }

    let pc = theme.get("popup_colors").cloned().unwrap_or(Value::Null);
    p.keys(&pc, &["volume", "brightness", "music"], "popup_colors.");
    let popup_ci = [
        p.num(&pc, "volume", 4.0, 1.0, 6.0, "popup_colors.") as usize - 1,
        p.num(&pc, "brightness", 3.0, 1.0, 6.0, "popup_colors.") as usize - 1,
        p.num(&pc, "music", 5.0, 1.0, 6.0, "popup_colors.") as usize - 1,
    ];

    let font = theme.get("font").cloned().unwrap_or(Value::Null);
    p.keys(&font, &["family", "size"], "font.");
    let shape = theme.get("shape").cloned().unwrap_or(Value::Null);
    p.keys(&shape, &["radius", "strip", "icon_size", "gap", "separator", "end_padding", "edge_margin"], "shape.");
    let pop = theme.get("popup").cloned().unwrap_or(Value::Null);
    p.keys(&pop, &["slider_length", "song_max_width", "song_max_height", "opacity"], "popup.");
    // ---- pill / menu / clipboard window style
    let pill_v = theme.get("pill").cloned().unwrap_or(Value::Null);
    p.keys(
        &pill_v,
        &[
            "style", "blur", "margin", "padding_x", "padding_y", "spacing", "icon_gap", "icon_size", "radius", "opacity", "background", "text_color", "border_width", "border_opacity", "border_color",
            "gradient", "bold", "separator_style", "separator_opacity",
        ],
        "pill.",
    );
    let menu_v = theme.get("menu").cloned().unwrap_or(Value::Null);
    p.keys(&menu_v, &["blur", "opacity", "radius", "border_width", "border_opacity", "background"], "menu.");
    let floating = match p.string(&pill_v, "style", "tab", "pill.").as_str() {
        "tab" => false,
        "floating" => true,
        other => {
            p.warn(format!("pill.style: \"{other}\" is not tab or floating, using tab"));
            false
        }
    };
    let sep_style = match p.string(&pill_v, "separator_style", "line", "pill.").as_str() {
        "line" => SepStyle::Line,
        "dot" => SepStyle::Dot,
        "none" => SepStyle::None,
        other => {
            p.warn(format!("pill.separator-style: \"{other}\" is not line, dot or none, using line"));
            SepStyle::Line
        }
    };
    let dp = d.pill;
    let pill = PillStyle {
        floating,
        blur: p.boolean(&pill_v, "blur", false, "pill."),
        margin: p.num(&pill_v, "margin", dp.margin as f64, 0.0, 200.0, "pill.") as f32,
        pad_y: p.num(&pill_v, "padding_y", dp.pad_y as f64, 0.0, 40.0, "pill.") as f32,
        radius: p.opt_num(&pill_v, "radius", 0.0, 40.0, "pill."),
        opacity: p.opt_num(&pill_v, "opacity", 0.0, 1.0, "pill."),
        popup_opacity: p.opt_num(&pop, "opacity", 0.0, 1.0, "popup."),
        bg: p.opt_rgb(&pill_v, "background", "pill."),
        fg: p.opt_rgb(&pill_v, "text_color", "pill."),
        border_width: p.num(&pill_v, "border_width", dp.border_width as f64, 0.0, 8.0, "pill.") as f32,
        border_opacity: p.num(&pill_v, "border_opacity", dp.border_opacity as f64, 0.0, 1.0, "pill.") as f32,
        border_color: p.opt_rgb(&pill_v, "border_color", "pill."),
        gradient: p.boolean(&pill_v, "gradient", true, "pill."),
        bold: p.boolean(&pill_v, "bold", true, "pill."),
        sep_style,
        sep_opacity: p.num(&pill_v, "separator_opacity", dp.sep_opacity as f64, 0.0, 1.0, "pill.") as f32,
    };
    let menu = p.window(&menu_v, d.menu, "menu.");
    let clip_v = cfg.get("clipboard").filter(|c| c.is_object()).cloned().unwrap_or(Value::Null);
    let clip = ClipStyle {
        win: p.window(&clip_v, d.clip.win, "clipboard."),
        width: p.num(&clip_v, "width", d.clip.width as f64, 320.0, 1200.0, "clipboard.") as f32,
        row_h: p.num(&clip_v, "row_height", d.clip.row_h as f64, 22.0, 64.0, "clipboard.") as f32,
    };

    let mut look = Look {
        pill,
        menu,
        clip,
        radius: p.num(&shape, "radius", d.radius as f64, 0.0, 40.0, "shape.") as f32,
        strip: p.num(&shape, "strip", d.strip as f64, 2.0, 40.0, "shape.") as f32,
        icon: p.num(&shape, "icon_size", d.icon as f64, 8.0, 40.0, "shape.") as f32,
        gap: p.num(&shape, "gap", d.gap as f64, 0.0, 40.0, "shape.") as f32,
        sep: p.num(&shape, "separator", d.sep as f64, 6.0, 80.0, "shape.") as f32,
        end_pad: p.num(&shape, "end_padding", d.end_pad as f64, 0.0, 80.0, "shape.") as f32,
        edge_margin: p.num(&shape, "edge_margin", d.edge_margin as f64, 0.0, 200.0, "shape.") as f32,
        font_pt: p.num(&font, "size", d.font_pt as f64, 5.0, 40.0, "font.") as f32,
        slider_len: p.num(&pop, "slider_length", d.slider_len as f64, 20.0, 600.0, "popup.") as f32,
        song_max_h: p.num(&pop, "song_max_width", d.song_max_h as f64, 60.0, 2000.0, "popup.") as f32,
        song_max_v: p.num(&pop, "song_max_height", d.song_max_v as f64, 60.0, 2000.0, "popup.") as f32,
        glow: p.boolean(theme, "glow", true, ""),
    };
    // pill{} spacing wins over the older shape{} keys
    for (key, slot, lo, hi) in [
        ("padding_x", &mut look.end_pad, 0.0, 80.0),
        ("spacing", &mut look.sep, 2.0, 80.0),
        ("icon_gap", &mut look.gap, 0.0, 40.0),
        ("icon_size", &mut look.icon, 8.0, 40.0),
    ] {
        *slot = p.num(&pill_v, key, *slot as f64, lo, hi, "pill.") as f32;
    }
    let font = p.string(&font, "family", "Sans", "font.");

    let warns: Vec<String> = warns.iter().map(|w| pretty(w)).collect();
    (Settings { behavior, opts, customs, look, font, pywal, fixed, opacity, accent, item_colors, item_icons, popup_ci, corners, alerts, idle, clipboard, notifications }, warns)
}

impl Settings {
    /// Short human-readable summary for `apill check`.
    pub fn summary(&self) -> String {
        format!(
            "colors: {} | font: {} {}pt | radius {} strip {} | contract on hover: {} (delay {} ms, hold {} ms) | adaptive refresh: {} | notifications: {} | custom items: {} | hot corners: {} | battery alerts: {} | idle rules: {} | clipboard history: {}",
            if self.pywal { "pywal (fixed palette as fallback)" } else { "fixed" },
            self.font,
            self.look.font_pt,
            self.look.radius,
            self.look.strip,
            self.behavior.contract,
            self.behavior.hover_delay_ms,
            self.behavior.hold_ms,
            self.behavior.adaptive_refresh,
            if self.notifications.enabled { "on" } else { "off" },
            self.customs.len(),
            self.corners.corners.iter().filter(|c| c.active()).count(),
            self.alerts.len(),
            self.idle.len(),
            if self.clipboard.is_some() { "on" } else { "off" }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kdlconf;

    #[test]
    fn cpu_psi_ram_and_adaptive_config_parse() {
        let cfg = kdlconf::parse(
            r#"
            items "ram" "cpu" "psi" "time"
            behavior { adaptive-refresh false; }
            ram { unit "percent"; every 15; adaptive true; }
            cpu { every 5; }
            psi { every 12; digits true; threshold 25; }
            item-colors { psi 1; }
            "#,
        )
        .unwrap();
        let (st, warns) = load(&cfg);
        assert!(warns.is_empty(), "unexpected warnings: {warns:?}");
        assert!(!st.behavior.adaptive_refresh);
        assert_eq!(st.opts.ram_unit, RamUnit::Percent);
        assert_eq!(st.opts.ram_interval, 15);
        assert_eq!(st.opts.ram_adaptive, Some(true));
        assert_eq!(st.opts.cpu_interval, 5);
        assert_eq!(st.opts.psi_interval, 12);
        assert!(st.opts.psi_digits);
        assert_eq!(st.opts.psi_threshold, 25);
        assert_eq!(st.item_colors["psi"], 0);
    }

    #[test]
    fn cpu_interval_is_capped_and_legacy_interval_works() {
        let cfg = kdlconf::parse("cpu { every 1; }\nram { interval 20; }\n").unwrap();
        let (st, warns) = load(&cfg);
        assert_eq!(st.opts.cpu_interval, 2);
        assert_eq!(st.opts.ram_interval, 20);
        assert_eq!(warns.len(), 1);
        assert!(warns[0].contains("cpu.every"));

        let legacy = kdlconf::parse("cpu { interval 4; }\n").unwrap();
        let (st2, warns2) = load(&legacy);
        assert!(warns2.is_empty(), "unexpected warnings: {warns2:?}");
        assert_eq!(st2.opts.cpu_interval, 4);
        assert!(st2.opts.psi_digits);
        assert!(st2.notifications.enabled);
    }

    #[test]
    fn notifications_config_parses_and_disables() {
        let cfg = kdlconf::parse(
            r##"
            notifications {
                enabled true
                position "bottom-left"
                layer "overlay"
                sort "oldest"
                width 380
                max-visible 3
                timeout-ms 4000
                ignore-timeout true
                margin-x 18
                margin-y 14
                gap 10
                padding 14
                border-size 2
                border-radius 8
                accent-bar false
                show-app-name false
                show-time false
                markup false
                actions false
                on-button-left "dismiss"
                on-button-middle "none"
                on-button-right "dismiss-all"
                background-color "#112233"
                history-max 200
                dnd true
            }
            "##,
        )
        .unwrap();
        let (st, warns) = load(&cfg);
        assert!(warns.is_empty(), "unexpected warnings: {warns:?}");
        assert!(st.notifications.enabled);
        assert_eq!(st.notifications.position, NotifyPos::BottomLeft);
        assert_eq!(st.notifications.layer, ShellLayer::Overlay);
        assert_eq!(st.notifications.sort, NotifySort::Oldest);
        assert_eq!(st.notifications.width, 380);
        assert_eq!(st.notifications.max_visible, 3);
        assert_eq!(st.notifications.timeout_ms, 4000);
        assert!(st.notifications.ignore_timeout);
        assert_eq!(st.notifications.margin_x, 18);
        assert_eq!(st.notifications.margin_y, 14);
        assert_eq!(st.notifications.gap, 10);
        assert_eq!(st.notifications.padding, 14.0);
        assert_eq!(st.notifications.border_size, 2.0);
        assert_eq!(st.notifications.border_radius, Some(8.0));
        assert!(!st.notifications.accent_bar);
        assert!(!st.notifications.show_app_name);
        assert!(!st.notifications.show_time);
        assert!(!st.notifications.markup);
        assert!(!st.notifications.actions);
        assert_eq!(st.notifications.on_button_left, NotifyBtnAct::Dismiss);
        assert_eq!(st.notifications.on_button_middle, NotifyBtnAct::None);
        assert_eq!(st.notifications.on_button_right, NotifyBtnAct::DismissAll);
        assert!(st.notifications.bg_color.is_some());
        assert_eq!(st.notifications.history_max, 200);
        assert!(st.notifications.dnd);

        let off = kdlconf::parse("notifications false\n").unwrap();
        let (st_off, warns_off) = load(&off);
        assert!(warns_off.is_empty(), "unexpected warnings: {warns_off:?}");
        assert!(!st_off.notifications.enabled);
    }

    #[test]
    fn hot_corners_overlay_and_pointer_actions_parse() {
        let cfg = kdlconf::parse(
            r#"
            hot-corners {
                size 4
                hold-ms 350
                top-left "rofi -show drun"
                top-right {
                    enter "hyprctl dispatch togglespecialworkspace"
                    left-click "wlogout"
                    right-click "apill notifications dnd toggle"
                    middle-click "apill clipboard"
                    left-hold "hyprlock"
                    right-hold "systemctl suspend"
                    scroll-up "pactl set-sink-volume @DEFAULT_SINK@ +5%"
                    scroll-down "pactl set-sink-volume @DEFAULT_SINK@ -5%"
                    dwell-ms 100
                    hold-ms 500
                }
            }
            "#,
        )
        .unwrap();
        let (st, warns) = load(&cfg);
        assert!(warns.is_empty(), "unexpected warnings: {warns:?}");
        assert_eq!(st.corners.layer, ShellLayer::Overlay);
        assert_eq!(st.corners.size, 4);
        assert_eq!(st.corners.hold_ms, 350);
        assert_eq!(st.corners.corners[0].enter.as_deref(), Some("rofi -show drun"));
        let tr = &st.corners.corners[1];
        assert!(tr.active());
        assert_eq!(tr.left_click.as_deref(), Some("wlogout"));
        assert_eq!(tr.right_click.as_deref(), Some("apill notifications dnd toggle"));
        assert_eq!(tr.middle_click.as_deref(), Some("apill clipboard"));
        assert_eq!(tr.left_hold.as_deref(), Some("hyprlock"));
        assert_eq!(tr.right_hold.as_deref(), Some("systemctl suspend"));
        assert_eq!(tr.scroll_up.as_deref(), Some("pactl set-sink-volume @DEFAULT_SINK@ +5%"));
        assert_eq!(tr.scroll_down.as_deref(), Some("pactl set-sink-volume @DEFAULT_SINK@ -5%"));
        assert_eq!(tr.dwell_ms, Some(100));
        assert_eq!(tr.hold_ms, Some(500));
    }
}
