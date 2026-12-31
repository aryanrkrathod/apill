//! Drawing. Everything is plain vector work on a tiny-skia pixmap; text comes from ab_glyph.
use crate::config::Side;
pub use crate::settings::Look;
use crate::settings::{SepStyle, WinStyle};
use ab_glyph::{point, Font, FontRef, PxScale, ScaleFont};
use std::f32::consts::PI;
use tiny_skia::*;

// ---- look: sizes come from theme.kdl (see settings.rs); these are fixed geometry
pub type Rgb = [f32; 3];

thread_local! {
    static SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
    static LOOK: std::cell::Cell<Look> = const { std::cell::Cell::new(Look::DEFAULT) };
}

pub fn set_look(l: Look) {
    LOOK.with(|c| c.set(l));
}

pub fn look() -> Look {
    LOOK.with(|c| c.get())
}

/// Everything is laid out in logical pixels; this maps them to device pixels (HiDPI).
fn root() -> Transform {
    let s = SCALE.with(|c| c.get());
    Transform::from_scale(s, s)
}

/// Logical size of the pixmap.
fn logical(pm: &PixmapMut) -> (f32, f32) {
    let s = SCALE.with(|c| c.get());
    (pm.width() as f32 / s, pm.height() as f32 / s)
}

#[derive(Clone, PartialEq)]
pub struct Theme {
    pub bg: Rgb,
    pub bg_a: f32,
    pub fg: Rgb,
    pub green: Rgb,
    pub red: Rgb,
    pub pal: [Rgb; 6],
    pub accent: Rgb,
}

impl Default for Theme {
    fn default() -> Self {
        let pal = [
            [0.85, 0.45, 0.45],
            [0.50, 0.78, 0.55],
            [0.88, 0.76, 0.45],
            [0.50, 0.65, 0.92],
            [0.72, 0.58, 0.90],
            [0.50, 0.80, 0.85],
        ];
        Theme {
            bg: [0.11, 0.11, 0.12],
            bg_a: 0.94,
            fg: [0.93, 0.93, 0.93],
            green: [0.45, 0.85, 0.50],
            red: [0.95, 0.40, 0.40],
            pal,
            accent: pal[3],
        }
    }
}

fn hex(h: &str) -> Option<Rgb> {
    let h = h.trim_start_matches('#');
    if h.len() < 6 {
        return None;
    }
    let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(|v| v as f32 / 255.0);
    Some([c(0)?, c(2)?, c(4)?])
}

impl Theme {
    /// Pull colors from pywal; None if the file is missing or malformed (keep defaults).
    pub fn build(bg: Rgb, fg: Rgb, green: Rgb, red: Rgb, pal: [Rgb; 6], accent: usize, opacity: f32) -> Theme {
        Theme { bg, bg_a: opacity, fg, green, red, pal, accent: pal[accent.min(5)] }
    }

    pub fn from_wal(path: &str, opacity: f32, accent: usize) -> Option<Theme> {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        let col = |i: usize| hex(v["colors"][format!("color{i}")].as_str()?);
        let mut pal = [[0.0; 3]; 6];
        for (k, slot) in pal.iter_mut().enumerate() {
            *slot = col(k + 1)?;
        }
        Some(Theme::build(
            hex(v["special"]["background"].as_str()?)?,
            hex(v["special"]["foreground"].as_str()?)?,
            col(2)?,
            col(1)?,
            pal,
            accent,
            opacity,
        ))
    }
}

pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] * (1.0 - t) + b[0] * t, a[1] * (1.0 - t) + b[1] * t, a[2] * (1.0 - t) + b[2] * t]
}

fn color(c: Rgb, a: f32) -> Color {
    Color::from_rgba(c[0].clamp(0.0, 1.0), c[1].clamp(0.0, 1.0), c[2].clamp(0.0, 1.0), a.clamp(0.0, 1.0)).unwrap()
}

// --------------------------------------------------------------- fonts
pub struct Fonts {
    bold: FontRef<'static>,
    reg: FontRef<'static>,
}

fn map_font(pattern: &str, fallback: &str) -> FontRef<'static> {
    let path = std::process::Command::new("fc-match")
        .args(["-f", "%{file}", pattern])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string());
    let file = std::fs::File::open(&path)
        .or_else(|_| std::fs::File::open(fallback))
        .unwrap_or_else(|_| panic!("no font found ({path})"));
    // mmap instead of reading: pages load lazily and are shared with the page cache
    let map = unsafe { memmap2::Mmap::map(&file).expect("mmap font") };
    let bytes: &'static [u8] = Box::leak(Box::new(map));
    FontRef::try_from_slice(bytes).expect("parse font")
}

impl Fonts {
    pub fn load(family: &str) -> Fonts {
        Fonts {
            bold: map_font(&format!("{family}:bold"), "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"),
            reg: map_font(family, "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
        }
    }

    /// Pango "Sans Bold 9" = 9pt at 96 dpi
    fn scale(font: &FontRef<'static>, pt: f32) -> PxScale {
        let em = pt * 96.0 / 72.0;
        let h = font.height_unscaled();
        let upm = font.units_per_em().unwrap_or(h);
        PxScale::from(em * h / upm)
    }

    fn pick(&self, bold: bool) -> &FontRef<'static> {
        if bold {
            &self.bold
        } else {
            &self.reg
        }
    }

    /// (width, height, ascent) in pixels
    pub fn measure(&self, text: &str, bold: bool, pt: f32) -> (f32, f32, f32) {
        let f = self.pick(bold);
        let s = f.as_scaled(Self::scale(f, pt));
        let mut w = 0.0;
        let mut prev = None;
        for ch in text.chars() {
            let id = s.glyph_id(ch);
            if let Some(p) = prev {
                w += s.kern(p, id);
            }
            w += s.h_advance(id);
            prev = Some(id);
        }
        (w.ceil(), (s.ascent() - s.descent()).ceil(), s.ascent())
    }

    /// Draw text with its logical box's top-left at (x, y), under transform `ts`.
    pub fn draw(&self, pm: &mut PixmapMut, text: &str, bold: bool, pt: f32, x: f32, y: f32, c: Rgb, a: f32, ts: Transform) {
        // glyphs are rasterised at device size, so HiDPI text stays sharp
        let m = ts.sx.hypot(ts.ky).max(0.01);
        let f = self.pick(bold);
        let scale = Self::scale(f, pt * m);
        let s = f.as_scaled(scale);
        let (w, h, asc) = self.measure(text, bold, pt * m);
        let (xs, ys) = (x * m, y * m);
        let (ix, iy) = (xs.floor(), ys.floor());
        let fx = xs - ix;
        let (tw, th) = (w as u32 + 3, h as u32 + 3);
        let Some(mut tmp) = Pixmap::new(tw, th) else { return };
        let (pw, ph) = (tmp.width() as i32, tmp.height() as i32);
        let data = tmp.data_mut();
        let mut pen = fx;
        let mut prev = None;
        for ch in text.chars() {
            let id = s.glyph_id(ch);
            if let Some(p) = prev {
                pen += s.kern(p, id);
            }
            let g = id.with_scale_and_position(scale, point(pen, asc + (ys - iy)));
            pen += s.h_advance(id);
            prev = Some(id);
            if let Some(og) = f.outline_glyph(g) {
                let b = og.px_bounds();
                og.draw(|gx, gy, cov| {
                    let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                    if px < 0 || py < 0 || px >= pw || py >= ph {
                        return;
                    }
                    let i = ((py * pw + px) * 4) as usize;
                    let al = (cov * a).clamp(0.0, 1.0);
                    let inv = 1.0 - al;
                    for k in 0..3 {
                        let v = data[i + k] as f32 / 255.0 * inv + c[k] * al;
                        data[i + k] = (v * 255.0 + 0.5) as u8;
                    }
                    data[i + 3] = ((data[i + 3] as f32 / 255.0 * inv + al) * 255.0 + 0.5) as u8;
                });
            }
        }
        let t = ts.pre_scale(1.0 / m, 1.0 / m).pre_translate(ix, iy);
        let q = if ts.kx == 0.0 && ts.ky == 0.0 { FilterQuality::Nearest } else { FilterQuality::Bilinear };
        let paint = PixmapPaint { quality: q, ..PixmapPaint::default() };
        pm.draw_pixmap(0, 0, tmp.as_ref(), &paint, t, None);
    }
}

