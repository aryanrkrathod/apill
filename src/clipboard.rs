//! FEATURES: clipboard history (replaces cliphist + `wl-paste --watch`).
//!
//! Only active when the config has a `clipboard` block. It uses the compositor's data-control
//! protocol, so nothing polls: the compositor tells us when the clipboard changes. Text and pictures
//! are streamed straight to files (see `clip_store`); apill keeps none of the history in memory.
//! Entries marked secret by password managers are skipped.
use crate::{
    clip_store::{self as store, Entry, Incoming},
    render,
    sources::Msg,
    App,
};
use smithay_client_toolkit::{
    reexports::calloop::{
        timer::{TimeoutAction, Timer},
        RegistrationToken,
    },
    shell::{
        wlr_layer::{KeyboardInteractivity, Layer, LayerSurface},
        WaylandSurface,
    },
};
use std::{
    fs,
    io::Write,
    os::fd::{AsFd, FromRawFd, OwnedFd},
    os::unix::fs::FileExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use wayland_client::{event_created_child, protocol::wl_shm, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

/// Hand freed pages back to the system.
fn release_memory() {
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::malloc_trim(0);
    }
}

fn old_json() -> PathBuf {
    store::dir(true).with_extension("json")
}

// --------------------------------------------------------------- state kept in the app
pub struct ClipUi {
    pub layer: LayerSurface,
    pub rows: Vec<String>,
    /// small picture of each row, where there is one
    pub thumbs: Vec<Option<tiny_skia::Pixmap>>,
    /// the file behind each row
    pub picks: Vec<Entry>,
    pub size: (u32, u32),
    pub hover: Option<usize>,
    pub timer: Option<RegistrationToken>,
}

#[derive(Default)]
pub struct Clip {
    /// folder in use while history is on
    dir: Option<PathBuf>,
    persist: bool,
    pub device: Option<ZwlrDataControlDeviceV1>,
    pub own: Option<ZwlrDataControlSourceV1>,
    pub ui: Option<ClipUi>,
}

impl Clip {
    /// On quit: without `persist` nothing is left behind.
    pub fn shutdown(&self) {
        if let Some(d) = self.dir.as_ref().filter(|_| !self.persist) {
            store::clear(d);
        }
    }
}

#[derive(Default)]
pub struct OfferData {
    mimes: Mutex<Vec<String>>,
}

pub struct SrcData {
    /// kept open, so pasting still works after the entry is dropped from the history
    file: Arc<fs::File>,
}

impl App {
    fn clip_entries(&self) -> Vec<Entry> {
        self.clip.dir.as_deref().map(store::list).unwrap_or_default()
    }

    /// Use the folder the config asks for and tidy it.
    fn clip_folder(&mut self) {
        let Some(cfg) = self.settings.clipboard.clone() else { return };
        let dir = store::dir(cfg.persist);
        if self.clip.dir.as_ref() != Some(&dir) {
            // Without `persist`, never bring back (or leave behind) an earlier session.
            store::clear(&store::dir(false));
            store::create_dir(&dir);
            if cfg.persist {
                store::import_json(&dir, &old_json(), cfg.max_entries);
            } else {
                store::clear(&store::dir(true));
                store::create_dir(&dir);
                let _ = fs::remove_file(old_json());
            }
        }
        store::trim(&dir, cfg.max_entries);
        self.clip.dir = Some(dir);
        self.clip.persist = cfg.persist;
    }

    /// Start or stop watching the clipboard to match the config.
    pub fn sync_clipboard(&mut self) {
        if std::env::var_os("APILL_DEBUG").is_some() {
            eprintln!("[apill] sync_clipboard: enabled={} manager={} seat={} device={}", self.settings.clipboard.is_some(), self.dc_manager.is_some(), self.wl_seat.is_some(), self.clip.device.is_some());
        }
        match (self.settings.clipboard.is_some(), self.clip.device.is_some()) {
            (true, false) => {
                let (Some(mgr), Some(seat)) = (&self.dc_manager, &self.wl_seat) else {
                    if self.dc_manager.is_none() {
                        eprintln!("[apill] clipboard history is off: this compositor does not support wlr-data-control");
                    }
                    return;
                };
                let device = mgr.get_data_device(seat, &self.qh, ());
                self.clip_folder(); // before the first selection arrives
                self.clip.device = Some(device);
            }
            (false, true) => {
                if let Some(d) = self.clip.device.take() {
                    d.destroy();
                }
                self.clip_close();
                self.clip.shutdown();
                self.clip.dir = None;
            }
            (true, true) => self.clip_folder(),
            (false, false) => {}
        }
    }

    pub fn clip_push(&mut self, new: Incoming) {
        match (&self.clip.dir, &self.settings.clipboard) {
            (Some(dir), Some(cfg)) if new.tmp.parent() == Some(dir) => store::push(dir, new, cfg.max_entries),
            _ => {
                let _ = fs::remove_file(&new.tmp);
            }
        }
    }

    /// Make an entry the current clipboard (and the newest history entry).
    pub fn clip_set(&mut self, entry: &Entry) -> bool {
        let (Some(mgr), Some(dev), Some(dir)) = (&self.dc_manager, &self.clip.device, &self.clip.dir) else { return false };
        let Ok(file) = fs::File::open(&entry.path) else { return false };
        let src = mgr.create_data_source(&self.qh, SrcData { file: Arc::new(file) });
        match entry.mime() {
            Some(m) => src.offer(m.to_string()),
            None => store::TEXTS.iter().for_each(|m| src.offer(m.to_string())),
        }
        src.offer(store::OWN_MIME.to_string());
        dev.set_selection(Some(&src));
        store::touch(dir, entry);
        if let Some(old) = self.clip.own.replace(src) {
            old.destroy();
        }
        true
    }

    // ---- command-line side: `apill clipboard ...`
    pub fn clip_ipc(&mut self, args: &[&str]) -> String {
        if self.settings.clipboard.is_none() {
            return "clipboard history is not enabled (add a `clipboard` block to config.kdl)".into();
        }
        match args {
            [] => {
                if self.clip.ui.is_some() {
                    self.clip_close();
                } else {
                    self.clip_open();
                }
                "ok".into()
            }
            ["list"] => self.clip_entries().iter().enumerate().map(|(i, e)| format!("{i}\t{}", e.label())).collect::<Vec<_>>().join("\n"),
            ["select", n] => match n.parse::<usize>().ok().and_then(|i| self.clip_entries().into_iter().nth(i)) {
                Some(e) if self.clip_set(&e) => "ok".into(),
                _ => "no such entry".into(),
            },
            ["clear"] => {
                if let Some(d) = &self.clip.dir {
                    store::trim(d, 0);
                }
                "ok".into()
            }
            _ => "usage: apill clipboard [list | select N | clear]".into(),
        }
    }

    // ---- the picker window
    pub fn clip_open(&mut self) {
        let Some(cfg) = self.settings.clipboard.clone() else { return };
        if self.clip.ui.is_some() {
            return;
        }
        let picks: Vec<Entry> = self.clip_entries().into_iter().take(cfg.rows).collect();
        let rows: Vec<String> = picks.iter().map(Entry::label).collect();
        let side = (render::look().clip.row_h * 1.6) as u32 * self.scale.max(1) as u32;
        let thumbs = picks.iter().map(|e| (e.ext == "png").then(|| crate::images::thumbnail_file(&e.path, side)).flatten()).collect();
        release_memory(); // decoding a large screenshot takes a while's worth of pages
        // an empty history still needs one line for its message
        let size = render::clip_size(rows.len().max(1));
        let out = self.chosen().map(|o| o.output);
        let surface = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Overlay, Some("apill-clipboard"), out.as_ref());
        layer.set_size(size.0, size.1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.commit();
        let timer = self
            .lh
            .insert_source(Timer::from_duration(Duration::from_secs(20)), |_, _, app| {
                if let Some(u) = app.clip.ui.as_mut() {
                    u.timer = None;
                }
                app.clip_close();
                TimeoutAction::Drop
            })
            .ok();
        self.clip.ui = Some(ClipUi { layer, rows, thumbs, picks, size, hover: None, timer });
    }

    pub fn clip_close(&mut self) {
        if let Some(mut u) = self.clip.ui.take() {
            if let Some(t) = u.timer.take() {
                self.lh.remove(t);
            }
            drop(u);
            release_memory();
        }
    }

    pub fn clip_draw(&mut self) {
        let Some(u) = &self.clip.ui else { return };
        let (w, h) = u.size;
        let sc = self.scale.max(1) as u32;
        let (bw, bh) = (w * sc, h * sc);
        let Ok((buffer, canvas)) = self.pool.create_buffer(bw as i32, bh as i32, (bw * 4) as i32, wl_shm::Format::Argb8888) else { return };
        if let Some(mut pm) = tiny_skia::PixmapMut::from_bytes(canvas, bw, bh) {
            let list: Vec<(usize, &str)> = u.rows.iter().enumerate().map(|(i, t)| (i + 1, t.as_str())).collect();
            render::render_clip(&mut pm, &self.theme, &self.fonts, &list, &u.thumbs, u.hover, sc as f32);
        }
        for px in canvas.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let s = u.layer.wl_surface();
        let win = render::look().clip.win;
        self.blur.apply(&self.compositor, &self.qh, s, win.blur, win.opacity, canvas, bw, sc);
        s.set_buffer_scale(sc as i32);
        s.damage_buffer(0, 0, bw as i32, bh as i32);
        let _ = buffer.attach_to(s);
        u.layer.commit();
    }

    pub fn clip_hover(&mut self, hit: Option<usize>) {
        if let Some(u) = self.clip.ui.as_mut() {
            if u.hover != hit {
                u.hover = hit;
                self.clip_draw();
            }
        }
    }

    pub fn clip_pick(&mut self, row: usize) {
        if let Some(e) = self.clip.ui.as_ref().and_then(|u| u.picks.get(row).cloned()) {
            self.clip_close();
            self.clip_set(&e);
        }
    }

    /// Raw evdev key codes, so it works with any keyboard layout.
    pub fn clip_key(&mut self, key: u32) {
        let n = self.clip.ui.as_ref().map_or(0, |u| u.rows.len());
        let hover = self.clip.ui.as_ref().and_then(|u| u.hover);
        match key {
            1 => self.clip_close(),                              // Escape
            28 | 96 => self.clip_pick(hover.unwrap_or(0)),       // Enter / keypad Enter
            103 => self.clip_hover(Some(hover.map_or(n.saturating_sub(1), |h| (h + n - 1) % n.max(1)))), // Up
            108 => self.clip_hover(Some(hover.map_or(0, |h| (h + 1) % n.max(1)))), // Down
            2..=10 => {
                if ((key - 2) as usize) < n {
                    self.clip_pick((key - 2) as usize);
                }
            }
            _ => {}
        }
    }
}

// --------------------------------------------------------------- Wayland side
impl Dispatch<ZwlrDataControlManagerV1, ()> for App {
    fn event(_: &mut Self, _: &ZwlrDataControlManagerV1, _: <ZwlrDataControlManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for App {
    fn event(app: &mut Self, _: &ZwlrDataControlDeviceV1, ev: zwlr_data_control_device_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            zwlr_data_control_device_v1::Event::Selection { id: Some(offer) } => {
                if std::env::var_os("APILL_DEBUG").is_some() {
                    let m = offer.data::<OfferData>().map(|d| d.mimes.lock().map(|m| m.clone()).unwrap_or_default());
                    eprintln!("[apill] clipboard selection event, offered types: {m:?}");
                }
                let Some(cfg) = app.settings.clipboard.clone() else {
                    offer.destroy();
                    return;
                };
                let mimes = offer.data::<OfferData>().map(|d| d.mimes.lock().map(|m| m.clone()).unwrap_or_default()).unwrap_or_default();
                let wanted = store::pick_mime(&mimes, cfg.max_image_bytes > 0);
                if let (Some((mime, ext)), Some(dir)) = (wanted, app.clip.dir.clone()) {
                    let mut fds = [0i32; 2];
                    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } == 0 {
                        let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
                        offer.receive(mime.to_string(), w.as_fd());
                        drop(w);
                        let tx = app.tx.clone();
                        let max = if ext == "txt" { cfg.max_bytes } else { cfg.max_image_bytes } as u64;
                        std::thread::spawn(move || {
                            if let Some(new) = store::receive(&dir, r, ext, max) {
                                let _ = tx.send(Msg::Clip(new));
                            }
                        });
                    }
                }
                offer.destroy();
            }
            zwlr_data_control_device_v1::Event::Selection { id: None } => {}
            zwlr_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => offer.destroy(),
            _ => {}
        }
    }

    event_created_child!(App, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, OfferData::default()),
    ]);
}

impl Dispatch<ZwlrDataControlOfferV1, OfferData> for App {
    fn event(_: &mut Self, _: &ZwlrDataControlOfferV1, ev: zwlr_data_control_offer_v1::Event, data: &OfferData, _: &Connection, _: &QueueHandle<Self>) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = ev {
            if let Ok(mut m) = data.mimes.lock() {
                m.push(mime_type);
            }
        }
    }
}

impl Dispatch<ZwlrDataControlSourceV1, SrcData> for App {
    fn event(app: &mut Self, src: &ZwlrDataControlSourceV1, ev: zwlr_data_control_source_v1::Event, data: &SrcData, _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            zwlr_data_control_source_v1::Event::Send { fd, .. } => {
                let file = data.file.clone();
                std::thread::spawn(move || {
                    let mut out = fs::File::from(fd);
                    let (mut buf, mut at) = (vec![0u8; 32 * 1024], 0u64);
                    while let Ok(n @ 1..) = file.read_at(&mut buf, at) {
                        if out.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        at += n as u64;
                    }
                });
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                src.destroy();
                if app.clip.own.as_ref().is_some_and(|o| o.id() == src.id()) {
                    app.clip.own = None;
                }
            }
            _ => {}
        }
    }
}

