//! Window borders and the bar's accent follow the formation on screen.
//!
//! Hyprland takes new border colours at runtime through an `eval` request (the same
//! `hl.config` call a theme's hyprland.lua makes), and the Omarchy shell recolours itself
//! in place through its `applyTheme` IPC call, the one `omarchy theme set` uses; neither
//! reloads anything. Both go straight to their sockets, as `hyprctl` and `omarchy-shell`
//! would send them, so a recolour costs well under a millisecond instead of starting two
//! programs (20 ms or more), and only falls back to those programs when a socket isn't
//! there. The palette comes from the formation's table in omasim.toml
//! (`border`, `accent`) or, failing that, from the formation's own colours, sampled once
//! from a frame. Restoring sends the theme's own files back unchanged.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    /// Active-border gradient stops.
    pub border: Vec<[u8; 3]>,
    pub accent: [u8; 3],
}

pub fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

pub(crate) fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

pub(crate) fn hsl(h: f64, s: f64, l: f64) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = (h.rem_euclid(1.0)) * 6.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [
        ((r + m) * 255.0).round() as u8,
        ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8,
    ]
}

/// The formation's main hues from a rendered frame (RGBA): a hue histogram weighted by
/// how saturated and bright each pixel is, its strongest peaks at least 40° apart, made
/// vivid enough to read as a border. None for a frame with no colour to speak of.
pub fn from_pixels(rgba: &[u8]) -> Option<Palette> {
    const BINS: usize = 72;
    let mut hist = [0.0f64; BINS];
    // Every 7th pixel is plenty and keeps this to a few milliseconds.
    for px in rgba.as_chunks::<4>().0.iter().step_by(7) {
        let (r, g, b) = (
            px[0] as f64 / 255.0,
            px[1] as f64 / 255.0,
            px[2] as f64 / 255.0,
        );
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let d = max - min;
        if max < 0.12 || d < 0.08 {
            continue;
        }
        let s = d / max;
        let h = if max == r {
            ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        } / 6.0;
        hist[((h * BINS as f64) as usize).min(BINS - 1)] += s * max;
    }
    // Smooth over neighbouring bins so one hue split across two isn't missed.
    let smooth: Vec<f64> = (0..BINS)
        .map(|i| hist[(i + BINS - 1) % BINS] * 0.5 + hist[i] + hist[(i + 1) % BINS] * 0.5)
        .collect();
    let total: f64 = smooth.iter().sum();
    if total <= 0.0 {
        return None;
    }
    let mut order: Vec<usize> = (0..BINS).collect();
    order.sort_by(|a, b| smooth[*b].total_cmp(&smooth[*a]));
    let mut peaks: Vec<usize> = vec![];
    for i in order {
        if smooth[i] < total * 0.04 || peaks.len() == 3 {
            break;
        }
        let far = peaks.iter().all(|&p| {
            let d = (i as i64 - p as i64).unsigned_abs() as usize;
            d.min(BINS - d) * 360 / BINS >= 40
        });
        if far {
            peaks.push(i);
        }
    }
    if peaks.is_empty() {
        return None;
    }
    let hue = |i: usize| (i as f64 + 0.5) / BINS as f64;
    let accent = hsl(hue(peaks[0]), 0.85, 0.62);
    // Keep the gradient in hue order so it sweeps rather than zigzags.
    let mut stops = peaks.clone();
    stops.sort();
    let mut border: Vec<[u8; 3]> = stops.iter().map(|&i| hsl(hue(i), 0.85, 0.58)).collect();
    if border.len() == 1 {
        border.push(hsl(hue(peaks[0]) + 0.08, 0.85, 0.5));
    }
    Some(Palette { border, accent })
}

/// "rgba(f2337fee) rgba(9b4dffee) 45deg": the theme files' gradient notation.
fn gradient(p: &Palette) -> String {
    let stops: Vec<String> = p
        .border
        .iter()
        .map(|c| format!("rgba({:02x}{:02x}{:02x}ee)", c[0], c[1], c[2]))
        .collect();
    format!("{} 45deg", stops.join(" "))
}

/// The Lua a theme's hyprland.lua would run for this gradient.
fn lua(stops: &[String], angle: u32) -> String {
    let list: Vec<String> = stops.iter().map(|s| format!("\"{}\"", s)).collect();
    let g = format!(
        "{{ colors = {{ {} }}, angle = {} }}",
        list.join(", "),
        angle
    );
    format!(
        "hl.config({{ general = {{ col = {{ active_border = {g} }} }}, group = {{ col = {{ border_active = {g} }} }} }})"
    )
}