// --------------------------------------------------------------- path helpers
fn arc(pb: &mut PathBuilder, cx: f32, cy: f32, r: f32, a0: f32, a1: f32, new_sub: bool) {
    let n = (((a1 - a0).abs() / (PI / 2.0)) * 10.0).ceil().max(4.0) as i32;
    for k in 0..=n {
        let a = a0 + (a1 - a0) * k as f32 / n as f32;
        let (x, y) = (cx + r * a.cos(), cy + r * a.sin());
        if k == 0 && new_sub {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
}

fn line(pb: &mut PathBuilder, x0: f32, y0: f32, x1: f32, y1: f32) {
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
}

fn stroke(pm: &mut PixmapMut, pb: PathBuilder, c: Rgb, a: f32, w: f32, ts: Transform) {
    if let Some(p) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color(c, a));
        paint.anti_alias = true;
        let st = Stroke { width: w, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
        pm.stroke_path(&p, &paint, &st, ts, None);
    }
}

fn fill_rect(pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32, c: Rgb, ts: Transform) {
    if let Some(r) = Rect::from_xywh(x, y, w.max(0.01), h.max(0.01)) {
        let mut paint = Paint::default();
        paint.set_color(color(c, 1.0));
        paint.anti_alias = true;
        pm.fill_path(&PathBuilder::from_rect(r), &paint, FillRule::Winding, ts, None);
    }
}

fn stroke_rect(pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32, c: Rgb, lw: f32, ts: Transform) {
    if let Some(r) = Rect::from_xywh(x, y, w, h) {
        let mut paint = Paint::default();
        paint.set_color(color(c, 1.0));
        paint.anti_alias = true;
        let st = Stroke { width: lw, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
        pm.stroke_path(&PathBuilder::from_rect(r), &paint, &st, ts, None);
    }
}

// --------------------------------------------------------------- the bar
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconKind {
    Ram,
    Cpu,
    Psi,
    Gauge,
    Pulse,
    Arrows,
    Chevrons,
    Chip,
    Triangles,
    /// up to three characters typed in the config, padded with '\0'
    Glyph([char; 3]),
    Clock,
    Battery,
    Dot,
    Bolt,
    Disk,
    Temp,
    Bar,
    None,
}

#[derive(Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub icon: IconKind,
    pub ci: usize,
    pub text: String,
    /// drawn before the icon; empty for most items
    pub pre: String,
    pub level: i32,
    pub charging: bool,
    pub low_pct: i32,
}

/// Width of the icon slot.
fn icon_w(k: IconKind) -> f32 {
    match k {
        IconKind::None => 0.0,
        IconKind::Glyph(g) => look().icon * (1.0 + 0.75 * (g.iter().filter(|&&c| c != '\0').count().max(1) - 1) as f32),
        _ => look().icon,
    }
}

/// Icon slot plus the gap after it (nothing at all when the item has no icon).
fn lead(e: &Entry) -> f32 {
    if e.icon == IconKind::None {
        0.0
    } else if e.text.is_empty() {
        icon_w(e.icon)
    } else {
        icon_w(e.icon) + look().gap
    }
}

struct Row {
    w: f32,
    /// fixed width of each number beside a centred icon (0 for ordinary items)
    slot: f32,
}

/// Size of the bar window for these entries on this side.
pub fn metrics(fonts: &Fonts, entries: &[Entry], side: Side, osd: Option<&Osd>) -> (u32, u32) {
    if let Some(o) = osd {
        return osd_metrics(fonts, entries, side, o);
    }
    let (rows, depth) = rows(fonts, entries);
    let n = entries.len();
    let length = (rows.iter().map(|r| r.w).sum::<f32>() + look().sep * n.saturating_sub(1) as f32 + 2.0 * look().end_pad).max(60.0);
    let (l, d) = (length.ceil() as u32, depth.ceil() as u32);
    if side.horizontal() {
        (l, d)
    } else {
        (d, l)
    }
}

fn rows(fonts: &Fonts, entries: &[Entry]) -> (Vec<Row>, f32) {
    let mut out = vec![];
    let mut depth = look().icon;
    for e in entries {
        let (tw, th, _) = fonts.measure(&e.text, look().pill.bold, look().font_pt);
        if e.pre.is_empty() {
            out.push(Row { w: lead(e) + tw, slot: 0.0 });
        } else {
            // reserve room for three digits so the bar does not resize on every sample
            let wide = |t: &str| fonts.measure(t, look().pill.bold, look().font_pt).0;
            let slot = tw.max(wide(&e.pre)).max(wide("999KB"));
            let middle = if e.icon == IconKind::None { look().gap } else { icon_w(e.icon) + 2.0 * look().gap };
            out.push(Row { w: 2.0 * slot + middle, slot });
        }
        depth = depth.max(th.max(look().icon));
    }
    (out, depth + 2.0 * look().pill.pad_y)
}

/// The installed font that has `ch` (a Nerd Font for its private-use symbols), looked up once.
fn font_with(ch: char) -> Option<FontRef<'static>> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static FOUND: RefCell<HashMap<char, Option<FontRef<'static>>>> = RefCell::new(HashMap::new());
        static FILES: RefCell<HashMap<String, FontRef<'static>>> = RefCell::new(HashMap::new());
    }
    let load = || {
        let query = |cmd: &str, args: &[&str]| {
            let out = std::process::Command::new(cmd).args(args).output().ok()?;
            String::from_utf8(out.stdout).ok()
        };
        let set = format!(":charset={:x}", ch as u32);
        // Private-use symbols mean different things in different fonts: ask the Nerd Fonts first.
        let private = matches!(ch as u32, 0xE000..=0xF8FF | 0xF0000..=0x10FFFD);
        let nerd = private
            .then(|| query("fc-list", &["-f", "%{file}\n", &set]))
            .flatten()
            .and_then(|all| {
                let mut files: Vec<&str> = all.lines().filter(|l| l.contains("Nerd")).collect();
                // the symbols-only font draws icons at their natural width
                files.sort_by_key(|l| (!l.contains("SymbolsNerd"), l.to_string()));
                files.first().map(|l| l.to_string())
            });
        let path = match nerd {
            Some(p) => p,
            None => query("fc-match", &["-f", "%{file}", &set])?,
        };
        let font = match FILES.with(|f| f.borrow().get(&path).cloned()) {
            Some(f) => f,
            None => {
                let file = std::fs::File::open(&path).ok()?;
                let map = unsafe { memmap2::Mmap::map(&file).ok()? };
                let bytes: &'static [u8] = Box::leak(Box::new(map));
                let f = FontRef::try_from_slice(bytes).ok()?;
                FILES.with(|c| c.borrow_mut().insert(path.clone(), f.clone()));
                f
            }
        };
        // fc-match always answers with something, so check the character is really there
        (font.glyph_id(ch).0 != 0).then_some(font)
    };
    FOUND.with(|c| c.borrow_mut().entry(ch).or_insert_with(load).clone())
}

/// Draw the configured characters centred in the icon slot.
fn glyph_icon(pm: &mut PixmapMut, g: [char; 3], x: f32, y: f32, s: f32, col: Rgb, ts: Transform) {
    let chars = g.iter().copied().filter(|&c| c != '\0');
    let slot = s * 0.75;
    for (i, ch) in chars.enumerate() {
        if ch == ' ' {
            continue;
        }
        // '?' marks a character that no installed font has
        let (ch, font) = match font_with(ch) {
            Some(f) => (ch, f),
            None => match font_with('?') {
                Some(f) => ('?', f),
                None => continue,
            },
        };
        let fonts = Fonts { bold: font.clone(), reg: font };
        let text = ch.to_string();
        let pt = s * 0.75; // 96 dpi: an em as tall as the icon slot
        let (w, h, _) = fonts.measure(&text, false, pt);
        let cx = x + s / 2.0 + i as f32 * slot;
        fonts.draw(pm, &text, false, pt, cx - w / 2.0, y + s / 2.0 - h / 2.0, col, 1.0, ts);
    }
}

