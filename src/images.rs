//! Notification pictures, shrunk to thumbnail size as soon as they arrive.
use tiny_skia::{IntSize, Pixmap};

const MAX_SIDE: u32 = 8192;
const MAX_FILE: u64 = 16 * 1024 * 1024;

/// Raw RGB(A) rows as sent in the `image-data` hint.
#[derive(Clone, Debug, PartialEq)]
pub struct Raw {
    w: u32,
    h: u32,
    /// premultiplied RGBA, tightly packed
    rgba: Vec<u8>,
}

impl Raw {
    pub fn new(w: i32, h: i32, stride: i32, bits: i32, channels: i32, data: &[u8]) -> Option<Raw> {
        if w <= 0 || h <= 0 || w as u32 > MAX_SIDE || h as u32 > MAX_SIDE || bits != 8 || !(3..=4).contains(&channels) {
            return None;
        }
        let (w, h, stride, ch) = (w as usize, h as usize, usize::try_from(stride).ok()?, channels as usize);
        // the last row may be shorter than the stride
        if stride < w * ch || data.len() < stride.checked_mul(h - 1)? + w * ch {
            return None;
        }
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for p in data[y * stride..y * stride + w * ch].chunks_exact(ch) {
                let a = if ch == 4 { p[3] as u32 } else { 255 };
                rgba.extend([0, 1, 2].map(|i| (p[i] as u32 * a / 255) as u8));
                rgba.push(a as u8);
            }
        }
        Some(Raw { w: w as u32, h: h as u32, rgba })
    }
}

/// Average blocks of pixels so large screenshots shrink without jagged edges.
fn shrink(src: &[u8], w: u32, h: u32, max: u32) -> Option<Pixmap> {
    let scale = (max as f32 / w.max(h) as f32).min(1.0);
    let (nw, nh) = (((w as f32 * scale) as u32).max(1), ((h as f32 * scale) as u32).max(1));
    let mut out = Vec::with_capacity((nw * nh * 4) as usize);
    for y in 0..nh {
        let (y0, y1) = (y as u64 * h as u64 / nh as u64, ((y + 1) as u64 * h as u64 / nh as u64).max(y as u64 * h as u64 / nh as u64 + 1));
        for x in 0..nw {
            let (x0, x1) = (x as u64 * w as u64 / nw as u64, ((x + 1) as u64 * w as u64 / nw as u64).max(x as u64 * w as u64 / nw as u64 + 1));
            let mut sum = [0u64; 4];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = ((sy * w as u64 + sx) * 4) as usize;
                    for c in 0..4 {
                        sum[c] += src[i + c] as u64;
                    }
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            out.extend(sum.map(|s| (s / n) as u8));
        }
    }
    Pixmap::from_vec(out, IntSize::from_wh(nw, nh)?)
}

/// A path, a `file://` URI or an icon name to a PNG file on disk.
fn find(name: &str) -> Option<std::path::PathBuf> {
    if name.is_empty() {
        return None;
    }
    if let Some(rest) = name.strip_prefix("file://") {
        return Some(percent_decode(rest).into());
    }
    if name.starts_with('/') {
        return Some(name.into());
    }
    if name.contains('/') {
        return None;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs = vec![format!("{home}/.local/share/icons/hicolor")];
    dirs.push("/usr/share/icons/hicolor".into());
    let mut tries = Vec::new();
    for d in &dirs {
        for size in ["128x128", "96x96", "64x64", "48x48", "256x256", "32x32"] {
            for kind in ["apps", "status"] {
                tries.push(format!("{d}/{size}/{kind}/{name}.png"));
            }
        }
    }
    tries.push(format!("/usr/share/pixmaps/{name}.png"));
    tries.into_iter().map(std::path::PathBuf::from).find(|p| p.is_file())
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_file(name: &str, max: u32) -> Option<Pixmap> {
    let path = find(name)?;
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    let data = std::fs::read(&path).ok()?;
    // check the size in the PNG header before decoding it into memory
    let side = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    if !data.starts_with(b"\x89PNG") || side(16)? > MAX_SIDE || side(20)? > MAX_SIDE {
        return None;
    }
    let img = Pixmap::decode_png(&data).ok()?;
    shrink(img.data(), img.width(), img.height(), max)
}

/// Small preview of a PNG on disk (the clipboard picker).
pub fn thumbnail_file(path: &std::path::Path, max: u32) -> Option<Pixmap> {
    from_file(path.to_str()?, max)
}

/// The attached picture if there is one, otherwise the app icon.
pub fn thumbnail(data: Option<&Raw>, path: &str, app_icon: &str, max: u32) -> Option<Pixmap> {
    data.and_then(|r| shrink(&r.rgba, r.w, r.h, max))
        .or_else(|| from_file(path, max))
        .or_else(|| from_file(app_icon, max))
}
