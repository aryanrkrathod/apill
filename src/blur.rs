//! FEATURES: `blur true` asks the compositor to blur what is behind a window
//! (ext-background-effect-v1, e.g. Hyprland 0.56+). apill cannot blur by itself: a Wayland client
//! never sees what is behind it.
//! The blur region is taken from the drawn pixels, so it follows rounded corners, the floating
//! pill, the contracted strip and separate notification cards. Nothing is created unless blur is on.
use crate::App;
use smithay_client_toolkit::compositor::{CompositorState, Region};
use wayland_client::{globals::GlobalList, protocol::wl_surface::WlSurface, Connection, Dispatch, Proxy, QueueHandle};

#[allow(clippy::all, unused)]
pub mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/ext-background-effect-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/ext-background-effect-v1.xml");
}
use protocol::{ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1 as Manager, ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1 as Effect};

/// x, y, width, height in surface coordinates
type Rect = (i32, i32, i32, i32);

#[derive(Default)]
pub struct Blur {
    manager: Option<Manager>,
    surfaces: Vec<(WlSurface, Effect, Vec<Rect>)>,
    warned: bool,
}

impl Blur {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> Self {
        Blur { manager: globals.bind(qh, 1..=1, ()).ok(), ..Default::default() }
    }

    /// Call after drawing into `pixels` (ARGB, `bw` wide) and before the commit.
    pub fn apply(&mut self, compositor: &CompositorState, qh: &QueueHandle<App>, surface: &WlSurface, on: bool, opacity: f32, pixels: &[u8], bw: u32, scale: u32) {
        self.surfaces.retain(|(s, e, _)| {
            let keep = s.is_alive();
            if !keep {
                e.destroy();
            }
            keep
        });
        let at = self.surfaces.iter().position(|(s, ..)| s == surface);
        if !on {
            // destroying (not emptying) the object hands the surface back to the compositor's rules
            if let Some(i) = at {
                self.surfaces.remove(i).1.destroy();
            }
            return;
        }
        let Some(manager) = &self.manager else {
            if !std::mem::replace(&mut self.warned, true) {
                eprintln!("[apill] blur: this compositor cannot blur on request (no ext-background-effect-v1); use its own blur rules instead");
            }
            return;
        };
        // above the soft glow, below the window body
        let threshold = (opacity * 255.0 * 0.8).clamp(8.0, 60.0) as u8;
        let rects = solid_rects(pixels, bw, scale.max(1), threshold);
        let i = at.unwrap_or_else(|| {
            let effect = manager.get_background_effect(surface, qh, ());
            self.surfaces.push((surface.clone(), effect, vec![]));
            self.surfaces.len() - 1
        });
        if at.is_some() && self.surfaces[i].2 == rects {
            return;
        }
        let Ok(region) = Region::new(compositor) else { return };
        for &(x, y, w, h) in &rects {
            region.add(x, y, w, h);
        }
        self.surfaces[i].1.set_blur_region(Some(region.wl_region()));
        self.surfaces[i].2 = rects;
    }
}

/// Rectangles covering the pixels whose alpha is at least `threshold`, in surface coordinates.
fn solid_rects(pixels: &[u8], bw: u32, scale: u32, threshold: u8) -> Vec<Rect> {
    if bw == 0 {
        return vec![];
    }
    let (w, h) = ((bw / scale) as usize, pixels.len() / (bw as usize * 4) / scale as usize);
    let sc = scale as usize;
    let solid = |x: usize, y: usize| pixels[((y * sc + sc / 2) * bw as usize + x * sc + sc / 2) * 4 + 3] >= threshold;
    let mut done = vec![];
    let mut open: Vec<Rect> = vec![];
    for y in 0..h {
        let mut runs = vec![];
        let mut x = 0;
        while x < w {
            if solid(x, y) {
                let start = x;
                while x < w && solid(x, y) {
                    x += 1;
                }
                runs.push((start as i32, (x - start) as i32));
            }
            x += 1;
        }
        let mut next = vec![];
        for (rx, rw) in runs {
            match open.iter().position(|r| r.0 == rx && r.2 == rw) {
                Some(i) => {
                    let mut r = open.swap_remove(i);
                    r.3 += 1;
                    next.push(r);
                }
                None => next.push((rx, y as i32, rw, 1)),
            }
        }
        done.append(&mut open);
        open = next;
    }
    done.append(&mut open);
    done
}

impl Dispatch<Manager, ()> for App {
    fn event(_: &mut Self, _: &Manager, _: <Manager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<Effect, ()> for App {
    fn event(_: &mut Self, _: &Effect, _: <Effect as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_follows_the_drawn_shape() {
        // 4x3: a full middle row, the outer rows without their corners
        let alpha = [0, 200, 200, 0, 200, 200, 200, 200, 0, 200, 200, 20];
        let px: Vec<u8> = alpha.iter().flat_map(|&a| [0, 0, 0, a]).collect();
        let mut got = solid_rects(&px, 4, 1, 60);
        got.sort_by_key(|r| r.1);
        assert_eq!(got, [(1, 0, 2, 1), (0, 1, 4, 1), (1, 2, 2, 1)]);
        let column: Vec<u8> = [0u8, 0, 0, 255].repeat(6);
        assert_eq!(solid_rects(&column, 2, 1, 60), [(0, 0, 2, 3)]);
    }
}
