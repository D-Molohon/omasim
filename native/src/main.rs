#![recursion_limit = "256"]
mod apps;
mod battery;
mod behind;
mod blur;
mod broker;
mod camera;
mod colors;
mod config;
mod daemon;
mod export;
mod gpu;
mod image;
mod js;
mod paths;
mod picture;
mod portal;
mod raster;
mod sheet;
mod tiff;
mod vk;
mod wgsl;
mod windows;
mod wl;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};

/// The largest side `--size` takes: 8192 pixels (a 8192x8192 picture is 256 MB to draw).
const MAX_SIDE: u32 = 8192;

/// `--size WxH`, each side 1 to `MAX_SIDE`.
fn picture_size(v: &str) -> (u32, u32) {
    let side = |s: &str| s.parse::<u32>().ok().filter(|n| (1..=MAX_SIDE).contains(n));
    match v.split_once('x').map(|(w, h)| (side(w), side(h))) {
        Some((Some(w), Some(h))) => (w, h),
        _ => {
            eprintln!("omasim: --size is WIDTHxHEIGHT, each 1 to {}", MAX_SIDE);
            std::process::exit(2);
        }
    }
}

const USAGE: &str = "usage: omasim [daemon]   (no word: run the wallpaper; the systemd service does this)\n       omasim help\n       omasim next|prev|status|reload|save\n       omasim screensaver [stop]\n       omasim reset all   (every unsaved change, every formation: the theme as saved)\n       omasim defaults   (every formation and the panel's settings at their defaults, until saved)\n       omasim set KEY VALUE [FORMATION]   (FORMATION: that one's setting, not the one showing; KEY: man omasim lists them, e.g. density, trails, brightness, fps, window_opacity)\n       omasim set KEY VALUE --screen MONITOR   (independent screens: just that monitor; its formation's view settings, particle_shape, window_opacity, fps)\n       omasim reset [FORMATION | --screen MONITOR]   (unsaved changes; no word: the one showing)\n       omasim enable|disable|goto|delete|duplicate FORMATION   (duplicate: a copy named Name_1)\n       omasim rename FORMATION NEW NAME   (up to 20 characters)\n       omasim move FORMATION up|down|first|last\n       omasim performance [on|off|toggle] [--always]   (--always: low battery's switch follows, for good)\n       omasim app add|remove|enable|disable NAME   (programs that turn performance mode on)\n       omasim screens mirror|independent   (one simulation on every monitor, or one each)\n       omasim screen MONITOR FORMATION|follow   (a monitor's own formation, independent screens)\n       omasim gpu [auto|ID]   (list the GPUs, or draw with one: an ID from the list, or auto)\n       omasim hold [on|off|toggle]   (stop or resume the rotation on the current formation; no word: toggle)\n       omasim version   (what it was built and tested with, and the ffmpeg it finds)\n       omasim init [THEME] [--lock-screen]   (make a theme live with Omasim's own formations; --lock-screen: the live lock screen too)\n       omasim uninstall [--purge] [--keep-package]   (undo what init set up, then remove the package; --purge: the settings and every theme's live/ folder too)\n       omasim restore-colors\n       omasim lock-screen [on|off|check|status]   (no word: status; opt-in: the simulation keeps running on the lock screen, through a plugin that loads Omarchy's lock unchanged; off puts Omarchy's own back; on|off --detach: run in the background, as the panel's switch does)\n       omasim import FILE|- [picture flags]   (a .formation.js file, formation code, or a picture or video)\n       omasim image FILE|- [--name NAME] [picture flags]   (a picture or GIF as a turning formation of dots)\n       omasim pick [picture flags]   (choose a picture or GIF in the file picker, and import it)\n         picture flags: --dots N, --layers 1-4, --force (an animation past 7200 frames, at your peril), --density 25-200 (percent), --jitter 0-1 (to 10 in experimental mode): starting values; change them later with omasim set density|jitter N\n       omasim shot <file> <out.png> [--time S] [--size WxH, to 8192] [--fps N] [--distance D] [--height H] [--shape circle|square] [--particles SHARE] [--scale SHARE]\n       omasim still <file> <out.png> [--size WxH] [--distance D] [--height H] [--move-x|y N] [--camera-x|y|z N] [--tilt|--roll DEG] [--zoom N]   (a theme background; colour and time flags: man omasim)\n       omasim clip <file> <outdir> [--from S] [flags as still]   (frames ending on the still, for an intro video)\n       omasim palette <file> [flags as still]   (the border and accent colours it gives, as JSON)\n       omasim bench <file> [--frames N] [--fps N] [--size WxH] [--particles SHARE] [--scale SHARE] [--shape circle|square] [--density 25-200]   (the renderer's cost per frame)\n         <file>: a .formation.js path, e.g. ~/.local/state/omarchy/current/theme/live/6-conduits.formation.js";

/// A known command with its arguments missing or wrong: only its own usage lines.
fn usage_of(command: &str) -> ! {
    let lines = usage_lines(command);
    if lines.is_empty() {
        eprintln!("omasim: no command called {} (omasim help lists them)", command);
        std::process::exit(2);
    }
    eprintln!("omasim {}: missing or unexpected arguments", command);
    for (i, l) in lines.iter().enumerate() {
        eprintln!("{}{}", if i == 0 { "usage: " } else { "       " }, l);
    }
    std::process::exit(2);
}

/// A rendering flag that's missing its value, isn't a number, or isn't known: says which,
/// rather than every command's usage.
fn flag_error<T>(flag: &str, why: &str) -> T {
    eprintln!("omasim: {} {}", flag, why);
    std::process::exit(2);
}

/// `--shape`: circle or square, and nothing else taken quietly as a circle.
fn shape_flag(flag: &str, v: &str) -> bool {
    match v {
        "square" => true,
        "circle" => false,
        _ => flag_error(flag, "is circle or square"),
    }
}

/// The usage lines whose command (`omasim a|b ...`) is `command`.
fn usage_lines(command: &str) -> Vec<&'static str> {
    USAGE
        .lines()
        .map(|l| l.trim_start().trim_start_matches("usage:").trim_start())
        .filter(|l| {
            l.strip_prefix("omasim ")
                .and_then(|r| r.split_whitespace().next())
                .is_some_and(|w| w.trim_start_matches('[').trim_end_matches(']').split('|').any(|c| c == command))
        })
        .collect()
}

/// Sends one command to the running daemon and prints its reply. Exits 1 if no daemon
/// answered or the reply is an error.
/// The daemon's status, if it's running (quietly: None otherwise).
fn daemon_status() -> Option<serde_json::Value> {
    let path = daemon::socket_path();
    if !path.parent().is_some_and(daemon::is_private) {
        return None;
    }
    let mut s = std::os::unix::net::UnixStream::connect(&path).ok()?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok()?;
    s.set_write_timeout(Some(std::time::Duration::from_secs(5))).ok()?;
    s.write_all(b"status\n").ok()?;
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).ok()?;
    serde_json::from_str(line.trim()).ok()
}

/// `omasim gpu`: the GPUs to choose from, the one drawing, and the setting. From the
/// daemon when it runs (it lists those that can draw to this desktop), else from Vulkan.
fn list_gpus() -> i32 {
    struct Row {
        id: String,
        name: String,
        kind: String,
        displays: bool,
        current: bool,
    }
    let status = daemon_status();
    let from_daemon = status
        .as_ref()
        .and_then(|s| s.get("gpus")?.as_array().cloned())
        .filter(|a| !a.is_empty());
    let rows: Vec<Row> = match from_daemon {
        Some(list) => list
            .iter()
            .map(|g| Row {
                id: g["id"].as_str().unwrap_or("").into(),
                name: g["name"].as_str().unwrap_or("").into(),
                kind: g["type"].as_str().unwrap_or("").into(),
                displays: g["displays"].as_bool().unwrap_or(false),
                current: g["current"].as_bool().unwrap_or(false),
            })
            .collect(),
        None => match vk::list() {
            Ok(list) => list
                .into_iter()
                .map(|g| Row {
                    id: g.id,
                    name: g.name,
                    kind: g.kind.into(),
                    displays: g.displays,
                    current: false,
                })
                .collect(),
            Err(e) => {
                eprintln!("omasim: {}", e);
                return 1;
            }
        },
    };
    if rows.is_empty() {
        eprintln!("omasim: no Vulkan 1.3 GPU ({})", crate::vk::DRIVER_HINT);
        return 1;
    }
    let width = rows.iter().map(|r| r.id.len()).max().unwrap_or(0);
    for r in &rows {
        let monitors = if r.displays { ", monitors" } else { "" };
        let mark = if r.current { "   <- drawing" } else { "" };
        println!("  {:width$}  {}  ({}{}){}", r.id, r.name, r.kind, monitors, mark);
    }
    let setting = status
        .as_ref()
        .and_then(|s| s["gpu"].as_str().map(String::from))
        .unwrap_or_else(daemon::configured_gpu);
    println!("gpu = \"{}\"   (omasim gpu ID to choose one, omasim gpu auto to let Omasim)", setting);
    0
}

fn client(cmd: &str) -> i32 {
    match ask(cmd) {
        Ok(line) if cmd == "status" => {
            println!("{}", line);
            exit_code(&line)
        }
        Ok(line) => report(&line),
        Err(code) => code,
    }
}

/// Sends one command to the running daemon and returns its reply, or the exit code
/// after saying why there's none.
fn ask(cmd: &str) -> Result<String, i32> {
    // A command is one line to the daemon: a new line (or any control character) in an
    // argument would end it early and start another.
    if cmd.chars().any(char::is_control) {
        eprintln!("omasim: arguments can't contain new lines or other control characters");
        return Err(2);
    }
    let path = daemon::socket_path();
    if !path.parent().is_some_and(daemon::is_private) {
        eprintln!(
            "omasim: {} isn't a private folder of yours, so the daemon isn't asked",
            path.parent().unwrap_or(&path).display()
        );
        return Err(1);
    }
    let Ok(mut s) = std::os::unix::net::UnixStream::connect(&path) else {
        eprintln!("omasim: the daemon isn't running (systemctl --user start omasim)");
        return Err(1);
    };
    // A daemon that took the connection and never answers (stopped, wedged, or something
    // else at its socket) doesn't hold the command, or the panel calling it, for good.
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(30)));
    let _ = s.set_write_timeout(Some(std::time::Duration::from_secs(5)));
    let _ = s.write_all(format!("{}\n", cmd).as_bytes());
    let mut line = String::new();
    if let Err(e) = BufReader::new(&s).read_line(&mut line)
        && matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
    {
        eprintln!("omasim: the daemon didn't answer within 30 s");
        return Err(1);
    }
    Ok(line.trim().to_string())
}

/// Prints a reply; 1 if it's empty or an error.
fn report(line: &str) -> i32 {
    // For someone at a terminal, a line saying what happened; for scripts and the panel,
    // which read the output, the daemon's JSON as it is (`omasim status` always gives it).
    let v = serde_json::from_str::<serde_json::Value>(line).ok();
    if unsafe { isatty(1) } == 1
        && let Some(v) = &v
    {
        if let Some(e) = v.get("error").and_then(|e| e.as_str()) {
            eprintln!("omasim: {}", e);
            return 1;
        }
        if let Some(text) = summary(v) {
            println!("{}", text);
            return 0;
        }
    }
    println!("{}", line);
    // Off a terminal the JSON stays on stdout (the panel reads it); an error is also said
    // in words on stderr, for logs and scripts.
    if let Some(e) = v.as_ref().and_then(|v| v.get("error")).and_then(|e| e.as_str()) {
        eprintln!("omasim: {}", e);
    }
    exit_code(line)
}

fn exit_code(line: &str) -> i32 {
    let err = serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(|v| v.get("error").cloned())
        .is_some();
    if line.is_empty() || err { 1 } else { 0 }
}

