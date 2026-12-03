//! The desktop's file picker, through the XDG desktop portal (`org.freedesktop.portal.
//! FileChooser`), as Omarchy's own apps open it. Just enough D-Bus to make one call and
//! wait for its answer, so Omasim needs no D-Bus library. (`busctl` or `gdbus` can't do
//! it: the portal sends its answer only to the connection that asked, and cancels the
//! request when that connection goes away.)

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;

/// The MIME types the picker offers.
pub const IMAGE_TYPES: &[&str] = &[
    "image/png", "image/apng", "image/jpeg", "image/gif", "image/webp", "image/svg+xml", "image/bmp",
    "image/vnd.microsoft.icon", "image/x-icon", "image/x-tga", "image/tiff", "image/qoi",
    "image/x-portable-anymap", "image/x-portable-bitmap", "image/x-portable-graymap",
    "image/x-portable-pixmap", "video/mp4", "video/quicktime", "video/webm", "video/x-matroska",
    "video/x-msvideo",
];

/// Asks for one picture or GIF. `None` when the user cancels.
pub fn pick_image(title: &str) -> Result<Option<String>, String> {
    let mut bus = Bus::connect()?;
    let token = format!("omasim{}", std::process::id());
    // Where the answer will come from (the portal's documented request path).
    let me = bus.unique.trim_start_matches(':').replace('.', "_");
    let expect = format!("/org/freedesktop/portal/desktop/request/{}/{}", me, token);
    bus.call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "AddMatch",
        "s",
        |w| w.string(&format!(
            "type='signal',interface='org.freedesktop.portal.Request',member='Response',path='{}'",
            expect
        )),
    )?;

    let pictures = std::env::var_os("HOME")
        .map(|h| std::path::PathBuf::from(h).join("Pictures"))
        .filter(|p| p.is_dir());
    let reply = bus.call(
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
        "OpenFile",
        "ssa{sv}",
        |w| {
            w.string("");
            w.string(title);
            w.array(8, |w| {
                w.dict_entry("handle_token", "s", |w| w.string(&token));
                w.dict_entry("modal", "b", |w| w.u32(1));
                w.dict_entry("filters", "a(sa(us))", |w| {
                    w.array(8, |w| {
                        w.align(8);
                        w.string("Pictures, GIFs and videos");
                        w.array(8, |w| {
                            for t in IMAGE_TYPES {
                                w.align(8);
                                w.u32(1); // a MIME type, not a glob
                                w.string(t);
                            }
                        });
                    })
                });
                if let Some(p) = &pictures {
                    use std::os::unix::ffi::OsStrExt;
                    let mut bytes = p.as_os_str().as_bytes().to_vec();
                    bytes.push(0);
                    w.dict_entry("current_folder", "ay", |w| w.bytes(&bytes));
                }
            })
        },
    )?;
    // Older portals answer on a path of their own choosing, which the reply gives.
    let handle = match reply.first() {
        Some(V::S(s)) => s.clone(),
        _ => expect.clone(),
    };
    loop {
        let m = bus.read()?;
        if m.kind == SIGNAL
            && m.member.as_deref() == Some("Response")
            && m.path.as_deref().is_some_and(|p| p == expect || p == handle)
        {
            let [V::U(code), V::A(results)] = &m.body[..] else {
                return Err("the file picker answered strangely".into());
            };
            if *code != 0 {
                return Ok(None);
            }
            for e in results {
                if let V::St(kv) = e
                    && let [V::S(k), V::Var(v)] = &kv[..]
                    && k == "uris"
                    && let V::A(uris) = &**v
                    && let Some(V::S(uri)) = uris.first()
                {
                    let path = uri.strip_prefix("file://").ok_or_else(|| {
                        format!("the file picker gave {}, which isn't a local file", uri)
                    })?;
                    return crate::percent_decode(path)
                        .map(Some)
                        .ok_or_else(|| format!("couldn't read the file picker's {}", uri));
                }
            }
            return Ok(None);
        }
    }
}

const CALL: u8 = 1;
const RETURN: u8 = 2;
const SIGNAL: u8 = 4;

/// A D-Bus value, as far as Omasim reads them: numbers, strings (and object paths and
/// signatures), arrays, structs and dict entries, and variants.
#[derive(Debug, Clone, PartialEq)]
enum V {
    U(u64),
    I(i64),
    F(f64),
    S(String),
    A(Vec<V>),
    St(Vec<V>),
    Var(Box<V>),
}

