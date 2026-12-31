//! Clipboard history on disk: one file per entry, nothing kept in memory.
//! The file name carries everything needed to order and de-duplicate entries:
//! `<sequence>-<content hash>-<length>.<kind>` in a private (0700) folder.
use std::{
    fs,
    io::{Read, Write},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// (MIME type, file extension) of the pictures that are kept.
pub const IMAGES: [(&str, &str); 5] = [("image/png", "png"), ("image/jpeg", "jpg"), ("image/webp", "webp"), ("image/gif", "gif"), ("image/bmp", "bmp")];
pub const TEXTS: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"];
/// Added to what apill itself offers, so it does not record its own selection again.
pub const OWN_MIME: &str = "application/x-apill";

/// What to read from an offer: text wins over pictures (office apps offer both for a selection).
/// Returns (MIME type, extension). Password-manager secrets are never taken.
pub fn pick_mime(mimes: &[String], images: bool) -> Option<(&'static str, &'static str)> {
    let has = |w: &str| mimes.iter().any(|m| m == w);
    if has("x-kde-passwordManagerHint") || has(OWN_MIME) {
        return None;
    }
    TEXTS
        .into_iter()
        .find(|t| has(t))
        .map(|t| (t, "txt"))
        .or_else(|| IMAGES.into_iter().filter(|_| images).find(|(m, _)| has(m)))
}

/// `persist` history lives in the state folder; otherwise in the cache folder, wiped on start and quit.
pub fn dir(persist: bool) -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    let (var, def) = if persist { ("XDG_STATE_HOME", ".local/state") } else { ("XDG_CACHE_HOME", ".cache") };
    PathBuf::from(std::env::var(var).unwrap_or_else(|_| format!("{home}/{def}"))).join("apill/clipboard")
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    seq: u64,
    hash: u64,
    pub len: u64,
    pub ext: String,
}

impl Entry {
    fn parse(path: PathBuf) -> Option<Entry> {
        let name = path.file_name()?.to_str()?;
        let (stem, ext) = name.split_once('.')?;
        let mut p = stem.split('-');
        let seq = u64::from_str_radix(p.next()?, 16).ok()?;
        let hash = u64::from_str_radix(p.next()?, 16).ok()?;
        let len = p.next()?.parse().ok()?;
        let ext = ext.to_string();
        p.next().is_none().then_some(Entry { path, seq, hash, len, ext })
    }

    pub fn mime(&self) -> Option<&'static str> {
        IMAGES.iter().find(|(_, e)| *e == self.ext).map(|(m, _)| *m)
    }

    /// One line for the picker and `apill clipboard list`; reads only the start of the file.
    pub fn label(&self) -> String {
        let mut head = Vec::new();
        let limit = if self.mime().is_some() { 24 } else { 4096 };
        if let Ok(f) = fs::File::open(&self.path) {
            let _ = f.take(limit).read_to_end(&mut head);
        }
        if self.mime().is_none() {
            return label(&String::from_utf8_lossy(&head), 100);
        }
        let size = match self.len {
            n if n < 1024 => format!("{n} B"),
            n if n < 1024 * 1024 => format!("{} KB", n / 1024),
            n => format!("{:.1} MB", n as f64 / 1048576.0),
        };
        let be = |at: usize| head.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        let dims = match (self.ext.as_str(), be(16), be(20)) {
            ("png", Some(w), Some(h)) => format!(" {w}\u{d7}{h}"),
            _ => String::new(),
        };
        format!("[image] {}{dims}, {size}", self.ext.to_uppercase())
    }
}

/// One-line preview of a text: whitespace collapsed, cut with an ellipsis.
pub fn label(text: &str, max_chars: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > max_chars {
        one.chars().take(max_chars.saturating_sub(1)).collect::<String>() + "\u{2026}"
    } else {
        one
    }
}

/// Content received from another program, waiting in a temporary file.
#[derive(Debug)]
pub struct Incoming {
    pub tmp: PathBuf,
    pub hash: u64,
    pub len: u64,
    pub ext: &'static str,
}

const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;
fn fnv(mut h: u64, data: &[u8]) -> u64 {
    for &b in data {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    h
}

pub fn create_dir(dir: &Path) -> bool {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).is_ok()
}

fn temp_file(dir: &Path) -> Option<(PathBuf, fs::File)> {
    static N: AtomicU32 = AtomicU32::new(0);
    create_dir(dir);
    let p = dir.join(format!(".tmp-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p).ok()?;
    Some((p, f))
}

/// Copy `source` into a temporary file in `dir`, a block at a time. None if it is empty, only
/// blank text, larger than `max`, or fails.
fn stream(dir: &Path, ext: &'static str, max: u64, mut source: impl FnMut(&mut [u8]) -> Option<usize>) -> Option<Incoming> {
    let (tmp, mut file) = temp_file(dir)?;
    let mut buf = vec![0u8; 32 * 1024];
    let (mut hash, mut len, mut blank) = (FNV_START, 0u64, ext == "txt");
    let ok = loop {
        let Some(n) = source(&mut buf) else { break false };
        if n == 0 {
            break true;
        }
        len += n as u64;
        if len > max || file.write_all(&buf[..n]).is_err() {
            break false;
        }
        hash = fnv(hash, &buf[..n]);
        blank = blank && buf[..n].iter().all(|b| b.is_ascii_whitespace());
    };
    if ok && len > 0 && !blank {
        Some(Incoming { tmp, hash, len, ext })
    } else {
        let _ = fs::remove_file(&tmp);
        None
    }
}

/// Read what a source client writes into a pipe (it may be slow or never finish: give up after
/// 5 s without data).
pub fn receive(dir: &Path, fd: OwnedFd, ext: &'static str, max: u64) -> Option<Incoming> {
    stream(dir, ext, max, |buf| loop {
        let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut p, 1, 5000) } <= 0 {
            return None;
        }
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n >= 0 {
            return Some(n as usize);
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return None;
        }
    })
}