fn icon(pm: &mut PixmapMut, th: &Theme, e: &Entry, x: f32, y: f32, s: f32, ts: Transform) {
    let col = mix(th.pal[e.ci], th.fg, 0.18);
    let lw = 1.4;
    match e.icon {
        IconKind::None => {}
        IconKind::Glyph(g) => glyph_icon(pm, g, x, y, s, col, ts),
        IconKind::Ram => {
            stroke_rect(pm, x + 1.5, y + s * 0.2, s - 3.0, s * 0.5, col, lw, ts);
            let mut pb = PathBuilder::new();
            for i in 0..4 {
                let px = x + 3.5 + i as f32 * (s - 7.0) / 3.0;
                line(&mut pb, px, y + s * 0.7, px, y + s * 0.92);
            }
            stroke(pm, pb, col, 1.0, lw, ts);
        }
        IconKind::Cpu => {
            stroke_rect(pm, x + 3.0, y + 3.0, s - 6.0, s - 6.0, col, lw, ts);
            fill_rect(pm, x + 6.0, y + 6.0, s - 12.0, s - 12.0, col, ts);
            let mut pb = PathBuilder::new();
            for i in 0..3 {
                let p = 4.5 + i as f32 * (s - 9.0) / 2.0;
                line(&mut pb, x + p, y, x + p, y + 2.0);
                line(&mut pb, x + p, y + s - 2.0, x + p, y + s);
                line(&mut pb, x, y + p, x + 2.0, y + p);
                line(&mut pb, x + s - 2.0, y + p, x + s, y + p);
            }
            stroke(pm, pb, col, 1.0, lw, ts);
        }
        IconKind::Psi => {
            // 3-bar CPU pressure meter: level 0 = all dim, 1..3 = lit bars (level 3 = red alert)
            let active_col = if e.level >= 3 { th.red } else { col };
            let bw = ((s - 3.0) / 3.0 - 1.2).max(1.5);
            for (i, hh) in [0.35_f32, 0.62, 0.90].iter().enumerate() {
                let bx = x + 1.5 + i as f32 * (s - 3.0) / 3.0;
                let bh = s * hh;
                let by = y + s - bh;
                let lit = (i as i32) < e.level;
                let (c, a) = if lit { (active_col, 1.0) } else { (col, 0.28) };
                if let Some(r) = Rect::from_xywh(bx, by, bw, bh) {
                    let mut paint = Paint::default();
                    paint.set_color(color(c, a));
                    paint.anti_alias = true;
                    pm.fill_path(&PathBuilder::from_rect(r), &paint, FillRule::Winding, ts, None);
                }
            }
        }
        IconKind::Gauge => {
            // a dial whose needle swings right as CPU pressure rises
            let c = if e.level >= 3 { th.red } else { col };
            let (cx, cy, r) = (x + s / 2.0, y + s * 0.56, s * 0.44);
            let (from, sweep) = (PI * 5.0 / 6.0, PI * 4.0 / 3.0);
            let mut pb = PathBuilder::new();
            arc(&mut pb, cx, cy, r, from, from + sweep, true);
            stroke(pm, pb, c, 1.0, lw, ts);
            let a = from + sweep * (0.12 + 0.76 * e.level.clamp(0, 3) as f32 / 3.0);
            let mut pb = PathBuilder::new();
            line(&mut pb, cx, cy, cx + r * 0.68 * a.cos(), cy + r * 0.68 * a.sin());
            stroke(pm, pb, c, 1.0, lw + 0.2, ts);
            fill_rect(pm, cx - 1.2, cy - 1.2, 2.4, 2.4, c, ts);
        }
        IconKind::Pulse => {
            let c = if e.level >= 3 { th.red } else { col };
            let mid = y + s / 2.0;
            let mut pb = PathBuilder::new();
            pb.move_to(x + 0.5, mid);
            for (px, py) in [(0.26, 0.5), (0.40, 0.14), (0.60, 0.86), (0.74, 0.5), (0.96, 0.5)] {
                pb.line_to(x + s * px, y + s * py);
            }
            stroke(pm, pb, c, 1.0, lw, ts);
        }
        IconKind::Arrows => {
            // up arrow on the left (upload), down arrow on the right (download)
            let mut pb = PathBuilder::new();
            for (ax, tip, tail) in [(0.30, 0.12, 0.88), (0.70, 0.88, 0.12)] {
                let (px, ty) = (x + s * ax, y + s * tip);
                let wing = if tip < tail { s * 0.22 } else { -s * 0.22 };
                line(&mut pb, px, y + s * tail, px, ty);
                line(&mut pb, px, ty, px - s * 0.18, ty + wing);
                line(&mut pb, px, ty, px + s * 0.18, ty + wing);
            }
            stroke(pm, pb, col, 1.0, lw, ts);
        }
        IconKind::Chip => {
            // a processor that fills from the bottom as pressure rises
            let c = if e.level >= 3 { th.red } else { col };
            let (bx, by, side) = (x + 2.0, y + 2.0, s - 4.0);
            stroke(pm, rrect(bx, by, side, side, 2.5), c, 1.0, lw, ts);
            let mut pb = PathBuilder::new();
            for f in [0.33_f32, 0.67] {
                let p = side * f;
                line(&mut pb, bx + p, y, bx + p, by);
                line(&mut pb, bx + p, by + side, bx + p, y + s);
                line(&mut pb, x, by + p, bx, by + p);
                line(&mut pb, bx + side, by + p, x + s, by + p);
            }
            stroke(pm, pb, c, 1.0, lw, ts);
            let inner = side - 4.0;
            let fill = inner * (0.18 + 0.82 * e.level.clamp(0, 3) as f32 / 3.0);
            fill_rect(pm, bx + 2.0, by + 2.0 + inner - fill, inner, fill, c, ts);
        }
        IconKind::Triangles => {
            // solid up (upload) and down (download) triangles
            for (ax, tip, base) in [(0.26_f32, 0.20_f32, 0.72_f32), (0.74, 0.80, 0.28)] {
                let mut pb = PathBuilder::new();
                pb.move_to(x + s * ax, y + s * tip);
                pb.line_to(x + s * (ax + 0.23), y + s * base);
                pb.line_to(x + s * (ax - 0.23), y + s * base);
                pb.close();
                fill_path(pm, pb, col, 1.0, ts);
            }
        }
        IconKind::Chevrons => {
            let mut pb = PathBuilder::new();
            for (tip, base) in [(0.10, 0.38), (0.90, 0.62)] {
                line(&mut pb, x + s * 0.22, y + s * base, x + s * 0.5, y + s * tip);
                line(&mut pb, x + s * 0.5, y + s * tip, x + s * 0.78, y + s * base);
            }
            stroke(pm, pb, col, 1.0, lw, ts);
        }
        IconKind::Clock => {
            // a plain clock face: circle, hand up to 12, short hand towards 4
            let (cx, cy, r) = (x + s / 2.0, y + s / 2.0, s * 0.43);
            let mut pb = PathBuilder::new();
            arc(&mut pb, cx, cy, r, 0.0, 2.0 * PI, true);
            pb.close();
            stroke(pm, pb, col, 1.0, lw, ts);
            let mut pb = PathBuilder::new();
            pb.move_to(cx, cy - r * 0.62);
            pb.line_to(cx, cy);
            pb.line_to(cx + r * 0.46, cy + r * 0.28);
            stroke(pm, pb, col, 1.0, lw, ts);
        }
        IconKind::Dot => {
            let mut pb = PathBuilder::new();
            arc(&mut pb, x + s / 2.0, y + s / 2.0, s * 0.38, 0.0, 2.0 * PI, true);
            pb.close();
            stroke(pm, pb, col, 1.0, lw, ts);
            let mut pb = PathBuilder::new();
            arc(&mut pb, x + s / 2.0, y + s / 2.0, s * 0.16, 0.0, 2.0 * PI, true);
            pb.close();
            fill_path(pm, pb, col, 1.0, ts);
        }
        IconKind::Bolt => {
            let mut pb = PathBuilder::new();
            pb.move_to(x + s * 0.60, y + 0.8);
            pb.line_to(x + s * 0.26, y + s * 0.56);
            pb.line_to(x + s * 0.50, y + s * 0.56);
            pb.line_to(x + s * 0.40, y + s - 0.8);
            pb.line_to(x + s * 0.76, y + s * 0.40);
            pb.line_to(x + s * 0.52, y + s * 0.40);
            pb.close();
            stroke(pm, pb, col, 1.0, lw, ts);
        }
        IconKind::Disk => {
            stroke_rect(pm, x + 1.5, y + 2.5, s - 3.0, s - 5.0, col, lw, ts);
            let mut pb = PathBuilder::new();
            line(&mut pb, x + 3.5, y + s * 0.64, x + s * 0.52, y + s * 0.64);
            stroke(pm, pb, col, 1.0, lw, ts);
            let mut pb = PathBuilder::new();
            arc(&mut pb, x + s - 4.2, y + s * 0.64, 1.0, 0.0, 2.0 * PI, true);
            pb.close();
            fill_path(pm, pb, col, 1.0, ts);
        }
        IconKind::Temp => {
            stroke_rect(pm, x + s / 2.0 - 1.6, y + 0.8, 3.2, s - 6.0, col, lw, ts);
            let mut pb = PathBuilder::new();
            arc(&mut pb, x + s / 2.0, y + s - 3.4, 2.6, 0.0, 2.0 * PI, true);
            pb.close();
            fill_path(pm, pb, col, 1.0, ts);
        }
        IconKind::Bar => {
            for (i, hh) in [0.35, 0.6, 0.85].iter().enumerate() {
                fill_rect(pm, x + 1.5 + i as f32 * (s - 3.0) / 3.0, y + s * (1.0 - hh) , (s - 3.0) / 3.0 - 1.2, s * hh, col, ts);
            }
        }
        IconKind::Battery => {
            stroke_rect(pm, x + 0.5, y + s * 0.25, s - 3.0, s * 0.5, col, lw, ts);
            fill_rect(pm, x + s - 2.5, y + s * 0.38, 2.0, s * 0.24, col, ts);
            let fc = if e.charging {
                th.green
            } else if e.level <= e.low_pct {
                th.red
            } else {
                col
            };
            fill_rect(pm, x + 2.5, y + s * 0.25 + 2.0, (s - 7.0) * e.level as f32 / 100.0, s * 0.5 - 4.0, fc, ts);
            if e.charging {
                // lightning bolt in the middle of the battery
                let (cx, cy) = (x + 0.5 + (s - 3.0) / 2.0, y + s * 0.25 + s * 0.25);
                let mut bolt = PathBuilder::new();
                bolt.move_to(cx + 1.3, cy - 3.0);
                bolt.line_to(cx - 2.3, cy + 0.6);
                bolt.line_to(cx - 0.2, cy + 0.6);
                bolt.line_to(cx - 1.3, cy + 3.0);
                bolt.line_to(cx + 2.3, cy - 0.7);
                bolt.line_to(cx + 0.2, cy - 0.7);
                bolt.close();
                let outline = bolt.clone();
                stroke(pm, outline, th.bg, 0.8, 1.0, ts);
                fill_path(pm, bolt, th.fg, 1.0, ts);
            }
        }
    }
}

