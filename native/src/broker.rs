//! The broker: what the daemon may do outside its sandbox, and nothing more.
//!
//! The daemon reads what themes bring (formation code, pictures, settings), so it confines
//! itself before it reads any (`paths::confine_daemon`): it can no longer connect to
//! Hyprland's request socket, the Omarchy shell's or the session bus, each of which can
//! start programs, nor write a theme's files, some of which are code other programs run
//! (a theme's hyprland.lua, neovim.lua). What it needs of them it asks this broker for: a
//! second `omasim` process, started by the daemon just before that, on a socket in the
//! daemon's private runtime folder that only the daemon itself may use. Each request is
//! one of a few kinds, checked here, and the broker writes the Lua and the shell call
//! itself: border colours, the blur, the rule that lifts Omasim's layers over the lock,
//! Hyprland's read-only queries, the lock screen's calls, whether media is playing, owe's
//! status, the background, and files in a theme's live/ and backgrounds/ folders only.
//! So a flaw that took over the daemon can recolour borders, but not run a program or
//! plant code outside the sandbox.
//!
//! Without a broker (tests, and the commands other than `omasim daemon`), the same calls
//! are made in-process, through the same checks.

use crate::colors::HyprOp;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

static SOCKET: OnceLock<PathBuf> = OnceLock::new();

/// Whether this process (the daemon) goes through the broker.
pub fn active() -> bool {
    SOCKET.get().is_some()
}

/// A request's header (JSON) and body (a file's contents) at most: a formation's frames
/// are the biggest body (export::MAX_FRAMES), Hyprland's window list the biggest answer.
const MAX_HEAD: usize = 8 << 20;
const MAX_BODY: usize = 256 << 20;

fn send(s: &mut UnixStream, head: &[u8], body: &[u8]) -> std::io::Result<()> {
    let too_big = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "too big for the broker");
    if head.len() > MAX_HEAD || body.len() > MAX_BODY {
        return Err(too_big());
    }
    let mut b = Vec::with_capacity(8 + head.len());
    b.extend_from_slice(&(head.len() as u32).to_le_bytes());
    b.extend_from_slice(head);
    b.extend_from_slice(&(body.len() as u32).to_le_bytes());
    s.write_all(&b)?;
    s.write_all(body)
}

fn receive(s: &mut UnixStream) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let bad = |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_string());
    let mut read = |max: usize| -> std::io::Result<Vec<u8>> {
        let mut n = [0u8; 4];
        s.read_exact(&mut n)?;
        let n = u32::from_le_bytes(n) as usize;
        if n > max {
            return Err(bad("too big for the broker"));
        }
        let mut out = Vec::new();
        (&mut *s).take(n as u64).read_to_end(&mut out)?;
        if out.len() != n {
            return Err(bad("cut short"));
        }
        Ok(out)
    };
    let head = read(MAX_HEAD)?;
    let body = read(MAX_BODY)?;
    Ok((head, body))
}

fn call(head: Value, body: &[u8], wait: Duration) -> Result<Value, String> {
    let path = SOCKET.get().ok_or("no broker")?;
    let mut s = UnixStream::connect(path).map_err(|e| format!("the broker: {}", e))?;
    s.set_write_timeout(Some(Duration::from_secs(10))).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(wait)).map_err(|e| e.to_string())?;
    send(&mut s, head.to_string().as_bytes(), body).map_err(|e| format!("the broker: {}", e))?;
    let (h, _) = receive(&mut s).map_err(|e| format!("the broker didn't answer: {}", e))?;
    let v: Value = serde_json::from_slice(&h).map_err(|e| e.to_string())?;
    match v.get("error").and_then(Value::as_str) {
        Some(e) => Err(e.to_string()),
        None => Ok(v.get("value").cloned().unwrap_or(Value::Null)),
    }
}

/// Hyprland calls give up after 2 s (colors::request), each of a few tries.
const QUICK: Duration = Duration::from_secs(10);
/// File writes: a formation's frames, to a slow disk.
const SLOW: Duration = Duration::from_secs(60);

pub fn hypr(op: &HyprOp) -> bool {
    call(json!({"op": "hypr", "what": op.to_json()}), &[], QUICK).ok().and_then(|v| v.as_bool()).unwrap_or(false)
}

