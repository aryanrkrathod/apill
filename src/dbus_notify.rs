//! Minimal D-Bus session bus client for `org.freedesktop.Notifications`.
//!
//! Speaks just enough of the D-Bus wire protocol (little-endian v1 + SASL EXTERNAL)
//! to register `org.freedesktop.Notifications` and handle `Notify`, `CloseNotification`,
//! `GetCapabilities`, `GetServerInformation`, plus `NotificationClosed` / `ActionInvoked` signals.
//! Runs on a blocking reader thread so idle CPU and timer wake-ups remain zero.
use crate::sources::Msg;
use smithay_client_toolkit::reexports::calloop::channel::Sender;
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    },
};

#[derive(Clone, Debug, PartialEq)]
pub struct IncomingNotify {
    pub id: u32,
    pub replaces: bool,
    pub app_name: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub urgency: u8,
    pub timeout_ms: i32,
    pub app_icon: String,
    pub image_path: String,
    /// Pixels sent inside the message (`image-data` hint).
    pub image_data: Option<crate::images::Raw>,
}

#[derive(Clone)]
pub struct DbusHandle {
    writer: Arc<Mutex<UnixStream>>,
    serial: Arc<AtomicU32>,
}

impl DbusHandle {
    pub fn emit_closed(&self, id: u32, reason: u32) {
        let ser = self.serial.fetch_add(1, Ordering::Relaxed);
        let mut body = Vec::new();
        put_u32(&mut body, id);
        put_u32(&mut body, reason);
        let pkt = encode_message(
            4, // SIGNAL
            0,
            ser,
            &[
                (1, 'o', "/org/freedesktop/Notifications"),
                (2, 's', "org.freedesktop.Notifications"),
                (3, 's', "NotificationClosed"),
            ],
            None,
            Some("uu"),
            &body,
        );
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(&pkt);
        }
    }

    pub fn emit_action(&self, id: u32, key: &str) {
        let ser = self.serial.fetch_add(1, Ordering::Relaxed);
        let mut body = Vec::new();
        put_u32(&mut body, id);
        put_str(&mut body, key);
        let pkt = encode_message(
            4, // SIGNAL
            0,
            ser,
            &[
                (1, 'o', "/org/freedesktop/Notifications"),
                (2, 's', "org.freedesktop.Notifications"),
                (3, 's', "ActionInvoked"),
            ],
            None,
            Some("us"),
            &body,
        );
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(&pkt);
        }
    }
}

fn session_bus_socket() -> Option<String> {
    let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| {
        let rt = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc::getuid() }));
        format!("unix:path={rt}/bus")
    });
    for part in addr.split(';') {
        if let Some(rest) = part.strip_prefix("unix:") {
            for kv in rest.split(',') {
                if let Some(p) = kv.strip_prefix("path=") {
                    return Some(p.to_string());
                }
            }
        }
    }
    None
}

fn uid_hex() -> String {
    let uid = unsafe { libc::getuid() }.to_string();
    uid.bytes().map(|b| format!("{b:02x}")).collect()
}

