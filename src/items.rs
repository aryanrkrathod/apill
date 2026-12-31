//! FEATURES: the things shown in the bar. Built-in items read /proc and /sys; custom items run
//! a user command in the background (see `sources::run_command`) and show its first output line.
use crate::render::IconKind;
use crate::settings::{CustomDef, RamUnit, Settings};
use std::{fs, time::Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Ram,
    Cpu,
    Psi,
    Net,
    Clock,
    Battery,
    Custom,
}

pub struct Item {
    pub kind: Kind,
    pub id: String,
    pub label: String,
    /// index into the palette (0 = color1)
    pub ci: usize,
    pub icon: IconKind,
    /// configured base seconds between refreshes
    pub base_interval: u64,
    /// effective seconds between refreshes (scaled when adaptive is enabled)
    pub cur_interval: u64,
    pub adaptive: bool,
    unchanged_streak: u32,
    pub txt: String,
    /// text drawn before the icon (upload speed)
    pub pre: String,
    prev_net: Option<(u64, u64, Instant)>,
    interface: String,
    pub due: Option<Instant>,
    prev_cpu: Option<(u64, u64)>,
    pub level: i32,
    pub charging: bool,
    pub low_pct: i32,
    fmt: String,
    unit: RamUnit,
    psi_digits: bool,
    psi_threshold: u32,
    pub custom: Option<CustomDef>,
}

pub fn registry(s: &Settings) -> Vec<Item> {
    let col = |id: &str| s.item_colors.get(id).copied().unwrap_or(3);
    let global_adapt = s.behavior.adaptive_refresh;
    let mk = |kind, id: &str, label: &str, icon, interval, adaptive_ov: Option<bool>| Item {
        kind,
        id: id.into(),
        label: label.into(),
        ci: col(id),
        icon,
        base_interval: interval,
        cur_interval: interval,
        adaptive: adaptive_ov.unwrap_or(global_adapt) && kind != Kind::Clock,
        unchanged_streak: 0,
        txt: String::new(),
        pre: String::new(),
        prev_net: None,
        interface: s.opts.net_interface.clone(),
        due: None,
        prev_cpu: None,
        level: 0,
        charging: false,
        low_pct: s.opts.low_pct,
        fmt: s.opts.clock_fmt.clone(),
        unit: s.opts.ram_unit,
        psi_digits: s.opts.psi_digits,
        psi_threshold: s.opts.psi_threshold,
        custom: None,
    };
    let mut v = vec![
        mk(Kind::Ram, "ram", "Memory used", IconKind::Ram, s.opts.ram_interval, s.opts.ram_adaptive),
        mk(Kind::Cpu, "cpu", "CPU usage", IconKind::Cpu, s.opts.cpu_interval, s.opts.cpu_adaptive),
        mk(Kind::Psi, "psi", "CPU pressure", IconKind::Chip, s.opts.psi_interval, s.opts.psi_adaptive),
        mk(Kind::Net, "net", "Network speed", IconKind::Arrows, s.opts.net_interval, s.opts.net_adaptive),
        mk(Kind::Clock, "time", "Date and time", IconKind::Clock, 60, Some(false)),
    ];
    v.push(mk(Kind::Battery, "battery", "Battery", IconKind::Battery, 60, s.opts.battery_adaptive));
    for it in &mut v {
        if let Some(name) = s.item_icons.get(&it.id) {
            it.icon = icon_from_name(name);
        }
    }
    for c in &s.customs {
        let icon = icon_from_name(&c.icon);
        let mut it = mk(Kind::Custom, &c.id, &c.id, icon, c.interval, c.adaptive);
        it.txt = "\u{2026}".into();
        it.custom = Some(c.clone());
        v.push(it);
    }
    v
}

/// One to three typed characters, e.g. a Nerd Font symbol.
pub fn glyph_from(text: &str) -> Option<IconKind> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() || chars.len() > 3 {
        return None;
    }
    let mut g = ['\0'; 3];
    g[..chars.len()].copy_from_slice(&chars);
    Some(IconKind::Glyph(g))
}