pub fn hypr_query(what: &str) -> Option<Vec<u8>> {
    call(json!({"op": "hypr_query", "what": what}), &[], QUICK).ok()?.as_str().map(|s| s.as_bytes().to_vec())
}

pub fn shell(fields: &[&str]) -> Option<bool> {
    call(json!({"op": "shell", "fields": fields}), &[], QUICK).ok()?.as_bool()
}

/// A read-only shell question's answer (see colors::shell_query_ok).
pub fn shell_text(fields: &[&str]) -> Option<String> {
    call(json!({"op": "shell_text", "fields": fields}), &[], QUICK).ok()?.as_str().map(String::from)
}

/// Omarchy's screensaver-off toggle, held or let go for Omasim (see saver.rs): what it is after.
pub fn saver_toggle(want: crate::saver::Want) -> Option<crate::saver::Toggle> {
    crate::saver::Toggle::from_word(call(json!({"op": "saver_toggle", "want": want.word()}), &[], QUICK).ok()?.as_str()?)
}

/// Starts Omarchy's own screensaver (Omasim's couldn't start when Omarchy's idle asked for one).
pub fn stock_saver() {
    let _ = call(json!({"op": "stock_saver"}), &[], QUICK);
}

/// Whether media is playing; `want` false lets go of the session bus.
pub fn media(want: bool) -> bool {
    call(json!({"op": "media", "want": want}), &[], QUICK).ok().and_then(|v| v.as_bool()).unwrap_or(false)
}

/// `owe status`: its output, and whether it finished within a second.
pub fn owe_status() -> Option<(Vec<u8>, bool)> {
    let v = call(json!({"op": "owe_status"}), &[], QUICK).ok()?;
    Some((v.get("stdout")?.as_str()?.as_bytes().to_vec(), v.get("finished")?.as_bool()?))
}

/// Makes a theme's picture the desktop background (owe, and the shell's own).
pub fn set_background(path: &Path) {
    if let Some(p) = path.to_str() {
        let _ = call(json!({"op": "set_background", "path": p}), &[], QUICK);
    }
}

fn path_str(p: &Path) -> std::io::Result<&str> {
    p.to_str().ok_or_else(|| std::io::Error::other(format!("{}: not a UTF-8 path", p.display())))
}

fn io(r: Result<Value, String>) -> std::io::Result<()> {
    r.map(|_| ()).map_err(std::io::Error::other)
}

/// `paths::replace`, for a file in a theme's live/ or backgrounds/ folder.
pub fn write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if !active() {
        return crate::paths::replace(path, data);
    }
    io(call(json!({"op": "write", "path": path_str(path)?}), data, SLOW))
}

/// `fs::remove_file`, for a file in a theme's live/ or backgrounds/ folder.
pub fn remove(path: impl AsRef<Path>) -> std::io::Result<()> {
    let path = path.as_ref();
    if !active() {
        return std::fs::remove_file(path);
    }
    io(call(json!({"op": "remove", "path": path_str(path)?}), &[], QUICK))
}

/// `fs::rename` within a theme's live/ or backgrounds/ folder; never over a file.
pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> std::io::Result<()> {
    let (from, to) = (from.as_ref(), to.as_ref());
    if !active() {
        return std::fs::rename(from, to);
    }
    io(call(json!({"op": "rename", "from": path_str(from)?, "to": path_str(to)?}), &[], QUICK))
}

/// `fs::create_dir_all`, for a theme's live/ or backgrounds/ folder.
pub fn mkdir(path: &Path) -> std::io::Result<()> {
    if !active() {
        return std::fs::create_dir_all(path);
    }
    io(call(json!({"op": "mkdir", "path": path_str(path)?}), &[], QUICK))
}

/// `paths::trash`, for files in a theme's live/ or backgrounds/ folder.
pub fn trash(paths: &[PathBuf]) -> Result<(), String> {
    if !active() {
        return crate::paths::trash(paths);
    }
    let list: Vec<&str> = paths.iter().map(|p| path_str(p)).collect::<Result<_, _>>().map_err(|e| e.to_string())?;
    call(json!({"op": "trash", "paths": list}), &[], SLOW).map(|_| ())
}