unsafe extern "C" {
    fn isatty(fd: i32) -> i32;
}

/// A formation's name as one word for the daemon's line ("Ocean Grid" → "ocean-grid",
/// which it finds as the file name without its number).
fn one_word(name: &str) -> String {
    if name.contains(char::is_whitespace) { export::slug(name) } else { name.to_string() }
}

/// A status in a line: what's showing, and whether it's held, paused or has changes to
/// save. None for an answer that isn't a status.
fn summary(v: &serde_json::Value) -> Option<String> {
    let current = v.get("current")?.as_str()?;
    if current.is_empty() {
        return Some("nothing showing: the theme has no live formations".into());
    }
    let title = v["formations"]
        .as_array()
        .and_then(|fs| fs.iter().find(|f| f["current"] == true))
        .and_then(|f| f["title"].as_str())
        .unwrap_or(current);
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    let mut s = format!("showing {} ({} of {})", title, n("index") + 1, n("count"));
    // What a command made, first.
    for (key, what) in [("imported", "added"), ("duplicated", "copied as"), ("renamed", "renamed to")] {
        if let Some(name) = v[key].as_str() {
            s = format!("{} {}; {}", what, name, s);
        }
    }
    if v["held"] == true {
        s.push_str(", held");
    }
    if v["screens_mode"] == "independent" {
        s.push_str(", screens independent");
    }
    if v["performance"] == true {
        s.push_str(", performance mode");
    }
    if v["screensaver"] == true {
        s.push_str(", screensaver");
    }
    if v["paused"] == true {
        match v["pause_reason"].as_str().filter(|r| !r.is_empty()) {
            Some(r) => s.push_str(&format!(", paused ({})", r)),
            None => s.push_str(", paused"),
        }
    }
    if v["unsaved"] == true {
        s.push_str("; unsaved changes (omasim save keeps them)");
    }
    Some(s)
}

/// Hands an export to the daemon: it's copied to a private file first, so stdin works
/// and the daemon never reads from somewhere the user didn't pick. A picture or GIF (its
/// bytes, or a path or file:// URI to one, as a file manager copies it) becomes an image
/// formation.
fn import(src: &str, opts: &image::Options) -> i32 {
    let mut bytes = Vec::new();
    let read = if src == "-" {
        export::read_stdin_capped(picture::MAX_FILE).map(|b| bytes = b)
    } else {
        export::read_capped(std::path::Path::new(src), picture::MAX_FILE).map(|b| bytes = b)
    };
    if let Err(e) = read {
        eprintln!("omasim: {}: {}", src, e);
        return 1;
    }
    if picture::kind(&bytes).is_some() {
        let name = if src == "-" {
            "Pasted image".to_string()
        } else {
            image::name_from_file(src)
        };
        return import_image(&bytes, &name, opts);
    }
    let Ok(text) = String::from_utf8(bytes) else {
        eprintln!("omasim: that isn't formation code or {}", picture::READS);
        return 1;
    };
    if let Some(file) = image_path(&text) {
        return match export::read_capped(std::path::Path::new(&file), picture::MAX_FILE) {
            Ok(b) => import_image(&b, &image::name_from_file(&file), opts),
            Err(e) => {
                eprintln!("omasim: {}: {}", file, e);
                1
            }
        };
    }
    if text.trim().is_empty() {
        // The panel's Import pipes the clipboard in, so its wording is the clipboard's.
        if src == "-" {
            eprintln!("omasim: nothing to import: the input was empty (pipe in formation code or a picture; from the panel, copy one first)");
        } else {
            eprintln!("omasim: nothing to import: {} is empty", src);
        }
        return 1;
    }
    // An image formation file brings its frames file from beside it.
    if let Some(name) = export::native_header(&text).and_then(|(h, _)| h.frames) {
        if src == "-" {
            eprintln!(
                "omasim: an image formation needs its {} too: import the .formation.js file",
                name
            );
            return 1;
        }
        let name = match export::frames_name(&name) {
            Ok(n) => n.to_string(),
            Err(e) => {
                eprintln!("omasim: {}", e);
                return 1;
            }
        };
        let from = std::path::Path::new(src)
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join(&name);
        return match export::read_capped(&from, export::MAX_FRAMES) {
            Ok(frames) => hand_over(&text, &name, &frames),
            Err(e) => {
                eprintln!("omasim: {}: {}", from.display(), e);
                1
            }
        };
    }
    let dir = match private_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("omasim: {}", e);
            return 1;
        }
    };
    let path = dir.join(format!("omasim-import-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    if let Err(e) = paths::write_new(&path, text.as_bytes()) {
        eprintln!("omasim: {}: {}", path.display(), e);
        return 1;
    }
    let reply = ask(&format!("import {}", path.display()));
    // Gone before anything is printed (printing can end the program).
    let _ = std::fs::remove_file(&path);
    match reply {
        Ok(line) => report(&line),
        Err(code) => code,
    }
}

use daemon::private_dir;

/// A single path or file:// URI on the clipboard naming a picture or GIF.
fn image_path(text: &str) -> Option<String> {
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    let line = lines.next()?;
    if lines.next().is_some() {
        return None;
    }
    let path = match line.strip_prefix("file://") {
        // file:///home/... (an empty host), with spaces and the like %-escaped.
        Some(rest) => percent_decode(rest.strip_prefix("localhost").unwrap_or(rest))?,
        None if line.starts_with('/') => line.to_string(),
        None => return None,
    };
    // Enough of the file to see past an SVG's XML declaration and comments; the whole of a
    // smaller file, whose end can matter too (an icon's pictures, a TGA's footer).
    // Only an ordinary file: a pasted /dev/zero or a pipe would otherwise hang the import.
    if !std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    use std::io::Read;
    let mut head = vec![];
    std::fs::File::open(&path)
        .and_then(|f| f.take(picture::SNIFF as u64).read_to_end(&mut head))
        .ok()?;
    if picture::kind(&head).is_none() {
        head = export::read_capped(std::path::Path::new(&path), 64 << 20).ok()?;
    }
    picture::kind(&head).map(|_| path)
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut k = 0;
    while k < b.len() {
        if b[k] == b'%' {
            let hex = std::str::from_utf8(b.get(k + 1..k + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            k += 3;
        } else {
            out.push(b[k]);
            k += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `omasim pick`: the desktop's file picker, then the chosen picture or GIF imported as
/// `omasim image` would. Cancelling prints {"cancelled":true}.
fn pick(opts: &image::Options) -> i32 {
    match portal::pick_image("Choose a picture or GIF for Omasim") {
        Ok(Some(path)) => match export::read_capped(std::path::Path::new(&path), picture::MAX_FILE)
        {
            Ok(b) => import_image(&b, &image::name_from_file(&path), opts),
            Err(e) => {
                eprintln!("omasim: {}: {}", path, e);
                1
            }
        },
        Ok(None) => {
            println!("{{\"cancelled\":true}}");
            0
        }
        Err(e) => {
            eprintln!("omasim: the file picker: {}", e);
            1
        }
    }
}

/// The flags that say how a picture becomes a formation, for `image`, `import` and
/// `pick`: `--name NAME` (`image` only), `--dots N`, `--layers 1-4`, `--force` (an
/// animation past the usual length), `--density 25-200`
/// (percent) and `--jitter 0-1`.
fn picture_flags(
    rest: &[&str],
    name_allowed: bool,
) -> Result<(image::Options, Option<String>), String> {
    let mut o = image::Options::default();
    let mut name = None;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        if *a == "--force" {
            o.force = true;
            continue;
        }
        let known = ["--dots", "--layers", "--density", "--resolution", "--jitter"];
        if !(known.contains(a) || (*a == "--name" && name_allowed)) {
            return Err(format!("unknown option {}", a));
        }
        let v = it.next().ok_or_else(|| format!("{} needs a value", a))?;
        let num = |lo: f64, hi: f64| -> Result<f64, String> {
            v.parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && (lo..=hi).contains(n))
                .ok_or_else(|| format!("{} takes {} to {}", a, lo, hi))
        };
        match *a {
            "--name" if name_allowed => name = Some(v.to_string()),
            "--dots" => o.dots = num(1.0, sheet::MAX_DOTS as f64)?.round() as u32,
            "--layers" => o.layers = num(1.0, image::MAX_LAYERS as f64)?.round() as u32,
            // `--resolution` was its name in 1.1's first builds.
            "--density" | "--resolution" => {
                o.density =
                    num(image::MIN_RESOLUTION as f64, image::MAX_RESOLUTION as f64)?.round() as u32
            }
            "--jitter" => o.jitter = num(0.0, image::MAX_JITTER)?,
            _ => return Err(format!("unknown option {}", a)),
        }
    }
    Ok((o, name))
}

/// `omasim image FILE|- [--name NAME] [picture flags]`
fn image_cmd(src: &str, rest: &[&str]) -> i32 {
    let (opts, name) = match picture_flags(rest, true) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("omasim: {}", e);
            return 2;
        }
    };
    let mut bytes = Vec::new();
    let read = if src == "-" {
        export::read_stdin_capped(picture::MAX_FILE).map(|b| bytes = b)
    } else {
        export::read_capped(std::path::Path::new(src), picture::MAX_FILE).map(|b| bytes = b)
    };
    if let Err(e) = read {
        eprintln!("omasim: {}: {}", src, e);
        return 1;
    }
    let name = name.unwrap_or_else(|| {
        if src == "-" {
            "Pasted image".into()
        } else {
            image::name_from_file(src)
        }
    });
    import_image(&bytes, &name, &opts)
}

/// Makes the formation and its frames file in a private folder, and has the daemon add
/// them to the theme and show them.
fn import_image(bytes: &[u8], name: &str, opts: &image::Options) -> i32 {
    let p = match image::prepare(bytes, name, opts) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("omasim: {}", e);
            return 1;
        }
    };
    if let Some(n) = &p.note {
        eprintln!("omasim: {}", n);
    }
    hand_over(&p.formation, image::FRAMES_FILE, &p.frames)
}

/// Gives the daemon an image formation and its frames file, from a private folder (its
/// commands are split at spaces, and it only reads what the user picked).
fn hand_over(formation_text: &str, frames_name: &str, frames_bytes: &[u8]) -> i32 {
    let dir = match private_dir() {
        Ok(d) => d.join(format!("omasim-image-{}", std::process::id())),
        Err(e) => {
            eprintln!("omasim: {}", e);
            return 1;
        }
    };
    let formation = dir.join("image.formation.js");
    let frames = dir.join(frames_name);
    use std::os::unix::fs::DirBuilderExt;
    // A folder of its own, made fresh (one left by a run that died goes first).
    let _ = std::fs::remove_file(&formation);
    let _ = std::fs::remove_file(&frames);
    let _ = std::fs::remove_dir(&dir);
    let written = std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .and_then(|_| paths::write_new(&frames, frames_bytes))
        .and_then(|_| paths::write_new(&formation, formation_text.as_bytes()));
    let reply = match &written {
        Ok(()) => ask(&format!("import {}", formation.display())),
        Err(_) => Err(1),
    };
    // Gone before anything is printed: printing can end the program (its reader may
    // have gone), and the private files mustn't outlive it.
    let _ = std::fs::remove_file(&formation);
    let _ = std::fs::remove_file(&frames);
    let _ = std::fs::remove_dir(&dir);
    if let Err(e) = written {
        eprintln!("omasim: {}: {}", dir.display(), e);
    }
    match reply {
        Ok(line) => report(&line),
        Err(code) => code,
    }
}

