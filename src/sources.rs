//! FEATURES: background event sources (volume, songs, brightness, file watching, custom commands).
use crate::config::Side;
use smithay_client_toolkit::reexports::calloop::channel::Sender;
use std::{
    io::{BufRead, BufReader},
    os::fd::{FromRawFd, OwnedFd},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
};

// --------------------------------------------------------------- background sources
pub enum Msg {
    VolPoke,
    MicPoke,
    /// default sink or source changed: look at both
    ServerPoke,
    Song(String, String),
    /// result of a smart-placement run: the chosen spot, or None if it could not be computed
    Placed(Option<(Side, f64)>),
    /// new content on the clipboard, already written to a file
    Clip(crate::clip_store::Incoming),
    /// output of a custom item's command: (item id, text)
    Custom(String, String),
    /// incoming desktop notification (org.freedesktop.Notifications)
    Notify(crate::dbus_notify::IncomingNotify),
    /// D-Bus CloseNotification(id)
    CloseNotify(u32),
}

/// Run a user command through `sh -c`, wait at most 5 s, and return its first output line
/// (cut to `max_chars`). Used by custom items; runs on a helper thread.
pub fn run_command(cmd: &str, max_chars: usize) -> String {
    let child = Command::new("sh").args(["-c", cmd]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let Ok(mut child) = child else { return "?".into() };
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < std::time::Duration::from_secs(5) => std::thread::sleep(std::time::Duration::from_millis(40)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return "timeout".into();
            }
        }
    }
    let mut out = String::new();
    if let Some(mut o) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut o, &mut out);
    }
    let line = out.lines().next().unwrap_or("").trim().to_string();
    if line.chars().count() > max_chars {
        line.chars().take(max_chars.saturating_sub(1)).collect::<String>() + "\u{2026}"
    } else {
        line
    }
}

/// Run a long-lived command and turn each stdout line into a message. Dies with us.
pub fn spawn_lines(cmd: &str, args: &[&str], tx: Sender<Msg>, f: fn(&str) -> Option<Msg>) -> Option<Child> {
    let mut c = Command::new(cmd);
    c.args(args).stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let mut child = c.spawn().ok()?;
    let out = child.stdout.take()?;
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(m) = f(&line) {
                if tx.send(m).is_err() {
                    break;
                }
            }
        }
    });
    Some(child)
}

pub fn inotify_watch(path: &str, mask: u32) -> Option<OwnedFd> {
    unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        if fd < 0 {
            return None;
        }
        let owned = OwnedFd::from_raw_fd(fd);
        let c = std::ffi::CString::new(path).ok()?;
        (libc::inotify_add_watch(fd, c.as_ptr(), mask) >= 0).then_some(owned)
    }
}

/// Drain an inotify fd; returns the file names it reported.
pub fn inotify_drain(fd: i32) -> Vec<Vec<u8>> {
    let mut names = vec![];
    let mut buf = [0u8; 1024];
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
        let (n, mut off) = (n as usize, 0usize);
        while off + 16 <= n {
            let len = u32::from_ne_bytes(buf[off + 12..off + 16].try_into().unwrap()) as usize;
            let end = (off + 16 + len).min(n);
            let mut name = buf[off + 16..end].to_vec();
            while name.last() == Some(&0) {
                name.pop();
            }
            names.push(name);
            off += 16 + len;
        }
    }
    names
}

pub fn backlight_dir() -> Option<String> {
    let base = "/sys/class/backlight";
    let mut v: Vec<String> = std::fs::read_dir(base).ok()?.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
    v.sort();
    v.first().map(|n| format!("{base}/{n}"))
}

pub fn read_brightness() -> Option<i32> {
    let d = backlight_dir()?;
    let cur: f64 = std::fs::read_to_string(format!("{d}/brightness")).ok()?.trim().parse().ok()?;
    let top: f64 = std::fs::read_to_string(format!("{d}/max_brightness")).ok()?.trim().parse().ok()?;
    (top > 0.0).then(|| (100.0 * cur / top).round() as i32)
}

/// Is the default microphone muted? (None if pactl is missing or fails.)
pub fn read_mic_muted() -> Option<bool> {
    let o = Command::new("pactl").args(["get-source-mute", "@DEFAULT_SOURCE@"]).env("LC_ALL", "C").output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).contains("yes"))
}

/// Run a command detached from apill: programs it starts outlive us and never become zombies.
pub fn spawn_detached(cmd: &str) {
    let mut c = Command::new("sh");
    c.args(["-c", "(sh -c \"$1\" >/dev/null 2>&1 </dev/null &)", "sh", cmd]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    if let Ok(mut child) = c.spawn() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

pub fn read_volume() -> Option<(i32, bool)> {
    let run = |what: &str| {
        Command::new("pactl").args([what, "@DEFAULT_SINK@"]).env("LC_ALL", "C").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).to_string())
    };
    let v = run("get-sink-volume")?;
    let m = run("get-sink-mute")?;
    let i = v.find('%')?;
    let digits: String = v[..i].chars().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
    Some((digits.parse().ok()?, m.contains("yes")))
}