/// Entries, newest first.
pub fn list(dir: &Path) -> Vec<Entry> {
    let mut v: Vec<Entry> = fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| Entry::parse(e.path())).collect();
    v.sort_by(|a, b| b.seq.cmp(&a.seq));
    v
}

fn next_seq(entries: &[Entry]) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0);
    now.max(entries.first().map_or(0, |e| e.seq + 1))
}

fn file_name(seq: u64, hash: u64, len: u64, ext: &str) -> String {
    format!("{seq:016x}-{hash:016x}-{len}.{ext}")
}

/// Make `new` the newest entry: an identical older one is replaced, the oldest beyond `max` dropped.
pub fn push(dir: &Path, new: Incoming, max: usize) {
    let entries = list(dir);
    let name = file_name(next_seq(&entries), new.hash, new.len, new.ext);
    if fs::rename(&new.tmp, dir.join(name)).is_err() {
        let _ = fs::remove_file(&new.tmp);
        return;
    }
    let mut kept = 1;
    for e in &entries {
        if (e.hash, e.len, e.ext.as_str()) != (new.hash, new.len, new.ext) && kept < max {
            kept += 1;
        } else {
            let _ = fs::remove_file(&e.path);
        }
    }
}

pub fn push_text(dir: &Path, text: &str, max: usize) {
    let mut left = text.as_bytes();
    let got = stream(dir, "txt", u64::MAX, |buf| {
        let n = left.len().min(buf.len());
        buf[..n].copy_from_slice(&left[..n]);
        left = &left[n..];
        Some(n)
    });
    if let Some(new) = got {
        push(dir, new, max);
    }
}

/// Move an existing entry to the top; returns its new path.
pub fn touch(dir: &Path, e: &Entry) -> PathBuf {
    let new = dir.join(file_name(next_seq(&list(dir)), e.hash, e.len, &e.ext));
    if fs::rename(&e.path, &new).is_ok() {
        new
    } else {
        e.path.clone()
    }
}

/// Drop entries beyond `max` and half-written files left by a crash.
pub fn trim(dir: &Path, max: usize) {
    for e in list(dir).iter().skip(max) {
        let _ = fs::remove_file(&e.path);
    }
    for f in fs::read_dir(dir).into_iter().flatten().flatten() {
        if f.file_name().to_string_lossy().starts_with(".tmp-") {
            let _ = fs::remove_file(f.path());
        }
    }
}

pub fn clear(dir: &Path) {
    trim(dir, 0);
    let _ = fs::remove_dir(dir);
}

/// The single JSON file of earlier versions, newest first.
pub fn import_json(dir: &Path, old: &Path, max: usize) {
    let Some(items) = fs::read_to_string(old).ok().and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok()) else { return };
    for t in items.iter().take(max).rev() {
        push_text(dir, t, max);
    }
    let _ = fs::remove_file(old);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("apill-clip-{name}-{}", std::process::id()));
        clear(&d);
        d
    }

    fn texts(d: &Path) -> Vec<String> {
        list(d).iter().map(|e| fs::read_to_string(&e.path).unwrap()).collect()
    }

    #[test]
    fn newest_first_without_duplicates_and_capped() {
        let d = tmp("order");
        for t in ["a", "b", "c", "a"] {
            push_text(&d, t, 10);
        }
        assert_eq!(texts(&d), ["a", "c", "b"]);
        push_text(&d, "  \n ", 10);
        assert_eq!(list(&d).len(), 3);
        for i in 0..6 {
            push_text(&d, &i.to_string(), 3);
        }
        assert_eq!(texts(&d), ["5", "4", "3"]);
        let older = list(&d)[2].clone();
        touch(&d, &older);
        assert_eq!(texts(&d), ["3", "5", "4"]);
        clear(&d);
        assert!(!d.exists());
    }

    #[test]
    fn old_json_history_is_imported_in_order() {
        let d = tmp("json");
        create_dir(&d);
        let old = d.join("clipboard.json");
        fs::write(&old, r#"["new","old"]"#).unwrap();
        import_json(&d, &old, 10);
        assert_eq!(texts(&d), ["new", "old"]);
        assert!(!old.exists());
        clear(&d);
    }

    #[test]
    fn mime_choice() {
        let m = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(pick_mime(&m(&["STRING", "text/plain"]), true), Some(("text/plain", "txt")));
        assert_eq!(pick_mime(&m(&["text/html", "image/png"]), true), Some(("image/png", "png")));
        assert_eq!(pick_mime(&m(&["image/png"]), false), None);
        assert_eq!(pick_mime(&m(&["text/plain", "x-kde-passwordManagerHint"]), true), None);
        assert_eq!(pick_mime(&m(&["text/plain", OWN_MIME]), true), None);
    }

    #[test]
    fn labels_are_one_line_and_short() {
        assert_eq!(label("  hello\n\tworld  ", 50), "hello world");
        assert_eq!(label("abcdefghij", 5), "abcd\u{2026}");
    }
}