struct Message {
    kind: u8,
    reply_to: Option<u32>,
    path: Option<String>,
    member: Option<String>,
    error: Option<String>,
    body: Vec<V>,
}

struct Bus {
    stream: BufReader<UnixStream>,
    serial: u32,
    unique: String,
}

impl Bus {
    fn connect() -> Result<Bus, String> {
        let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        let stream = open(addr.as_deref())?;
        let mut stream = BufReader::new(stream);
        // EXTERNAL authentication: the kernel vouches for our user id.
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata("/proc/self").map_err(|e| e.to_string())?.uid();
        let hex: String = uid.to_string().bytes().map(|b| format!("{:02x}", b)).collect();
        let s = stream.get_mut();
        s.write_all(format!("\0AUTH EXTERNAL {}\r\n", hex).as_bytes())
            .map_err(|e| format!("session bus: {}", e))?;
        let mut line = String::new();
        stream.read_line(&mut line).map_err(|e| format!("session bus: {}", e))?;
        if !line.starts_with("OK ") {
            return Err(format!("the session bus refused Omasim ({})", line.trim()));
        }
        stream.get_mut().write_all(b"BEGIN\r\n").map_err(|e| e.to_string())?;
        let mut bus = Bus { stream, serial: 0, unique: String::new() };
        let r = bus.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", "", |_| {})?;
        match r.first() {
            Some(V::S(name)) => bus.unique = name.clone(),
            _ => return Err("the session bus didn't say who Omasim is".into()),
        }
        Ok(bus)
    }

    /// Calls a method and waits for its reply (other messages meanwhile are dropped).
    fn call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        body: impl FnOnce(&mut W),
    ) -> Result<Vec<V>, String> {
        self.serial += 1;
        let serial = self.serial;
        let msg = encode(serial, dest, path, iface, member, sig, body);
        self.stream.get_mut().write_all(&msg).map_err(|e| format!("session bus: {}", e))?;
        loop {
            let m = self.read()?;
            if m.reply_to == Some(serial) {
                return match m.kind {
                    RETURN => Ok(m.body),
                    // An error reply.
                    _ => Err(format!(
                        "{}: {}",
                        m.error.unwrap_or_else(|| "error".into()),
                        match m.body.first() {
                            Some(V::S(s)) => s.clone(),
                            _ => String::new(),
                        }
                    )),
                };
            }
        }
    }

    fn read(&mut self) -> Result<Message, String> {
        let mut head = [0u8; 16];
        self.stream.read_exact(&mut head).map_err(|e| format!("session bus: {}", e))?;
        let be = match head[0] {
            b'l' => false,
            b'B' => true,
            _ => return Err("the session bus sent something unreadable".into()),
        };
        let u = |b: &[u8]| {
            let a = [b[0], b[1], b[2], b[3]];
            if be { u32::from_be_bytes(a) } else { u32::from_le_bytes(a) }
        };
        let (body_len, fields_len) = (u(&head[4..8]) as usize, u(&head[12..16]) as usize);
        let total = (16 + fields_len).div_ceil(8) * 8 + body_len;
        if total > 64 << 20 {
            return Err("the session bus sent too much".into());
        }
        let mut msg = head.to_vec();
        msg.resize(total, 0);
        self.stream.read_exact(&mut msg[16..]).map_err(|e| format!("session bus: {}", e))?;
        decode(&msg)
    }
}

fn open(addr: Option<&str>) -> Result<UnixStream, String> {
    let mut tried = vec![];
    for a in addr.unwrap_or("").split(';').filter(|a| a.starts_with("unix:")) {
        for kv in a[5..].split(',') {
            let r = if let Some(p) = kv.strip_prefix("path=") {
                UnixStream::connect(crate::percent_decode(p).unwrap_or_default())
            } else if let Some(n) = kv.strip_prefix("abstract=") {
                use std::os::linux::net::SocketAddrExt;
                std::os::unix::net::SocketAddr::from_abstract_name(n.as_bytes())
                    .and_then(|s| UnixStream::connect_addr(&s))
            } else {
                continue;
            };
            match r {
                Ok(s) => return Ok(s),
                Err(e) => tried.push(e.to_string()),
            }
        }
    }
    // The usual place, when the variable isn't set.
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR")
        && let Ok(s) = UnixStream::connect(std::path::Path::new(&d).join("bus"))
    {
        return Ok(s);
    }
    Err(format!("couldn't reach the session bus{}", if tried.is_empty() { String::new() } else { format!(" ({})", tried.join(", ")) }))
}

