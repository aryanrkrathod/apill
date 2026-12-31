//! FEATURES: kernel events that replace polling: power / backlight / input uevents, a wall-clock
//! timer for the clock item, and long-running `listen` commands for custom items.
use crate::{
    capslock, items,
    render::{Glyph, Osd},
    sources::{run_command, Msg},
    App,
};
use smithay_client_toolkit::reexports::calloop::{
    generic::Generic,
    timer::{TimeoutAction, Timer},
    Interest, Mode, PostAction,
};
use std::{
    io::{BufRead, BufReader},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::Duration,
};

// --------------------------------------------------------------- kernel uevents
/// The socket udev listens on: the kernel announces device changes here (no root needed).
fn uevent_socket() -> Option<OwnedFd> {
    unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, libc::NETLINK_KOBJECT_UEVENT);
        if fd < 0 {
            return None;
        }
        let owned = OwnedFd::from_raw_fd(fd);
        let mut addr: libc::sockaddr_nl = std::mem::zeroed();
        addr.nl_family = libc::AF_NETLINK as u16;
        addr.nl_groups = 1; // kernel events
        let len = std::mem::size_of::<libc::sockaddr_nl>() as u32;
        (libc::bind(fd, (&addr as *const libc::sockaddr_nl).cast(), len) == 0).then_some(owned)
    }
}

/// (action, subsystem) of one uevent packet.
pub fn parse_uevent(packet: &[u8]) -> Option<(&str, &str)> {
    let (mut action, mut subsystem) = (None, None);
    for field in packet.split(|&b| b == 0) {
        if let Some(v) = field.strip_prefix(b"ACTION=") {
            action = std::str::from_utf8(v).ok();
        } else if let Some(v) = field.strip_prefix(b"SUBSYSTEM=") {
            subsystem = std::str::from_utf8(v).ok();
        }
    }
    Some((action?, subsystem?))
}

// --------------------------------------------------------------- wall clock
const TFD_ABSTIME_CANCEL_ON_SET: i32 = 1 | 2;

/// Fire on every multiple of `step` seconds of real time (0 = off). A wall-clock timer also fires
/// right after suspend and is cancelled (and so wakes us) when the time is changed.
fn set_clock(fd: RawFd, step: i64) {
    unsafe {
        let mut spec: libc::itimerspec = std::mem::zeroed();
        if step > 0 {
            let now = libc::time(std::ptr::null_mut()) as i64;
            spec.it_value.tv_sec = ((now / step + 1) * step) as libc::time_t;
            spec.it_interval.tv_sec = step as libc::time_t;
        }
        libc::timerfd_settime(fd, TFD_ABSTIME_CANCEL_ON_SET, &spec, std::ptr::null_mut());
    }
}

pub fn has_seconds(fmt: &str) -> bool {
    ["%S", "%T", "%s", "%X", "%r", "%c"].iter().any(|s| fmt.contains(s))
}

#[derive(Default)]
pub struct Events {
    clock_fd: Option<RawFd>,
    plugged: Option<bool>,
    power_pending: bool,
    input_pending: bool,
    listeners: Vec<u32>,
    keyboards: std::collections::HashSet<std::path::PathBuf>,
    warned_caps: bool,
}

