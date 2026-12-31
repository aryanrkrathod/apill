//! CORE: where the bar sits. Pure geometry plus the screenshot-based "emptiest spot" search.
use crate::config::Side;
use std::process::{Command, Stdio};

// --------------------------------------------------------------- placement maths
/// Margin from the start of the edge (left / top) so the bar is centred on `t`, clamped on screen.
pub fn start_margin_for(side: Side, t: f64, w: u32, h: u32, mon: (i32, i32), margin: f64) -> i32 {
    let (span, size) = if side.horizontal() { (mon.0 as f64, w as f64) } else { (mon.1 as f64, h as f64) };
    let lo = margin;
    let hi = lo.max(span - size - lo);
    (t * span - size / 2.0).clamp(lo, hi) as i32
}

/// Top-left of the bar in monitor coordinates.
pub fn origin_for(side: Side, t: f64, w: u32, h: u32, mon: (i32, i32), margin: f64) -> (f64, f64) {
    let m = start_margin_for(side, t, w, h, mon, margin) as f64;
    match side {
        Side::Bottom => (m, mon.1 as f64 - h as f64),
        Side::Top => (m, 0.0),
        Side::Left => (0.0, m),
        Side::Right => (mon.0 as f64 - w as f64, m),
    }
}

// --------------------------------------------------------------- smart placement
pub struct Shot {
    pub w: usize,
    pub h: usize,
    pub rgb: Vec<u8>,
}

pub fn ppm_token(b: &[u8], pos: &mut usize) -> Option<usize> {
    while *pos < b.len() && b[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
    let st = *pos;
    while *pos < b.len() && !b[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
    std::str::from_utf8(&b[st..*pos]).ok()?.parse().ok()
}

/// Parse a binary PPM (what `grim -t ppm -` writes).
pub fn parse_ppm(b: &[u8]) -> Option<Shot> {
    if b.get(..2)? != b"P6" {
        return None;
    }
    let mut pos = 2;
    let (w, h, _max) = (ppm_token(b, &mut pos)?, ppm_token(b, &mut pos)?, ppm_token(b, &mut pos)?);
    pos += 1; // single whitespace before the pixel data
    let rgb = b.get(pos..pos + w * h * 3)?.to_vec();
    Some(Shot { w, h, rgb })
}

/// Take a (downscaled) screenshot of one monitor and find the emptiest spot for the bar.
pub fn pick_position(mon_pos: (i32, i32), mon: (i32, i32), wh: (u32, u32), vh: (u32, u32), cur: (Side, f64), margin: f64) -> Option<(Side, f64)> {
    let out = Command::new("grim")
        .args(["-t", "ppm", "-s", "0.25", "-g", &format!("{},{} {}x{}", mon_pos.0, mon_pos.1, mon.0, mon.1), "-"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let img = parse_ppm(&out.stdout)?;
    drop(out);
    let (kx, ky) = (img.w as f64 / mon.0 as f64, img.h as f64 / mon.1 as f64);
    let px = |x: usize, y: usize| -> i32 {
        let i = (y * img.w + x) * 3;
        img.rgb[i] as i32 + img.rgb[i + 1] as i32 + img.rgb[i + 2] as i32
    };
    // how "busy" (edgy, textured) a rectangle is: mean colour gradient
    let busy = |x0: f64, y0: f64, x1: f64, y1: f64| -> f64 {
        let (x0, y0) = (((x0 * kx).max(0.0)) as usize, ((y0 * ky).max(0.0)) as usize);
        let (x1, y1) = (((x1 * kx) as usize).min(img.w - 1), ((y1 * ky) as usize).min(img.h - 1));
        let (mut tot, mut cnt) = (0i64, 0i64);
        for y in y0..y1 {
            for x in x0..x1 {
                let a = px(x, y);
                tot += ((a - px(x + 1, y)).abs() + (a - px(x, y + 1)).abs()) as i64;
                cnt += 1;
            }
        }
        if cnt > 0 { tot as f64 / cnt as f64 } else { 1e9 }
    };
    let halo = 12.0;
    let steps: Vec<f64> = (0..=8).map(|i| i as f64 / 8.0).collect();
    let mut scores: Vec<((Side, f64), f64)> = vec![];
    for side in [Side::Bottom, Side::Top, Side::Left, Side::Right] {
        let (w, h) = if side.horizontal() { wh } else { vh };
        for &t in &steps {
            let (x0, y0) = origin_for(side, t, w, h, mon, margin);
            scores.push(((side, t), busy(x0 - halo, y0 - halo, x0 + w as f64 + halo, y0 + h as f64 + halo)));
        }
    }
    let best = scores.iter().fold(None::<&((Side, f64), f64)>, |b, c| if b.map_or(true, |b| c.1 < b.1) { Some(c) } else { b })?;
    let cur_t = steps.iter().cloned().min_by(|a, b| (a - cur.1).abs().partial_cmp(&(b - cur.1).abs()).unwrap()).unwrap_or(0.5);
    let cur_score = scores.iter().find(|(k, _)| k.0 == cur.0 && k.1 == cur_t).map_or(1e9, |x| x.1);
    // hysteresis: do not flip-flop on near ties
    Some(if cur_score <= best.1 * 1.15 + 2.0 { cur } else { best.0 })
}