/// Draw the whole bar into `pm` (w x h pixels, transparent background).

/// `strip`: draw only a thin, content-less sliver of this depth against the screen edge
/// (the "contracted" look that lets clicks reach whatever is behind the bar).
pub fn render(pm: &mut PixmapMut, th: &Theme, fonts: &Fonts, side: Side, entries: &[Entry], osd: Option<&Osd>, strip: Option<f32>, scale: f32) {
    SCALE.with(|c| c.set(scale));
    pm.fill(Color::TRANSPARENT);
    let (w, h) = logical(pm);
    let horiz = side.horizontal();
    let (l, d) = if horiz { (w, h) } else { (h, w) };

    // lx runs along the edge, ly is depth from the outer tip towards the screen edge
    let to_win = |lx: f32, ly: f32| -> (f32, f32) {
        match side {
            Side::Bottom => (lx, ly),
            Side::Top => (lx, d - ly),
            Side::Right => (ly, lx),
            Side::Left => (d - ly, lx),
        }
    };

    // ---- body: rounded tab (or floating pill), gradient fill, soft accent rim
    let ps = look().pill;
    // text and icon colors may be overridden for the bar only
    let own;
    let th = match ps.fg {
        Some(fg) => {
            own = Theme { fg, ..th.clone() };
            &own
        }
        None => th,
    };
    let bg_a = if osd.is_some() { ps.popup_opacity.or(ps.opacity) } else { ps.opacity }.unwrap_or(th.bg_a);
    let bg = ps.bg.unwrap_or(th.bg);
    let db = strip.unwrap_or(d); // depth of the drawn body
    let off = d - db; // the sliver hugs the screen edge, so its tip sits further in
    let r = ps.radius.unwrap_or_else(|| look().radius).min(db - 2.0).min(l / 2.0).max(0.0);
    // floating: a closed shape, inset so the border and glow are not cut off
    let inset = if ps.floating { (ps.border_width / 2.0).max(if look().glow { 2.0 } else { 0.5 }) } else { 0.0 };
    let mut pts = vec![];
    let mut corner = |cx: f32, cy: f32, from: f32| {
        for k in 0..=8 {
            let a = from + k as f32 * (PI / 2.0) / 8.0;
            pts.push((cx + r.min((db - 2.0 * inset) / 2.0) * a.cos(), cy + r.min((db - 2.0 * inset) / 2.0) * a.sin()));
        }
    };
    if ps.floating {
        let rr = r.min((db - 2.0 * inset) / 2.0).max(0.0);
        corner(inset + rr, inset + rr, PI);
        corner(l - inset - rr, inset + rr, 1.5 * PI);
        corner(l - inset - rr, db - inset - rr, 0.0);
        corner(inset + rr, db - inset - rr, 0.5 * PI);
    } else {
        pts.push((0.0, db + 2.0));
        pts.push((0.0, r));
        for k in 1..=8 {
            let a = PI + k as f32 * (PI / 2.0) / 8.0;
            pts.push((r + r * a.cos(), r + r * a.sin()));
        }
        for k in 0..=8 {
            let a = 1.5 * PI + k as f32 * (PI / 2.0) / 8.0;
            pts.push((l - r + r * a.cos(), r + r * a.sin()));
        }
        pts.push((l, db + 2.0));
    }
    let path = |close: bool| {
        let mut pb = PathBuilder::new();
        for (i, p) in pts.iter().enumerate() {
            let (x, y) = to_win(p.0, p.1 + off);
            if i == 0 {
                pb.move_to(x, y)
            } else {
                pb.line_to(x, y)
            }
        }
        if close {
            pb.close();
        }
        pb.finish()
    };
    let (x0, y0) = to_win(l / 2.0, off);
    let (x1, y1) = to_win(l / 2.0, d);
    let (tip, base, tip_a) = if ps.gradient {
        (mix(bg, th.accent, 0.16), mix(bg, [0.0; 3], 0.15), if bg_a > 0.0 { (bg_a + 0.02).min(1.0) } else { 0.0 })
    } else {
        (bg, bg, bg_a)
    };
    if let Some(shader) = LinearGradient::new(
        Point::from_xy(x0, y0),
        Point::from_xy(x1, y1),
        vec![GradientStop::new(0.0, color(tip, tip_a)), GradientStop::new(1.0, color(base, bg_a))],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        let mut paint = Paint::default();
        paint.shader = shader;
        paint.anti_alias = true;
        if let Some(p) = path(true) {
            pm.fill_path(&p, &paint, FillRule::Winding, root(), None);
        }
    }
    let rim = ps.border_color.unwrap_or_else(|| mix(th.accent, th.fg, 0.25));
    let glow: &[(f32, f32)] = if look().glow { &[(4.0, 0.07), (2.5, 0.10)] } else { &[] };
    let border = (ps.border_width > 0.0).then_some((ps.border_width, ps.border_opacity));
    for (width, alpha) in glow.iter().copied().chain(border) {
        if let Some(p) = path(ps.floating) {
            let mut paint = Paint::default();
            paint.set_color(color(rim, alpha));
            paint.anti_alias = true;
            let st = Stroke { width, line_join: LineJoin::Round, ..Stroke::default() };
            pm.stroke_path(&p, &paint, &st, root(), None);
        }
    }

    if let Some(o) = osd {
        draw_osd(pm, th, fonts, side, o);
        return;
    }
    if strip.is_some() {
        return;
    }

    // ---- content, drawn in the horizontal frame; vertical bars turn that frame 90 degrees
    let (rows, _) = rows(fonts, entries);
    let (lw_, lh_) = (l, d);
    let (base_ts, ang) = match side {
        Side::Left => (root().pre_concat(Transform::from_translate(0.0, h)).pre_concat(Transform::from_rotate(-90.0)), -90.0),
        Side::Right => (root().pre_concat(Transform::from_translate(w, 0.0)).pre_concat(Transform::from_rotate(90.0)), 90.0),
        _ => (root(), 0.0),
    };
    let n = entries.len();
    let total = rows.iter().map(|r| r.w).sum::<f32>() + look().sep * n.saturating_sub(1) as f32;
    let (mut x, cy) = ((lw_ - total) / 2.0, lh_ / 2.0);
    for (i, (e, row)) in entries.iter().zip(rows.iter()).enumerate() {
        let iy = cy - look().icon / 2.0;
        // where the icon goes: after the first number for two-sided items
        let ix = if row.slot > 0.0 { x + row.slot + look().gap } else { x };
        // icons stay upright: turn back around their own centre
        let (icx, icy) = (ix + icon_w(e.icon) / 2.0, iy + look().icon / 2.0);
        let its = base_ts
            .pre_translate(icx, icy)
            .pre_concat(Transform::from_rotate(-ang))
            .pre_translate(-icx, -icy);
        if e.icon != IconKind::None {
            icon(pm, th, e, ix, iy, look().icon, its);
        }
        if !e.pre.is_empty() {
            let (pw, ph, _) = fonts.measure(&e.pre, ps.bold, look().font_pt);
            fonts.draw(pm, &e.pre, ps.bold, look().font_pt, x + row.slot - pw, cy - ph / 2.0, th.fg, 1.0, base_ts);
        }
        if !e.text.is_empty() {
            let (_, th_, _) = fonts.measure(&e.text, ps.bold, look().font_pt);
            let tx = match (row.slot > 0.0, e.icon == IconKind::None) {
                (false, _) => x + lead(e),
                (true, true) => ix,
                (true, false) => ix + icon_w(e.icon) + look().gap,
            };
            fonts.draw(pm, &e.text, ps.bold, look().font_pt, tx, cy - th_ / 2.0, th.fg, 1.0, base_ts);
        }
        x += row.w;
        if i + 1 < n {
            let mut pb = PathBuilder::new();
            let sx = (x + look().sep / 2.0).round() + 0.5;
            match ps.sep_style {
                SepStyle::Line => {
                    let half = (lh_ / 2.0 - 3.0).clamp(3.0, 7.0);
                    line(&mut pb, sx, cy - half, sx, cy + half);
                    stroke(pm, pb, th.accent, ps.sep_opacity, 1.0, base_ts);
                }
                SepStyle::Dot => {
                    arc(&mut pb, sx, cy, 1.6, 0.0, 2.0 * PI, true);
                    pb.close();
                    fill_path(pm, pb, th.accent, ps.sep_opacity, base_ts);
                }
                SepStyle::None => {}
            }
            x += look().sep;
        }
    }
}