/// Starts the broker, from the daemon, before it confines itself (`paths::confine_daemon`).
/// The broker stops when the daemon does (its stdin closes); the daemon stops if the
/// broker does (it can't do its job without it), and systemd starts both again.
pub fn start() -> Result<PathBuf, String> {
    use std::process::{Command, Stdio};
    let dir = crate::paths::private_dir()?;
    let sock = dir.join(format!("omasim-broker-{}.sock", std::process::id()));
    let exe = std::env::current_exe().map_err(|e| format!("omasim's own program: {}", e))?;
    let mut child = Command::new(exe)
        .arg("broker")
        .arg(&sock)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("the broker: {}", e))?;
    let mut out = child.stdout.take().ok_or("the broker's output")?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut b = [0u8; 6];
        let _ = tx.send(out.read_exact(&mut b).is_ok() && &b == b"ready\n");
    });
    if rx.recv_timeout(Duration::from_secs(5)) != Ok(true) {
        let _ = child.kill();
        let _ = child.wait();
        return Err("the broker didn't start".into());
    }
    // Held open for as long as the daemon runs: its closing tells the broker to stop.
    std::mem::forget(child.stdin.take());
    SOCKET.set(sock.clone()).map_err(|_| "a broker is already running")?;
    std::thread::spawn(move || {
        let _ = child.wait();
        eprintln!("omasim: the broker stopped, so the daemon stops too (systemd starts both again)");
        std::process::exit(1);
    });
    Ok(sock)
}

unsafe extern "C" {
    fn getppid() -> i32;
    fn prctl(option: i32, arg2: u64, arg3: u64, arg4: u64, arg5: u64) -> i32;
    fn getsockopt(fd: i32, level: i32, name: i32, value: *mut std::ffi::c_void, len: *mut u32) -> i32;
}

/// The process at the other end of a Unix socket (SO_PEERCRED).
fn peer_pid(s: &UnixStream) -> Option<i32> {
    use std::os::fd::AsRawFd;
    let mut cred = [0i32; 3]; // struct ucred: pid, uid, gid
    let mut len = std::mem::size_of_val(&cred) as u32;
    // SAFETY: getsockopt writes at most `len` bytes into `cred`.
    let r = unsafe { getsockopt(s.as_raw_fd(), 1, 17, cred.as_mut_ptr().cast(), &mut len) };
    (r == 0 && len as usize == std::mem::size_of_val(&cred)).then_some(cred[0])
}

/// `omasim broker SOCKET`: the broker itself, started by `start`. Answers only the
/// daemon that started it (its parent, by the socket's peer credentials).
pub fn serve(sock: &str) -> i32 {
    // SAFETY: plain syscalls.
    let parent = unsafe { getppid() };
    // SIGTERM when the daemon goes, even killed: never a broker left without one.
    if unsafe { prctl(1, 15, 0, 0, 0) } != 0 || unsafe { getppid() } != parent || parent <= 1 {
        return 1;
    }
    let sock = PathBuf::from(sock);
    let Ok(dir) = crate::paths::private_dir() else { return 1 };
    let named = sock.file_name().and_then(|n| n.to_str()).is_some_and(|n| n == format!("omasim-broker-{}.sock", parent));
    if sock.parent() != Some(dir.as_path()) || !named {
        eprintln!("omasim broker: only the daemon starts the broker");
        return 1;
    }
    let _ = std::fs::remove_file(&sock);
    let Ok(listener) = UnixListener::bind(&sock) else { return 1 };
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600)).is_err() {
            return 1;
        }
    }
    let mut stdout = std::io::stdout();
    if stdout.write_all(b"ready\n").and_then(|_| stdout.flush()).is_err() {
        return 1;
    }
    let gone = sock.clone();
    std::thread::spawn(move || {
        let mut b = [0u8; 64];
        while matches!(std::io::stdin().read(&mut b), Ok(n) if n > 0) {}
        let _ = std::fs::remove_file(&gone);
        std::process::exit(0);
    });
    let busy = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for stream in listener.incoming() {
        use std::sync::atomic::Ordering;
        let Ok(mut s) = stream else { continue };
        if peer_pid(&s) != Some(parent) || busy.load(Ordering::Relaxed) >= 64 {
            continue;
        }
        busy.fetch_add(1, Ordering::Relaxed);
        let busy = busy.clone();
        std::thread::spawn(move || {
            let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
            if let Ok((head, body)) = receive(&mut s) {
                let answer = std::panic::catch_unwind(|| handle(&head, &body))
                    .unwrap_or_else(|_| json!({"error": "the broker failed at that"}));
                let _ = send(&mut s, answer.to_string().as_bytes(), &[]);
            }
            busy.fetch_sub(1, Ordering::Relaxed);
        });
    }
    0
}

