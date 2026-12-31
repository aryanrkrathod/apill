//! KDL <-> settings tree. Users write KDL (like niri's config); the rest of the program works on
//! a `serde_json::Value` tree, so the validation in settings.rs does not care about the file syntax.
//!
//! Rules (kebab-case in the file, snake_case inside):
//!   name "x"                  -> name: "x"
//!   name 1 2 3                -> name: [1, 2, 3]
//!   name                      -> name: true            (bare flag, like niri)
//!   name { a 1; b 2 }         -> name: {a: 1, b: 2}
//!   name k=v k2=v2            -> name: {k: v, k2: v2}
//!   item "id" { ... }         -> custom: [{id: "id", ...}]
//!   include "file.kdl"       -> include: ["file.kdl"]   (resolved by config.rs)
use kdl::{KdlDocument, KdlNode, KdlValue};
use serde_json::{Map, Number, Value};

/// Nodes that may appear several times; each occurrence becomes `{args: [...], prop: ...}` in a list.
const REPEAT_KEYS: [&str; 2] = ["alert", "after"];

/// Keys that are always lists, even with one value or none.
const LIST_KEYS: [&str; 2] = ["items", "palette"];

/// KDL v1 wants a `;` (or newline) after the last node of a one-line block: `ram { unit "Gi" }` is
/// rejected by the strict parser. People write that all the time, so add the missing `;` ourselves.
fn forgive(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for line in text.split_inclusive('\n') {
        let (mut in_str, mut esc, mut last) = (false, false, None::<char>);
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if in_str {
                out.push(c);
                if esc {
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    in_str = false;
                    last = Some('"');
                }
                continue;
            }
            match c {
                '"' => {
                    in_str = true;
                    out.push(c);
                }
                '/' if chars.peek() == Some(&'/') => {
                    out.push(c);
                    out.extend(chars.by_ref()); // the rest of the line is a comment
                }
                '}' => {
                    if !matches!(last, None | Some('{') | Some(';') | Some('}')) {
                        out.push(';');
                    }
                    out.push(c);
                    last = Some('}');
                }
                c if c.is_whitespace() => out.push(c),
                c => {
                    out.push(c);
                    last = Some(c);
                }
            }
        }
    }
    out
}