fn shot(file: &str, out: &str, args: &[String]) -> Result<(), String> {
    let (mut time, mut size, mut fps, mut distance, mut height, mut stride, mut scale) = (
        10.0f64,
        (1920u32, 1200u32),
        30.0f64,
        100.0f64,
        0.0f64,
        1u32,
        1.0f64,
    );
    let mut square = false;
    let mut share = 1.0f64;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let v = it.next().unwrap_or_else(|| flag_error(a, "needs a value"));
        match a.as_str() {
            // Every frame up to --time is simulated: an hour at 240 fps at most.
            "--time" => time = config::number(v).unwrap_or_else(|| flag_error(a, "takes a number")).clamp(0.0, 3600.0),
            "--fps" => fps = config::number(v).unwrap_or_else(|| flag_error(a, "takes a number")).clamp(1.0, 240.0),
            "--distance" => distance = v.parse().unwrap_or_else(|_| flag_error(a, "takes a number")),
            "--height" => height = v.parse().unwrap_or_else(|_| flag_error(a, "takes a number")),
            "--shape" => square = shape_flag(a, v),
            // A share of the particles, as performance mode draws them (0.25 = every 4th).
            "--particles" => {
                share = v
                    .parse::<f64>()
                    .unwrap_or_else(|_| flag_error(a, "takes a number"))
                    .clamp(0.02, 1.0);
                stride = (1.0 / share).round() as u32
            }
            // Renders at this share of --size, as performance mode does (the PNG is that size).
            "--scale" => scale = v.parse::<f64>().unwrap_or_else(|_| flag_error(a, "takes a number")).clamp(0.1, 1.0),
            "--size" => size = picture_size(v),
            _ => flag_error(a, "isn't one of its flags (omasim help lists them)"),
        }
    }
    let mut ex = export::load_file(std::path::Path::new(file), &HashMap::new())
        .map_err(|e| e.to_string())?;
    // An image formation is thinned as the daemon thins it, by giving it fewer particles
    // (it samples the picture more coarsely), not by drawing every stride-th.
    if ex.frames.is_some() {
        ex.count = ex.thinned_count(share);
        stride = 1;
    }
    let gpu = vk::Gpu::new(None)?;
    let size = (
        (((size.0 as f64) * scale) as u32).max(1),
        (((size.1 as f64) * scale) as u32).max(1),
    );
    let (w, h) = size;
    let mut cam = camera::Camera::new(distance, height, w as f64 / h as f64);
    let rate = if ex.spins {
        camera::Camera::orbit_rate(ex.spin_rate)
    } else {
        0.0
    };
    let speed = ex.speed;
    let grow = gpu::particle_grow_for(&ex, stride as f64, scale);
    let mut r = gpu::Renderer::new(gpu, ex, w, h)?;
    r.set_thinning(stride, grow);
    r.set_square(square);
    let dt = 1.0 / fps;
    let scratch = r.offscreen(w, h)?;
    for f in 0..(time * fps).round() as u32 {
        let p = gpu::FrameParams {
            time: (f as f64 * dt * speed) as f32,
            dt: dt as f32,
            step_hz: 60.0,
            view_proj: cam.view_proj(),
            gain: 1.0,
            k: 0.0,
        };
        r.frame_offscreen(&scratch, &p)?;
        cam.rotate(rate * dt);
    }
    let p = gpu::FrameParams {
        time: (time * speed) as f32,
        dt: dt as f32,
        step_hz: 60.0,
        view_proj: cam.view_proj(),
        gain: 1.0,
        k: 0.0,
    };
    let px = r.snapshot(&p)?;
    let f = std::fs::File::create(out).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut wr| wr.write_image_data(&px))
        .map_err(|e| e.to_string())
}

/// Renders a formation offscreen with its omasim.toml settings, given as flags:
/// [--distance D] [--height H] [--speed S] [--brightness B] [--highlights K]
/// [--saturation S] [--red|--green|--blue X]
/// [--const NAME=V]... [--size WxH] [--seconds T]. Returns RGBA pixels and the size.
/// Renders a formation offscreen and returns the last frame as RGBA pixels, or with
/// `probe`, the colour probe's pixels (what the daemon samples live), so palettes worked
/// out ahead of time and live ones come from the same view of the frame.
fn render_formation(
    file: &str,
    args: &[String],
    default_size: (u32, u32),
    default_secs: f64,
    dt: f32,
    probe: bool,
    dump: Option<(&std::path::Path, f64)>,
) -> Result<(Vec<u8>, u32, u32), String> {
    let (mut distance, mut height, mut speed, mut gain, mut k) =
        (100.0f64, 0.0f64, 1.0f64, 1.0f32, 0.0f32);
    let (mut size, mut secs) = (default_size, default_secs);
    let (mut shift, mut eye, mut tilt, mut roll, mut zoom) =
        ([0.0f64; 2], [0.0f64; 3], None, 0.0f64, 0.0f64);
    let (mut saturation, mut rgb) = (1.0f64, [1.0f64; 3]);
    let mut consts = HashMap::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let v = it.next().unwrap_or_else(|| flag_error(a, "needs a value"));
        let num = || v.parse::<f64>().unwrap_or_else(|_| flag_error(a, "takes a number"));
        match a.as_str() {
            "--distance" => distance = num(),
            "--height" => height = num(),
            "--move-x" => shift[0] = num().clamp(-config::MOVE, config::MOVE),
            "--move-y" => shift[1] = num().clamp(-config::MOVE, config::MOVE),
            "--camera-x" => eye[0] = num().clamp(-config::MOVE, config::MOVE),
            "--camera-y" => eye[1] = num().clamp(-config::MOVE, config::MOVE),
            "--camera-z" => eye[2] = num().clamp(-config::MOVE, config::MOVE),
            // Not a number: the tilt distance and height make.
            "--tilt" => {
                tilt = Some(num())
                    .filter(|t| t.is_finite())
                    .map(|t| t.clamp(-180.0, 180.0))
            }
            "--roll" => roll = num().clamp(-180.0, 180.0),
            "--zoom" => zoom = num().clamp(-config::MOVE, config::MOVE),
            "--speed" => speed = num(),
            "--brightness" => gain = num() as f32,
            "--highlights" => k = num() as f32,
            "--saturation" => saturation = num().clamp(0.0, 2.0),
            "--red" => rgb[0] = num().clamp(0.0, 2.0),
            "--green" => rgb[1] = num().clamp(0.0, 2.0),
            "--blue" => rgb[2] = num().clamp(0.0, 2.0),
            "--seconds" => secs = num().clamp(0.5, 120.0),
            "--size" => size = picture_size(v),
            "--const" => {
                let (n, x) = v.split_once('=').unwrap_or_else(|| flag_error(a, "is NAME=NUMBER"));
                consts.insert(n.to_string(), x.parse::<f64>().unwrap_or_else(|_| flag_error(a, "takes a number")));
            }
            _ => flag_error(a, "isn't one of its flags (omasim help lists them)"),
        }
    }
    let ex = export::load_file(std::path::Path::new(file), &consts).map_err(|e| e.to_string())?;
    let speed = speed * ex.speed;
    let (spin, spin_speed) = (ex.spins, ex.spin_rate);
    let gpu = vk::Gpu::new(None)?;
    let (w, h) = size;
    let mut cam = camera::Camera::new(distance, height, w as f64 / h as f64);
    (cam.shift, cam.eye) = (shift, eye);
    let f = config::zoom_factor(zoom);
    cam.set_view(distance * f, height * f, tilt);
    cam.roll = roll.to_radians();
    let mut r = gpu::Renderer::new(gpu, ex, w, h)?;
    r.set_tint(saturation, rgb);
    let target = r.offscreen(w, h)?;
    let frames = (secs / dt as f64).round() as u32;
    let mut params = gpu::FrameParams {
        time: 0.0,
        dt,
        step_hz: 60.0,
        view_proj: cam.view_proj(),
        gain,
        k,
    };
    for f in 0..frames {
        params.time = (f as f64 * dt as f64 * speed) as f32;
        if spin {
            cam.rotate(camera::Camera::orbit_rate(spin_speed) * dt as f64);
        }
        params.view_proj = cam.view_proj();
        r.frame_offscreen(&target, &params)?;
        // `omasim clip`: every frame from the start time on, as numbered PNGs.
        if let Some((dir, from)) = dump
            && (f + 1) as f64 * dt as f64 >= from - 1e-6
        {
            let px = r.snapshot(&gpu::FrameParams { dt: 0.0, ..params })?;
            let n = std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0);
            write_png(&dir.join(format!("frame-{:05}.png", n)), &px, w, h)?;
        }
    }
    if probe && let Some(found) = r.probe() {
        return Ok(found);
    }
    let px = r.snapshot(&gpu::FrameParams { dt: 0.0, ..params })?;
    Ok((px, w, h))
}

/// `omasim palette FILE [flags]`: the formation's border and accent colours as JSON
/// ({"border": [...], "accent": "..."} or null), from a small render four seconds in.
/// The daemon runs it in its own process so the work never stalls a frame.
fn palette(file: &str, args: &[String]) -> Result<(), String> {
    // At screen size, as the wallpaper draws it: the probe is the picture as shown.
    let (px, _, _) = render_formation(file, args, (1920, 1200), 4.0, 0.1, true, None)?;
    let hex = |c: [u8; 3]| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
    let out = match colors::from_pixels(&px) {
        Some(p) => {
            serde_json::json!({ "border": p.border.iter().map(|c| hex(*c)).collect::<Vec<_>>(), "accent": hex(p.accent) })
        }
        None => serde_json::Value::Null,
    };
    println!("{}", out);
    Ok(())
}

/// The moment `omasim still` shows: ten seconds in, or for an image formation 15, when
/// it has settled face-on at the start of its second turn.
fn still_time(file: &str) -> f64 {
    let text = export::read_code(std::path::Path::new(file)).unwrap_or_default();
    if export::native_header(&text)
        .and_then(|(h, _)| h.frames)
        .is_none()
    {
        return 10.0;
    }
    // An image formation rests face-on as each turn starts: after one turn, `hold`
    // seconds in (15 in ones made before 1.1's slower turn).
    text.lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("const hold = ")?
                .split(';')
                .next()?
                .trim()
                .parse::<f64>()
                .ok()
        })
        .filter(|h| h.is_finite() && (1.0..=600.0).contains(h))
        .unwrap_or(15.0)
}

/// `omasim still FILE OUT.png [flags]`: the formation's still image, ten seconds in (see
/// `still_time`), for the theme's backgrounds/ (what shows whenever Omasim isn't drawing).
fn still(file: &str, out: &str, args: &[String]) -> Result<(), String> {
    let (px, w, h) = render_formation(
        file,
        args,
        (1920, 1200),
        still_time(file),
        1.0 / 30.0,
        false,
        None,
    )?;
    write_png(std::path::Path::new(out), &px, w, h)
}

/// `omasim clip FILE OUTDIR --from T [flags]`: the frames `omasim still` renders, at 30
/// per second, from T seconds in up to the still's moment (ten seconds, or --seconds),
/// as OUTDIR/frame-NNNNN.png. The last frame is the still, so a video made from them,
/// such as a theme's intro (backgrounds/intros/), ends exactly on the background.
fn clip(file: &str, out: &str, args: &[String]) -> Result<(), String> {
    let mut from = 4.0;
    let mut rest = vec![];
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--from" {
            from = it
                .next()
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or_else(|| flag_error(a, "takes a number"));
        } else {
            rest.push(a.clone());
        }
    }
    let dir = std::path::Path::new(out);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {}", out, e))?;
    if std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0) > 0 {
        return Err(format!("{} isn't empty", out));
    }
    render_formation(
        file,
        &rest,
        (1920, 1200),
        still_time(file),
        1.0 / 30.0,
        false,
        Some((dir, from)),
    )?;
    Ok(())
}

