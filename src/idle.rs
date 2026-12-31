//! FEATURES: idle actions (replaces swayidle / hypridle for the common cases).
//!
//! Uses the compositor's `ext-idle-notify-v1`: we register "tell me after N seconds without input"
//! and the compositor wakes us exactly then. apill runs no timer and does no polling for this.
//! (Locking before suspend needs logind over D-Bus, which apill does not speak: bind your lock
//! command to idle, or call it from the suspend command itself.)
use crate::{sources::spawn_detached, App};
use smithay_client_toolkit::reexports::protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use wayland_client::{Connection, Dispatch, QueueHandle};

impl App {
    /// Make the compositor's idle notifications match `idle { after ... }` in the config.
    pub fn sync_idle(&mut self) {
        if std::env::var_os("APILL_DEBUG").is_some() {
            eprintln!("[apill] sync_idle: rules={} notifier={} seat={} notes={}", self.settings.idle.len(), self.idle_notifier.is_some(), self.wl_seat.is_some(), self.idle_notes.len());
        }
        if self.idle_rules == self.settings.idle && (self.idle_rules.is_empty() == self.idle_notes.is_empty()) {
            return;
        }
        for n in self.idle_notes.drain(..) {
            n.destroy();
        }
        self.idle_rules = self.settings.idle.clone();
        if self.idle_rules.is_empty() {
            return;
        }
        let (Some(notifier), Some(seat)) = (&self.idle_notifier, &self.wl_seat) else {
            if self.idle_notifier.is_none() {
                eprintln!("[apill] idle rules ignored: this compositor does not support ext-idle-notify-v1");
            }
            return;
        };
        for (i, r) in self.idle_rules.iter().enumerate() {
            let ms = (r.seconds.saturating_mul(1000)).min(u32::MAX as u64) as u32;
            self.idle_notes.push(notifier.get_idle_notification(ms, seat, &self.qh, i));
        }
    }
}

impl Dispatch<ExtIdleNotifierV1, ()> for App {
    fn event(_: &mut Self, _: &ExtIdleNotifierV1, _: <ExtIdleNotifierV1 as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtIdleNotificationV1, usize> for App {
    fn event(app: &mut Self, _: &ExtIdleNotificationV1, ev: ext_idle_notification_v1::Event, i: &usize, _: &Connection, _: &QueueHandle<Self>) {
        let Some(rule) = app.idle_rules.get(*i) else { return };
        match ev {
            ext_idle_notification_v1::Event::Idled => spawn_detached(&rule.command),
            ext_idle_notification_v1::Event::Resumed => {
                if let Some(cmd) = &rule.resume {
                    spawn_detached(cmd);
                }
            }
            _ => {}
        }
    }
}