/// Start the `org.freedesktop.Notifications` D-Bus daemon thread.
/// Returns `None` if the session bus cannot be reached or another daemon refuses replacement.
pub fn start(tx: Sender<Msg>) -> Option<DbusHandle> {
    let sock_path = session_bus_socket()?;
    let mut stream = UnixStream::connect(&sock_path).ok()?;

    // SASL EXTERNAL handshake
    stream.write_all(b"\0").ok()?;
    let auth = format!("AUTH EXTERNAL {}\r\n", uid_hex());
    stream.write_all(auth.as_bytes()).ok()?;
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    if !line.starts_with("OK ") {
        return None;
    }
    stream.write_all(b"BEGIN\r\n").ok()?;

    let serial = Arc::new(AtomicU32::new(1));
    // Hello()
    let hello_pkt = encode_message(
        1,
        0,
        serial.fetch_add(1, Ordering::Relaxed),
        &[
            (1, 'o', "/org/freedesktop/DBus"),
            (2, 's', "org.freedesktop.DBus"),
            (3, 's', "Hello"),
            (6, 's', "org.freedesktop.DBus"),
        ],
        None,
        None,
        &[],
    );
    stream.write_all(&hello_pkt).ok()?;
    let _ = read_message(&mut reader)?;

    // RequestName("org.freedesktop.Notifications", ALLOW_REPLACEMENT | REPLACE_EXISTING | DO_NOT_QUEUE = 7)
    let mut rn_body = Vec::new();
    put_str(&mut rn_body, "org.freedesktop.Notifications");
    put_u32(&mut rn_body, 7);
    let rn_pkt = encode_message(
        1,
        0,
        serial.fetch_add(1, Ordering::Relaxed),
        &[
            (1, 'o', "/org/freedesktop/DBus"),
            (2, 's', "org.freedesktop.DBus"),
            (3, 's', "RequestName"),
            (6, 's', "org.freedesktop.DBus"),
        ],
        None,
        Some("su"),
        &rn_body,
    );
    stream.write_all(&rn_pkt).ok()?;
    let rn_reply = read_message(&mut reader)?;
    if rn_reply.msg_type == 2 {
        let mut r = Reader::new(&rn_reply.body, rn_reply.le);
        let code = r.u32().unwrap_or(0);
        // 1 = PRIMARY_OWNER, 4 = ALREADY_OWNER
        if code != 1 && code != 4 {
            eprintln!("[apill] D-Bus RequestName(org.freedesktop.Notifications) returned {code}");
            return None;
        }
    }

    let writer = Arc::new(Mutex::new(stream));
    let handle = DbusHandle {
        writer: writer.clone(),
        serial: serial.clone(),
    };

    std::thread::spawn(move || {
        let mut next_id: u32 = 1;
        while let Some(msg) = read_message(&mut reader) {
            if msg.msg_type != 1 {
                continue;
            }
            if msg.interface.as_deref() == Some("org.freedesktop.DBus.Peer") && msg.member.as_deref() == Some("Ping") {
                if msg.flags & 1 == 0 {
                    let ser = serial.fetch_add(1, Ordering::Relaxed);
                    let pkt = encode_reply(ser, msg.serial, msg.sender.as_deref(), None, &[]);
                    if let Ok(mut w) = writer.lock() {
                        let _ = w.write_all(&pkt);
                    }
                }
                continue;
            }
            if msg.interface.as_deref() != Some("org.freedesktop.Notifications") && msg.path.as_deref() != Some("/org/freedesktop/Notifications") {
                continue;
            }
            let reply_pkt = handle_call(&msg, &mut next_id, &serial, &tx);
            if msg.flags & 1 == 0 {
                if let Ok(mut w) = writer.lock() {
                    let _ = w.write_all(&reply_pkt);
                }
            }
        }
    });

    Some(handle)
}