fn write_png(path: &std::path::Path, px: &[u8], w: u32, h: u32) -> Result<(), String> {
    let f = std::fs::File::create(path).map_err(|e| format!("{}: {}", path.display(), e))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut wr| wr.write_image_data(px))
        .map_err(|e| format!("{}: {}", path.display(), e))
}

/// Where Omasim's own formations are installed: $OMASIM_FORMATIONS, then
/// ~/.local/share/omasim/formations, then /usr/share/omasim/formations, then (running from
/// a checkout) the repository's formations/.
pub(crate) fn formations_dir() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut dirs: Vec<PathBuf> = vec![];
    if let Some(d) = std::env::var_os("OMASIM_FORMATIONS") {
        dirs.push(d.into());
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(d) = data {
        dirs.push(d.join("omasim/formations"));
    }
    dirs.push("/usr/share/omasim/formations".into());
    if let Ok(exe) = std::env::current_exe() {
        // native/target/release/omasim → formations/
        if let Some(root) = exe.ancestors().nth(4) {
            dirs.push(root.join("formations"));
        }
    }
    dirs.into_iter().find(|d| d.is_dir())
}

/// The order the starter pack rotates in; anything else follows alphabetically.
const STARTER_ORDER: &[&str] = &[
    "star-tunnel",
    "ocean-grid",
    "dipole-field",
    "breathing-lattice",
    "fibonacci-pulse",
    "hypernova",
    "conduits",
    "omarchy",
];

/// Writes the formations in `src` into the live folder `live` as numbered pages in
/// rotation order, with an omasim.toml holding each one's suggested camera (unless there
/// is one already). Returns the formations' names.
fn lay_out(src: &std::path::Path, live: &std::path::Path) -> Result<Vec<String>, String> {
    use std::path::PathBuf;
    let mut files: Vec<PathBuf> = std::fs::read_dir(src)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(".formation.js"))
        .collect();
    let stem = |p: &PathBuf| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .trim_end_matches(".formation.js")
            .to_string()
    };
    let rank = |p: &PathBuf| {
        STARTER_ORDER
            .iter()
            .position(|n| *n == stem(p))
            .unwrap_or(usize::MAX)
    };
    files.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| stem(a).cmp(&stem(b))));
    if files.is_empty() {
        return Err(format!("no formations in {}", src.display()));
    }
    std::fs::create_dir_all(live).map_err(|e| format!("{}: {}", live.display(), e))?;
    let mut toml = String::from(
        "# omasim: settings for this theme's live wallpaper (see the omasim README).\n",
    );
    let mut names = vec![];
    for (k, f) in files.iter().enumerate() {
        let text = export::read_code(f).map_err(|e| format!("{}: {}", f.display(), e))?;
        if export::native_header(&text).is_none() {
            return Err(format!("{} isn't a formation file", f.display()));
        }
        export::load(&text, &HashMap::new()).map_err(|e| format!("{}: {}", f.display(), e))?;
        let name = format!("{}-{}", k, stem(f));
        paths::replace(
            &live.join(format!("{}{}", name, export::NATIVE_EXT)),
            text.as_bytes(),
        )
        .map_err(|e| e.to_string())?;
        if let Some((h, _)) = export::native_header(&text) {
            // The same suggestions an imported formation's header gives its table.
            for (key, v) in [
                ("distance", h.distance),
                ("height", h.height),
                ("jitter", h.jitter),
                ("density", h.start_density),
            ] {
                if let Some(v) = v {
                    toml =
                        config::Config::update_text(&toml, &name, key, &config::toml_value(key, v));
                }
            }
        }
        names.push(name);
    }
    let toml_path = live.join("omasim.toml");
    if !toml_path.exists() {
        paths::replace(&toml_path, toml.as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(names)
}

/// `omasim init [THEME]`: makes a theme live with Omasim's own formations, so there is
/// something to show straight after installing. The formations go into
/// ~/.config/omarchy/themes/THEME/live/, which Omarchy lays over a built-in theme of the
/// same name, and into the current theme's copy when THEME is the current one. Each
/// formation gets its still from the daemon.
/// Where Omasim's own theme lives, for `omasim init omasim` to install it.
const OMASIM_THEME_URL: &str = "https://github.com/D-Molohon/omarchy-omasim-theme";

fn init(theme: Option<&str>) -> Result<String, String> {
    use std::path::PathBuf;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME isn't set")?);
    let state = home.join(".local/state/omarchy/current");
    let current = std::fs::read_to_string(state.join("theme.name"))
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut current = current;
    let theme = theme.map(String::from).unwrap_or_else(|| current.clone());
    if theme.is_empty() || theme == "." || theme == ".." || theme.contains('/') || theme.starts_with('-') {
        return Err("usage: omasim init [THEME]   (makes THEME, or the current theme, live with Omasim's own formations)".into());
    }
    // Only a theme that exists: one of the user's, or one of Omarchy's own.
    let omarchy = std::env::var_os("OMARCHY_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share/omarchy"));
    let installed = |t: &str| {
        home.join(".config/omarchy/themes").join(t).is_dir()
            || omarchy.join("themes").join(t).is_dir()
    };
    // Omasim's own theme is installed on the way, the way the theme store does it (which
    // also switches to it), so `omasim init omasim` is the whole setup after the package.
    let mut installed_now = false;
    if theme == "omasim" && !installed(&theme) {
        let ok = std::process::Command::new("omarchy-theme-install")
            .arg(OMASIM_THEME_URL)
            .stdin(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok || !installed(&theme) {
            return Err(format!(
                "couldn't install the Omasim theme; install it with omarchy theme install {}",
                OMASIM_THEME_URL
            ));
        }
        installed_now = true;
        current = std::fs::read_to_string(state.join("theme.name"))
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    // Nothing is written through a link: not the theme's folder, not its live/.
    let mine = home.join(".config/omarchy/themes").join(&theme);
    let link = |p: &std::path::Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    if link(&mine) || link(&mine.join("live")) {
        return Err(format!(
            "{} (or its live/) is a link; Omasim doesn't follow links in a theme, so make it a folder of its own",
            mine.display()
        ));
    }
    if !installed(&theme) {
        return Err(format!(
            "there's no theme called {} (see omarchy theme list)",
            theme
        ));
    }
    let src = formations_dir()
        .ok_or("Omasim's formations aren't installed (no /usr/share/omasim/formations)")?;
    let live = home
        .join(".config/omarchy/themes")
        .join(&theme)
        .join("live");
    let has_formations = |d: &PathBuf| {
        std::fs::read_dir(d).is_ok_and(|rd| {
            rd.flatten()
                .any(|e| export::is_formation_file(&e.file_name().to_string_lossy()))
        })
    };
    if has_formations(&live) {
        let mut out = format!("{} is already live: add more with omasim import", theme);
        for note in set_up_desktop(&home) {
            out.push_str(&format!("\n{}", note));
        }
        return Ok(out);
    }
    let names = lay_out(&src, &live)?;
    // The current theme's copy too, so it goes live now rather than at the next
    // `omarchy theme set`.
    if theme == current {
        let copy = state.join("theme/live");
        std::fs::create_dir_all(&copy).map_err(|e| e.to_string())?;
        for e in std::fs::read_dir(&live)
            .map_err(|e| e.to_string())?
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        {
            // Plain files only (a link in the theme isn't followed), and never written
            // through a link in the copy.
            std::fs::read(e.path())
                .and_then(|data| paths::replace(&copy.join(e.file_name()), &data))
                .map_err(|e| e.to_string())?;
        }
    }
    let mut out = format!(
        "{}{} is live with {} formations: {}",
        if installed_now {
            "Installed the Omasim theme. "
        } else {
            ""
        },
        theme,
        names.len(),
        names.join(", ")
    );
    if theme != current {
        out.push_str(&format!("\nSwitch to it with omarchy theme set {}", theme));
    }
    for note in set_up_desktop(&home) {
        out.push_str(&format!("\n{}", note));
    }
    Ok(out)
}

/// The menu's Screensaver item (Super+Escape) launches Omarchy's screensaver directly:
/// the user's menu extensions override it to try Omasim's first, as the idle clone does.
/// An override of that item the user wrote is left alone.
/// `omasim init`'s words: a theme, `--lock-screen`, both (in either order) or neither.
fn init_args<'a>(rest: &[&'a str]) -> Option<(Option<&'a str>, bool)> {
    let lock = rest.contains(&"--lock-screen");
    let others: Vec<&str> = rest.iter().copied().filter(|a| *a != "--lock-screen").collect();
    match others.as_slice() {
        [] => Some((None, lock)),
        [t] if !t.starts_with('-') && rest.len() <= 2 => Some((Some(*t), lock)),
        _ => None,
    }
}