// --------------------------------------------------------------- popups (volume / brightness / song)

pub const VGAP: f32 = 3.0;
pub const VPAD: f32 = 8.0;



#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OsdKind {
    Volume,
    Brightness,
    Music,
    /// icon + text, no slider (battery warning, mic, caps lock)
    Text,
}

/// Icons for `OsdKind::Text` popups.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    None,
    Battery,
    Mic,
    MicOff,
    CapsOn,
    CapsOff,
    Charging,
}

#[derive(Clone, PartialEq)]
pub struct Osd {
    pub kind: OsdKind,
    pub ci: usize,
    pub frac: f32,
    pub mute: bool,
    pub text: String,
    pub glyph: Glyph,
}

impl Osd {
    pub fn notice(glyph: Glyph, ci: usize, text: impl Into<String>) -> Osd {
        Osd { kind: OsdKind::Text, ci, frac: 0.0, mute: false, text: text.into(), glyph }
    }

    /// Popups that are just an icon and a line of text.
    fn is_text(&self) -> bool {
        matches!(self.kind, OsdKind::Music | OsdKind::Text)
    }
}

/// Cut `text` so it fits in `max` pixels, ending with an ellipsis (Pango's EllipsizeMode.END).
fn ellipsize(fonts: &Fonts, text: &str, max: f32) -> String {
    if fonts.measure(text, true, look().font_pt).0 <= max {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let cand: String = chars.iter().collect::<String>().trim_end().to_string() + "\u{2026}";
        if fonts.measure(&cand, true, look().font_pt).0 <= max {
            return cand;
        }
    }
    "\u{2026}".into()
}

fn osd_text(fonts: &Fonts, o: &Osd, horiz: bool) -> (String, f32, f32) {
    let t = match o.kind {
        OsdKind::Music | OsdKind::Text => ellipsize(fonts, &o.text, if horiz { look().song_max_h } else { look().song_max_v }),
        _ if horiz && o.text.chars().all(|c| c.is_ascii_digit()) => format!("{}%", o.text),
        _ => o.text.clone(),
    };
    let (tw, th, _) = if o.is_text() {
        fonts.measure(&t, true, look().font_pt)
    } else {
        // fixed width so the bar does not jitter, but never narrower than the text itself ("mute")
        let (fw, fh, fa) = fonts.measure(if horiz { "100%" } else { "100" }, true, look().font_pt);
        (fw.max(fonts.measure(&t, true, look().font_pt).0), fh, fa)
    };
    (t, tw, th)
}

fn osd_metrics(fonts: &Fonts, entries: &[Entry], side: Side, o: &Osd) -> (u32, u32) {
    let (nw, nh) = metrics(fonts, entries, side, None);
    let horiz = side.horizontal();
    let (_, tw, th) = osd_text(fonts, o, horiz);
    let music = o.is_text();
    let bh = fonts.measure("0", true, look().font_pt).1;
    if horiz {
        let body = if music { tw } else { look().slider_len + look().gap + tw };
        ((look().icon + look().gap + body + 2.0 * look().end_pad).ceil() as u32, nh)
    } else {
        let body = if music { tw } else { look().slider_len + VGAP + bh };
        ((nw as f32).max(th + 2.0 * VPAD).ceil() as u32, (look().icon + VGAP + body + 2.0 * look().end_pad - 4.0).ceil() as u32)
    }
}

fn fill_path(pm: &mut PixmapMut, pb: PathBuilder, c: Rgb, a: f32, ts: Transform) {
    if let Some(p) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color(c, a));
        paint.anti_alias = true;
        pm.fill_path(&p, &paint, FillRule::Winding, ts, None);
    }
}

fn osd_icon(pm: &mut PixmapMut, o: &Osd, x: f32, y: f32, s: f32, c: Rgb) {
    let ts = root();
    let lw = 1.4;
    match o.kind {
        OsdKind::Volume => {
            let mut pb = PathBuilder::new();
            pb.move_to(x + 0.8, y + s * 0.38);
            pb.line_to(x + 3.4, y + s * 0.38);
            pb.line_to(x + 6.8, y + s * 0.12);
            pb.line_to(x + 6.8, y + s * 0.88);
            pb.line_to(x + 3.4, y + s * 0.62);
            pb.line_to(x + 0.8, y + s * 0.62);
            pb.close();
            stroke(pm, pb, c, 1.0, lw, ts);
            let mut pb = PathBuilder::new();
            if o.mute {
                line(&mut pb, x + 9.0, y + s * 0.36, x + 12.0, y + s * 0.64);
                line(&mut pb, x + 12.0, y + s * 0.36, x + 9.0, y + s * 0.64);
            } else {
                arc(&mut pb, x + 6.8, y + s / 2.0, 3.0, -0.85, 0.85, true);
                if o.frac >= 0.5 {
                    arc(&mut pb, x + 6.8, y + s / 2.0, 5.4, -0.85, 0.85, true);
                }
            }
            stroke(pm, pb, c, 1.0, lw, ts);
        }
        OsdKind::Brightness => {
            let (cx, cy) = (x + s / 2.0, y + s / 2.0);
            let mut pb = PathBuilder::new();
            arc(&mut pb, cx, cy, 2.5, 0.0, 2.0 * PI, true);
            pb.close();
            stroke(pm, pb, c, 1.0, lw, ts);
            let mut pb = PathBuilder::new();
            for k in 0..8 {
                let a = k as f32 * PI / 4.0;
                line(&mut pb, cx + 4.2 * a.cos(), cy + 4.2 * a.sin(), cx + 5.9 * a.cos(), cy + 5.9 * a.sin());
            }
            stroke(pm, pb, c, 1.0, lw, ts);
        }
        OsdKind::Text => osd_glyph(pm, o.glyph, x, y, s, c),
        OsdKind::Music => {
            let mut pb = PathBuilder::new();
            arc(&mut pb, x + 3.8, y + s - 3.4, 2.3, 0.0, 2.0 * PI, true);
            pb.close();
            fill_path(pm, pb, c, 1.0, ts);
            let mut pb = PathBuilder::new();
            pb.move_to(x + 6.1, y + s - 3.6);
            pb.line_to(x + 6.1, y + 1.4);
            pb.line_to(x + 10.6, y + 3.4);
            pb.line_to(x + 10.6, y + 5.4);
            stroke(pm, pb, c, 1.0, lw, ts);
        }
    }
}

fn osd_glyph(pm: &mut PixmapMut, g: Glyph, x: f32, y: f32, s: f32, c: Rgb) {
    let (ts, lw) = (root(), 1.4);
    let cx = x + s / 2.0;
    match g {
        Glyph::None => {}
        Glyph::Battery => {
            stroke_rect(pm, x + 0.5, y + s * 0.25, s - 3.0, s * 0.5, c, lw, ts);
            fill_rect(pm, x + s - 2.5, y + s * 0.38, 2.0, s * 0.24, c, ts);
            fill_rect(pm, x + 2.5, y + s * 0.25 + 2.0, 2.0, s * 0.5 - 4.0, c, ts); // one sliver left: nearly empty
        }
        Glyph::Charging => {
            stroke_rect(pm, x + 0.5, y + s * 0.25, s - 3.0, s * 0.5, c, lw, ts);
            fill_rect(pm, x + s - 2.5, y + s * 0.38, 2.0, s * 0.24, c, ts);
            let (bx, by) = (x + 0.5 + (s - 3.0) / 2.0, y + s / 2.0);
            let mut pb = PathBuilder::new();
            pb.move_to(bx + 1.3, by - 3.0);
            pb.line_to(bx - 2.3, by + 0.6);
            pb.line_to(bx - 0.2, by + 0.6);
            pb.line_to(bx - 1.3, by + 3.0);
            pb.line_to(bx + 2.3, by - 0.7);
            pb.line_to(bx + 0.2, by - 0.7);
            pb.close();
            fill_path(pm, pb, c, 1.0, ts);
        }
        Glyph::Mic | Glyph::MicOff => {
            stroke(pm, rrect(cx - 2.0, y + 0.8, 4.0, 7.2, 2.0), c, 1.0, lw, ts);
            let mut pb = PathBuilder::new();
            arc(&mut pb, cx, y + 6.8, 4.2, 0.0, PI, true);
            line(&mut pb, cx, y + 11.0, cx, y + s - 0.4);
            stroke(pm, pb, c, 1.0, lw, ts);
            if g == Glyph::MicOff {
                let mut pb = PathBuilder::new();
                line(&mut pb, x + 1.5, y + 1.2, x + s - 1.5, y + s - 1.2);
                stroke(pm, pb, c, 1.0, lw + 0.2, ts);
            }
        }
        Glyph::CapsOn | Glyph::CapsOff => {
            let mut pb = PathBuilder::new();
            pb.move_to(cx, y + 1.0);
            pb.line_to(cx - 4.6, y + 6.2);
            pb.line_to(cx - 1.9, y + 6.2);
            pb.line_to(cx - 1.9, y + 9.6);
            pb.line_to(cx + 1.9, y + 9.6);
            pb.line_to(cx + 1.9, y + 6.2);
            pb.line_to(cx + 4.6, y + 6.2);
            pb.close();
            if g == Glyph::CapsOn {
                fill_path(pm, pb, c, 1.0, ts);
            } else {
                stroke(pm, pb, c, 1.0, lw, ts);
            }
            let mut pb = PathBuilder::new();
            line(&mut pb, cx - 3.2, y + s - 0.8, cx + 3.2, y + s - 0.8);
            stroke(pm, pb, c, 1.0, lw, ts);
        }
    }
}