fn refused(why: &str) -> Value {
    json!({"error": why})
}

/// One request, answered.
fn handle(head: &[u8], body: &[u8]) -> Value {
    let Ok(v) = serde_json::from_slice::<Value>(head) else { return refused("not a request") };
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    let ok = |x: Value| json!({ "value": x });
    let done = |r: std::io::Result<()>| match r {
        Ok(()) => ok(Value::Null),
        Err(e) => refused(&e.to_string()),
    };
    let roots = Roots::from_env();
    match s("op").unwrap_or("") {
        "hypr" => match v.get("what").and_then(HyprOp::from_json) {
            Some(op) => ok(json!(crate::colors::hypr_here(&op))),
            None => refused("not a change Omasim makes to Hyprland"),
        },
        "hypr_query" => {
            let what = s("what").unwrap_or("");
            if !crate::colors::query_ok(what) {
                return refused("not a question Omasim asks Hyprland");
            }
            ok(crate::colors::hypr_query_here(what)
                .map(|r| Value::String(String::from_utf8_lossy(&r).into_owned()))
                .unwrap_or(Value::Null))
        }
        "shell" => {
            let fields: Vec<&str> = v.get("fields").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            if !crate::colors::shell_fields_ok(&fields) {
                return refused("not a call Omasim makes to the shell");
            }
            ok(crate::colors::shell_here(&fields).map_or(Value::Null, Value::Bool))
        }
        "shell_text" => {
            let fields: Vec<&str> = v.get("fields").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            if !crate::colors::shell_query_ok(&fields) {
                return refused("not a question Omasim asks the shell");
            }
            ok(crate::colors::shell_text_here(&fields).map_or(Value::Null, Value::String))
        }
        "saver_toggle" => match s("want").and_then(crate::saver::Want::from_word) {
            Some(w) => ok(crate::saver::toggle_here(w).map_or(Value::Null, |t| json!(t.word()))),
            None => refused("not a way Omasim sets the screensaver toggle"),
        },
        "stock_saver" => {
            crate::saver::stock_saver_here();
            ok(Value::Null)
        }
        "media" => {
            static BUS: std::sync::Mutex<Option<crate::portal::MediaBus>> = std::sync::Mutex::new(None);
            let Ok(mut bus) = BUS.lock() else { return ok(json!(false)) };
            if v.get("want").and_then(Value::as_bool) != Some(true) {
                *bus = None;
                return ok(json!(false));
            }
            let b = bus.get_or_insert_with(crate::portal::MediaBus::new);
            // Answers come from any program on the bus: one that panics the reader counts
            // as not playing, on a new connection next time.
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| b.playing())) {
                Ok(r) => ok(json!(r.unwrap_or(false))),
                Err(_) => {
                    *bus = None;
                    ok(json!(false))
                }
            }
        }
        "owe_status" => {
            let mut c = std::process::Command::new("/usr/bin/owe");
            c.arg("status").stdin(std::process::Stdio::null());
            match crate::picture::run_tool(&mut c, Duration::from_secs(1)) {
                Ok((out, _, finished)) => ok(json!({"stdout": String::from_utf8_lossy(&out), "finished": finished})),
                Err(e) => refused(&e.to_string()),
            }
        }
        "set_background" => {
            let p = PathBuf::from(s("path").unwrap_or(""));
            if !roots.file(&p, &["backgrounds"]) || !std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
                return refused("not one of a theme's backgrounds");
            }
            let Some(path) = p.to_str() else { return refused("not a UTF-8 path") };
            // owe moves the background link; the shell, which draws stills, is told directly.
            for args in [vec!["/usr/bin/owe", "set", path], vec!["omarchy-shell", "-q", "background", "set", path]] {
                if let Ok(mut c) = std::process::Command::new(args[0])
                    .args(&args[1..])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    std::thread::spawn(move || c.wait());
                }
            }
            ok(Value::Null)
        }
        "write" => {
            let p = PathBuf::from(s("path").unwrap_or(""));
            if !roots.file(&p, THEME_FOLDERS) {
                return refused(&format!("{}: Omasim changes only a theme's live/ and backgrounds/ folders", p.display()));
            }
            done(crate::paths::replace(&p, body))
        }
        "remove" => {
            let p = PathBuf::from(s("path").unwrap_or(""));
            if !roots.file(&p, THEME_FOLDERS) || std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
                return refused(&format!("{}: Omasim removes only files in a theme's live/ and backgrounds/ folders", p.display()));
            }
            done(std::fs::remove_file(&p))
        }
        "rename" => {
            let (from, to) = (PathBuf::from(s("from").unwrap_or("")), PathBuf::from(s("to").unwrap_or("")));
            if !roots.file(&from, THEME_FOLDERS) || !roots.file(&to, THEME_FOLDERS) || from.parent() != to.parent() {
                return refused("Omasim renames only within a theme's live/ or backgrounds/ folder");
            }
            if std::fs::symlink_metadata(&to).is_ok() {
                return refused(&format!("{} is already there", to.display()));
            }
            done(std::fs::rename(&from, &to))
        }
        "mkdir" => {
            let p = PathBuf::from(s("path").unwrap_or(""));
            if !roots.folder(&p, THEME_FOLDERS) {
                return refused(&format!("{}: Omasim makes only a theme's live/ and backgrounds/ folders", p.display()));
            }
            done(match std::fs::create_dir(&p) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                r => r,
            })
        }
        "trash" => {
            let list: Vec<PathBuf> = v.get("paths").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(PathBuf::from).collect()).unwrap_or_default();
            if list.is_empty() || list.len() > 16 || !list.iter().all(|p| roots.file(p, THEME_FOLDERS)) {
                return refused("Omasim moves to the trash only files in a theme's live/ and backgrounds/ folders");
            }
            match crate::paths::trash(&list) {
                Ok(()) => ok(Value::Null),
                Err(e) => refused(&e),
            }
        }
        _ => refused("not something the broker does"),
    }
}

