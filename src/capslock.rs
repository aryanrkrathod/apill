//! FEATURES: caps lock indicator.
//!
//! Wayland never tells a background program about caps lock, and the LED files in /sys do not
//! notify on change. The one event-driven source is the keyboard's evdev node: the kernel emits
//! an EV_LED event when the LED changes. We ask the kernel (EVIOCSMASK) to deliver *only* EV_LED
//! events, so apill is not woken by ordinary key presses. Needs read access to /dev/input/event*
//! (usually the `input` group); without it the indicator simply stays off.
use std::{
    fs,
    os::fd::{FromRawFd, OwnedFd},
};

const EV_LED: u16 = 0x11;
const LED_CAPSL: u16 = 1;

const fn ioc(dir: u32, nr: u32, size: u32) -> libc::c_ulong {
    ((dir << 30) | (size << 16) | ((b'E' as u32) << 8) | nr) as libc::c_ulong
}
const READ: u32 = 2;
const WRITE: u32 = 1;
const fn eviocgbit(ev: u32, len: u32) -> libc::c_ulong {
    ioc(READ, 0x20 + ev, len)
}
const fn eviocgled(len: u32) -> libc::c_ulong {
    ioc(READ, 0x19, len)
}
const EVIOCSMASK: libc::c_ulong = ioc(WRITE, 0x93, 16);

#[repr(C)]
struct InputMask {
    kind: u32,
    codes_size: u32,
    codes_ptr: u64,
}

pub struct Led {
    pub fd: OwnedFd,
    /// caps lock state when we opened it
    pub on: bool,
    pub path: std::path::PathBuf,
}

/// Open every keyboard we may read. Second value: some device was there but not readable.
pub fn open_devices(skip: &std::collections::HashSet<std::path::PathBuf>) -> (Vec<Led>, bool) {
    let (mut found, mut denied) = (vec![], false);
    let Ok(rd) = fs::read_dir("/dev/input") else { return (found, denied) };
    for e in rd.flatten() {
        let name = e.file_name();
        if !name.to_string_lossy().starts_with("event") || skip.contains(&e.path()) {
            continue;
        }
        let Ok(path) = std::ffi::CString::new(e.path().to_string_lossy().as_bytes()) else { continue };
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            denied |= std::io::Error::last_os_error().raw_os_error() == Some(libc::EACCES);
            continue;
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        // does it have a caps lock LED?
        let mut bits = [0u8; 1];
        let ok = unsafe { libc::ioctl(fd, eviocgbit(EV_LED as u32, 1), bits.as_mut_ptr()) } >= 0;
        if !ok || bits[0] & (1 << LED_CAPSL) == 0 {
            continue;
        }
        // deliver only EV_LED events (event type mask, type 0)
        let mut types = [0u8; 4];
        types[(EV_LED / 8) as usize] |= 1 << (EV_LED % 8);
        let mask = InputMask { kind: 0, codes_size: types.len() as u32, codes_ptr: types.as_ptr() as u64 };
        unsafe { libc::ioctl(fd, EVIOCSMASK, &mask as *const InputMask) };
        let mut leds = [0u8; 1];
        unsafe { libc::ioctl(fd, eviocgled(1), leds.as_mut_ptr()) };
        found.push(Led { fd: owned, on: leds[0] & (1 << LED_CAPSL) != 0, path: e.path() });
    }
    (found, denied)
}

/// Last caps lock state announced in a chunk of raw evdev events, if any.
pub fn parse_events(buf: &[u8]) -> Option<bool> {
    let size = std::mem::size_of::<libc::input_event>();
    let mut state = None;
    for chunk in buf.chunks_exact(size) {
        let ev: libc::input_event = unsafe { std::ptr::read_unaligned(chunk.as_ptr().cast()) };
        if ev.type_ == EV_LED && ev.code == LED_CAPSL {
            state = Some(ev.value != 0);
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: u16, code: u16, value: i32) -> Vec<u8> {
        let mut e: libc::input_event = unsafe { std::mem::zeroed() };
        (e.type_, e.code, e.value) = (kind, code, value);
        unsafe { std::slice::from_raw_parts((&e as *const libc::input_event).cast::<u8>(), std::mem::size_of::<libc::input_event>()).to_vec() }
    }

    #[test]
    fn caps_on_and_off_are_recognised() {
        assert_eq!(parse_events(&ev(EV_LED, LED_CAPSL, 1)), Some(true));
        assert_eq!(parse_events(&ev(EV_LED, LED_CAPSL, 0)), Some(false));
    }

    #[test]
    fn other_leds_and_keys_are_ignored() {
        assert_eq!(parse_events(&ev(EV_LED, 0, 1)), None); // num lock
        assert_eq!(parse_events(&ev(1, 30, 1)), None); // a key press
    }

    #[test]
    fn last_event_in_a_burst_wins() {
        let mut b = ev(EV_LED, LED_CAPSL, 1);
        b.extend(ev(0, 0, 0));
        b.extend(ev(EV_LED, LED_CAPSL, 0));
        assert_eq!(parse_events(&b), Some(false));
    }

    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        // EVIOCGBIT(EV_LED, 1) = 0x80014531, EVIOCSMASK = 0x40104593 (x86-64 / aarch64)
        assert_eq!(eviocgbit(EV_LED as u32, 1), 0x8001_4531);
        assert_eq!(EVIOCSMASK, 0x4010_4593);
    }
}
