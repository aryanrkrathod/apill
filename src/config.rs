//! CORE: saved state, `include`s and live reload.
//!
//! Everything you write lives in ONE file, `config.kdl`; it may `include "other.kdl"` to split a
//! big config by topic. State apill writes itself (position, monitor, menu toggles) goes to
//! `state.kdl` and overrides the config; delete it to go back to exactly what the config says.
//!
//! Merge order: included files first (in the order listed), then the including file on top, then
//! state.kdl. Later wins; blocks merge key by key; `item`s merge by id.
use crate::kdlconf;
use serde_json::{json, Map, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

impl Side {
    pub fn parse(s: &str) -> Option<Side> {
        Some(match s {
            "top" => Side::Top,
            "bottom" => Side::Bottom,
            "left" => Side::Left,
            "right" => Side::Right,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Side::Top => "top",
            Side::Bottom => "bottom",
            Side::Left => "left",
            Side::Right => "right",
        }
    }
    pub fn horizontal(self) -> bool {
        matches!(self, Side::Top | Side::Bottom)
    }
}

/// Old (corner + orientation) position syntax -> (side, t)
pub fn legacy_pos(corner: &str, orient: &str) -> (Side, f64) {
    let c: Vec<char> = corner.chars().collect();
    if orient == "h" {
        (if c[0] == 't' { Side::Top } else { Side::Bottom }, if c[1] == 'l' { 0.0 } else { 1.0 })
    } else {
        (if c[1] == 'l' { Side::Left } else { Side::Right }, if c[0] == 't' { 0.0 } else { 1.0 })
    }
}

pub fn conf_dir() -> PathBuf {
    let home = env::var("HOME").unwrap_or_default();
    PathBuf::from(env::var("XDG_CONFIG_HOME").unwrap_or_else(|_| format!("{home}/.config"))).join("apill")
}

pub fn conf_path() -> PathBuf {
    conf_dir().join("config.kdl")
}

pub fn state_path() -> PathBuf {
    conf_dir().join("state.kdl")
}

/// Merge `over` into `base`: blocks merge key by key, lists are replaced, `custom` items merge by id.
pub fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(Value::Array(ba)) if k == "custom" && v.is_array() => {
                        for item in v.as_array().into_iter().flatten() {
                            let id = item.get("id");
                            match ba.iter_mut().find(|x| x.get("id") == id) {
                                Some(slot) => *slot = item.clone(),
                                None => ba.push(item.clone()),
                            }
                        }
                    }
                    Some(slot) if slot.is_object() && v.is_object() => merge(slot, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

fn expand(p: &str, base: &Path) -> PathBuf {
    let t = match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(p),
    };
    if t.is_absolute() {
        t
    } else {
        base.join(t)
    }
}

/// Load one file and everything it includes. `files` collects every file read (with its text).
fn load_tree(path: &Path, depth: usize, stack: &mut Vec<PathBuf>, files: &mut Vec<(PathBuf, String)>, required: bool) -> Result<Value, String> {
    if depth > 8 {
        return Err(format!("{}: includes are nested too deeply", path.display()));
    }
    let norm = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if stack.contains(&norm) {
        return Err(format!("{}: include loop (a file includes itself, directly or through another file)", path.display()));
    }
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if required => return Err(format!("{}: cannot read ({e})", path.display())),
        Err(_) => String::new(),
    };
    files.push((path.to_path_buf(), text.clone()));
    let mut own = if text.trim().is_empty() { json!({}) } else { kdlconf::parse(&text).map_err(|e| format!("{}: {e}", path.display()))? };
    let includes: Vec<String> = match own.as_object_mut().and_then(|o| o.remove("include")) {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        _ => vec![],
    };
    stack.push(norm);
    let mut base = json!({});
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    for inc in includes {
        let sub = load_tree(&expand(&inc, dir), depth + 1, stack, files, true)?;
        merge(&mut base, &sub);
    }
    stack.pop();
    merge(&mut base, &own);
    Ok(base)
}

pub struct Config {
    cfg: Value,
    state: Value,
    merged: Value,
    /// every config file read (the root and its includes) with the text we saw: lets us ignore
    /// the echo of our own saves and notice real edits
    files: Vec<(PathBuf, String)>,
    state_text: String,
    pub notices: Vec<String>,
}

impl Config {
    fn defaults() -> Value {
        json!({"items": ["ram", "time", "battery"]})
    }

    fn rebuild(&mut self) {
        let mut m = Self::defaults();
        merge(&mut m, &self.cfg);
        merge(&mut m, &self.state);
        self.merged = m;
    }

    fn empty() -> Config {
        Config { cfg: json!({}), state: json!({}), merged: Self::defaults(), files: vec![], state_text: String::new(), notices: vec![] }
    }

    /// Like `load`, but reports a broken file instead of falling back to defaults (for `apill check`).
    pub fn try_load() -> Result<Config, String> {
        let mut c = Self::empty();
        c.reload()?;
        Ok(c)
    }

    pub fn load() -> Config {
        let mut c = Self::empty();
        if let Err(e) = c.reload() {
            eprintln!("[apill] {e} - using defaults");
        }
        for n in &c.notices {
            eprintln!("[apill] {n}");
        }
        c
    }

    /// Re-read everything. Ok(true) = something changed, Ok(false) = same as before,
    /// Err = a file is not valid (the previous settings stay in force).
    pub fn reload(&mut self) -> Result<bool, String> {
        let read = |p: &Path| fs::read_to_string(p).unwrap_or_default();
        let st = read(&state_path());
        if !self.files.is_empty() && st == self.state_text && self.files.iter().all(|(p, t)| read(p) == *t) {
            return Ok(false);
        }
        let (mut files, mut stack, mut notices) = (vec![], vec![], vec![]);
        let mut cfg = load_tree(&conf_path(), 0, &mut stack, &mut files, false)?;
        // an old separate theme.kdl keeps working (below config.kdl) until it is included explicitly
        let theme = conf_dir().join("theme.kdl");
        if theme.is_file() && !files.iter().any(|(p, _)| fs::canonicalize(p).ok() == fs::canonicalize(&theme).ok()) {
            let mut more = vec![];
            let mut base = load_tree(&theme, 0, &mut vec![], &mut more, true)?;
            files.extend(more);
            merge(&mut base, &cfg);
            cfg = base;
            notices.push("theme.kdl is no longer a separate file: it is loaded automatically for now. Add `include \"theme.kdl\"` to config.kdl (or paste its contents in) so it stays.".to_string());
        }
        let state = if st.trim().is_empty() { json!({}) } else { kdlconf::parse(&st).map_err(|e| format!("state.kdl: {e}"))? };
        (self.cfg, self.state, self.files, self.state_text, self.notices) = (cfg, state, files, st, notices);
        self.rebuild();
        Ok(true)
    }

    /// Every file that can change the settings (for the file watcher).
    pub fn files(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self.files.iter().map(|(p, _)| p.clone()).collect();
        v.push(state_path());
        v
    }

    pub fn raw(&self) -> &Value {
        &self.merged
    }

    /// Write state.kdl (only what the user changed through the bar).
    pub fn save(&mut self) {
        let text = kdlconf::to_kdl(&self.state);
        if text.is_empty() && !state_path().exists() {
            return;
        }
        let _ = fs::create_dir_all(conf_dir());
        let text = format!("// Written by apill: what you changed with the mouse. Overrides config.kdl.\n// Delete this file to go back to exactly what config.kdl says.\n{text}");
        if fs::write(state_path(), &text).is_ok() {
            self.state_text = text;
        }
    }

    fn put(&mut self, path: &[&str], v: Value) {
        let mut cur = &mut self.state;
        for k in &path[..path.len() - 1] {
            if !cur[*k].is_object() {
                cur[*k] = Value::Object(Map::new());
            }
            cur = &mut cur[*k];
        }
        cur[path[path.len() - 1]] = v;
        self.rebuild();
    }

    pub fn items(&self) -> Vec<String> {
        self.merged["items"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
    }

    pub fn set_items(&mut self, items: &[String]) {
        self.put(&["items"], json!(items));
    }

    pub fn pos(&self) -> Option<(Side, f64)> {
        let p = self.merged.get("pos")?;
        let side = p.get("side").and_then(|s| s.as_str()).and_then(Side::parse)?;
        Some((side, p.get("t").and_then(|t| t.as_f64()).unwrap_or(0.5)))
    }

    pub fn set_pos(&mut self, side: Side, t: f64) {
        self.put(&["pos"], json!({"side": side.name(), "t": t}));
    }

    /// Name of the chosen monitor; None = first one.
    pub fn monitor(&self) -> Option<String> {
        self.merged.get("monitor").and_then(|m| m.as_str()).map(String::from)
    }

    pub fn set_monitor(&mut self, name: Option<&str>) {
        match name {
            Some(n) => self.put(&["monitor"], json!(n)),
            None => {
                if let Some(o) = self.state.as_object_mut() {
                    o.remove("monitor");
                }
                self.rebuild();
            }
        }
    }

    pub fn osd_on(&self, kind: &str) -> bool {
        self.merged["osd"].get(kind).and_then(|b| b.as_bool()).unwrap_or(true)
    }

    pub fn set_osd(&mut self, kind: &str, on: bool) {
        self.put(&["osd", kind], json!(on));
    }

    /// Set a boolean under "behavior" (used by menu toggles).
    pub fn set_behavior(&mut self, key: &str, on: bool) {
        self.put(&["behavior", key], json!(on));
    }
}