impl App {
    pub fn start_events(&mut self) {
        self.ev.plugged = items::plugged();
        if let Some(fd) = uevent_socket() {
            let _ = self.lh.insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, f, app| {
                let mut buf = [0u8; 4096];
                let (mut power, mut light, mut input) = (false, false, false);
                loop {
                    let n = unsafe { libc::recv(f.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
                    if n <= 0 {
                        break;
                    }
                    match parse_uevent(&buf[..n as usize]) {
                        Some((_, "power_supply")) => power = true,
                        Some((_, "backlight")) => light = true,
                        Some(("add", "input")) => input = true,
                        _ => {}
                    }
                }
                if power {
                    app.on_power();
                }
                if light {
                    app.on_bri_event();
                }
                if input {
                    app.on_input_added();
                }
                Ok(PostAction::Continue)
            });
        }
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC) };
        if fd >= 0 {
            let owned = unsafe { OwnedFd::from_raw_fd(fd) };
            let source = Generic::new(owned, Interest::READ, Mode::Level);
            let added = self.lh.insert_source(source, |_, f, app| {
                let mut n = 0u64;
                let r = unsafe { libc::read(f.as_raw_fd(), (&mut n as *mut u64).cast(), 8) };
                // r < 0: the time was set; either way the text may be out of date
                if r != 0 {
                    app.on_clock();
                }
                Ok(PostAction::Continue)
            });
            if added.is_ok() {
                self.ev.clock_fd = Some(fd);
            }
        }
    }

    pub fn clock_driven(&self) -> bool {
        self.ev.clock_fd.is_some()
    }

    /// Run the wall-clock timer only while the clock is visible.
    pub fn arm_clock(&mut self) {
        let Some(fd) = self.ev.clock_fd else { return };
        let wanted = !self.is_paused() && self.conf.items().iter().any(|i| i == "time");
        let step = match (wanted, has_seconds(&self.settings.opts.clock_fmt)) {
            (false, _) => 0,
            (true, true) => 1,
            (true, false) => 60,
        };
        set_clock(fd, step);
    }

    fn on_clock(&mut self) {
        self.arm_clock(); // re-arm after a time change
        for it in self.registry.iter_mut().filter(|i| i.id == "time") {
            it.due = None;
        }
        if !self.is_paused() {
            self.tick();
        }
    }

    /// The charger or the battery changed. Status can settle a moment after the event, so look twice.
    fn on_power(&mut self) {
        if self.ev.power_pending {
            return;
        }
        self.ev.power_pending = true;
        let mut looks = 0;
        let _ = self.lh.insert_source(Timer::from_duration(Duration::from_millis(120)), move |_, _, app| {
            app.refresh_power();
            looks += 1;
            if looks < 2 {
                TimeoutAction::ToDuration(Duration::from_millis(1500))
            } else {
                app.ev.power_pending = false;
                TimeoutAction::Drop
            }
        });
    }

    fn refresh_power(&mut self) {
        for it in self.registry.iter_mut().filter(|i| i.id == "battery") {
            it.due = None;
            it.reset_adaptive();
        }
        if !self.is_paused() {
            self.tick();
            self.reschedule();
        }
        if !self.settings.alerts.is_empty() {
            self.check_alerts();
        }
        let now = items::plugged();
        if now.is_some() && now != self.ev.plugged {
            let first = self.ev.plugged.is_none();
            self.ev.plugged = now;
            if !first && self.osd_on("charging") {
                let level = items::battery_now().map_or(0, |b| b.0);
                let (g, t) = if now == Some(true) { (Glyph::Charging, "Charging") } else { (Glyph::Battery, "On battery") };
                self.show_osd(Osd::notice(g, self.settings.popup_ci[1], format!("{t} {level}%")));
            }
        }
    }

    // ---- custom items
    /// (Re)start the long-running commands of `listen` items that are on the bar.
    pub fn sync_listeners(&mut self) {
        self.stop_listeners();
        let active = self.conf.items();
        let wanted: Vec<_> = self.settings.customs.iter().filter(|c| c.listen && active.contains(&c.id)).cloned().collect();
        for c in wanted {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", &c.command]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
            unsafe {
                cmd.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    Ok(())
                });
            }
            let Ok(mut child) = cmd.spawn() else { continue };
            let Some(out) = child.stdout.take() else { continue };
            self.ev.listeners.push(child.id());
            let (tx, id) = (self.tx.clone(), c.id.clone());
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if tx.send(Msg::Custom(id.clone(), items::cut(line.trim()))).is_err() {
                        break;
                    }
                }
                let _ = child.wait();
            });
        }
    }

    pub fn stop_listeners(&mut self) {
        for pid in self.ev.listeners.drain(..) {
            // the whole process group, so pipelines go too
            unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
        }
    }

    /// `apill update ID [text]`: show the given text, or run the item's command again now.
    pub fn update_cmd(&mut self, id: &str, text: &[&str]) -> String {
        let Some(c) = self.settings.customs.iter().find(|c| c.id == id).cloned() else {
            return format!("no item \"{id}\" in the config");
        };
        if !text.is_empty() {
            self.on_msg(Msg::Custom(c.id, items::cut(&text.join(" "))));
        } else if c.listen {
            return "that item is `listen`: it updates itself (or pass the text to show)".into();
        } else {
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Msg::Custom(c.id.clone(), run_command(&c.command, items::CUSTOM_MAX_CHARS)));
            });
        }
        "ok".into()
    }

    // ---- keyboards (caps lock LED), including ones plugged in later
    pub fn open_keyboards(&mut self) {
        if !self.osd_on("caps") {
            return;
        }
        let (leds, denied) = capslock::open_devices(&self.ev.keyboards);
        if leds.is_empty() && denied && self.ev.keyboards.is_empty() && !self.ev.warned_caps {
            self.ev.warned_caps = true;
            eprintln!("[apill] caps lock indicator is off: no read access to /dev/input/event* (add yourself to the 'input' group, or write `osd {{ caps false; }}` to hide this note)");
        }
        for led in leds {
            self.caps_last.get_or_insert(led.on);
            let path = led.path.clone();
            let added = self.lh.insert_source(Generic::new(led.fd, Interest::READ, Mode::Level), move |_, f, app| {
                let mut buf = [0u8; 24 * 16];
                loop {
                    let n = unsafe { libc::read(f.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                    if n > 0 {
                        if let Some(on) = capslock::parse_events(&buf[..n as usize]) {
                            app.on_caps(on);
                        }
                        continue;
                    }
                    if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock {
                        return Ok(PostAction::Continue);
                    }
                    // unplugged: drop the device, or its error state would wake us forever
                    app.ev.keyboards.remove(&path);
                    return Ok(PostAction::Remove);
                }
            });
            if added.is_ok() {
                self.ev.keyboards.insert(led.path);
            }
        }
    }

    fn on_input_added(&mut self) {
        if self.ev.input_pending {
            return;
        }
        self.ev.input_pending = true;
        // udev needs a moment to set the new node's permissions
        let _ = self.lh.insert_source(Timer::from_duration(Duration::from_millis(1000)), |_, _, app| {
            app.ev.input_pending = false;
            app.open_keyboards();
            TimeoutAction::Drop
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uevents_are_read() {
        let p = b"change@/devices/x\0ACTION=change\0DEVPATH=/devices/x\0SUBSYSTEM=power_supply\0SEQNUM=1\0";
        assert_eq!(parse_uevent(p), Some(("change", "power_supply")));
        assert_eq!(parse_uevent(b"libudev\0"), None);
    }

    #[test]
    fn clock_formats_with_seconds_tick_every_second() {
        assert!(has_seconds("%H:%M:%S"));
        assert!(!has_seconds("%a %H:%M"));
    }
}