/// The only folders of a theme the daemon changes. Nothing else in a theme: its other
/// files (hyprland.lua, neovim.lua, kitty.conf …) are read, and some run, by other programs.
const THEME_FOLDERS: &[&str] = &["live", "backgrounds"];

/// Where themes are: installed (~/.config/omarchy/themes/NAME) and the active copy
/// (~/.local/state/omarchy/current/theme), as the daemon finds them (daemon::State::new).
pub struct Roots {
    themes: PathBuf,
    active: PathBuf,
}

impl Roots {
    fn from_env() -> Roots {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        Roots::at(&home)
    }

    pub fn at(home: &Path) -> Roots {
        Roots {
            themes: home.join(".config/omarchy/themes"),
            active: home.join(".local/state/omarchy/current/theme"),
        }
    }

    /// Whether `dir` is one of `kinds` (live, backgrounds) directly in an installed theme
    /// or the active one: the theme's folder a real one (not a link), and `dir` too if it's
    /// there. A plain path: absolute, no `..` or `.`.
    pub fn folder(&self, dir: &Path, kinds: &[&str]) -> bool {
        use std::path::Component;
        let real = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
        if !dir.is_absolute() || !dir.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_))) {
            return false;
        }
        let (Some(kind), Some(theme)) = (dir.file_name().and_then(|n| n.to_str()), dir.parent()) else {
            return false;
        };
        let named = theme.file_name().and_then(|n| n.to_str()).is_some_and(|n| !n.is_empty() && !n.starts_with('.'));
        let in_themes = theme.parent() == Some(self.themes.as_path()) && named;
        kinds.contains(&kind)
            && (in_themes || theme == self.active)
            && real(theme)
            && (std::fs::symlink_metadata(dir).is_err() || real(dir))
    }

    /// Whether `p` is a file directly in such a folder, that folder there: a plain name
    /// (not hidden, at most 255 bytes).
    pub fn file(&self, p: &Path, kinds: &[&str]) -> bool {
        let name_ok = p.file_name().and_then(|n| n.to_str()).is_some_and(|n| !n.is_empty() && !n.starts_with('.') && n.len() <= 255);
        name_ok
            && p.parent().is_some_and(|d| self.folder(d, kinds) && std::fs::symlink_metadata(d).is_ok_and(|m| m.is_dir()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_broker_changes_only_a_themes_live_and_backgrounds_folders() {
        let home = std::env::temp_dir().join(format!("omasim-broker-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let theme = home.join(".config/omarchy/themes/mine");
        let active = home.join(".local/state/omarchy/current/theme");
        for d in [theme.join("live"), theme.join("backgrounds"), active.join("live")] {
            std::fs::create_dir_all(&d).unwrap();
        }
        let r = Roots::at(&home);
        assert!(r.file(&theme.join("live/1-a.formation.js"), THEME_FOLDERS));
        assert!(r.file(&theme.join("live/omasim.toml"), THEME_FOLDERS));
        assert!(r.file(&theme.join("backgrounds/1-a.png"), THEME_FOLDERS));
        assert!(r.file(&active.join("live/1-a.formation.js"), THEME_FOLDERS));
        // The theme's code, other folders, hidden names, other places: no.
        assert!(!r.file(&theme.join("hyprland.lua"), THEME_FOLDERS));
        assert!(!r.file(&theme.join("live/.hidden"), THEME_FOLDERS));
        assert!(!r.file(&theme.join("live/sub/x.js"), THEME_FOLDERS));
        assert!(!r.file(&theme.join("live/../hyprland.lua"), THEME_FOLDERS));
        assert!(!r.file(&home.join(".config/omarchy/themes/live/x"), THEME_FOLDERS));
        assert!(!r.file(&home.join(".config/hypr/live/x.lua"), THEME_FOLDERS));
        assert!(!r.file(Path::new("live/x"), THEME_FOLDERS));
        assert!(!r.file(&active.join("backgrounds/x.png"), THEME_FOLDERS), "not there yet: made first");
        assert!(r.folder(&active.join("backgrounds"), THEME_FOLDERS));
        assert!(!r.folder(&active.join("icons"), THEME_FOLDERS));
        // Never through a link: a linked live/ or a linked theme.
        std::os::unix::fs::symlink(home.join(".config/hypr"), theme.join("linked")).unwrap();
        std::fs::create_dir_all(home.join(".config/hypr/live")).unwrap();
        std::os::unix::fs::symlink(home.join(".config/hypr"), home.join(".config/omarchy/themes/other")).unwrap();
        assert!(!r.file(&home.join(".config/omarchy/themes/other/live/x.js"), THEME_FOLDERS));
        std::fs::remove_dir_all(active.join("live")).unwrap();
        std::os::unix::fs::symlink(home.join(".config/hypr/live"), active.join("live")).unwrap();
        assert!(!r.file(&active.join("live/x.js"), THEME_FOLDERS));
        assert!(!r.folder(&active.join("live"), THEME_FOLDERS));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn requests_outside_the_list_are_refused() {
        let ask = |v: Value| handle(v.to_string().as_bytes(), &[]);
        let refused = |v: &Value| v.get("error").is_some();
        assert!(refused(&ask(json!({"op": "exec", "what": "sh"}))));
        assert!(refused(&ask(json!({"op": "hypr", "what": {"lua": "os.execute('x')"}}))));
        assert!(refused(&ask(json!({"op": "hypr_query", "what": "dispatch exec kitty"}))));
        assert!(refused(&ask(json!({"op": "hypr_query", "what": "keyword exec-once x"}))));
        assert!(refused(&ask(json!({"op": "hypr_query", "what": "getoption a;b"}))));
        assert!(refused(&ask(json!({"op": "shell", "fields": ["shell", "run", "x"]}))));
        assert!(refused(&ask(json!({"op": "shell", "fields": ["omasim.lock", "drawingAs", "1", "not-an-id"]}))));
        assert!(refused(&ask(json!({"op": "write", "path": "/etc/passwd"}))));
        assert!(refused(&ask(json!({"op": "shell_text", "fields": ["shell", "run", "x"]}))));
        assert!(refused(&ask(json!({"op": "shell_text", "fields": ["lock", "unlock"]}))));
        assert!(refused(&ask(json!({"op": "saver_toggle", "want": "../../x"}))));
        assert!(refused(&ask(json!({"op": "trash", "paths": ["/home/x/.bashrc"]}))));
        assert!(refused(&ask(json!({"op": "set_background", "path": "/tmp/x.png"}))));
        assert!(refused(&ask(json!("not an object"))));
        assert!(refused(&handle(b"\xff not json", &[])));
    }
}