/// Writes a message body or header, aligned from the start of the message.
struct W {
    buf: Vec<u8>,
}

impl W {
    fn align(&mut self, n: usize) {
        while !self.buf.len().is_multiple_of(n) {
            self.buf.push(0);
        }
    }
    fn u32(&mut self, v: u32) {
        self.align(4);
        self.buf.extend(v.to_le_bytes());
    }
    fn string(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend(s.as_bytes());
        self.buf.push(0);
    }
    fn signature(&mut self, s: &str) {
        self.buf.push(s.len() as u8);
        self.buf.extend(s.as_bytes());
        self.buf.push(0);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.buf.extend(b);
    }
    /// An array whose elements align to `elem_align`; `f` writes them.
    fn array(&mut self, elem_align: usize, f: impl FnOnce(&mut W)) {
        self.u32(0);
        let len_at = self.buf.len() - 4;
        self.align(elem_align);
        let start = self.buf.len();
        f(self);
        let n = (self.buf.len() - start) as u32;
        self.buf[len_at..len_at + 4].copy_from_slice(&n.to_le_bytes());
    }
    /// One `{sv}` entry of an `a{sv}`.
    fn dict_entry(&mut self, key: &str, sig: &str, value: impl FnOnce(&mut W)) {
        self.align(8);
        self.string(key);
        self.signature(sig);
        value(self);
    }
}

fn encode(
    serial: u32,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
    sig: &str,
    body: impl FnOnce(&mut W),
) -> Vec<u8> {
    // The body first, from an 8-aligned start, as it will sit in the message.
    let mut b = W { buf: vec![] };
    body(&mut b);
    let mut w = W { buf: vec![b'l', CALL, 0, 1] };
    w.u32(b.buf.len() as u32);
    w.u32(serial);
    w.array(8, |w| {
        let mut field = |code: u8, s: &str, t: &str| {
            w.align(8);
            w.buf.push(code);
            w.signature(t);
            if t == "g" { w.signature(s) } else { w.string(s) }
        };
        field(1, path, "o");
        field(2, iface, "s");
        field(3, member, "s");
        field(6, dest, "s");
        if !sig.is_empty() {
            field(8, sig, "g");
        }
    });
    w.align(8);
    w.buf.extend(b.buf);
    w.buf
}

/// Reads values, aligned from the start of the message.
struct R<'a> {
    m: &'a [u8],
    at: usize,
    be: bool,
}