/// init's last line: which lock screen is in use. With `turn_on`, Omasim's live lock
/// screen is switched on first (`omasim lock-screen on`), saying how that went;
/// otherwise, where it isn't on, how to have it.
/// What init says about the lock screen, and whether it went as asked.
fn lock_note(turn_on: bool) -> (String, bool) {
    let ours = || {
        std::env::var_os("HOME")
            .map(|h| std::path::PathBuf::from(h).join(".config/omarchy/plugins/omasim.lock/.omasim-lock"))
            .is_some_and(|m| m.is_file())
    };
    if turn_on {
        let out = std::process::Command::new("omasim-lock-screen")
            .arg("on")
            .stdin(std::process::Stdio::null())
            .output();
        let said = |o: &std::process::Output| {
            let text = String::from_utf8_lossy(if o.status.success() { &o.stdout } else { &o.stderr }).into_owned();
            text.lines()
                .rfind(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .trim_start_matches("omasim-lock-screen: ")
                .to_string()
        };
        return match out {
            Ok(o) if o.status.success() => (format!("Lock screen: {}", said(&o)), true),
            Ok(o) => (format!("Lock screen: not turned on: {} (Omarchy's own lock stays)", said(&o)), false),
            Err(e) => (format!("Lock screen: couldn't run omasim-lock-screen ({}); Omarchy's own lock stays", e), false),
        };
    }
    // Made again from this Omasim if it's an older one's (1.2.6's patched copy of the lock
    // isn't drawn on: its calls went to the lock's own target); nothing happens if current.
    if ours() {
        let _ = std::process::Command::new("omasim-lock-screen")
            .arg("check")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let note = if ours() {
        "Lock screen: Omasim's, the simulation keeps running on it (omasim lock-screen off puts Omarchy's back)"
    } else {
        "Lock screen: Omarchy's. omasim lock-screen on keeps the simulation running on it, with the password field over it"
    };
    (note.into(), true)
}

const MENU_ENTRY: &str = "  // Omasim: its screensaver when the wallpaper is live, Omarchy's otherwise.\n  \"system.screensaver\": {\"icon\":\"\u{f1104}\",\"label\":\"Screensaver\",\"action\":\"omasim-screensaver || omarchy-launch-screensaver force\"},\n";
/// The idle plugin's screensaver command: Omarchy's, and as `omasim init` changes it.
const IDLE_STOCK: &str = "|| omarchy-launch-screensaver\"";
const IDLE_OURS: &str = "|| { omasim-screensaver || omarchy-launch-screensaver; }\"";
/// Where the package puts the bar widget, which init links into Omarchy's plugins.
const WIDGET: &str = "/usr/share/omasim/omarchy-plugin/omasim";
/// What `omasim init` changed that isn't plain to see afterwards, for `omasim uninstall`.
const INIT_NOTES: &str = "omasim/init.toml";

fn menu_screensaver(file: &std::path::Path) -> String {
    const ENTRY: &str = MENU_ENTRY;
    let text = std::fs::read_to_string(file).unwrap_or_default();
    if text.contains("omasim-screensaver") {
        return "Menu: Screensaver is already Omasim's while the theme is live".into();
    }
    if text.contains("\"system.screensaver\"") {
        return format!("Menu: Screensaver left as set in {}", file.display());
    }
    let new = match text.trim_end().rfind('}') {
        Some(i) => format!("{}{}{}", &text[..i], ENTRY, &text[i..]),
        None if text.trim().is_empty() => format!("{{\n{}}}\n", ENTRY),
        None => return format!("Menu: {} isn't a JSONC object; left alone", file.display()),
    };
    let written = file.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok())
        && paths::replace(file, new.as_bytes()).is_ok();
    if written {
        "Menu: Screensaver starts Omasim's while the theme is live, Omarchy's otherwise".into()
    } else {
        format!("Menu: couldn't write {}", file.display())
    }
}

#[cfg(test)]
mod menu_tests {
    #[test]
    fn menu_screensaver_goes_into_the_extensions_once() {
        let dir = std::env::temp_dir().join(format!("omasim-menu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let f = dir.join("omarchy-menu.jsonc");
        // Missing file: created.
        assert!(super::menu_screensaver(&f).contains("starts Omasim's"));
        let t = std::fs::read_to_string(&f).unwrap();
        assert!(t.starts_with("{\n") && t.trim_end().ends_with('}') && t.contains("omasim-screensaver"));
        // Again: unchanged.
        assert!(super::menu_screensaver(&f).contains("already"));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), t);
        // Existing file with comments: inserted before the closing brace.
        std::fs::write(&f, "{\n  // mine\n  \"about\": {\"label\":\"A\"},\n}\n").unwrap();
        super::menu_screensaver(&f);
        let t = std::fs::read_to_string(&f).unwrap();
        assert!(t.contains("// mine") && t.find("about").unwrap() < t.find("omasim-screensaver").unwrap());
        assert!(t.trim_end().ends_with('}'));
        // The user's own override of the item: left alone.
        std::fs::write(&f, "{\n  \"system.screensaver\": {\"action\":\"x\"},\n}\n").unwrap();
        assert!(super::menu_screensaver(&f).contains("left as set"));
        assert!(!std::fs::read_to_string(&f).unwrap().contains("omasim"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_takes_a_theme_and_lock_screen_in_either_order() {
        use super::init_args;
        assert_eq!(init_args(&[]), Some((None, false)));
        assert_eq!(init_args(&["omasim"]), Some((Some("omasim"), false)));
        assert_eq!(init_args(&["--lock-screen"]), Some((None, true)));
        assert_eq!(init_args(&["omasim", "--lock-screen"]), Some((Some("omasim"), true)));
        assert_eq!(init_args(&["--lock-screen", "omasim"]), Some((Some("omasim"), true)));
        assert_eq!(init_args(&["a", "b"]), None);
        assert_eq!(init_args(&["--lock"]), None);
        assert_eq!(init_args(&["omasim", "--lock-screen", "x"]), None);
    }

    #[test]
    fn uninstall_takes_out_only_what_init_put_in() {
        let dir = std::env::temp_dir().join(format!("omasim-unmenu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let f = dir.join("omarchy-menu.jsonc");
        // A file init made: gone again.
        super::menu_screensaver(&f);
        assert!(super::menu_unset(&f).unwrap().contains("Omarchy's again"));
        assert!(!f.exists());
        // Omarchy's template with the user's own lines: exactly as it was before init.
        let before = "{\n  // mine\n  \"about\": {\"label\":\"A\"},\n}\n";
        std::fs::write(&f, before).unwrap();
        super::menu_screensaver(&f);
        super::menu_unset(&f);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), before);
        // Nothing of Omasim's: untouched, nothing said.
        assert!(super::menu_unset(&f).is_none());
        // A line of the user's own naming omasim-screensaver: left, and said so.
        std::fs::write(&f, "{\n  \"system.screensaver\": {\"action\":\"omasim-screensaver\"},\n}\n").unwrap();
        assert!(super::menu_unset(&f).unwrap().contains("left as it is"));
        assert!(std::fs::read_to_string(&f).unwrap().contains("omasim-screensaver"));

        // The idle clone: the same as Omarchy's but for Omasim's command, or not.
        let (stock, clone) = (dir.join("stock"), dir.join("clone"));
        for d in [&stock, &clone] {
            std::fs::create_dir_all(d.join("sub")).unwrap();
            std::fs::write(d.join("sub/x.qml"), "x").unwrap();
        }
        std::fs::write(stock.join("manifest.json"), "{\"id\":\"omarchy.idle\"}").unwrap();
        std::fs::write(clone.join("manifest.json"), "{\"id\":\"u.idle\"}").unwrap();
        let stock_qml = format!("run(\"a {}", super::IDLE_STOCK);
        std::fs::write(stock.join("Service.qml"), &stock_qml).unwrap();
        std::fs::write(clone.join("Service.qml"), stock_qml.replace(super::IDLE_STOCK, super::IDLE_OURS)).unwrap();
        assert!(super::same_tree(&clone, &stock, "manifest.json", ("Service.qml", &stock_qml)));
        std::fs::write(clone.join("sub/x.qml"), "changed by the user").unwrap();
        assert!(!super::same_tree(&clone, &stock, "manifest.json", ("Service.qml", &stock_qml)));
        std::fs::write(clone.join("sub/x.qml"), "x").unwrap();
        std::fs::write(clone.join("extra.qml"), "added by the user").unwrap();
        assert!(!super::same_tree(&clone, &stock, "manifest.json", ("Service.qml", &stock_qml)));

        // init's notes: once glassy, a later init that finds it glassy doesn't forget.
        let home = dir.join("home");
        super::note_init(&home, false);
        let notes = home.join(".config").join(super::INIT_NOTES);
        assert!(std::fs::read_to_string(&notes).unwrap().contains("= false"));
        super::note_init(&home, true);
        super::note_init(&home, false);
        assert!(std::fs::read_to_string(&notes).unwrap().contains("windows_made_glassy = true"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The rest of a first run, so that installing a theme and running `omasim init` is all
/// it takes: the bar widget linked into Omarchy's plugins and placed in the bar (unless
/// it's already enabled, so a widget the user moved stays put), Omasim as the
/// screensaver, and the user service enabled and started. Each step says what it did; one that can't run (not Omarchy,
/// no systemd) is skipped with the reason.
fn set_up_desktop(home: &std::path::Path) -> Vec<String> {
    use std::process::{Command, Stdio};
    let mut notes = vec![];
    // Set up by an earlier init (one older than its notes, if there are none yet): the
    // widget linked under either name it has had.
    let set_up_before = ["omasim.panel", "omasim"].iter().any(|n| {
        std::fs::read_link(home.join(".config/omarchy/plugins").join(n))
            .is_ok_and(|t| t == std::path::Path::new(WIDGET))
    });
    let had_notes = home.join(".config").join(INIT_NOTES).exists();
    let quiet = |cmd: &str, args: &[&str]| {
        Command::new(cmd)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let output = |cmd: &str, args: &[&str]| {
        Command::new(cmd)
            .args(args)
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };

    // The bar widget.
    let widget = std::path::Path::new(WIDGET);
    let plugins = home.join(".config/omarchy/plugins");
    // Named after the plugin's id, as Omarchy names its own: `omarchy plugin remove`
    // looks the folder name up as the id, and only an enabled plugin it finds by that id
    // is disabled, which is what takes the widget out of the bar. 1.2.1 and earlier
    // named the link `omasim`, so removing it left the widget's bar entry behind; such a
    // link is renamed.
    let link = plugins.join("omasim.panel");
    let old_link = plugins.join("omasim");
    if std::fs::symlink_metadata(&link).is_err()
        && std::fs::read_link(&old_link).is_ok_and(|t| t == widget)
    {
        let _ = std::fs::rename(&old_link, &link);
    }
    let enabled = || {
        output("omarchy-plugin-list", &["--json"])
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| {
                v.as_array()?
                    .iter()
                    .find(|p| p["id"] == "omasim.panel")
                    .map(|p| p["enabled"] == true)
            })
    };
    if !widget.is_dir() || !plugins.parent().is_some_and(|d| d.is_dir()) {
        notes.push(
            "Bar widget: skipped (not an Omarchy desktop, or the widget isn't installed)".into(),
        );
    } else {
        // Something else already at that name isn't Omasim's widget: it's left alone and
        // not put on the bar.
        let ours = |l: &std::path::Path| std::fs::read_link(l).is_ok_and(|t| t == std::path::Path::new(widget));
        let other = std::fs::symlink_metadata(&link).is_ok() && !ours(&link);
        let linked = !other
            && (ours(&link)
                || (std::fs::create_dir_all(&plugins).is_ok()
                    && std::os::unix::fs::symlink(widget, &link).is_ok()));
        if other {
            notes.push(format!(
                "Bar widget: {} is there and isn't Omasim's, so it's left as it is",
                link.display()
            ));
        } else if !linked {
            notes.push(format!(
                "Bar widget: couldn't link it into {}",
                plugins.display()
            ));
        } else if enabled() == Some(true) {
            notes.push("Bar widget: already in the bar".into());
        } else {
            // The shell notices a new plugin folder on its own; asking it to rescan
            // makes that immediate, and the enable is retried while it catches up.
            quiet("omarchy-shell", &["shell", "rescanPlugins"]);
            let mut done = false;
            for _ in 0..10 {
                done = quiet(
                    "omarchy-plugin-enable",
                    &[
                        "omasim.panel",
                        "--section",
                        "right",
                        "--after",
                        "omarchy.tray",
                    ],
                ) || quiet(
                    "omarchy-plugin-enable",
                    &["omasim.panel", "--section", "right"],
                );
                if done {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            notes.push(if done {
                "Bar widget: added to the right of the bar".into()
            } else {
                "Bar widget: linked, but the shell didn't take it; run omarchy plugin enable omasim.panel --section right".into()
            });
        }
    }

    // The screensaver. Omarchy's idle plugin always launches its own screensaver, so
    // Omasim's takes over through Omarchy's way of customising a built-in plugin: a clone
    // (`omarchy plugin clone omarchy.idle`, which then replaces the built-in) whose
    // launch command tries omasim-screensaver first. That exits 1 when the current
    // theme isn't live, so other themes keep Omarchy's screensaver.
    let (ours, stock) = (IDLE_OURS, IDLE_STOCK);
    let idle_clone = || idle_clone(&plugins);
    if !plugins.parent().is_some_and(|d| d.is_dir()) {
        notes.push("Screensaver: skipped (not an Omarchy desktop)".into());
    } else {
        let mut fresh = None;
        let clone = idle_clone().or_else(|| {
            // omarchy-plugin-clone ends with a notification of its own, "Editing Cloned
            // Plugin: Original plugin has been replace by clone", which reads like an
            // error when it pops up during `omasim init`. The clone runs with
            // omarchy-notification-send replaced by a bash function that does nothing,
            // and Omasim says what it did instead.
            let cloned = Command::new("omarchy-plugin-clone")
                .arg("omarchy.idle")
                .env("BASH_FUNC_omarchy-notification-send%%", "() { :; }")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            let clone = idle_clone();
            if cloned {
                fresh = clone
                    .as_ref()
                    .and_then(|d| d.file_name())
                    .map(|n| n.to_string_lossy().into_owned());
            }
            clone
        });
        let service = clone.as_ref().map(|d| d.join("Service.qml"));
        match service.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            None => notes.push(
                "Screensaver: couldn't copy Omarchy's idle plugin; run omarchy plugin clone omarchy.idle".into(),
            ),
            Some(t) if t.contains("omasim-screensaver") => {
                notes.push("Screensaver: already Omasim's while the theme is live".into())
            }
            Some(t) if t.contains(stock) => {
                let p = service.unwrap();
                let written = paths::replace(&p, t.replacen(stock, ours, 1).as_bytes()).is_ok();
                // The shell loads a clone as soon as it appears, usually before this edit
                // lands, and doesn't reload it for a changed file; restarting the shell
                // makes it pick up the new command now rather than at the next login.
                if written {
                    quiet("omarchy-restart-shell", &[]);
                }
                notes.push(if written {
                    "Screensaver: Omasim's while the theme is live, Omarchy's otherwise".into()
                } else {
                    format!("Screensaver: couldn't write {}", p.display())
                });
            }
            Some(_) => notes.push(format!(
                "Screensaver: {} doesn't launch the screensaver the expected way; change its command to omasim-screensaver || omarchy-launch-screensaver",
                service.unwrap().display()
            )),
        }
        // Sent after the shell restart above, which would otherwise take it away.
        if let Some(name) = fresh {
            quiet(
                "omarchy-notification-send",
                &[
                    "-g",
                    "\u{f0379}",
                    "Omasim is the screensaver",
                    &format!(
                        "Idle now runs from a copy, {name}. To undo: omarchy plugin remove {name}"
                    ),
                ],
            );
        }
        notes.push(menu_screensaver(&home.join(".config/omarchy/extensions/omarchy-menu.jsonc")));
    }

    // Glassy windows: terminals with a see-through (65%) background, so the wallpaper shows
    // behind them and the panel's Window opacity slider has something to work on. With
    // Omarchy's default (transparent) they're 96-98.5% opaque and the wallpaper barely
    // shows. Only the default is changed: opaque is a choice the user made.
    let mode = |out: Option<String>| out.map(|s| s.trim().to_string());
    match mode(output("omarchy-hyprland-window-transparency", &[])).as_deref() {
        None => notes.push("Windows: skipped (not an Omarchy desktop)".into()),
        Some("glassy") => {
            // An init older than its notes made them glassy, as far as can be told.
            if set_up_before && !had_notes {
                note_init(home, true);
            }
            notes.push("Windows: already glassy".into())
        }
        Some("transparent") => notes.push(
            if quiet("omarchy-hyprland-window-transparency", &["glassy"]) {
                note_init(home, true);
                "Windows: glassy, so the wallpaper shows behind terminals (omarchy hyprland window transparency transparent undoes it)".into()
            } else {
                "Windows: couldn't make them glassy; run omarchy hyprland window transparency glassy".into()
            },
        ),
        Some(m) => notes.push(format!(
            "Windows: left {} (omarchy hyprland window transparency glassy shows the wallpaper behind terminals)",
            m
        )),
    }
    // Written whatever happened above, so `omasim uninstall` can tell a setup made by
    // this init (which says whether it made the windows glassy) from an older one.
    note_init(home, false);

    // The wallpaper itself.
    let unit = "omasim.service";
    if !quiet("systemctl", &["--user", "cat", unit]) {
        notes.push(
            "Wallpaper: the omasim user service isn't installed; start it with omasim daemon"
                .into(),
        );
    } else if quiet("systemctl", &["--user", "is-active", unit])
        && quiet("systemctl", &["--user", "is-enabled", unit])
    {
        notes.push("Wallpaper: already running".into());
    } else if quiet("systemctl", &["--user", "enable", "--now", unit]) {
        notes.push("Wallpaper: started, and starts with every session".into());
    } else {
        notes.push(
            "Wallpaper: couldn't start the service; see systemctl --user status omasim".into(),
        );
    }
    notes
}

/// The first clone of Omarchy's idle plugin among the user's plugins, if any.
fn idle_clone(plugins: &std::path::Path) -> Option<std::path::PathBuf> {
    std::fs::read_dir(plugins)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|d| {
            !d.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                && std::fs::read_to_string(d.join("manifest.json"))
                    .ok()
                    .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                    .is_some_and(|m| m["omarchy"]["clonedFrom"] == "omarchy.idle")
        })
}

/// Records what init changed (only ever set to true: a second init that finds the
/// windows already glassy keeps the first one's answer).
fn note_init(home: &std::path::Path, made_glassy: bool) {
    let f = home.join(".config").join(INIT_NOTES);
    let was = std::fs::read_to_string(&f).ok();
    if was.as_deref().is_some_and(|t| t.contains("windows_made_glassy = true")) {
        return;
    }
    if was.is_some() && !made_glassy {
        return;
    }
    let _ = f.parent().map(std::fs::create_dir_all);
    let _ = paths::replace(
        &f,
        format!("# What omasim init changed, for omasim uninstall to undo.\nwindows_made_glassy = {}\n", made_glassy).as_bytes(),
    );
}

/// Takes Omasim's entry out of the menu extensions, as `menu_screensaver` put it in; a
/// file that held nothing else (init made it) goes too.
fn menu_unset(file: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    if !text.contains(MENU_ENTRY) {
        return text.contains("omasim-screensaver").then(|| {
            format!("Menu: {} still names omasim-screensaver, in a line of your own; left as it is", file.display())
        });
    }
    let new = text.replacen(MENU_ENTRY, "", 1);
    let empty = new.chars().filter(|c| !c.is_whitespace()).collect::<String>() == "{}";
    let done = if empty {
        std::fs::remove_file(file).is_ok()
    } else {
        paths::replace(file, new.as_bytes()).is_ok()
    };
    Some(if done {
        "Menu: Screensaver is Omarchy's again".into()
    } else {
        format!("Menu: couldn't write {}", file.display())
    })
}

/// Whether two folders hold the same files (no links), `skip` left out, `changed` read
/// as given rather than from `a`.
fn same_tree(a: &std::path::Path, b: &std::path::Path, skip: &str, changed: (&str, &str)) -> bool {
    fn files(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) -> bool {
        let Ok(rd) = std::fs::read_dir(dir) else { return false };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { return false };
            if t.is_dir() {
                if !files(root, &e.path(), out) {
                    return false;
                }
            } else if t.is_file() {
                out.push(e.path().strip_prefix(root).unwrap_or(&e.path()).to_string_lossy().into_owned());
            } else {
                return false;
            }
        }
        true
    }
    let (mut fa, mut fb) = (vec![], vec![]);
    if !files(a, a, &mut fa) || !files(b, b, &mut fb) {
        return false;
    }
    fa.retain(|f| f != skip);
    fb.retain(|f| f != skip);
    fa.sort();
    fb.sort();
    fa == fb
        && fa.iter().all(|f| {
            let mine = if f == changed.0 {
                Some(changed.1.as_bytes().to_vec())
            } else {
                std::fs::read(a.join(f)).ok()
            };
            mine.is_some() && mine == std::fs::read(b.join(f)).ok()
        })
}

/// `omasim uninstall`: undoes what `omasim init` set up, in the user's own session, and
/// then removes the package (unless `keep_package`; the package's removal runs it that
/// way for each signed-in user, so `pacman -R omasim` alone cleans up too). What's the
/// user's own stays: an idle clone they changed, a menu line they wrote, their settings
/// and their themes' formations (unless `purge`).
fn uninstall(purge: bool, keep_package: bool) -> i32 {
    use std::process::{Command, Stdio};
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        eprintln!("omasim: HOME isn't set");
        return 1;
    };
    let quiet = |cmd: &str, args: &[&str]| {
        Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let output = |cmd: &str, args: &[&str]| {
        Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let is_link = |p: &std::path::Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    let mut notes: Vec<String> = vec![];
    let omarchy = home.join(".config/omarchy");
    let plugins = omarchy.join("plugins");

    // The live lock screen first, while its script is still there.
    let hooks = ["post-update.d", "post-boot.d"].map(|d| omarchy.join("hooks").join(d).join("omasim-lock"));
    if plugins.join("omasim.lock").exists() || hooks.iter().any(|h| h.exists()) {
        match output("omasim-lock-screen", &["off"]) {
            Some(o) => notes.push(format!("Lock screen: {}", o.trim().trim_start_matches("omasim-lock-screen: "))),
            // Nothing is removed yet: stopping here keeps the package's script for the
            // lock plugin, rather than leave Omarchy's lock switched off for a plugin nothing updates.
            None => {
                eprintln!("omasim: the live lock screen couldn't be turned off (the session is locked, or the shell can't say), so nothing was undone; run omasim uninstall again once unlocked");
                return 1;
            }
        }
    }
    let _ = std::fs::remove_file(plugins.join(".omasim-lock-screen.lock"));

    // The bar widget: disabled by its id (which takes it out of the bar), then its link,
    // under either name an install gave it.
    let links: Vec<_> = ["omasim.panel", "omasim"]
        .iter()
        .map(|n| plugins.join(n))
        .filter(|l| std::fs::read_link(l).is_ok_and(|t| t == std::path::Path::new(WIDGET)))
        .collect();
    let shell_json = omarchy.join("shell.json");
    let on_bar = || std::fs::read_to_string(&shell_json).is_ok_and(|t| t.contains("\"omasim.panel\""));
    if !links.is_empty() || on_bar() {
        quiet("omarchy-plugin-disable", &["omasim.panel"]);
        for l in &links {
            let _ = std::fs::remove_file(l);
        }
        quiet("omarchy-shell", &["shell", "rescanPlugins"]);
        notes.push(if on_bar() {
            "Bar widget: link removed, but the shell didn't take it off the bar (is it running?); omarchy plugin disable omasim.panel does".into()
        } else {
            "Bar widget: removed from the bar".into()
        });
    }

    // The screensaver: init's idle clone goes if it's still just Omarchy's with Omasim's
    // command; one the user changed since keeps their changes, with Omarchy's command back.
    if let Some(clone) = idle_clone(&plugins).filter(|d| !is_link(d)) {
        let service = clone.join("Service.qml");
        let text = std::fs::read_to_string(&service).unwrap_or_default();
        let id = std::fs::read_to_string(clone.join("manifest.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|m| m["id"].as_str().map(String::from))
            .unwrap_or_default();
        if text.contains(IDLE_OURS) && !id.is_empty() {
            let reverted = text.replacen(IDLE_OURS, IDLE_STOCK, 1);
            let stock = output("omarchy-plugin-catalog", &[])
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| {
                    v.as_array()?
                        .iter()
                        .find(|p| p["id"] == "omarchy.idle")
                        .and_then(|p| p["sourceDir"].as_str().map(std::path::PathBuf::from))
                });
            let untouched = stock.is_some_and(|s| same_tree(&clone, &s, "manifest.json", ("Service.qml", &reverted)));
            if untouched {
                quiet("omarchy-plugin-disable", &[&id]);
                let gone = std::fs::remove_dir_all(&clone).is_ok();
                quiet("omarchy-shell", &["shell", "rescanPlugins"]);
                notes.push(if gone {
                    format!("Screensaver: Omarchy's again ({} removed, Omarchy's idle plugin back)", id)
                } else {
                    format!("Screensaver: couldn't remove {}; omarchy plugin remove {} --yes does", clone.display(), id)
                });
            } else if paths::replace(&service, reverted.as_bytes()).is_ok() {
                notes.push(format!(
                    "Screensaver: Omarchy's again from the next login (or omarchy restart shell); {} has changes of yours, so it stays",
                    id
                ));
            } else {
                notes.push(format!("Screensaver: couldn't write {}", service.display()));
            }
        }
    }
    if let Some(n) = menu_unset(&omarchy.join("extensions/omarchy-menu.jsonc")) {
        notes.push(n);
    }

    // Glassy windows, if init made them so (a setup older than its notes: as its README
    // said to undo it).
    let init_notes = std::fs::read_to_string(home.join(".config").join(INIT_NOTES)).ok();
    let made_glassy = init_notes.as_deref().is_none_or(|t| t.contains("windows_made_glassy = true"));
    let was_set_up = init_notes.is_some() || !links.is_empty();
    if made_glassy
        && was_set_up
        && output("omarchy-hyprland-window-transparency", &[]).is_some_and(|m| m.trim() == "glassy")
    {
        notes.push(if quiet("omarchy-hyprland-window-transparency", &["transparent"]) {
            "Windows: as Omarchy has them again".into()
        } else {
            "Windows: couldn't change them back; omarchy hyprland window transparency transparent does".into()
        });
    }

    // The wallpaper: stopping it puts the theme's colours and Hyprland's blur back.
    let unit = "omasim.service";
    if quiet("systemctl", &["--user", "cat", unit])
        && (quiet("systemctl", &["--user", "is-enabled", unit]) || quiet("systemctl", &["--user", "is-active", unit]))
    {
        notes.push(if quiet("systemctl", &["--user", "disable", "--now", unit]) {
            "Wallpaper: stopped, and no longer starts with the session".into()
        } else {
            "Wallpaper: couldn't stop it; systemctl --user disable --now omasim does".into()
        });
    }
    let _ = std::fs::remove_file(daemon::socket_path());
    // The session's runtime folder goes at logout anyway; Omasim's things in it go now:
    // the lock screen's stills folder and the lock-screen script's lock file.
    if let Some(run) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(std::path::PathBuf::from) {
        let stills = run.join("omasim");
        if is_link(&stills) {
            let _ = std::fs::remove_file(&stills);
        } else if stills.is_dir() {
            let _ = std::fs::remove_dir_all(&stills);
        }
        let _ = std::fs::remove_file(run.join("omasim-lock-screen.lock"));
    }

    // What's the user's own: kept unless asked.
    let themes = omarchy.join("themes");
    let live: Vec<_> = std::fs::read_dir(&themes)
        // Not through a theme folder that's a link (a checkout linked in: its live/ may be
        // the only copy), and only a live/ that's Omasim's (formations or omasim.toml in it).
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path().join("live"))
                .filter(|l| {
                    std::fs::read_dir(l).is_ok_and(|mut rd| {
                        rd.any(|f| f.is_ok_and(|f| {
                            let n = f.file_name().to_string_lossy().into_owned();
                            n == "omasim.toml" || n.ends_with(".formation.js")
                        }))
                    }) || is_link(l)
                })
                .collect()
        })
        .unwrap_or_default();
    // Where the daemon keeps them: $XDG_CONFIG_HOME/omasim when that's set.
    let settings = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
        .join("omasim");
    if purge {
        let remove = |p: &std::path::Path| {
            if is_link(p) || p.is_file() {
                std::fs::remove_file(p).is_ok()
            } else {
                std::fs::remove_dir_all(p).is_ok()
            }
        };
        let mut gone = 0;
        for l in &live {
            gone += remove(l) as usize;
        }
        let copy = home.join(".local/state/omarchy/current/theme/live");
        if std::fs::symlink_metadata(&copy).is_ok() {
            remove(&copy);
        }
        if std::fs::symlink_metadata(&settings).is_ok() {
            remove(&settings);
        }
        notes.push(format!("Purged: Omasim's settings and the live/ folders of {} theme(s)", gone));
        let current = std::fs::read_to_string(home.join(".local/state/omarchy/current/theme.name")).unwrap_or_default();
        if themes.join("omasim").is_dir() {
            if current.trim() == "omasim" {
                notes.push("Theme: Omasim is the current theme, so it stays; switch to another, then omarchy theme remove omasim".into());
            } else if quiet("omarchy-theme-remove", &["omasim"]) {
                notes.push("Theme: Omasim removed".into());
            }
        }
    } else if !live.is_empty() || settings.exists() {
        let names: Vec<_> = live
            .iter()
            .filter_map(|l| l.parent()?.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        let _ = std::fs::remove_file(home.join(".config").join(INIT_NOTES));
        notes.push(format!(
            "Kept: your settings (~/.config/omasim){} (omasim uninstall --purge removes them)",
            if names.is_empty() { String::new() } else { format!(" and the formations of {}", names.join(", ")) }
        ));
    }
    if notes.is_empty() {
        notes.push("Nothing of Omasim's to undo".into());
    }
    for n in &notes {
        println!("{}", n);
    }

    if keep_package || !quiet("pacman", &["-Q", "omasim"]) {
        return 0;
    }
    println!("Removing the package: sudo pacman -R omasim");
    let err = std::os::unix::process::CommandExt::exec(Command::new("/usr/bin/sudo").args(["/usr/bin/pacman", "-R", "omasim"]));
    eprintln!("omasim: sudo: {}; remove it with sudo pacman -R omasim", err);
    1
}

fn cpu_ticks() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let f: Vec<&str> = s
        .rsplit(')')
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    f.get(11).and_then(|u| u.parse::<f64>().ok()).unwrap_or(0.0)
        + f.get(12).and_then(|u| u.parse::<f64>().ok()).unwrap_or(0.0)
}

/// Renderer cost without Wayland: CPU and wall time per frame, drawing offscreen.
fn bench(file: &str, args: &[String]) -> Result<(), String> {
    let (mut frames, mut size, mut fps) = (600u32, (1920u32, 1200u32), 15.0f64);
    let (mut share, mut scale, mut square, mut density) = (1.0f64, 1.0f64, false, 100.0f64);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let v = it.next().unwrap_or_else(|| flag_error(a, "needs a value"));
        match a.as_str() {
            "--frames" => frames = v.parse::<u32>().unwrap_or_else(|_| flag_error(a, "takes a number")).clamp(1, 100_000),
            "--fps" => fps = config::number(v).unwrap_or_else(|| flag_error(a, "takes a number")).clamp(1.0, 240.0),
            // The share of the formation's particles drawn, as `particles` and performance
            // mode set it, and the share of the resolution rendered.
            "--particles" => {
                share = v
                    .parse::<f64>()
                    .unwrap_or_else(|_| flag_error(a, "takes a number"))
                    .clamp(0.02, 1.0)
            }
            "--scale" => scale = v.parse::<f64>().unwrap_or_else(|_| flag_error(a, "takes a number")).clamp(0.1, 1.0),
            "--shape" => square = shape_flag(a, v),
            // The Density setting, 25 to 200 (percent).
            "--density" => {
                density = config::number(v)
                    .unwrap_or_else(|| flag_error(a, "takes a number"))
                    .clamp(25.0, 200.0)
            }
            "--size" => size = picture_size(v),
            _ => flag_error(a, "isn't one of its flags (omasim help lists them)"),
        }
    }
    let mut ex = export::load_file(std::path::Path::new(file), &HashMap::new())
        .map_err(|e| e.to_string())?;
    let sparse = 1.0 / share;
    ex.count = ex.count_for(density, share);
    let gpu = vk::Gpu::new(None)?;
    let (w, h) = (
        (((size.0 as f64) * scale) as u32).max(1),
        (((size.1 as f64) * scale) as u32).max(1),
    );
    let cam = camera::Camera::new(100.0, 0.0, w as f64 / h as f64);
    let grow = gpu::particle_grow_for(&ex, sparse, scale);
    let mut r = gpu::Renderer::new(gpu, ex, w, h)?;
    r.set_thinning(1, grow);
    r.set_square(square);
    let target = r.offscreen(w, h)?;
    let dt = 1.0 / fps;
    let run = |r: &mut gpu::Renderer, n: u32, from: u32| -> Result<(), String> {
        for f in from..from + n {
            let p = gpu::FrameParams {
                time: (f as f64 * dt) as f32,
                dt: dt as f32,
                step_hz: 60.0,
                view_proj: cam.view_proj(),
                gain: 1.0,
                k: 0.0,
            };
            r.frame_offscreen(&target, &p)?;
            r.finish();
        }
        Ok(())
    };
    run(&mut r, 60, 0)?;
    let (c0, t0) = (cpu_ticks(), std::time::Instant::now());
    run(&mut r, frames, 60)?;
    let cpu_ms = (cpu_ticks() - c0) * 1000.0 / 100.0 / frames as f64;
    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0 / frames as f64;
    eprintln!("{}", gpu::Renderer::profile());
    println!(
        "{{\"cpu_ms_per_frame\":{:.3},\"wall_ms_per_frame\":{:.3},\"cpu_pct_at_fps\":{:.2}}}",
        cpu_ms,
        wall_ms,
        cpu_ms * fps / 10.0
    );
    Ok(())
}

/// What this Omasim was built with and tested against, and what it finds installed.
fn version() -> i32 {
    println!("omasim {}", env!("CARGO_PKG_VERSION"));
    println!("built with {}", env!("OMASIM_RUSTC"));
    println!("crates: {}", env!("OMASIM_CRATES"));
    let (min, tested) = (picture::MIN_FFMPEG, picture::TESTED_FFMPEG);
    let found = match picture::ffmpeg_version() {
        Ok(picture::GIT_BUILD) => "a build from ffmpeg's git (works; not the tested version)".to_string(),
        Ok(v) if (v.0, v.1) < min => format!("{}.{}.{} (too old: videos need {}.{} or newer)", v.0, v.1, v.2, min.0, min.1),
        Ok(v) if format!("{}.{}.{}", v.0, v.1, v.2) == tested => format!("{}.{}.{}", v.0, v.1, v.2),
        Ok(v) => format!("{}.{}.{} (works; not the tested version)", v.0, v.1, v.2),
        Err(e) => e,
    };
    println!("ffmpeg: {} (tested with {}; needs {}.{} or newer)", found, tested, min.0, min.1);
    0
}

/// Commands end quietly when what reads their output stops (`omasim status | head`), as
/// other command-line tools do, instead of panicking at the next print. Rust starts every
/// program ignoring SIGPIPE; this puts the default back. Not for the daemon, which must
/// outlive clients that hang up.
fn quiet_on_closed_pipe() {
    unsafe extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    const SIGPIPE: i32 = 13;
    const SIG_DFL: usize = 0;
    // SAFETY: setting a signal's disposition to the default has no preconditions.
    unsafe {
        signal(SIGPIPE, SIG_DFL);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if !matches!(words.as_slice(), [] | ["daemon"]) {
        quiet_on_closed_pipe();
    }
    let code = match words.as_slice() {
        [] | ["daemon"] => {
            let home = std::env::var("HOME").unwrap_or_default();
            match wl::run_daemon(
                std::path::PathBuf::from(home).join(".local/state/omarchy/current"),
            ) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("omasim: {}", e);
                    1
                }
            }
        }
        // Started by the daemon only (broker.rs); not in the usage.
        ["broker", sock] => broker::serve(sock),
        ["version" | "--version"] => version(),
        ["help" | "--help" | "-h"] => {
            println!("{}", USAGE);
            0
        }
        [c @ ("next" | "prev" | "status" | "reload" | "save" | "reset" | "screensaver")] => {
            client(c)
        }
        ["screensaver", "stop"] => client("screensaver stop"),
        // The live lock screen's installer (extras/omasim-lock-screen), opt-in.
        // From the panel's switch: on and off restart the shell the panel runs in, which
        // would take a run started from it down part way, so it runs in the user's service
        // manager instead, on its own, and says so in a notification if it fails. One at a
        // time (the unit's name): a second while one runs is refused.
        ["lock-screen", action @ ("on" | "off"), "--detach"] => {
            let ok = std::process::Command::new("systemd-run")
                .args(["--user", "--collect", "--quiet", "--unit=omasim-lock-screen-switch", "/bin/sh", "-c"])
                .arg(r#"out=$(omasim-lock-screen "$1" 2>&1) || notify-send -a Omasim "Omasim lock screen" "$(printf '%s
' "$out" | tail -n 1 | sed 's/^omasim-lock-screen: //')""#)
                .args(["sh", action])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                0
            } else {
                eprintln!("omasim: the lock screen is still being switched (or systemd-run couldn't start it); try again in a moment");
                1
            }
        }
        ["lock-screen", rest @ ..] => {
            let err = std::os::unix::process::CommandExt::exec(
                std::process::Command::new("omasim-lock-screen").args(rest),
            );
            eprintln!("omasim: omasim-lock-screen: {}", err);
            1
        }
        ["set", k, v] => client(&format!("set {} {}", k, v)),
        // One monitor's own setting, while screens are independent.
        ["set", k, v, "--screen", screen] => client(&format!("set-screen {} {} {}", one_word(screen), k, v)),
        ["reset", "--screen", screen] => client(&format!("reset-screen {}", one_word(screen))),
        // --screen with no monitor after it: not a formation called --screen.
        ["set", _, _, "--screen"] => usage_of("set"),
        ["reset", "--screen"] => usage_of("reset"),
        // One formation's setting, by its file name or the name the panel shows.
        ["set", k, v, name @ ..] if !name.join("").trim().is_empty() => {
            client(&format!("set {} {} {}", k, v, one_word(&name.join(" "))))
        }
        // A formation by its file name, or the name the panel shows ("Ocean Grid").
        [c @ ("enable" | "disable" | "goto" | "delete" | "duplicate"), name @ ..]
            if !name.join("").trim().is_empty() =>
        {
            client(&format!("{} {}", c, name.join(" ")))
        }
        // One word to the daemon: "Ocean Grid" goes as ocean-grid, which finds it.
        ["move", name, dir] => client(&format!("move {} {}", one_word(name), dir)),
        [c @ ("import" | "pick"), rest @ ..] if *c == "pick" || !rest.is_empty() => {
            let (src, flags) = if *c == "pick" {
                ("", rest)
            } else {
                (rest[0], &rest[1..])
            };
            match picture_flags(flags, false) {
                Ok((o, _)) if *c == "pick" => pick(&o),
                Ok((o, _)) => import(src, &o),
                Err(e) => {
                    eprintln!("omasim: {}", e);
                    2
                }
            }
        }
        ["image", src, rest @ ..] => image_cmd(src, rest),
        ["still", file, out, rest @ ..] => match still(
            file,
            out,
            &rest.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        ) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("omasim: {}", e);
                1
            }
        },
        ["clip", file, out, rest @ ..] => match clip(
            file,
            out,
            &rest.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        ) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("omasim: {}", e);
                1
            }
        },
        ["reset", "all"] => client("reset all"),
        ["reset", name @ ..] if !name.join("").trim().is_empty() => {
            client(&format!("reset {}", one_word(&name.join(" "))))
        }
        ["defaults"] => client("defaults"),
        ["rename", name, new @ ..] if !new.is_empty() => {
            let new = new.join(" ");
            if new.trim().is_empty() {
                eprintln!("omasim: rename {} needs a new name", name);
                2
            } else {
                // The daemon checks the name (its length, its letters) and says what's wrong.
                client(&format!("rename {} {}", one_word(name), new))
            }
        }
        ["init", rest @ ..] if init_args(rest).is_some() => {
            let (theme, lock) = init_args(rest).unwrap_or_default();
            match init(theme) {
                Ok(m) => {
                    println!("{}", m);
                    // The theme is live either way; a lock screen asked for and not turned
                    // on goes to stderr, and the exit says so.
                    match lock_note(lock) {
                        (note, true) => {
                            println!("{}", note);
                            0
                        }
                        (note, false) => {
                            eprintln!("{}", note);
                            1
                        }
                    }
                }
                Err(e) => {
                    eprintln!("omasim: {}", e);
                    1
                }
            }
        }
        ["uninstall", rest @ ..]
            if rest.iter().all(|a| matches!(*a, "--purge" | "--keep-package")) =>
        {
            uninstall(rest.contains(&"--purge"), rest.contains(&"--keep-package"))
        }
        ["palette", file, rest @ ..] => match palette(
            file,
            &rest.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        ) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("omasim: {}", e);
                1
            }
        },
        ["performance"] => client("performance toggle"),
        ["hold"] => client("hold toggle"),
        ["hold", arg @ ("on" | "off" | "toggle")] => client(&format!("hold {}", arg)),
        ["screens", m @ ("mirror" | "independent")] => client(&format!("screens {}", m)),
        ["gpu"] | ["gpus"] => list_gpus(),
        ["gpu", choice] => client(&format!("gpu {}", one_word(choice))),
        ["screen", screen, formation] => client(&format!("screen {} {}", screen, one_word(formation))),
        ["performance", arg @ ("on" | "off" | "toggle")] => client(&format!("performance {}", arg)),
        ["performance", arg @ ("on" | "off" | "toggle"), "--always"]
        | ["performance", "--always", arg @ ("on" | "off" | "toggle")] => {
            client(&format!("performance {} --always", arg))
        }
        [
            "app",
            op @ ("add" | "remove" | "enable" | "disable"),
            name @ ..,
        ] if !name.is_empty() => client(&format!("app {} {}", op, name.join(" "))),
        // Puts the theme's own border and accent colours back (the service runs this when
        // it stops, so a formation's palette doesn't outlive the wallpaper).
        ["restore-colors"] => {
            // Blur too, if Omasim had turned it off.
            blur::restore();
            // The lock's own picture, whatever the theme.
            colors::shell_call(&["omasim.lock", "stopDrawing"]);
            let home = std::env::var("HOME").unwrap_or_default();
            // Whatever the theme: the wallpaper no longer drawn over the lock screen, and
            // each window's own border colours back to Hyprland's (a theme Omasim can't
            // read mustn't leave the lock rule on after a crash).
            colors::hypr(&colors::HyprOp::LockRule { on: false, id: None });
            behind::restore_all();
            behind::clear_lock_border();
            match colors::Theme::load(
                &std::path::PathBuf::from(home).join(".local/state/omarchy/current/theme"),
            ) {
                Some(t) => {
                    t.apply_now(None);
                    if unsafe { isatty(1) } == 1 {
                        println!("put the theme's own colours back");
                    }
                    0
                }
                None => {
                    eprintln!(
                        "omasim: the current theme has no colours Omasim can read (its colors.toml: an accent, and a border of hex colours), so there's nothing to restore"
                    );
                    1
                }
            }
        }
        ["shot", file, out, rest @ ..] => match shot(
            file,
            out,
            &rest.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        ) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("omasim: {}", e);
                1
            }
        },
        ["bench", file, rest @ ..] => match bench(
            file,
            &rest.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        ) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("omasim: {}", e);
                1
            }
        },
        // A command's own usage, not every command's.
        ["performance", ..] => {
            eprintln!("usage: omasim performance [on|off|toggle] [--always]");
            2
        }
        ["app", ..] => {
            eprintln!("usage: omasim app add|remove|enable|disable NAME   (programs that turn performance mode on)");
            2
        }
        ["hold", ..] => {
            eprintln!("usage: omasim hold [on|off|toggle]   (no word: toggle)");
            2
        }
        ["screens", ..] => {
            eprintln!("usage: omasim screens mirror|independent");
            2
        }
        [c, ..] => usage_of(c),
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_gives_each_formation_its_headers_camera_and_jitter() {
        let live = std::env::temp_dir().join(format!("omasim-test-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&live);
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../formations");
        let names = lay_out(&src, &live).unwrap();
        let toml = std::fs::read_to_string(live.join("omasim.toml")).unwrap();
        let _ = std::fs::remove_dir_all(&live);
        let omarchy = names.iter().find(|n| n.ends_with("-omarchy")).unwrap();
        let table = toml.split(&format!("[{}]", omarchy)).nth(1).unwrap();
        let table = table.split("\n[").next().unwrap();
        for line in ["distance = 56", "height = 6", "jitter = 0.5"] {
            assert!(table.contains(line), "{} missing from {}", line, table);
        }
    }

    #[test]
    fn a_status_reads_as_one_line_at_a_terminal() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"current":"6-conduits","index":2,"count":8,"held":true,"paused":true,"pause_reason":"performance mode","unsaved":true,
                "formations":[{"name":"6-conduits","title":"Conduits","current":true}]}"#,
        )
        .unwrap();
        assert_eq!(
            summary(&v).unwrap(),
            "showing Conduits (3 of 8), held, paused (performance mode); unsaved changes (omasim save keeps them)"
        );
        assert!(summary(&serde_json::json!({"current": ""})).unwrap().starts_with("nothing showing"));
        // Answers that aren't a status stay JSON.
        assert_eq!(summary(&serde_json::json!({"imported": "x"})), None);
        assert_eq!(picture_size("640x480"), (640, 480));
        let made: serde_json::Value = serde_json::from_str(r#"{"current":"9-pic-1","index":8,"count":9,"imported":"9-pic-1","formations":[]}"#).unwrap();
        assert!(summary(&made).unwrap().starts_with("added 9-pic-1; showing"));
        assert_eq!(one_word("Ocean Grid"), "ocean-grid");
        assert_eq!(one_word("6-conduits"), "6-conduits");
    }

    #[test]
    fn copied_image_files_are_found() {
        let dir = std::env::temp_dir().join(format!("omasim-test-paths-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gif = dir.join("a cat.gif");
        std::fs::write(&gif, b"GIF89a\x01\x00\x01\x00\x00\x00\x00;").unwrap();
        let txt = dir.join("notes.gif");
        std::fs::write(&txt, b"not a gif at all").unwrap();
        let g = gif.display().to_string();
        assert_eq!(image_path(&g), Some(g.clone()));
        assert_eq!(
            image_path(&format!("file://{}\n", g.replace(' ', "%20"))),
            Some(g.clone())
        );
        assert_eq!(
            image_path(&format!(
                "# a comment\r\nfile://localhost{}",
                g.replace(' ', "%20")
            )),
            Some(g.clone())
        );
        // Not a picture, two files, a relative path, or code: not an image.
        assert_eq!(image_path(&txt.display().to_string()), None);
        assert_eq!(image_path(&format!("{}\n{}", g, g)), None);
        assert_eq!(image_path("a cat.gif"), None);
        assert_eq!(image_path("target.set(0, 0, 0);"), None);
        assert_eq!(image_path("file:///bad%zz"), None);
        // A pasted device or pipe is never read (it would never end, or never start).
        assert_eq!(image_path("/dev/zero"), None);
        assert_eq!(image_path("file:///dev/zero"), None);
        let fifo = dir.join("pipe.gif");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(image_path(&fifo.display().to_string()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod usage_tests {
    #[test]
    fn a_commands_usage_is_its_own_lines() {
        let set = super::usage_lines("set");
        assert_eq!(set.len(), 2, "{set:?}");
        assert!(set.iter().all(|l| l.starts_with("omasim set ")));
        assert_eq!(super::usage_lines("enable").len(), 1);
        assert_eq!(super::usage_lines("duplicate").len(), 1);
        assert!(super::usage_lines("nosuch").is_empty());
    }

    /// Every command the usage text lists is in the man page (extras/omasim.1).
    #[test]
    fn man_page_covers_the_commands() {
        let man = include_str!("../../extras/omasim.1");
        let mut commands = vec![];
        for l in super::USAGE.lines() {
            let l = l.trim_start().trim_start_matches("usage:").trim_start();
            if let Some(w) = l.strip_prefix("omasim ").and_then(|r| r.split_whitespace().next()) {
                commands.extend(w.trim_start_matches('[').trim_end_matches(']').split('|').map(str::to_string));
            }
        }
        assert!(commands.len() > 30, "{commands:?}");
        // The whole word: "omasim screen" isn't found in "omasim screens".
        let named = |c: &str| {
            let w = format!("omasim {}", c);
            man.match_indices(&w)
                .any(|(i, _)| !man[i + w.len()..].chars().next().is_some_and(|n| n.is_ascii_alphanumeric() || n == '-'))
        };
        let missing: Vec<_> = commands.iter().filter(|c| !named(c)).collect();
        assert!(missing.is_empty(), "not in extras/omasim.1: {missing:?}");
    }
}