/// horizontal: from x=a along y=b; vertical: from y=a (top) down along x=b, filling upwards.
fn draw_slider(pm: &mut PixmapMut, th: &Theme, col: Rgb, a: f32, b: f32, len: f32, horiz: bool, frac: f32, dim: bool) {
    let frac = frac.clamp(0.0, 1.0);
    let ts = root();
    let fa = if dim { 0.3 } else { 0.95 };
    let (mut t1, mut t2) = (PathBuilder::new(), PathBuilder::new());
    let (kx, ky);
    if horiz {
        line(&mut t1, a, b, a + len, b);
        kx = a + len * frac;
        ky = b;
        line(&mut t2, a, b, kx, ky);
    } else {
        line(&mut t1, b, a, b, a + len);
        kx = b;
        ky = a + len * (1.0 - frac);
        line(&mut t2, b, a + len, kx, ky);
    }
    stroke(pm, t1, col, 0.22, 3.0, ts);
    stroke(pm, t2, col, fa, 3.0, ts);
    let mut pb = PathBuilder::new();
    arc(&mut pb, kx, ky, 4.0, 0.0, 2.0 * PI, true);
    pb.close();
    fill_path(pm, pb, th.fg, 1.0, ts);
}

fn draw_osd(pm: &mut PixmapMut, th: &Theme, fonts: &Fonts, side: Side, o: &Osd) {
    let (w, h) = logical(pm);
    let horiz = side.horizontal();
    let col = mix(th.pal[o.ci], th.fg, 0.18);
    let music = o.is_text();
    let (val, tw, tht) = osd_text(fonts, o, horiz);
    let bh = fonts.measure("0", true, look().font_pt).1;
    let id = root();
    if horiz {
        let cy = h / 2.0;
        let body = if music { tw } else { look().slider_len + look().gap + tw };
        let mut x = (w - (look().icon + look().gap + body)) / 2.0;
        osd_icon(pm, o, x, cy - look().icon / 2.0, look().icon, col);
        x += look().icon + look().gap;
        if music {
            fonts.draw(pm, &val, true, look().font_pt, x, cy - tht / 2.0, th.fg, 1.0, id);
        } else {
            draw_slider(pm, th, col, x, cy, look().slider_len, true, o.frac, o.mute);
            fonts.draw(pm, &val, true, look().font_pt, x + look().slider_len + look().gap, cy - tht / 2.0, th.fg, 1.0, id);
        }
    } else {
        let cx = w / 2.0;
        let body = if music { tw } else { look().slider_len + VGAP + bh };
        let mut y = (h - (look().icon + VGAP + body)) / 2.0;
        osd_icon(pm, o, cx - look().icon / 2.0, y, look().icon, col);
        y += look().icon + VGAP;
        if music {
            // reads bottom-to-top on the left edge, top-to-bottom elsewhere
            let ts = if side == Side::Left {
                root().pre_concat(Transform::from_translate(cx - tht / 2.0, y + tw)).pre_concat(Transform::from_rotate(-90.0))
            } else {
                root().pre_concat(Transform::from_translate(cx + tht / 2.0, y)).pre_concat(Transform::from_rotate(90.0))
            };
            fonts.draw(pm, &val, true, look().font_pt, 0.0, 0.0, th.fg, 1.0, ts);
        } else {
            draw_slider(pm, th, col, y, cx, look().slider_len, false, o.frac, o.mute);
            y += look().slider_len + VGAP;
            let vw = fonts.measure(&val, true, look().font_pt).0;
            fonts.draw(pm, &val, true, look().font_pt, cx - vw / 2.0, y, th.fg, 1.0, id);
        }
    }
}


// --------------------------------------------------------------- context menu
const ROW_H: f32 = 24.0;
const SEP_M: f32 = 9.0;
const MPAD: f32 = 5.0;
const CHECK_W: f32 = 24.0;

pub struct MenuRow {
    pub label: String,
    /// None: plain entry. Some(on): shows a check (or a dot when `radio`).
    pub checked: Option<bool>,
    pub radio: bool,
    pub sep: bool,
}

fn row_geometry(rows: &[MenuRow]) -> Vec<(f32, f32)> {
    let mut y = MPAD;
    rows.iter()
        .map(|r| {
            let h = if r.sep { SEP_M } else { ROW_H };
            let g = (y, h);
            y += h;
            g
        })
        .collect()
}

pub fn menu_size(fonts: &Fonts, rows: &[MenuRow]) -> (u32, u32) {
    let w = rows.iter().filter(|r| !r.sep).map(|r| fonts.measure(&r.label, false, look().font_pt).0).fold(60.0, f32::max);
    let h: f32 = rows.iter().map(|r| if r.sep { SEP_M } else { ROW_H }).sum::<f32>() + 2.0 * MPAD;
    ((w + CHECK_W + 18.0 + 2.0 * MPAD).ceil() as u32, h.ceil() as u32)
}

pub fn menu_hit(rows: &[MenuRow], y: f64) -> Option<usize> {
    row_geometry(rows).iter().enumerate().find(|(i, (ry, rh))| !rows[*i].sep && y >= *ry as f64 && y < (*ry + *rh) as f64).map(|(i, _)| i)
}

fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> PathBuilder {
    let mut pb = PathBuilder::new();
    arc(&mut pb, x + w - r, y + r, r, -PI / 2.0, 0.0, true);
    arc(&mut pb, x + w - r, y + h - r, r, 0.0, PI / 2.0, false);
    arc(&mut pb, x + r, y + h - r, r, PI / 2.0, PI, false);
    arc(&mut pb, x + r, y + r, r, PI, 1.5 * PI, false);
    pb.close();
    pb
}

/// Background and border of a popup window.
fn window_body(pm: &mut PixmapMut, th: &Theme, win: WinStyle, w: f32, h: f32) {
    let id = root();
    let r = win.radius.min(h / 2.0 - 1.0).min(w / 2.0 - 1.0).max(0.0);
    let inset = (win.border_width / 2.0).max(0.5);
    let base = win.bg.unwrap_or_else(|| mix(th.bg, [0.0; 3], 0.08));
    fill_path(pm, rrect(inset, inset, w - 2.0 * inset, h - 2.0 * inset, r), base, win.opacity, id);
    if win.border_width > 0.0 {
        stroke(pm, rrect(inset, inset, w - 2.0 * inset, h - 2.0 * inset, r), mix(th.accent, th.fg, 0.25), win.border_opacity, win.border_width, id);
    }
}

pub fn render_menu(pm: &mut PixmapMut, th: &Theme, fonts: &Fonts, rows: &[MenuRow], hover: Option<usize>, scale: f32) {
    SCALE.with(|c| c.set(scale));
    pm.fill(Color::TRANSPARENT);
    let (w, h) = logical(pm);
    let id = root();
    window_body(pm, th, look().menu, w, h);
    let geo = row_geometry(rows);
    for (i, (r, (y, rh))) in rows.iter().zip(geo.iter()).enumerate() {
        if r.sep {
            let mut pb = PathBuilder::new();
            line(&mut pb, MPAD + 6.0, (y + rh / 2.0).round() + 0.5, w - MPAD - 6.0, (y + rh / 2.0).round() + 0.5);
            stroke(pm, pb, th.accent, 0.32, 1.0, id);
            continue;
        }
        if hover == Some(i) {
            fill_path(pm, rrect(MPAD, *y, w - 2.0 * MPAD, *rh, 6.0), th.accent, 0.24, id);
        }
        let cy = y + rh / 2.0;
        if let Some(on) = r.checked {
            if on {
                let col = mix(th.accent, th.fg, 0.2);
                let (cx, mut pb) = (MPAD + 12.0, PathBuilder::new());
                if r.radio {
                    arc(&mut pb, cx, cy, 3.0, 0.0, 2.0 * PI, true);
                    pb.close();
                    fill_path(pm, pb, col, 1.0, id);
                } else {
                    pb.move_to(cx - 4.0, cy + 0.5);
                    pb.line_to(cx - 1.2, cy + 3.5);
                    pb.line_to(cx + 4.2, cy - 3.2);
                    stroke(pm, pb, col, 1.0, 1.7, id);
                }
            }
        }
        let (_, th_, _) = fonts.measure(&r.label, false, look().font_pt);
        fonts.draw(pm, &r.label, false, look().font_pt, MPAD + CHECK_W + 4.0, cy - th_ / 2.0, th.fg, 1.0, id);
    }
}