impl R<'_> {
    fn align(&mut self, n: usize) {
        self.at = self.at.div_ceil(n) * n;
    }
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let s = self.m.get(self.at..self.at + n).ok_or("the session bus sent a short message")?;
        self.at += n;
        Ok(s)
    }
    fn uint(&mut self, n: usize) -> Result<u64, String> {
        self.align(n);
        let be = self.be;
        let b = self.take(n)?;
        let mut v = 0u64;
        for k in 0..n {
            let byte = if be { b[k] } else { b[n - 1 - k] };
            v = (v << 8) | byte as u64;
        }
        Ok(v)
    }
    fn str_of(&mut self, len: usize) -> Result<String, String> {
        let s = String::from_utf8(self.take(len)?.to_vec()).map_err(|_| "bad text from the session bus")?;
        self.take(1)?;
        Ok(s)
    }
    /// One value of the complete type at the start of `sig`.
    fn value(&mut self, sig: &[u8], depth: u32) -> Result<V, String> {
        if depth > 32 {
            return Err("the session bus sent something too deep".into());
        }
        let t = *sig.first().ok_or("an empty type from the session bus")?;
        Ok(match t {
            b'y' => V::U(self.uint(1)?),
            b'b' | b'u' | b'h' => V::U(self.uint(4)?),
            b'q' => V::U(self.uint(2)?),
            b't' => V::U(self.uint(8)?),
            b'n' => V::I(self.uint(2)? as u16 as i16 as i64),
            b'i' => V::I(self.uint(4)? as u32 as i32 as i64),
            b'x' => V::I(self.uint(8)? as i64),
            b'd' => V::F(f64::from_bits(self.uint(8)?)),
            b's' | b'o' => {
                let n = self.uint(4)? as usize;
                V::S(self.str_of(n)?)
            }
            b'g' => {
                let n = self.take(1)?[0] as usize;
                V::S(self.str_of(n)?)
            }
            b'v' => {
                let n = self.take(1)?[0] as usize;
                let s = self.str_of(n)?;
                V::Var(Box::new(self.value(s.as_bytes(), depth + 1)?))
            }
            b'a' => {
                let elem = &sig[1..complete(sig, 0)?];
                let n = self.uint(4)? as usize;
                self.align(alignment(elem[0]));
                let end = self.at + n;
                if end > self.m.len() {
                    return Err("the session bus sent a short array".into());
                }
                let mut items = vec![];
                while self.at < end {
                    // An element that reads nothing (a malformed `a()`) would never end it.
                    let before = self.at;
                    items.push(self.value(elem, depth + 1)?);
                    if self.at == before {
                        return Err("the session bus sent an array of nothing".into());
                    }
                }
                V::A(items)
            }
            b'(' | b'{' => {
                self.align(8);
                let end = complete(sig, 0)? - 1;
                let mut k = 1;
                let mut items = vec![];
                while k < end {
                    let e = complete(sig, k)?;
                    items.push(self.value(&sig[k..e], depth + 1)?);
                    k = e;
                }
                V::St(items)
            }
            _ => return Err(format!("the session bus sent an unknown type {}", t as char)),
        })
    }
}

fn alignment(t: u8) -> usize {
    match t {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 4,
    }
}

/// Where the complete type starting at `sig[i]` ends.
fn complete(sig: &[u8], i: usize) -> Result<usize, String> {
    match sig.get(i) {
        Some(b'a') => complete(sig, i + 1),
        Some(&open @ (b'(' | b'{')) => {
            let close = if open == b'(' { b')' } else { b'}' };
            let mut k = i + 1;
            while sig.get(k).ok_or("a broken type from the session bus")? != &close {
                k = complete(sig, k)?;
            }
            Ok(k + 1)
        }
        Some(_) => Ok(i + 1),
        None => Err("a broken type from the session bus".into()),
    }
}