/// Splits "rgba(..) rgba(..) 45deg" into its stops and angle. The stops go into Lua
/// that Hyprland runs, so only colour syntax gets through (letters, digits, brackets,
/// commas, dots and #): a quote in a theme's colors.toml can't end the string early.
fn split_gradient(g: &str) -> Option<(Vec<String>, u32)> {
    let mut stops = vec![];
    let mut angle = 0;
    for t in g.split_whitespace() {
        if let Some(a) = t.strip_suffix("deg") {
            angle = a.parse().ok()?;
        } else if t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "(),.#".contains(c))
        {
            stops.push(t.to_string());
        } else {
            return None;
        }
    }
    (!stops.is_empty()).then_some((stops, angle))
}

/// The biggest colors.toml or shell.toml recoloured (Omarchy's are about 1 KB).
const MAX_COLOR_FILE: usize = 256 << 10;

/// `#rgb`, `#rrggbb` or `#rrggbbaa`.
fn is_hex(s: &str) -> bool {
    s.strip_prefix('#')
        .is_some_and(|h| matches!(h.len(), 3 | 6 | 8) && h.chars().all(|c| c.is_ascii_hexdigit()))
}

/// A quoted value from a theme TOML line: `key = "value"`.
fn toml_str(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
    })
}

/// The active theme's colour files, as `omarchy theme set` left them.
#[derive(Debug, Clone)]
pub struct Theme {
    colors: String,
    shell: String,
    accent: String,
    border: String,
}

impl Theme {
    pub fn load(theme_dir: &Path) -> Option<Theme> {
        // Never through a link: the text goes to omarchy-shell, so a link could hand it
        // any of the user's files.
        let colors = crate::export::read_theme_code(&theme_dir.join("colors.toml")).ok()?;
        let shell = crate::export::read_theme_code(&theme_dir.join("shell.toml")).unwrap_or_default();
        // Swapped in by find-and-replace, so each must be a real colour: an empty one
        // would match between every character (a 64 KB file became 200 MB). And the files
        // must be the size colour files are, so no swap can grow them without bound.
        if colors.len() > MAX_COLOR_FILE || shell.len() > MAX_COLOR_FILE {
            return None;
        }
        let accent = toml_str(&colors, "accent").filter(|a| is_hex(a))?;
        let border = toml_str(&colors, "hyprland_active_border")
            .filter(|b| b.len() >= 4 && split_gradient(b).is_some())?;
        Some(Theme {
            colors,
            shell,
            accent,
            border,
        })
    }

    /// The theme's files with the palette swapped in: the accent wherever the theme used
    /// its own (bar highlights, selected text, countdowns) and the border gradient wherever
    /// it used its own (panel, popup and notification borders follow it).
    fn recoloured(&self, p: &Palette) -> (String, String) {
        let (accent, border) = (hex(p.accent), gradient(p));
        let swap = |t: &str| {
            t.replace(&self.border, &border)
                .replace(&self.accent, &accent)
                .replace(&self.accent.to_uppercase(), &accent)
        };
        (swap(&self.colors), swap(&self.shell))
    }

    /// Applies a palette, or the theme's own colours for None, without waiting: the
    /// requests go out on a thread, so a busy shell never holds up a frame.
    ///
    /// With `windows`, every open window's own border colours follow too, as
    /// behind::paint_windows gives them (monitors with a formation of their own take its
    /// palette). A window that was ever given colours of its own (live colours,
    /// `restore-colors`, a daemon that stopped without restoring them) keeps them over the
    /// global ones, and Hyprland can't take them away again ("unset" leaves the border
    /// empty), so the new colours go to each window as well. None while live colours
    /// colour each window themselves.
    pub fn apply(&self, p: Option<&Palette>, windows: Option<Vec<(String, Palette)>>) {
        let (hypr, shell) = self.requests(p);
        std::thread::spawn(move || {
            send_all(hypr, shell);
            if let Some(own) = windows {
                crate::behind::paint_windows(&own);
            }
        });
    }

    /// Applies colours and returns once both have been taken (for `omasim restore-colors`,
    /// which runs as the service stops).
    pub fn apply_now(&self, p: Option<&Palette>) {
        let (hypr, shell) = self.requests(p);
        send_all(hypr, shell);
    }

    /// The Hyprland `eval` Lua and the shell's `applyTheme` arguments.
    fn requests(&self, p: Option<&Palette>) -> (Option<HyprOp>, [String; 2]) {
        let (colors, shell, g) = match p {
            Some(p) => {
                let (c, s) = self.recoloured(p);
                (c, s, gradient(p))
            }
            None => (self.colors.clone(), self.shell.clone(), self.border.clone()),
        };
        let hypr = split_gradient(&g).map(|(stops, angle)| HyprOp::Border { stops, angle });
        (hypr, [base64(colors.as_bytes()), base64(shell.as_bytes())])
    }
}