fn handle_call(msg: &WireMsg, next_id: &mut u32, serial: &AtomicU32, tx: &Sender<Msg>) -> Vec<u8> {
    let ser = serial.fetch_add(1, Ordering::Relaxed);
    let dest = msg.sender.as_deref();
    match msg.member.as_deref() {
        Some("GetCapabilities") => {
            let mut body = Vec::new();
            put_str_array(&mut body, &["body", "body-markup", "actions", "persistence", "icon-static"]);
            encode_reply(ser, msg.serial, dest, Some("as"), &body)
        }
        Some("GetServerInformation") => {
            let mut body = Vec::new();
            put_str(&mut body, "apill");
            put_str(&mut body, "apill");
            put_str(&mut body, env!("CARGO_PKG_VERSION"));
            put_str(&mut body, "1.2");
            encode_reply(ser, msg.serial, dest, Some("ssss"), &body)
        }
        Some("Notify") => {
            if let Some(mut inc) = parse_notify_body(&msg.body, msg.le) {
                let id = if inc.replaces {
                    inc.id
                } else {
                    let id = *next_id;
                    *next_id = next_id.wrapping_add(1).max(1);
                    id
                };
                inc.id = id;
                let _ = tx.send(Msg::Notify(inc));
                let mut body = Vec::new();
                put_u32(&mut body, id);
                encode_reply(ser, msg.serial, dest, Some("u"), &body)
            } else {
                encode_error(ser, msg.serial, dest, "org.freedesktop.DBus.Error.InvalidArgs", "invalid Notify arguments")
            }
        }
        Some("CloseNotification") => {
            let mut r = Reader::new(&msg.body, msg.le);
            if let Some(id) = r.u32() {
                let _ = tx.send(Msg::CloseNotify(id));
                encode_reply(ser, msg.serial, dest, None, &[])
            } else {
                encode_error(ser, msg.serial, dest, "org.freedesktop.DBus.Error.InvalidArgs", "expected u32 id")
            }
        }
        Some(other) => encode_error(
            ser,
            msg.serial,
            dest,
            "org.freedesktop.DBus.Error.UnknownMethod",
            &format!("unknown method {other}"),
        ),
        None => encode_error(ser, msg.serial, dest, "org.freedesktop.DBus.Error.UnknownMethod", "missing member"),
    }
}

// --------------------------------------------------------------- D-Bus wire codec
struct WireMsg {
    le: bool,
    msg_type: u8,
    flags: u8,
    serial: u32,
    path: Option<String>,
    interface: Option<String>,
    member: Option<String>,
    sender: Option<String>,
    body: Vec<u8>,
}

fn pad(buf: &mut Vec<u8>, align: usize) {
    let rem = buf.len() % align;
    if rem != 0 {
        buf.resize(buf.len() + (align - rem), 0);
    }
}

fn put_u32(buf: &mut Vec<u8>, v: u32) {
    pad(buf, 4);
    buf.extend_from_slice(&v.to_le_bytes());
}

fn put_str(buf: &mut Vec<u8>, s: &str) {
    put_u32(buf, s.len() as u32);
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn put_sig(buf: &mut Vec<u8>, s: &str) {
    buf.push(s.len() as u8);
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn put_str_array(buf: &mut Vec<u8>, items: &[&str]) {
    pad(buf, 4);
    let len_pos = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let start = buf.len();
    for s in items {
        put_str(buf, s);
    }
    let arr_len = (buf.len() - start) as u32;
    buf[len_pos..len_pos + 4].copy_from_slice(&arr_len.to_le_bytes());
}

fn encode_message(
    msg_type: u8,
    flags: u8,
    serial: u32,
    str_fields: &[(u8, char, &str)],
    reply_serial: Option<u32>,
    body_sig: Option<&str>,
    body: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + body.len());
    out.push(b'l');
    out.push(msg_type);
    out.push(flags);
    out.push(1); // version
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());

    let len_pos = out.len();
    out.extend_from_slice(&0u32.to_le_bytes());
    let arr_start = out.len();

    for &(code, sig, val) in str_fields {
        pad(&mut out, 8);
        out.push(code);
        let mut s = [0u8; 2];
        let s_str = sig.encode_utf8(&mut s);
        put_sig(&mut out, s_str);
        put_str(&mut out, val);
    }
    if let Some(rs) = reply_serial {
        pad(&mut out, 8);
        out.push(5); // REPLY_SERIAL
        put_sig(&mut out, "u");
        put_u32(&mut out, rs);
    }
    if let Some(bs) = body_sig {
        pad(&mut out, 8);
        out.push(8); // SIGNATURE
        put_sig(&mut out, "g");
        put_sig(&mut out, bs);
    }

    let arr_len = (out.len() - arr_start) as u32;
    out[len_pos..len_pos + 4].copy_from_slice(&arr_len.to_le_bytes());
    pad(&mut out, 8);
    out.extend_from_slice(body);
    out
}