fn icon_from_name(name: &str) -> IconKind {
    match name {
        "none" => IconKind::None,
        "dot" => IconKind::Dot,
        "bolt" => IconKind::Bolt,
        "disk" => IconKind::Disk,
        "temp" => IconKind::Temp,
        "bar" => IconKind::Bar,
        "ram" => IconKind::Ram,
        "cpu" => IconKind::Cpu,
        "psi" => IconKind::Psi,
        "clock" => IconKind::Clock,
        "gauge" => IconKind::Gauge,
        "pulse" => IconKind::Pulse,
        "arrows" => IconKind::Arrows,
        "chip" => IconKind::Chip,
        "triangles" => IconKind::Triangles,
        "chevrons" => IconKind::Chevrons,
        other => glyph_from(other).unwrap_or(IconKind::Dot),
    }
}

/// (received, sent) bytes from `/proc/net/dev`, for the interfaces `keep` accepts.
pub fn parse_net_dev(s: &str, keep: impl Fn(&str) -> bool) -> (u64, u64) {
    let (mut rx, mut tx) = (0u64, 0u64);
    for line in s.lines() {
        let Some((name, rest)) = line.split_once(':') else { continue };
        if !keep(name.trim()) {
            continue;
        }
        let v: Vec<u64> = rest.split_whitespace().filter_map(|n| n.parse().ok()).collect();
        if v.len() >= 9 {
            rx += v[0];
            tx += v[8];
        }
    }
    (rx, tx)
}

/// Bytes per second as a short label.
pub fn speed(bytes: f64) -> String {
    let kb = bytes / 1024.0;
    if kb < 999.5 {
        format!("{kb:.0}KB")
    } else if kb < 1024.0 * 99.95 {
        format!("{:.1}MB", kb / 1024.0)
    } else {
        format!("{:.0}MB", kb / 1024.0)
    }
}

fn battery_dir() -> Option<String> {
    // APILL_POWER_SUPPLY lets tests point at a fake directory
    let base = std::env::var("APILL_POWER_SUPPLY").unwrap_or_else(|_| "/sys/class/power_supply".into());
    let base = base.as_str();
    let mut names: Vec<String> = fs::read_dir(base)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("BAT"))
        .collect();
    names.sort();
    names.first().map(|n| format!("{base}/{n}"))
}

/// (charge percent, discharging) of the first battery, for the low-battery alerts.
pub fn battery_now() -> Option<(i32, bool)> {
    let d = battery_dir()?;
    let level = fs::read_to_string(format!("{d}/capacity")).ok()?.trim().parse().ok()?;
    let discharging = fs::read_to_string(format!("{d}/status")).map(|s| s.trim() == "Discharging").unwrap_or(false);
    Some((level, discharging))
}

/// Is the charger connected? None on machines without a battery.
pub fn plugged() -> Option<bool> {
    let bat = battery_dir()?;
    let base = std::path::Path::new(&bat).parent()?;
    let read = |d: &std::path::Path, f: &str| fs::read_to_string(d.join(f)).map(|s| s.trim().to_string()).unwrap_or_default();
    let mains: Vec<bool> = fs::read_dir(base).ok()?.flatten().map(|e| e.path()).filter(|d| read(d, "type") == "Mains").map(|d| read(&d, "online") == "1").collect();
    Some(if mains.is_empty() { read(std::path::Path::new(&bat), "status") != "Discharging" } else { mains.contains(&true) })
}

pub fn localtime() -> libc::tm {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    }
}