/// Borders first (a fraction of a millisecond), then the shell.
fn send_all(hypr: Option<HyprOp>, shell: [String; 2]) {
    if let Some(op) = hypr {
        self::hypr(&op);
    }
    // The broker falls back to `omarchy-shell` itself (see `shell_here`).
    if !shell_call(&["shell", "applyTheme", &shell[0], &shell[1]]) && !crate::broker::active() {
        run(
            "omarchy-shell",
            &["-q", "shell", "applyTheme", &shell[0], &shell[1]],
        );
    }
}

/// What Omasim has Hyprland do: these, and nothing else. The daemon asks the broker
/// (broker.rs), which writes the Lua; elsewhere they're made here, through the same
/// checks. Every part is checked to be what Omasim itself makes (colours, a window's
/// address, the session's layer id), so nothing else reaches the Lua.
#[derive(Clone, Debug, PartialEq)]
pub enum HyprOp {
    /// The active border's gradient, every window's (a formation's colours).
    Border { stops: Vec<String>, angle: u32 },
    /// Windows' own border colours (behind.rs): address, active, inactive.
    Props(Vec<[String; 3]>),
    /// The rule that lifts Omasim's layers over the lock (daemon::lock_rule); off without
    /// an id (`omasim restore-colors`, which doesn't know the daemon's).
    LockRule { on: bool, id: Option<String> },
    /// Hyprland's blur (blur.rs).
    Blur(bool),
    /// The see-through of the windows Omarchy opts in (`window_alpha_lua`); None turns
    /// Omasim's rule off, and Omarchy's own (opaque) applies again.
    WindowAlpha(Option<f64>),
}

/// The see-through Omasim allows: 0.3 (mostly wallpaper) to 1 (opaque).
pub fn window_alpha_ok(a: f64) -> bool {
    a.is_finite() && (0.3..=1.0).contains(&a)
}

/// Omasim's window rule: the windows Omarchy opts in to transparency, and no others. Omarchy
/// tags them `transparent-window` at runtime (terminals, Omawrite, 1Password, Nautilus,
/// Folio, LocalSend, the transparency hotkey's, and the user's own `o.transparent_window`
/// lines), so its list is followed as it is, never copied. A rule added at runtime comes
/// after Omarchy's, so it wins over the opaque mode's; off, the opaque mode's applies again.
pub fn window_alpha_lua(alpha: Option<f64>) -> String {
    let (on, a) = match alpha {
        Some(a) => (true, a),
        None => (false, 1.0),
    };
    format!(
        "hl.window_rule({{ name = 'omasim-window-alpha', enabled = {on}, match = {{ tag = 'transparent-window' }}, opacity = '{a:.2} {a:.2}' }})"
    )
}

/// A colour as Omasim writes them: rgba(…), #hex, hex, or set_prop's leading word.
fn colour_word(w: &str) -> bool {
    !w.is_empty() && w.len() <= 64 && w.chars().all(|c| c.is_ascii_alphanumeric() || "(),.#".contains(c))
}