fn encode_reply(serial: u32, reply_serial: u32, dest: Option<&str>, sig: Option<&str>, body: &[u8]) -> Vec<u8> {
    let mut fields = Vec::new();
    if let Some(d) = dest {
        fields.push((6, 's', d));
    }
    encode_message(2, 0, serial, &fields, Some(reply_serial), sig, body)
}

fn encode_error(serial: u32, reply_serial: u32, dest: Option<&str>, err_name: &str, msg: &str) -> Vec<u8> {
    let mut fields = vec![(4, 's', err_name)];
    if let Some(d) = dest {
        fields.push((6, 's', d));
    }
    let mut body = Vec::new();
    put_str(&mut body, msg);
    encode_message(3, 0, serial, &fields, Some(reply_serial), Some("s"), &body)
}

fn read_message<R: Read>(r: &mut R) -> Option<WireMsg> {
    let mut hdr = [0u8; 16];
    r.read_exact(&mut hdr).ok()?;
    let le = hdr[0] == b'l';
    let msg_type = hdr[1];
    let flags = hdr[2];
    let body_len = u32_of(&hdr[4..8], le) as usize;
    let serial = u32_of(&hdr[8..12], le);
    let fields_len = u32_of(&hdr[12..16], le) as usize;

    let total_hdr = 16 + fields_len;
    let padded_hdr = (total_hdr + 7) & !7;
    let mut rest_hdr = vec![0u8; padded_hdr - 16];
    r.read_exact(&mut rest_hdr).ok()?;

    let mut body = vec![0u8; body_len];
    if body_len > 0 {
        r.read_exact(&mut body).ok()?;
    }

    let (mut path, mut interface, mut member, mut sender) = (None, None, None, None);
    let mut fr = Reader::new(&rest_hdr[..fields_len], le);
    while fr.pos < fields_len {
        fr.align(8)?;
        if fr.pos >= fields_len {
            break;
        }
        let code = fr.u8()?;
        let sig = fr.sig()?;
        match (code, sig.as_str()) {
            (1, "o") => path = fr.str(),
            (2, "s") => interface = fr.str(),
            (3, "s") => member = fr.str(),
            (7, "s") => sender = fr.str(),
            _ => fr.skip_sig(&sig)?,
        }
    }

    Some(WireMsg {
        le,
        msg_type,
        flags,
        serial,
        path,
        interface,
        member,
        sender,
        body,
    })
}

