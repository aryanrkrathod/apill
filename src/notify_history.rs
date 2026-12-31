//! Persistent history for real desktop notifications (`org.freedesktop.Notifications`).
//!
//! Writes atomically to `$XDG_STATE_HOME/apill/notifications.json` (default:
//! `~/.local/state/apill/notifications.json`, or `APILL_NOTIFY_HISTORY` if set)
//! so external scripts and panels can read it. Internal OSD popups (volume,
//! brightness, song, mic, caps lock, battery warnings) are intentionally NOT logged.
use crate::items;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

/// One saved desktop notification (newest entries are stored first).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Notice {
    /// Unix timestamp in seconds when the notification arrived.
    pub timestamp: u64,
    /// Human-readable local timestamp (`YYYY-MM-DD HH:MM:SS`).
    pub time: String,
    /// Sending application name (omitted if empty).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Notification title / summary line (accepts legacy `"text"` when reading).
    #[serde(alias = "text")]
    pub summary: String,
    /// Optional body text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Urgency level: `0` = low, `1` = normal, `2` = critical.
    pub urgency: u8,
}

/// Resolve the JSON file path used to store notification history.
pub fn history_path() -> PathBuf {
    if let Ok(p) = std::env::var("APILL_NOTIFY_HISTORY") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(std::env::var("XDG_STATE_HOME").unwrap_or_else(|_| format!("{home}/.local/state")))
        .join("apill/notifications.json")
}

/// In-memory ring of saved notifications backed by a JSON file on disk.
pub struct NotifyHistory {
    pub items: Vec<Notice>,
    path: PathBuf,
}

impl NotifyHistory {
    pub fn load(max_entries: usize) -> Self {
        Self::load_from(history_path(), max_entries)
    }

    pub fn load_from(path: PathBuf, max_entries: usize) -> Self {
        let mut items: Vec<Notice> = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        items.truncate(max_entries.max(1));
        Self { items, path }
    }

    /// Record an incoming D-Bus desktop notification and persist immediately.
    pub fn push_desktop(&mut self, app: &str, summary: &str, body: &str, urgency: u8, max_entries: usize) {
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let time = items::strftime("%Y-%m-%d %H:%M:%S");
        let notice = Notice {
            timestamp,
            time,
            app: (!app.trim().is_empty()).then(|| app.trim().to_string()),
            summary: summary.to_string(),
            body: (!body.trim().is_empty()).then(|| body.to_string()),
            urgency,
        };
        let cap = max_entries.max(1);
        self.items.insert(0, notice);
        self.items.truncate(cap);
        self.store();
    }

    /// Delete all saved notifications from memory and disk.
    pub fn clear(&mut self) {
        self.items.clear();
        self.store();
    }

    /// Plain-text listing for `apill notifications`.
    pub fn format_lines(&self) -> String {
        if self.items.is_empty() {
            return String::new();
        }
        self.items
            .iter()
            .map(|n| match (&n.app, &n.body) {
                (Some(a), Some(b)) => format!("[{}] ({a}) {} — {b}", n.time, n.summary),
                (Some(a), None) => format!("[{}] ({a}) {}", n.time, n.summary),
                (None, Some(b)) => format!("[{}] {} — {b}", n.time, n.summary),
                (None, None) => format!("[{}] {}", n.time, n.summary),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Pretty-printed JSON array for `apill notifications json`.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.items).unwrap_or_else(|_| "[]".into())
    }

    /// Atomic write (temp file + rename) with `0600` permissions so readers never see partial JSON.
    fn store(&self) {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(d) = self.path.parent() {
            let _ = fs::create_dir_all(d);
        }
        let tmp = self.path.with_extension("tmp");
        if let Ok(mut f) = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp) {
            if f.write_all(self.to_json().as_bytes()).is_ok() {
                let _ = fs::rename(&tmp, &self.path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_desktop_notifications_only() {
        let dir = std::env::temp_dir().join(format!("apill-notify-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("notifications.json");

        let mut h = NotifyHistory::load_from(path.clone(), 2);
        assert!(h.items.is_empty());

        h.push_desktop("app1", "First", "Body 1", 0, 2);
        h.push_desktop("app2", "Second", "", 1, 2);
        h.push_desktop("notify-send", "Third", "Body 3", 2, 2);

        let reloaded = NotifyHistory::load_from(path.clone(), 10);
        assert_eq!(reloaded.items.len(), 2);
        assert_eq!(reloaded.items[0].app.as_deref(), Some("notify-send"));
        assert_eq!(reloaded.items[0].summary, "Third");
        assert_eq!(reloaded.items[0].body.as_deref(), Some("Body 3"));
        assert_eq!(reloaded.items[0].urgency, 2);
        assert_eq!(reloaded.items[1].summary, "Second");
        assert_eq!(reloaded.items[1].body, None);

        let _ = fs::remove_dir_all(&dir);
    }
}