/// "x rgba(..) rgba(..) 45deg" or one colour: colours and an angle, nothing else.
fn gradient_ok(g: &str) -> bool {
    let words: Vec<&str> = g.split_whitespace().collect();
    !words.is_empty()
        && words.len() <= 17
        && words.iter().all(|w| {
            colour_word(w) || w.strip_suffix("deg").is_some_and(|d| !d.is_empty() && d.len() <= 3 && d.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// A session's layer id (daemon::layer_id): a random UUID, lower-case.
pub fn layer_id_ok(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_digit() || ('a'..='f').contains(&c) })
}

impl HyprOp {
    /// Its Lua, or None if any part isn't what Omasim makes.
    pub fn lua(&self) -> Option<String> {
        match self {
            HyprOp::Border { stops, angle } => (!stops.is_empty()
                && stops.len() <= 16
                && stops.iter().all(|s| colour_word(s)))
                .then(|| lua(stops, *angle)),
            HyprOp::Props(windows) => {
                let address = |a: &str| a.strip_prefix("0x").is_some_and(|h| !h.is_empty() && h.len() <= 16 && h.bytes().all(|b| b.is_ascii_hexdigit()));
                if windows.is_empty() || windows.len() > 1024 || !windows.iter().all(|[a, on, off]| address(a) && gradient_ok(on) && gradient_ok(off)) {
                    return None;
                }
                let calls: Vec<String> = windows.iter().map(|[a, on, off]| crate::behind::set_props(a, on, off)).collect();
                // `eval` puts `return` before its code, so several statements go inside a
                // function called on the spot.
                Some(format!("(function() {} end)()", calls.join(" ")))
            }
            HyprOp::LockRule { on, id } => match id {
                Some(i) if !layer_id_ok(i) => None,
                _ => Some(crate::daemon::lock_rule(*on, id.as_deref())),
            },
            HyprOp::Blur(on) => Some(crate::blur::lua(*on)),
            HyprOp::WindowAlpha(a) => match a {
                Some(a) if !window_alpha_ok(*a) => None,
                _ => Some(window_alpha_lua(*a)),
            },
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            HyprOp::Border { stops, angle } => json!({"border": stops, "angle": angle}),
            HyprOp::Props(w) => json!({"props": w}),
            HyprOp::LockRule { on, id } => json!({"lock_rule": on, "id": id}),
            HyprOp::Blur(on) => json!({"blur": on}),
            HyprOp::WindowAlpha(a) => json!({"window_alpha": a}),
        }
    }

    pub fn from_json(v: &serde_json::Value) -> Option<HyprOp> {
        let strings = |v: &serde_json::Value| -> Option<Vec<String>> { v.as_array()?.iter().map(|s| s.as_str().map(String::from)).collect() };
        if let Some(stops) = v.get("border") {
            return Some(HyprOp::Border { stops: strings(stops)?, angle: u32::try_from(v.get("angle")?.as_u64()?).ok()? });
        }
        if let Some(w) = v.get("props") {
            let list = w.as_array()?.iter().map(|x| strings(x)?.try_into().ok()).collect::<Option<Vec<[String; 3]>>>()?;
            return Some(HyprOp::Props(list));
        }
        if let Some(on) = v.get("lock_rule") {
            let id = match v.get("id") {
                None | Some(serde_json::Value::Null) => None,
                Some(i) => Some(i.as_str()?.to_string()),
            };
            return Some(HyprOp::LockRule { on: on.as_bool()?, id });
        }
        if let Some(a) = v.get("window_alpha") {
            return Some(HyprOp::WindowAlpha(match a {
                serde_json::Value::Null => None,
                a => Some(a.as_f64()?),
            }));
        }
        Some(HyprOp::Blur(v.get("blur")?.as_bool()?))
    }
}

/// Makes the change: through the broker in the daemon, here otherwise.
pub fn hypr(op: &HyprOp) -> bool {
    if crate::broker::active() {
        return crate::broker::hypr(op);
    }
    hypr_here(op)
}

/// Makes the change in this process (the broker, or a command), if it checks out.
pub fn hypr_here(op: &HyprOp) -> bool {
    if let HyprOp::Blur(on) = op {
        return crate::blur::set_here(*on);
    }
    let Some(lua) = op.lua() else { return false };
    if hyprland_eval(&lua) {
        return true;
    }
    if matches!(op, HyprOp::Border { .. }) {
        run("hyprctl", &["eval", &lua]);
    }
    false
}

/// Hyprland's read-only questions Omasim asks: the screens, the windows, an option.
pub fn query_ok(what: &str) -> bool {
    let mut w = what.splitn(2, ' ');
    match (w.next(), w.next()) {
        (Some("monitors" | "clients" | "workspaces" | "activeworkspace" | "layers" | "version"), None) => true,
        (Some("getoption"), Some(o)) => !o.is_empty() && o.len() <= 64 && o.chars().all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c)),
        _ => false,
    }
}

/// `hyprctl -j WHAT`'s answer, for the questions `query_ok` allows.
pub fn hypr_query(what: &str) -> Option<Vec<u8>> {
    if !query_ok(what) {
        return None;
    }
    if crate::broker::active() {
        return crate::broker::hypr_query(what);
    }
    hypr_query_here(what)
}

pub fn hypr_query_here(what: &str) -> Option<Vec<u8>> {
    if !query_ok(what) {
        return None;
    }
    request(&hyprland_socket(".socket.sock")?, format!("j/{}", what).as_bytes())
}

fn run(cmd: &str, args: &[&str]) {
    let _ = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// One request on a fresh connection (both sockets answer one request and close), and
/// its whole reply.
pub fn request(path: &Path, body: &[u8]) -> Option<Vec<u8>> {
    let mut s = UnixStream::connect(path).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(body).ok()?;
    // Two seconds for the whole answer, not each read: an answer that trickles in never
    // holds the caller longer. And never more than a megabyte (a shell answer is a line).
    let end = std::time::Instant::now() + Duration::from_secs(2);
    let mut out = vec![];
    let mut buf = [0u8; 512];
    loop {
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() || out.len() > 1 << 20 {
            return (!out.is_empty() && out.len() <= 1 << 20).then_some(out);
        }
        s.set_read_timeout(Some(left)).ok()?;
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                // The shell ends its reply with a record separator and may keep the
                // connection open.
                if out.last() == Some(&0x1e) {
                    break;
                }
            }
            Err(_) if !out.is_empty() => break,
            Err(_) => return None,
        }
    }
    Some(out)
}