// --------------------------------------------------------------- clipboard history window
const CLIP_HEAD: f32 = 40.0;
const CLIP_FOOT: f32 = 28.0;
const CLIP_PAD: f32 = 8.0;

pub fn clip_size(rows: usize) -> (u32, u32) {
    (look().clip.width as u32, (CLIP_HEAD + rows as f32 * look().clip.row_h + CLIP_FOOT + 2.0 * CLIP_PAD) as u32)
}

pub fn clip_hit(rows: usize, y: f64) -> Option<usize> {
    let row = (y as f32 - CLIP_PAD - CLIP_HEAD) / look().clip.row_h;
    (row >= 0.0 && (row as usize) < rows).then_some(row as usize)
}

/// Cut `text` with an ellipsis so it fits `max` pixels.
fn fit(fonts: &Fonts, text: &str, pt: f32, max: f32) -> String {
    if fonts.measure(text, false, pt).0 <= max {
        return text.to_string();
    }
    let mut t = text.to_string();
    while t.pop().is_some() && fonts.measure(&format!("{t}…"), false, pt).0 > max {}
    format!("{t}…")
}

fn hex_colour(t: &str) -> Option<Rgb> {
    (t.len() == 7 && t.starts_with('#') && t[1..].chars().all(|c| c.is_ascii_hexdigit())).then(|| hex(t)).flatten()
}

/// `rows` are (slot number to show, text); an empty history passes no rows.
pub fn render_clip(pm: &mut PixmapMut, th: &Theme, fonts: &Fonts, rows: &[(usize, &str)], thumbs: &[Option<Pixmap>], hover: Option<usize>, scale: f32) {
    SCALE.with(|c| c.set(scale));
    pm.fill(Color::TRANSPARENT);
    let (w, h) = logical(pm);
    let id = root();
    let pt = look().font_pt;
    let dim = mix(th.fg, th.bg, 0.45);
    let accent = mix(th.accent, th.fg, 0.2);
    window_body(pm, th, look().clip.win, w, h);
    let row_h = look().clip.row_h;

    let text = |pm: &mut PixmapMut, t: &str, bold: bool, size: f32, x: f32, cy: f32, c: Rgb| {
        let (_, th_, _) = fonts.measure(t, bold, size);
        fonts.draw(pm, t, bold, size, x, cy - th_ / 2.0, c, 1.0, id);
    };
    let head = CLIP_PAD + CLIP_HEAD / 2.0 - 2.0;
    text(pm, "Clipboard", true, pt + 2.0, CLIP_PAD + 10.0, head, th.fg);
    let count = format!("{} recent", rows.len());
    let cw = fonts.measure(&count, false, pt).0;
    text(pm, &count, false, pt, w - CLIP_PAD - 10.0 - cw, head, dim);
    let mut pb = PathBuilder::new();
    line(&mut pb, CLIP_PAD + 6.0, CLIP_PAD + CLIP_HEAD - 3.5, w - CLIP_PAD - 6.0, CLIP_PAD + CLIP_HEAD - 3.5);
    stroke(pm, pb, th.accent, 0.3, 1.0, id);

    if rows.is_empty() {
        let msg = "Nothing copied yet";
        let mw = fonts.measure(msg, false, pt).0;
        text(pm, msg, false, pt, (w - mw) / 2.0, CLIP_PAD + CLIP_HEAD + row_h / 2.0, dim);
    }
    for (i, (slot, t)) in rows.iter().enumerate() {
        let y = CLIP_PAD + CLIP_HEAD + i as f32 * row_h;
        let cy = y + row_h / 2.0;
        let on = hover == Some(i);
        if on {
            fill_path(pm, rrect(CLIP_PAD, y + 1.0, w - 2.0 * CLIP_PAD, row_h - 2.0, 9.0), th.accent, 0.30, id);
        }
        // number key badge
        fill_path(pm, rrect(CLIP_PAD + 6.0, cy - 10.0, 20.0, 20.0, 6.0), if on { th.accent } else { th.fg }, if on { 0.55 } else { 0.09 }, id);
        let n = if *slot <= 9 { slot.to_string() } else { "·".into() };
        let nw = fonts.measure(&n, true, pt).0;
        text(pm, &n, true, pt, CLIP_PAD + 16.0 - nw / 2.0, cy, if on { th.fg } else { dim });

        let mut x = CLIP_PAD + 36.0;
        if let Some(c) = hex_colour(t) {
            fill_path(pm, rrect(x, cy - 6.0, 12.0, 12.0, 3.0), c, 1.0, id);
            x += 20.0;
        }
        if let Some(img) = thumbs.get(i).and_then(Option::as_ref) {
            // a picture preview fitted into the row
            let (bw, bh) = ((row_h - 8.0) * 1.6, row_h - 8.0);
            let k = (bw / img.width() as f32).min(bh / img.height() as f32);
            let at = id.pre_translate(x, cy - img.height() as f32 * k / 2.0).pre_scale(k, k);
            let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..PixmapPaint::default() };
            pm.draw_pixmap(0, 0, img.as_ref(), &paint, at, None);
            x += img.width() as f32 * k + 10.0;
        }
        let tag = if t.starts_with("http://") || t.starts_with("https://") {
            "link"
        } else if hex_colour(t).is_some() {
            "color"
        } else if t.starts_with('/') || t.starts_with("~/") {
            "path"
        } else {
            ""
        };
        let tw = fonts.measure(tag, false, pt - 1.0).0;
        let room = w - CLIP_PAD - 12.0 - x - if tag.is_empty() { 0.0 } else { tw + 12.0 };
        text(pm, &fit(fonts, t, pt, room), false, pt, x, cy, th.fg);
        if !tag.is_empty() {
            text(pm, tag, false, pt - 1.0, w - CLIP_PAD - 10.0 - tw, cy, accent);
        }
    }

    let hint = "1–9 copy    ↑↓ move    Enter select    Esc close";
    let hw = fonts.measure(hint, false, pt - 1.0).0;
    text(pm, hint, false, pt - 1.0, (w - hw) / 2.0, h - CLIP_PAD - CLIP_FOOT / 2.0 + 3.0, dim);
}

// --------------------------------------------------------------- notifications (SwayNC style + mako options)
#[derive(Clone, PartialEq)]
pub struct NotifyCard {
    pub image: Option<std::sync::Arc<tiny_skia::Pixmap>>,
    pub id: u32,
    pub app: String,
    pub summary: String,
    pub body: String,
    pub time: String,
    pub urgency: u8,
    pub actions: Vec<(String, String)>,
}

pub struct ActionHit {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub key: String,
}

pub struct CardLayout {
    pub id: u32,
    pub y: f32,
    pub h: f32,
    pub sum_lines: Vec<String>,
    pub body_lines: Vec<String>,
    pub action_hits: Vec<ActionHit>,
}