fn describe(e: &kdl::KdlError, text: &str) -> String {
    let off = e.span.offset();
    let (mut line, mut col) = (1, 1);
    for (i, ch) in text.chars().enumerate() {
        if i >= off {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    let hint = if e.to_string().contains("terminator") || format!("{}", e.kind).contains("terminator") {
        " - hint: end every node with a new line or `;`"
    } else {
        ""
    };
    format!("{} (line {line}, column {col}){hint}", e.kind)
}

pub fn parse(text: &str) -> Result<Value, String> {
    match text.parse::<KdlDocument>() {
        Ok(doc) => Ok(doc_to_value(&doc, true)),
        Err(first) => {
            let fixed = forgive(text);
            match fixed.parse::<KdlDocument>() {
                Ok(doc) => Ok(doc_to_value(&doc, true)),
                Err(_) => Err(describe(&first, text)),
            }
        }
    }
}

fn key(name: &str) -> String {
    name.replace('-', "_")
}

fn scalar(v: &KdlValue) -> Value {
    match v {
        KdlValue::RawString(s) | KdlValue::String(s) => Value::String(s.clone()),
        KdlValue::Base2(i) | KdlValue::Base8(i) | KdlValue::Base10(i) | KdlValue::Base16(i) => Value::from(*i),
        KdlValue::Base10Float(f) => Number::from_f64(*f).map(Value::Number).unwrap_or(Value::Null),
        KdlValue::Bool(b) => Value::Bool(*b),
        KdlValue::Null => Value::Null,
    }
}

fn doc_to_value(doc: &KdlDocument, top: bool) -> Value {
    let mut m = Map::new();
    let mut custom = vec![];
    let mut includes = vec![];
    let mut repeats: Vec<(String, Vec<Value>)> = vec![];
    for n in doc.nodes() {
        let name = n.name().value();
        if REPEAT_KEYS.contains(&name) {
            let mut o = Map::new();
            let args: Vec<Value> = n.entries().iter().filter(|e| e.name().is_none()).map(|e| scalar(e.value())).collect();
            for e in n.entries().iter().filter(|e| e.name().is_some()) {
                o.insert(key(e.name().map(|i| i.value()).unwrap_or("")), scalar(e.value()));
            }
            o.insert("args".into(), Value::Array(args));
            match repeats.iter_mut().find(|(k, _)| k == name) {
                Some((_, v)) => v.push(Value::Object(o)),
                None => repeats.push((name.to_string(), vec![Value::Object(o)])),
            }
            continue;
        }
        if top && name == "include" {
            for e in n.entries().iter().filter(|e| e.name().is_none()) {
                if let KdlValue::String(s) | KdlValue::RawString(s) = e.value() {
                    includes.push(Value::String(s.clone()));
                }
            }
            continue;
        }
        if top && name == "item" {
            custom.push(item_to_value(n));
            continue;
        }
        let k = key(name);
        let mut v = node_to_value(n);
        if LIST_KEYS.contains(&k.as_str()) {
            v = match v {
                Value::Array(a) => Value::Array(a),
                Value::Bool(true) => Value::Array(vec![]),
                other => Value::Array(vec![other]),
            };
        }
        m.insert(k, v);
    }
    if !custom.is_empty() {
        m.insert("custom".into(), Value::Array(custom));
    }
    if !includes.is_empty() {
        m.insert("include".into(), Value::Array(includes));
    }
    for (k, v) in repeats {
        m.insert(k, Value::Array(v));
    }
    Value::Object(m)
}

fn node_to_value(n: &KdlNode) -> Value {
    let args: Vec<&KdlValue> = n.entries().iter().filter(|e| e.name().is_none()).map(|e| e.value()).collect();
    let props: Vec<_> = n.entries().iter().filter(|e| e.name().is_some()).collect();
    let kids = n.children().map(|d| doc_to_value(d, false));
    if !props.is_empty() || (kids.is_some() && args.is_empty()) {
        let mut m = match kids {
            Some(Value::Object(k)) => k,
            _ => Map::new(),
        };
        for p in props {
            m.insert(key(p.name().map(|i| i.value()).unwrap_or("")), scalar(p.value()));
        }
        return Value::Object(m);
    }
    match args.len() {
        0 => Value::Bool(true),
        1 => scalar(args[0]),
        _ => Value::Array(args.into_iter().map(scalar).collect()),
    }
}

fn item_to_value(n: &KdlNode) -> Value {
    let mut m = match n.children().map(|d| doc_to_value(d, false)) {
        Some(Value::Object(k)) => k,
        _ => Map::new(),
    };
    for e in n.entries() {
        match e.name() {
            Some(name) => {
                m.insert(key(name.value()), scalar(e.value()));
            }
            None => {
                if !m.contains_key("id") {
                    m.insert("id".into(), scalar(e.value()));
                }
            }
        }
    }
    Value::Object(m)
}

// --------------------------------------------------------------- writing (state.kdl, migration)
fn quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            '\r' => o.push_str("\\r"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn fmt_scalar(v: &Value) -> Option<String> {
    Some(match v {
        Value::String(s) => quote(s),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.to_string(),
            None => format!("{:?}", n.as_f64()?),
        },
        _ => return None,
    })
}

fn write_obj(m: &Map<String, Value>, depth: usize, top: bool, out: &mut String) {
    let pad = "    ".repeat(depth);
    for (k, v) in m {
        let name = k.replace('_', "-");
        match v {
            Value::Array(list) if top && k == "custom" => {
                for it in list {
                    if let Value::Object(o) = it {
                        let id = o.get("id").and_then(|x| x.as_str()).unwrap_or("item");
                        out.push_str(&format!("{pad}item {} {{\n", quote(id)));
                        let rest: Map<String, Value> = o.iter().filter(|(k, _)| *k != "id").map(|(k, v)| (k.clone(), v.clone())).collect();
                        write_obj(&rest, depth + 1, false, out);
                        out.push_str(&format!("{pad}}}\n"));
                    }
                }
            }
            Value::Array(list) => {
                let vals: Vec<String> = list.iter().filter_map(fmt_scalar).collect();
                let line = format!("{pad}{name} {}", vals.join(" "));
                out.push_str(line.trim_end());
                out.push('\n');
            }
            Value::Object(o) => {
                out.push_str(&format!("{pad}{name} {{\n"));
                write_obj(o, depth + 1, false, out);
                out.push_str(&format!("{pad}}}\n"));
            }
            other => {
                if let Some(s) = fmt_scalar(other) {
                    out.push_str(&format!("{pad}{name} {s}\n"));
                }
            }
        }
    }
}

pub fn to_kdl(v: &Value) -> String {
    let mut out = String::new();
    if let Value::Object(m) = v {
        write_obj(m, 0, true, &mut out);
    }
    out
}