/// One of Hyprland's sockets: `.socket.sock` (requests) or `.socket2.sock` (events).
pub fn hyprland_socket(name: &str) -> Option<PathBuf> {
    let (Some(rt), Some(sig)) = (
        runtime_dir(),
        std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE"),
    ) else {
        return None;
    };
    Some(rt.join("hypr").join(sig).join(name))
}

/// `hyprctl eval LUA`, on Hyprland's request socket. Only for `HyprOp`'s own Lua.
pub(crate) fn hyprland_eval(lua: &str) -> bool {
    let Some(path) = hyprland_socket(".socket.sock") else {
        return false;
    };
    request(&path, format!("/eval {}", lua).as_bytes()).is_some_and(|r| r.starts_with(b"ok"))
}

/// The Omarchy shell's own IPC socket, named as `omarchy-shell` names it: the first 16
/// hex digits of md5("$OMARCHY_PATH/shell\n$WAYLAND_DISPLAY").
fn shell_socket() -> Option<PathBuf> {
    let omarchy = std::env::var("OMARCHY_PATH").ok()?;
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let digest = md5(format!("{}/shell\n{}", omarchy, display).as_bytes());
    let id: String = digest[..8].iter().map(|b| format!("{:02x}", b)).collect();
    Some(runtime_dir()?.join(format!("omarchy-shell-{}.sock", id)))
}

/// A shell IPC call: fields split by unit separators, ended by a record separator. True
/// when the shell ran it ("OK"); false sends the caller to `omarchy-shell`.
pub(crate) fn shell_call(fields: &[&str]) -> bool {
    shell_answer(fields).unwrap_or(false)
}

/// A shell call's answer: whether it said OK, or None if there was none (no shell, or
/// none within the timeout).
pub(crate) fn shell_answer(fields: &[&str]) -> Option<bool> {
    if !shell_fields_ok(fields) {
        return Some(false);
    }
    if crate::broker::active() {
        return crate::broker::shell(fields);
    }
    shell_answer_at(&shell_socket()?, fields)
}

/// The shell calls Omasim makes, and nothing else: the theme's colours, and its lock
/// screen plugin's own calls (see extras/omarchy-lock), each argument in the form Omasim writes it.
pub fn shell_fields_ok(fields: &[&str]) -> bool {
    if fields.iter().any(|f| f.contains(['\x1e', '\x1f'])) {
        return false;
    }
    let base64 = |s: &str| s.len() <= 1 << 20 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b));
    let screen = |s: &str| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
    let line = |s: &str| s.len() <= 1024 && s.chars().all(|c| c.is_ascii_alphanumeric() || "(),.# ".contains(c));
    let url = |s: &str| s.starts_with("file:///") && s.len() <= 512 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_.:?=-".contains(&b));
    match fields {
        ["shell", "applyTheme", a, b] => base64(a) && base64(b),
        ["omasim.lock", "borderOn", s, l] => screen(s) && line(l),
        ["omasim.lock", "border", l] => line(l),
        ["omasim.lock", "stopDrawing"] => true,
        ["omasim.lock", "drawingAs", "0" | "1", id] => layer_id_ok(id),
        ["omasim.lock", "still", s, u] => screen(s) && url(u),
        ["omasim.lock", "lifted"] => true,
        _ => false,
    }
}

/// A shell call made in this process (the broker, or a command): the theme's colours fall
/// back to `omarchy-shell`, which finds the shell's socket itself.
pub fn shell_here(fields: &[&str]) -> Option<bool> {
    if !shell_fields_ok(fields) {
        return Some(false);
    }
    let answer = shell_socket().and_then(|p| shell_answer_at(&p, fields));
    if answer != Some(true)
        && let ["shell", "applyTheme", a, b] = fields
    {
        run("omarchy-shell", &["-q", "shell", "applyTheme", a, b]);
    }
    answer
}

/// The shell questions Omasim asks, and nothing else: Omarchy's idle service's status
/// (when it starts the screensaver; see saver.rs). Read only.
pub fn shell_query_ok(fields: &[&str]) -> bool {
    matches!(fields, ["idle", "status"])
}