/// Remove simple Pango/HTML markup tags and decode common XML entities.
pub fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn wrap_lines(fonts: &Fonts, text: &str, bold: bool, pt: f32, max_w: f32, max_lines: usize) -> Vec<String> {
    if text.trim().is_empty() || max_lines == 0 {
        return vec![];
    }
    let mut lines: Vec<String> = vec![];
    for para in text.lines() {
        let mut cur = String::new();
        for word in para.split_whitespace() {
            let cand = if cur.is_empty() {
                word.to_string()
            } else {
                format!("{cur} {word}")
            };
            if fonts.measure(&cand, bold, pt).0 <= max_w {
                cur = cand;
            } else {
                if !cur.is_empty() {
                    lines.push(cur);
                    if lines.len() == max_lines {
                        let last = lines.last_mut().unwrap();
                        *last = ellipsize(fonts, &(last.clone() + " \u{2026}"), max_w);
                        return lines;
                    }
                }
                if fonts.measure(word, bold, pt).0 <= max_w {
                    cur = word.to_string();
                } else {
                    cur = ellipsize(fonts, word, max_w);
                }
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
            if lines.len() == max_lines {
                return lines;
            }
        }
    }
    lines
}

const NC_BAR_W: f32 = 3.0;
const NC_BAR_GAP: f32 = 9.0;
const NC_BTN_H: f32 = 22.0;
const NC_IMG_GAP: f32 = 10.0;

/// Buttons to draw. The catch-all `default` action is what a click on the card does,
/// so it only gets a button when the app gave it a label of its own.
pub fn buttons(c: &NotifyCard) -> impl Iterator<Item = &(String, String)> {
    c.actions.iter().filter(|(key, label)| {
        let label = label.trim();
        !label.is_empty() && !(key == "default" && label.eq_ignore_ascii_case("activate"))
    })
}

/// Width the picture takes away from the text.
fn image_column(c: &NotifyCard, cfg: &crate::settings::NotifyCfg) -> f32 {
    if c.image.is_some() { cfg.image_size as f32 + NC_IMG_GAP } else { 0.0 }
}

/// Compute total surface size and per-card hitboxes for the active notification stack.
pub fn notify_layout(fonts: &Fonts, cards: &[NotifyCard], cfg: &crate::settings::NotifyCfg) -> ((u32, u32), Vec<CardLayout>) {
    let w = cfg.width as f32;
    let pad = cfg.padding;
    let pt = look().font_pt;
    let sum_pt = pt * 1.05;
    let meta_pt = (pt * 0.9).max(7.0);
    let inner_x = if cfg.accent_bar { pad + NC_BAR_W + NC_BAR_GAP } else { pad };
    let text_w = (w - inner_x - pad).max(80.0);
    let meta_h = fonts.measure("Ag", false, meta_pt).1;
    let sum_lh = fonts.measure("Ag", true, sum_pt).1 + 2.0;
    let body_lh = fonts.measure("Ag", false, pt).1 + 2.0;

    let mut y = 0.0f32;
    let mut out = Vec::with_capacity(cards.len());
    let full_text_w = text_w;
    for (idx, c) in cards.iter().enumerate() {
        let text_w = (full_text_w - image_column(c, cfg)).max(60.0);
        let sum_clean = if cfg.markup { strip_markup(&c.summary) } else { c.summary.clone() };
        let body_clean = if cfg.markup { strip_markup(&c.body) } else { c.body.clone() };
        let sum_lines = wrap_lines(fonts, &sum_clean, true, sum_pt, text_w, 2);
        let body_lines = wrap_lines(fonts, &body_clean, false, pt, text_w, 4);

        let show_app = cfg.show_app_name && !c.app.is_empty();
        let show_time = cfg.show_time && !c.time.is_empty();

        let mut h = pad;
        if show_app || show_time {
            h += meta_h + 4.0;
        }
        h += (sum_lines.len().max(1) as f32) * sum_lh;
        if !body_lines.is_empty() {
            h += 3.0 + (body_lines.len() as f32) * body_lh;
        }

        if c.image.is_some() {
            h = h.max(pad + cfg.image_size as f32);
        }

        let mut action_hits = Vec::new();
        if cfg.actions && buttons(c).next().is_some() {
            h += 8.0;
            let btn_y = y + h;
            let n = buttons(c).count().min(3);
            let btn_gap = 6.0;
            let btn_w = (text_w - btn_gap * (n.saturating_sub(1) as f32)) / n as f32;
            for (i, (k, _)) in buttons(c).take(n).enumerate() {
                action_hits.push(ActionHit {
                    x: inner_x + image_column(c, cfg) + i as f32 * (btn_w + btn_gap),
                    y: btn_y,
                    w: btn_w,
                    h: NC_BTN_H,
                    key: k.clone(),
                });
            }
            h += NC_BTN_H;
        }
        h += pad;

        out.push(CardLayout {
            id: c.id,
            y,
            h,
            sum_lines,
            body_lines,
            action_hits,
        });
        y += h;
        if idx + 1 < cards.len() {
            y += cfg.gap as f32;
        }
    }
    ((cfg.width.max(1), y.ceil().max(1.0) as u32), out)
}

/// Render stacked SwayNC-style notification cards using the live theme + mako-style overrides.
pub fn render_notifications(
    pm: &mut PixmapMut,
    th: &Theme,
    fonts: &Fonts,
    cards: &[NotifyCard],
    cfg: &crate::settings::NotifyCfg,
    hover_id: Option<u32>,
    scale: f32,
) {
    SCALE.with(|c| c.set(scale));
    pm.fill(Color::TRANSPARENT);
    let (_, layouts) = notify_layout(fonts, cards, cfg);
    let id_ts = root();
    let w = cfg.width as f32;
    let pad = cfg.padding;
    let r = cfg.border_radius.unwrap_or_else(|| look().radius.clamp(6.0, 14.0));
    let bw = cfg.border_size;
    let pt = look().font_pt;
    let sum_pt = pt * 1.05;
    let meta_pt = (pt * 0.9).max(7.0);
    let meta_h = fonts.measure("Ag", false, meta_pt).1;
    let sum_lh = fonts.measure("Ag", true, sum_pt).1 + 2.0;
    let body_lh = fonts.measure("Ag", false, pt).1 + 2.0;
    let inner_x = if cfg.accent_bar { pad + NC_BAR_W + NC_BAR_GAP } else { pad };

    let base_bg = cfg.bg_color.unwrap_or_else(|| mix(th.bg, [0.0; 3], 0.06));
    let fg_col = cfg.text_color.unwrap_or(th.fg);
    let crit_col = cfg.critical_color.unwrap_or(th.red);
    let norm_rim = cfg.border_color.unwrap_or_else(|| mix(th.accent, th.fg, 0.25));

    for (c, lay) in cards.iter().zip(layouts.iter()) {
        let hovered = hover_id == Some(c.id);
        let bg = if hovered { mix(base_bg, fg_col, 0.05) } else { base_bg };
        let (accent_col, rim_col, rim_a) = match c.urgency {
            2 => (crit_col, crit_col, 0.80),
            0 => (mix(fg_col, base_bg, 0.55), norm_rim, 0.35),
            _ => (th.accent, norm_rim, 0.52),
        };

        let inset = (bw / 2.0).max(0.5);
        fill_path(pm, rrect(inset, lay.y + inset, w - 2.0 * inset, lay.h - 2.0 * inset, r.min(lay.h / 2.0)), bg, cfg.opacity.unwrap_or(th.bg_a), id_ts);
        if bw > 0.0 {
            stroke(pm, rrect(inset, lay.y + inset, w - 2.0 * inset, lay.h - 2.0 * inset, r.min(lay.h / 2.0)), rim_col, cfg.border_opacity.unwrap_or(rim_a), bw, id_ts);
        }
        if cfg.accent_bar {
            fill_path(
                pm,
                rrect(pad, lay.y + pad, NC_BAR_W, (lay.h - 2.0 * pad).max(8.0), 1.5),
                accent_col,
                0.95,
                id_ts,
            );
        }

        if let Some(img) = &c.image {
            // stored at twice the display size so it stays sharp on scaled monitors
            let k = 0.5 * cfg.image_size as f32 / (img.width().max(img.height()) as f32 / 2.0).max(1.0) ;
            let side = cfg.image_size as f32;
            let (dx, dy) = ((side - img.width() as f32 * k) / 2.0, (side - img.height() as f32 * k) / 2.0);
            let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
            let at = id_ts.pre_translate(inner_x + dx, lay.y + pad + dy).pre_scale(k, k);
            pm.draw_pixmap(0, 0, img.as_ref().as_ref(), &paint, at, None);
        }
        // text and buttons sit to the right of the picture
        let inner_x = inner_x + image_column(c, cfg);

        let show_app = cfg.show_app_name && !c.app.is_empty();
        let show_time = cfg.show_time && !c.time.is_empty();
        let mut cy = lay.y + pad;
        if show_app || show_time {
            let app_col = mix(accent_col, fg_col, 0.35);
            let time_col = mix(fg_col, base_bg, 0.48);
            if show_app {
                fonts.draw(pm, &c.app, false, meta_pt, inner_x, cy, app_col, 1.0, id_ts);
            }
            if show_time {
                let tw = fonts.measure(&c.time, false, meta_pt).0;
                fonts.draw(pm, &c.time, false, meta_pt, w - pad - tw, cy, time_col, 1.0, id_ts);
            }
            cy += meta_h + 4.0;
        }

        for line in &lay.sum_lines {
            fonts.draw(pm, line, true, sum_pt, inner_x, cy, fg_col, 1.0, id_ts);
            cy += sum_lh;
        }
        if !lay.body_lines.is_empty() {
            cy += 3.0;
            let body_col = mix(fg_col, base_bg, 0.22);
            for line in &lay.body_lines {
                fonts.draw(pm, line, false, pt, inner_x, cy, body_col, 1.0, id_ts);
                cy += body_lh;
            }
        }

        for (hit, (_, label)) in lay.action_hits.iter().zip(buttons(c)) {
            fill_path(pm, rrect(hit.x, hit.y, hit.w, hit.h, 6.0), accent_col, 0.18, id_ts);
            stroke(pm, rrect(hit.x, hit.y, hit.w, hit.h, 6.0), accent_col, 0.48, 1.0, id_ts);
            let lbl = ellipsize(fonts, label, hit.w - 10.0);
            let (lw, lh, _) = fonts.measure(&lbl, false, meta_pt);
            fonts.draw(pm, &lbl, false, meta_pt, hit.x + (hit.w - lw) / 2.0, hit.y + (hit.h - lh) / 2.0, fg_col, 1.0, id_ts);
        }
    }
}