fn decode(m: &[u8]) -> Result<Message, String> {
    let mut r = R { m, at: 12, be: m[0] == b'B' };
    let fields = r.value(b"a(yv)", 0)?;
    let mut msg = Message { kind: m[1], reply_to: None, path: None, member: None, error: None, body: vec![] };
    let mut sig = String::new();
    if let V::A(fields) = fields {
        for f in fields {
            if let V::St(f) = f
                && let [V::U(code), V::Var(v)] = &f[..]
            {
                match (code, &**v) {
                    (1, V::S(s)) => msg.path = Some(s.clone()),
                    (3, V::S(s)) => msg.member = Some(s.clone()),
                    (4, V::S(s)) => msg.error = Some(s.clone()),
                    (5, V::U(n)) => msg.reply_to = Some(*n as u32),
                    (8, V::S(s)) => sig = s.clone(),
                    _ => {}
                }
            }
        }
    }
    r.align(8);
    let sig = sig.as_bytes();
    // D-Bus caps a signature at 255 bytes; a longer one (sent as a string) could nest
    // deep enough to exhaust the stack in `complete`.
    if sig.len() > 255 {
        return Err("the session bus sent a type too long".into());
    }
    let mut k = 0;
    while k < sig.len() {
        let e = complete(sig, k)?;
        msg.body.push(r.value(&sig[k..e], 0)?);
        k = e;
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_encode_and_read_back() {
        // A method call is read back by the same reader the replies go through.
        let m = encode(7, "org.example", "/a/b", "org.example.I", "Do", "sa{sv}u", |w| {
            w.string("hi");
            w.array(8, |w| {
                w.dict_entry("token", "s", |w| w.string("t1"));
                w.dict_entry("flag", "b", |w| w.u32(1));
                w.dict_entry("list", "a(sa(us))", |w| {
                    w.array(8, |w| {
                        w.align(8);
                        w.string("F");
                        w.array(8, |w| {
                            w.align(8);
                            w.u32(1);
                            w.string("image/png");
                        });
                    })
                });
                w.dict_entry("dir", "ay", |w| w.bytes(b"/x\0"));
            });
            w.u32(42);
        });
        let d = decode(&m).unwrap();
        assert_eq!(d.kind, CALL);
        assert_eq!(d.path.as_deref(), Some("/a/b"));
        assert_eq!(d.member.as_deref(), Some("Do"));
        assert_eq!(d.body[0], V::S("hi".into()));
        assert_eq!(d.body[2], V::U(42));
        let V::A(dict) = &d.body[1] else { panic!() };
        assert_eq!(dict.len(), 4);
        assert_eq!(dict[0], V::St(vec![V::S("token".into()), V::Var(Box::new(V::S("t1".into())))]));
        assert_eq!(
            dict[2],
            V::St(vec![
                V::S("list".into()),
                V::Var(Box::new(V::A(vec![V::St(vec![
                    V::S("F".into()),
                    V::A(vec![V::St(vec![V::U(1), V::S("image/png".into())])])
                ])])))
            ])
        );
        assert_eq!(dict[3], V::St(vec![V::S("dir".into()), V::Var(Box::new(V::A(vec![V::U(b'/' as u64), V::U(b'x' as u64), V::U(0)])))]));
        // Its length is what the header says.
        let body_len = u32::from_le_bytes([m[4], m[5], m[6], m[7]]) as usize;
        let fields = u32::from_le_bytes([m[12], m[13], m[14], m[15]]) as usize;
        assert_eq!(m.len(), (16 + fields).div_ceil(8) * 8 + body_len);
    }

    /// On a desktop with a session bus: Omasim's own client signs in and makes a call
    /// (one that changes nothing). Skipped without a bus.
    #[test]
    fn talks_to_the_session_bus() {
        let Ok(mut bus) = Bus::connect() else { return };
        assert!(bus.unique.starts_with(':'), "{}", bus.unique);
        let id = bus.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetId", "", |_| {}).unwrap();
        let [V::S(id)] = &id[..] else { panic!("{:?}", id) };
        assert_eq!(id.len(), 32);
        // A method that doesn't exist comes back as an error, not a hang.
        let e = bus.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NoSuchMethod", "", |_| {}).unwrap_err();
        assert!(e.contains("UnknownMethod"), "{}", e);
        // And the portal's file chooser is there to ask (its version property).
        let v = bus
            .call("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.DBus.Properties", "Get", "ss", |w| {
                w.string("org.freedesktop.portal.FileChooser");
                w.string("version");
            })
            .unwrap();
        assert!(matches!(&v[..], [V::Var(b)] if matches!(**b, V::U(n) if n >= 1)), "{:?}", v);
    }

    #[test]
    fn broken_messages_are_errors_not_crashes() {
        let m = encode(1, "d", "/p", "i", "m", "s", |w| w.string("hello"));
        for cut in [20, m.len() - 3] {
            let mut short = m.clone();
            short.truncate(cut);
            let _ = decode(&short);
        }
        assert!(complete(b"a(s", 0).is_err());
        assert!(complete(b"", 0).is_err());
        let mut r = R { m: &[0u8; 8], at: 0, be: false };
        assert!(r.value(b"s", 0).is_ok() && r.value(b"a{sv}", 0).is_err());
    }

    /// A message whose header fields are written by `fields`, then `body` 8-aligned.
    fn hostile(fields: impl FnOnce(&mut W), body: &[u8]) -> Vec<u8> {
        let mut w = W { buf: vec![b'l', SIGNAL, 0, 1] };
        w.u32(body.len() as u32);
        w.u32(1);
        w.array(8, fields);
        w.align(8);
        w.buf.extend(body);
        w.buf
    }

    #[test]
    fn hostile_replies_end_in_an_error() {
        // An array of empty structs used to loop for ever.
        let m = hostile(|w| { w.align(8); w.buf.push(8); w.signature("g"); w.signature("a()"); }, &[16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(decode(&m).is_err());
        // A megabyte-long signature sent as a string used to overflow the stack.
        for sig in ["(".repeat(1 << 20), "a".repeat(1 << 20) + "y"] {
            let m = hostile(|w| { w.align(8); w.buf.push(8); w.signature("s"); w.string(&sig); }, &[0; 8]);
            assert!(decode(&m).is_err());
        }
    }
}