/// A shell question's answer text, or None (no shell, no answer in time, or not "OK").
pub(crate) fn shell_text(fields: &[&str]) -> Option<String> {
    if !shell_query_ok(fields) {
        return None;
    }
    if crate::broker::active() {
        return crate::broker::shell_text(fields);
    }
    shell_text_here(fields)
}

/// A shell question asked in this process (the broker, or a daemon without one).
pub fn shell_text_here(fields: &[&str]) -> Option<String> {
    if !shell_query_ok(fields) {
        return None;
    }
    shell_text_at(&shell_socket()?, fields)
}

pub(crate) fn shell_text_at(path: &Path, fields: &[&str]) -> Option<String> {
    let body = format!("{}\x1e", fields.join("\x1f"));
    let r = request(path, body.as_bytes())?;
    let r = r.strip_prefix(b"OK\x1f")?.strip_suffix(b"\x1e")?;
    String::from_utf8(r.to_vec()).ok()
}

pub(crate) fn shell_answer_at(path: &Path, fields: &[&str]) -> Option<bool> {
    let body = format!("{}\x1e", fields.join("\x1f"));
    request(path, body.as_bytes()).map(|r| r.starts_with(b"OK\x1f") && r.last() == Some(&0x1e))
}

/// MD5 (RFC 1321), only to name the shell's socket.
fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64)
        .map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32)
        .collect();
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_le_bytes());
    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = chunk
            .chunks(4)
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect();
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        h = [
            h[0].wrapping_add(a),
            h[1].wrapping_add(b),
            h[2].wrapping_add(c),
            h[3].wrapping_add(d),
        ];
    }
    let mut out = [0u8; 16];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= c.len() {
                s.push(T[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// Hue in degrees.
fn hue(c: [u8; 3]) -> f64 {
    let (r, g, b) = (c[0] as f64, c[1] as f64, c[2] as f64);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    if d <= 0.0 {
        return 0.0;
    }
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h * 60.0
}

fn hue_gap(a: [u8; 3], b: [u8; 3]) -> f64 {
    let d = (hue(a) - hue(b)).abs();
    d.min(360.0 - d)
}

/// Whether a new palette differs enough from the one on screen to be worth a recolour:
/// the accent's hue by 24° or more, or a border colour replaced by one 30° or more away
/// from all the old ones. A minor colour that comes and goes on its own (one hovering at
/// the sampler's cut-off) doesn't count.
pub fn moved(from: &Palette, to: &Palette) -> bool {
    let far = |c: [u8; 3], set: &[[u8; 3]]| set.iter().all(|&f| hue_gap(c, f) >= 30.0);
    let added = to.border.iter().any(|&c| far(c, &from.border));
    let dropped = from.border.iter().any(|&c| far(c, &to.border));
    hue_gap(from.accent, to.accent) >= 24.0 || (added && dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lock plugin's calls go to its own target, each in the form Omasim writes it;
    /// the 1.2.6 patched lock's calls on Omarchy's `lock` target are no longer made.
    #[test]
    fn lock_plugin_calls_are_on_its_own_target() {
        let id = "0123abcd-0123-4abc-8def-0123456789ab";
        assert!(shell_fields_ok(&["omasim.lock", "drawingAs", "1", id]));
        assert!(shell_fields_ok(&["omasim.lock", "stopDrawing"]));
        assert!(shell_fields_ok(&["omasim.lock", "lifted"]));
        assert!(shell_fields_ok(&["omasim.lock", "borderOn", "eDP-1", "#ffffff #aabbcc 45deg"]));
        assert!(shell_fields_ok(&["omasim.lock", "still", "eDP-1", "file:///run/user/1000/omasim/lock-eDP-1.bmp?v=1"]));
        assert!(!shell_fields_ok(&["omasim.lock", "drawingAs", "1", "not-an-id"]));
        assert!(!shell_fields_ok(&["omasim.lock", "lifted", "x"]));
        assert!(!shell_fields_ok(&["omasim.lock", "lock"]));
        assert!(!shell_fields_ok(&["lock", "omasimDrawingAs", "1", id]));
        assert!(!shell_fields_ok(&["lock", "lock"]));
    }

    /// The lock rule lifts the wallpaper, field and backdrop only when on; the still rule
    /// is on whenever there's an id, and matches only the still layers; no id, neither.
    #[test]
    fn the_window_alpha_rule_follows_omarchys_tag_and_checks_its_value() {
        let on = HyprOp::WindowAlpha(Some(0.75)).lua().unwrap();
        assert!(on.contains("name = 'omasim-window-alpha'") && on.contains("enabled = true"), "{}", on);
        assert!(on.contains("tag = 'transparent-window'") && on.contains("opacity = '0.75 0.75'"), "{}", on);
        assert!(!on.contains(".*"), "every window: no");
        let off = HyprOp::WindowAlpha(None).lua().unwrap();
        assert!(off.contains("enabled = false"), "{}", off);
        for bad in [0.1, 1.5, f64::NAN] {
            assert!(HyprOp::WindowAlpha(Some(bad)).lua().is_none());
        }
        let back = HyprOp::from_json(&HyprOp::WindowAlpha(Some(0.8)).to_json()).unwrap();
        assert_eq!(back.lua(), HyprOp::WindowAlpha(Some(0.8)).lua());
        assert_eq!(HyprOp::from_json(&HyprOp::WindowAlpha(None).to_json()).unwrap().lua(), Some(window_alpha_lua(None)));
    }

    #[test]
    fn the_still_rule_is_on_with_an_id_and_matches_only_stills() {
        let id = "0123abcd-0123-4abc-8def-0123456789ab";
        let off = crate::daemon::lock_rule(false, Some(id));
        assert!(off.contains(&format!("name = 'omasim-above-lock', enabled = false, match = {{ namespace = '^omasim-(lock-field-|lock-focus-)?{id}$' }}")));
        assert!(off.contains(&format!("name = 'omasim-lock-still', enabled = true, match = {{ namespace = '^omasim-lock-still-{id}$' }}, above_lock = 1")));
        let on = crate::daemon::lock_rule(true, Some(id));
        assert!(on.contains("name = 'omasim-above-lock', enabled = true"));
        assert!(on.contains("name = 'omasim-lock-still', enabled = true"));
        let none = crate::daemon::lock_rule(false, None);
        assert!(none.contains("name = 'omasim-lock-still', enabled = false, match = { namespace = '^omasim-none$' }"));
        assert!(!none.contains("lock-still-"));
        // One Lua expression, as `eval` takes it.
        assert!(on.starts_with("(function() ") && on.ends_with(" end)()"));
        assert_eq!(HyprOp::LockRule { on: true, id: Some("bad".into()) }.lua(), None);
    }

    /// An answer trickled a byte at a time, never ending, is given up within the two
    /// seconds the whole answer gets (each read alone had two seconds before).
    #[test]
    fn a_trickling_answer_is_given_up_in_time() {
        let dir = std::env::temp_dir().join(format!("omasim-colors-trickle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("s.sock");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let st = stop.clone();
        let h = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            while !st.load(std::sync::atomic::Ordering::Relaxed) {
                if c.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        let t = std::time::Instant::now();
        let r = request(&sock, b"lock\x1fomasimDrawing\x1f1\x1e");
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        h.join().unwrap();
        assert!(t.elapsed() < Duration::from_millis(2600), "took {:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(r.is_some_and(|r| r.last() != Some(&0x1e)), "an unfinished answer, never an OK");
    }

    #[test]
    fn colour_files_are_never_read_through_a_link() {
        let dir = std::env::temp_dir().join(format!("omasim-colors-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let secret = dir.join("secret.txt");
        std::fs::write(&secret, "CANARY").unwrap();
        let colors = "accent = \"#9b4dff\"\nhyprland_active_border = \"rgba(f2337fee) rgba(9b4dffee) 45deg\"\n";
        std::fs::write(dir.join("colors.toml"), colors).unwrap();
        // shell.toml a link: its target is never read (it would go to omarchy-shell).
        std::os::unix::fs::symlink(&secret, dir.join("shell.toml")).unwrap();
        let t = Theme::load(&dir).unwrap();
        assert!(!t.shell.contains("CANARY"));
        // colors.toml a link: no colours at all.
        std::fs::remove_file(dir.join("colors.toml")).unwrap();
        std::fs::write(&secret, colors).unwrap();
        std::os::unix::fs::symlink(&secret, dir.join("colors.toml")).unwrap();
        assert!(Theme::load(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_theme_with_an_empty_or_odd_colour_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("omasim-colors-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let border = "hyprland_active_border = \"rgba(f2337fee) rgba(9b4dffee) 45deg\"\n";
        for (accent, ok) in [("\"#9b4dff\"", true), ("\"\"", false), ("\"9b4dff\"", false), ("\"#12\"", false)] {
            std::fs::write(dir.join("colors.toml"), format!("accent = {}\n{}{}", accent, border, "x".repeat(4096))).unwrap();
            assert_eq!(Theme::load(&dir).is_some(), ok, "{}", accent);
        }
        std::fs::write(dir.join("colors.toml"), "accent = \"#9b4dff\"\nhyprland_active_border = \"\"\n").unwrap();
        assert!(Theme::load(&dir).is_none());
        std::fs::write(dir.join("colors.toml"), format!("accent = \"#9b4dff\"\n{}{}", border, "x".repeat(MAX_COLOR_FILE))).unwrap();
        assert!(Theme::load(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gradients_carry_only_colours_into_lua() {
        assert_eq!(
            split_gradient("rgba(33ccffee) rgba(00ff99ee) 45deg"),
            Some((vec!["rgba(33ccffee)".into(), "rgba(00ff99ee)".into()], 45))
        );
        assert_eq!(
            split_gradient("#89b4fa 0xff112233"),
            Some((vec!["#89b4fa".into(), "0xff112233".into()], 0))
        );
        // A quote (or anything else Lua could act on) refuses the whole gradient.
        for bad in [
            r#"rgba(1)"..os.execute("id").."#,
            "a\"}",
            "x;y",
            "a--b",
            "a[[b",
        ] {
            assert_eq!(split_gradient(bad), None, "{}", bad);
        }
    }

    #[test]
    fn palettes_move_past_a_threshold() {
        let blue = Palette {
            border: vec![[40, 90, 255], [40, 200, 255]],
            accent: [40, 90, 255],
        };
        let near = Palette {
            border: vec![[50, 100, 255], [40, 190, 255]],
            accent: [60, 90, 255],
        };
        let orange = Palette {
            border: vec![[255, 120, 20], [40, 200, 255]],
            accent: [255, 120, 20],
        };
        assert!(!moved(&blue, &near));
        assert!(moved(&blue, &orange));
        // A third colour appearing beside the same two isn't a change.
        let plus = Palette {
            border: vec![[40, 90, 255], [255, 120, 20], [40, 200, 255]],
            accent: [40, 90, 255],
        };
        assert!(!moved(&blue, &plus) && !moved(&plus, &blue));
    }

    #[test]
    fn md5_matches() {
        let hex = |d: [u8; 16]| d.iter().map(|b| format!("{:02x}", b)).collect::<String>();
        assert_eq!(hex(md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(
            hex(md5(b"The quick brown fox jumps over the lazy dog")),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
        assert_eq!(hex(md5(&[b'a'; 100])), "36a92cc94a9e0fa21f625f8bfb007adf");
    }

    #[test]
    fn base64_matches() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"hello world"), "aGVsbG8gd29ybGQ=");
    }

    #[test]
    fn palette_from_two_hues() {
        // Two thirds blue, one third orange, on black.
        let mut px = vec![];
        for i in 0..3000 {
            let c: [u8; 3] = match i % 3 {
                0 | 1 => [40, 90, 255],
                _ => [255, 120, 20],
            };
            px.extend_from_slice(&[c[0], c[1], c[2], 255]);
            px.extend_from_slice(&[0, 0, 0, 255]);
        }
        let p = from_pixels(&px).unwrap();
        assert_eq!(p.border.len(), 2);
        // The accent is the dominant hue: blue.
        assert!(p.accent[2] > p.accent[0], "{:?}", p.accent);
        assert!(from_pixels(&[0, 0, 0, 255].repeat(100)).is_none());
    }

    #[test]
    fn recolours_theme_files() {
        let t = Theme {
            colors: "accent = \"#9b4dff\"\nhyprland_active_border = \"rgba(f2337fee) rgba(9b4dffee) 45deg\"\n".into(),
            shell: "active-border = \"rgba(f2337fee) rgba(9b4dffee) 45deg\"\nselected-text = \"#9b4dff\"\n".into(),
            accent: "#9b4dff".into(),
            border: "rgba(f2337fee) rgba(9b4dffee) 45deg".into(),
        };
        let p = Palette {
            border: vec![[0x3e, 0xe8, 0xb0], [0x2f, 0xb4, 0xf5]],
            accent: [0x2f, 0xb4, 0xf5],
        };
        let (c, s) = t.recoloured(&p);
        assert!(c.contains("accent = \"#2fb4f5\""), "{}", c);
        assert!(c.contains("rgba(3ee8b0ee) rgba(2fb4f5ee) 45deg"), "{}", c);
        assert!(s.contains("selected-text = \"#2fb4f5\""), "{}", s);
        assert!(!s.contains("f2337f"), "{}", s);
        let (stops, angle) = split_gradient(&gradient(&p)).unwrap();
        assert_eq!(angle, 45);
        assert_eq!(
            lua(&stops, angle),
            "hl.config({ general = { col = { active_border = { colors = { \"rgba(3ee8b0ee)\", \"rgba(2fb4f5ee)\" }, angle = 45 } } }, group = { col = { border_active = { colors = { \"rgba(3ee8b0ee)\", \"rgba(2fb4f5ee)\" }, angle = 45 } } } })"
        );
    }
}