pub fn strftime(fmt: &str) -> String {
    let Ok(c) = std::ffi::CString::new(fmt) else { return String::new() };
    let tm = localtime();
    let mut buf = [0u8; 160];
    let n = unsafe { libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c.as_ptr(), &tm) };
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// Parse `avg10` from `/proc/pressure/cpu` ("some avg10=11.24 ...").
pub fn parse_psi_avg10(s: &str) -> Option<f64> {
    for line in s.lines() {
        if line.starts_with("some ") {
            for tok in line.split_whitespace() {
                if let Some(v) = tok.strip_prefix("avg10=") {
                    if let Ok(n) = v.parse::<f64>() {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

/// Map `avg10` (%) to a 0..=3 pressure level using `threshold` (%).
pub fn psi_level(avg10: f64, threshold: u32) -> i32 {
    let t = (threshold.max(1)) as f64;
    if avg10 >= t * 2.5 {
        3
    } else if avg10 >= t {
        2
    } else if avg10 >= t * 0.5 {
        1
    } else {
        0
    }
}

/// Longest text a custom element may show; longer output is cut with an ellipsis.
pub const CUSTOM_MAX_CHARS: usize = 24;

pub fn cut(line: &str) -> String {
    if line.chars().count() > CUSTOM_MAX_CHARS {
        line.chars().take(CUSTOM_MAX_CHARS - 1).collect::<String>() + "\u{2026}"
    } else {
        line.to_string()
    }
}

impl Item {
    pub fn available(&self) -> bool {
        match self.kind {
            Kind::Battery => battery_dir().is_some(),
            Kind::Psi => std::path::Path::new("/proc/pressure/cpu").exists(),
            _ => true,
        }
    }

    /// Update adaptive refresh interval based on whether this item's visual reading changed.
    pub fn record_sample(&mut self, changed: bool) {
        if !self.adaptive {
            return;
        }
        if changed {
            self.cur_interval = self.base_interval;
            self.unchanged_streak = 0;
        } else {
            self.unchanged_streak = self.unchanged_streak.saturating_add(1);
            if self.unchanged_streak >= 2 {
                let cap = (self.base_interval.saturating_mul(4)).clamp(self.base_interval, 300);
                self.cur_interval = (self.cur_interval.saturating_mul(2)).min(cap);
            }
        }
    }

    pub fn reset_adaptive(&mut self) {
        self.cur_interval = self.base_interval;
        self.unchanged_streak = 0;
    }

    /// Custom items are refreshed asynchronously; everything else is read right here.
    pub fn read(&mut self) -> String {
        match self.kind {
            Kind::Custom => self.txt.clone(),
            Kind::Ram => {
                let s = fs::read_to_string("/proc/meminfo").unwrap_or_default();
                let (mut total, mut avail) = (0f64, 0f64);
                for line in s.lines() {
                    let mut it = line.split_whitespace();
                    match it.next() {
                        Some("MemTotal:") => total = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0),
                        Some("MemAvailable:") => avail = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0),
                        _ => {}
                    }
                }
                let used = total - avail;
                match self.unit {
                    RamUnit::Gi => format!("{:.1}Gi", used / 1048576.0),
                    RamUnit::Mi => format!("{:.0}Mi", used / 1024.0),
                    RamUnit::Percent => format!("{:.0}%", if total > 0.0 { 100.0 * used / total } else { 0.0 }),
                }
            }
            Kind::Cpu => {
                let s = fs::read_to_string("/proc/stat").unwrap_or_default();
                let v: Vec<u64> = s
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .skip(1)
                    .filter_map(|n| n.parse().ok())
                    .collect();
                let mut pct = 0;
                if v.len() >= 5 {
                    let idle = v[3] + v[4];
                    let total: u64 = v.iter().sum();
                    if let Some((pi, pt)) = self.prev_cpu {
                        let (di, dt) = (idle.wrapping_sub(pi), total.wrapping_sub(pt));
                        pct = if dt > 0 { (100.0 * (1.0 - di as f64 / dt as f64)).round() as i32 } else { 0 };
                    }
                    self.prev_cpu = Some((idle, total));
                }
                format!("{pct}%")
            }
            Kind::Psi => {
                let s = fs::read_to_string("/proc/pressure/cpu").unwrap_or_default();
                let avg10 = parse_psi_avg10(&s).unwrap_or(0.0);
                let pct = avg10.round().clamp(0.0, 100.0) as i32;
                self.level = psi_level(avg10, self.psi_threshold);
                if self.psi_digits {
                    format!("{pct}%")
                } else {
                    String::new()
                }
            }
            Kind::Net => {
                let s = fs::read_to_string("/proc/net/dev").unwrap_or_default();
                // Count real hardware only, so VPNs and containers are not counted twice.
                let physical = |n: &str| std::path::Path::new(&format!("/sys/class/net/{n}/device")).exists();
                let any_physical = s.lines().filter_map(|l| l.split_once(':')).any(|(n, _)| physical(n.trim()));
                let wanted = self.interface.as_str();
                let (rx, tx) = parse_net_dev(&s, |n| {
                    if !wanted.is_empty() {
                        n == wanted
                    } else if any_physical {
                        physical(n)
                    } else {
                        n != "lo"
                    }
                });
                let now = Instant::now();
                let (mut down, mut up) = (0.0, 0.0);
                if let Some((prx, ptx, then)) = self.prev_net {
                    let secs = now.duration_since(then).as_secs_f64().max(0.1);
                    down = rx.saturating_sub(prx) as f64 / secs;
                    up = tx.saturating_sub(ptx) as f64 / secs;
                }
                self.prev_net = Some((rx, tx, now));
                self.pre = speed(up);
                speed(down)
            }
            Kind::Clock => strftime(&self.fmt),
            Kind::Battery => {
                if let Some(d) = battery_dir() {
                    if let Some(l) = fs::read_to_string(format!("{d}/capacity")).ok().and_then(|s| s.trim().parse().ok()) {
                        self.level = l;
                    }
                    if let Ok(s) = fs::read_to_string(format!("{d}/status")) {
                        self.charging = matches!(s.trim(), "Charging" | "Full");
                    }
                }
                format!("{}%", self.level)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{kdlconf, settings};

    #[test]
    fn net_counts_wanted_interfaces_and_formats_speed() {
        let s = "Inter-|\n  lo: 5 1 0 0 0 0 0 0 5 1\nwlan0: 2000 1 0 0 0 0 0 0 300 1 0 0 0 0 0 0\n";
        assert_eq!(parse_net_dev(s, |n| n == "wlan0"), (2000, 300));
        assert_eq!(speed(10.0 * 1024.0), "10KB");
        assert_eq!(speed(1024.0 * 1024.0), "1.0MB");
    }

    #[test]
    fn psi_parses_avg10_and_maps_levels() {
        let sample = "some avg10=12.50 avg60=3.17 avg300=0.76 total=58870226\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        let avg = parse_psi_avg10(sample).unwrap();
        assert!((avg - 12.5).abs() < 1e-6);
        assert_eq!(psi_level(2.0, 10), 0);
        assert_eq!(psi_level(5.0, 10), 1);
        assert_eq!(psi_level(10.0, 10), 2);
        assert_eq!(psi_level(25.0, 10), 3);
    }

    #[test]
    fn adaptive_interval_backs_off_and_resets() {
        let cfg = kdlconf::parse("cpu { every 3; }\n").unwrap();
        let (st, _) = settings::load(&cfg);
        let mut reg = registry(&st);
        let cpu = reg.iter_mut().find(|i| i.id == "cpu").unwrap();
        assert_eq!(cpu.cur_interval, 3);
        cpu.record_sample(false);
        assert_eq!(cpu.cur_interval, 3);
        cpu.record_sample(false);
        assert_eq!(cpu.cur_interval, 6);
        cpu.record_sample(false);
        assert_eq!(cpu.cur_interval, 12);
        cpu.record_sample(false);
        assert_eq!(cpu.cur_interval, 12); // capped at 4x base (12s)
        cpu.record_sample(true);
        assert_eq!(cpu.cur_interval, 3);
    }
}