fn u32_of(b: &[u8], le: bool) -> u32 {
    let arr: [u8; 4] = b.try_into().unwrap();
    if le { u32::from_le_bytes(arr) } else { u32::from_be_bytes(arr) }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    le: bool,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8], le: bool) -> Self {
        Self { buf, pos: 0, le }
    }

    fn align(&mut self, a: usize) -> Option<()> {
        let rem = self.pos % a;
        if rem != 0 {
            let next = self.pos + (a - rem);
            if next > self.buf.len() {
                return None;
            }
            self.pos = next;
        }
        Some(())
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        if end > self.buf.len() {
            return None;
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Some(s)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.align(2)?;
        let b: [u8; 2] = self.take(2)?.try_into().ok()?;
        Some(if self.le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    }

    fn u32(&mut self) -> Option<u32> {
        self.align(4)?;
        let b = self.take(4)?;
        Some(u32_of(b, self.le))
    }

    fn i32(&mut self) -> Option<i32> {
        Some(self.u32()? as i32)
    }

    fn u64(&mut self) -> Option<u64> {
        self.align(8)?;
        let b: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(if self.le { u64::from_le_bytes(b) } else { u64::from_be_bytes(b) })
    }

    fn str(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        let _nul = self.u8()?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    fn sig(&mut self) -> Option<String> {
        let len = self.u8()? as usize;
        let bytes = self.take(len)?;
        let _nul = self.u8()?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    fn str_array(&mut self) -> Option<Vec<String>> {
        let byte_len = self.u32()? as usize;
        self.align(4)?;
        let end = self.pos.checked_add(byte_len)?;
        if end > self.buf.len() {
            return None;
        }
        let mut out = Vec::new();
        while self.pos < end {
            out.push(self.str()?);
        }
        Some(out)
    }

    fn skip_sig(&mut self, sig: &str) -> Option<()> {
        let bytes = sig.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            i += self.skip_one(&bytes[i..])?;
        }
        Some(())
    }

    fn skip_one(&mut self, sig: &[u8]) -> Option<usize> {
        match *sig.first()? {
            b'y' => {
                self.u8()?;
                Some(1)
            }
            b'b' | b'u' | b'i' | b'h' => {
                self.u32()?;
                Some(1)
            }
            b'n' | b'q' => {
                self.u16()?;
                Some(1)
            }
            b'x' | b't' | b'd' => {
                self.u64()?;
                Some(1)
            }
            b's' | b'o' => {
                self.str()?;
                Some(1)
            }
            b'g' => {
                self.sig()?;
                Some(1)
            }
            b'v' => {
                let inner = self.sig()?;
                self.skip_sig(&inner)?;
                Some(1)
            }
            b'a' => {
                let elem = &sig[1..];
                let elem_len = complete_type_len(elem)?;
                let byte_len = self.u32()? as usize;
                let align = type_align(elem[0]);
                if byte_len == 0 {
                    // even an empty array aligns to its element's alignment
                    let _ = self.align(align);
                    return Some(1 + elem_len);
                }
                self.align(align)?;
                let end = self.pos.checked_add(byte_len)?;
                if end > self.buf.len() {
                    return None;
                }
                self.pos = end;
                Some(1 + elem_len)
            }
            b'(' => {
                let len = complete_type_len(sig)?;
                self.align(8)?;
                let inner = std::str::from_utf8(&sig[1..len - 1]).ok()?;
                self.skip_sig(inner)?;
                Some(len)
            }
            b'{' => {
                let len = complete_type_len(sig)?;
                self.align(8)?;
                let inner = std::str::from_utf8(&sig[1..len - 1]).ok()?;
                self.skip_sig(inner)?;
                Some(len)
            }
            _ => None,
        }
    }
}

fn type_align(c: u8) -> usize {
    match c {
        b'y' | b'g' => 1,
        b'n' | b'q' => 2,
        b'b' | b'u' | b'i' | b'h' | b's' | b'o' | b'a' => 4,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 1,
    }
}

fn complete_type_len(sig: &[u8]) -> Option<usize> {
    match *sig.first()? {
        b'a' => Some(1 + complete_type_len(&sig[1..])?),
        b'(' => {
            let mut d = 1;
            let mut i = 1;
            while i < sig.len() && d > 0 {
                if sig[i] == b'(' {
                    d += 1;
                } else if sig[i] == b')' {
                    d -= 1;
                }
                i += 1;
            }
            (d == 0).then_some(i)
        }
        b'{' => {
            let mut d = 1;
            let mut i = 1;
            while i < sig.len() && d > 0 {
                if sig[i] == b'{' {
                    d += 1;
                } else if sig[i] == b'}' {
                    d -= 1;
                }
                i += 1;
            }
            (d == 0).then_some(i)
        }
        _ => Some(1),
    }
}

fn parse_notify_body(body: &[u8], le: bool) -> Option<IncomingNotify> {
    let mut r = Reader::new(body, le);
    let app_name = r.str()?;
    let replaces_id = r.u32()?;
    let app_icon = r.str()?;
    let mut image_path = String::new();
    let mut image_data = None;
    let mut data_rank = 0;
    let summary = r.str()?;
    let body_text = r.str()?;
    let raw_actions = r.str_array()?;
    let actions: Vec<(String, String)> = raw_actions
        .chunks_exact(2)
        .map(|c| (c[0].clone(), c[1].clone()))
        .collect();

    let mut urgency = 1u8;
    let hints_len = r.u32()? as usize;
    r.align(8)?;
    let hints_end = r.pos.checked_add(hints_len)?;
    if hints_end > r.buf.len() {
        return None;
    }
    while r.pos < hints_end {
        r.align(8)?;
        if r.pos >= hints_end {
            break;
        }
        let k = r.str()?;
        let vsig = r.sig()?;
        if k == "urgency" && vsig == "y" {
            urgency = r.u8()?;
        } else if (k == "image-path" || k == "image_path") && vsig == "s" {
            image_path = r.str()?;
        } else if matches!(k.as_str(), "image-data" | "image_data" | "icon_data") && vsig == "(iiibiiay)" {
            // the current spelling wins over the deprecated ones
            let rank = if k == "icon_data" { 1 } else { 2 };
            r.align(8)?;
            let (w, h, stride) = (r.i32()?, r.i32()?, r.i32()?);
            let _has_alpha = r.u32()?;
            let (bits, channels) = (r.i32()?, r.i32()?);
            let len = r.u32()? as usize;
            let end = r.pos.checked_add(len).filter(|&e| e <= r.buf.len())?;
            if rank > data_rank {
                if let Some(raw) = crate::images::Raw::new(w, h, stride, bits, channels, &r.buf[r.pos..end]) {
                    image_data = Some(raw);
                    data_rank = rank;
                }
            }
            r.pos = end;
        } else {
            r.skip_sig(&vsig)?;
        }
    }
    let timeout_ms = r.i32()?;

    Some(IncomingNotify {
        id: replaces_id,
        replaces: replaces_id > 0,
        app_name,
        summary,
        body: body_text,
        actions,
        urgency,
        timeout_ms,
        app_icon,
        image_path,
        image_data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_notify_message() {
        let mut body = Vec::new();
        put_str(&mut body, "notify-send");
        put_u32(&mut body, 0);
        put_str(&mut body, "dialog-information");
        put_str(&mut body, "Build finished");
        put_str(&mut body, "All 14 tests passed");
        put_str_array(&mut body, &["default", "Open", "dismiss", "Dismiss"]);

        // a{sv} with urgency = 2 (critical)
        pad(&mut body, 4);
        let lp = body.len();
        body.extend_from_slice(&0u32.to_le_bytes());
        pad(&mut body, 8);
        let hs = body.len();
        put_str(&mut body, "urgency");
        put_sig(&mut body, "y");
        body.push(2);
        let hl = (body.len() - hs) as u32;
        body[lp..lp + 4].copy_from_slice(&hl.to_le_bytes());

        pad(&mut body, 4);
        body.extend_from_slice(&5000i32.to_le_bytes());

        let pkt = encode_message(
            1,
            0,
            42,
            &[
                (1, 'o', "/org/freedesktop/Notifications"),
                (2, 's', "org.freedesktop.Notifications"),
                (3, 's', "Notify"),
                (7, 's', ":1.99"),
            ],
            None,
            Some("susssasa{sv}i"),
            &body,
        );

        let mut cursor = std::io::Cursor::new(pkt);
        let msg = read_message(&mut cursor).unwrap();
        assert_eq!(msg.serial, 42);
        assert_eq!(msg.member.as_deref(), Some("Notify"));
        let inc = parse_notify_body(&msg.body, msg.le).unwrap();
        assert_eq!(inc.app_name, "notify-send");
        assert_eq!(inc.summary, "Build finished");
        assert_eq!(inc.body, "All 14 tests passed");
        assert_eq!(inc.actions, vec![("default".into(), "Open".into()), ("dismiss".into(), "Dismiss".into())]);
        assert_eq!(inc.urgency, 2);
        assert_eq!(inc.timeout_ms, 5000);
    }
}
