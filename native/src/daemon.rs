//! The daemon's state, independent of Wayland: the active theme and its exports, the
//! rotation, omasim.toml plus the bar widget's unsaved adjustments, the pause policy, and
//! the control socket's commands. The Wayland side (wl.rs) reads this every frame.

use crate::config::{self, Config, ExportOptions};
use crate::export::{self, Export};
use crate::sheet;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// The formation file being drawn, for the record made if the GPU gets stuck on it.
static DRAWING: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
/// Formations the GPU got stuck on, one mark a line, in the private runtime folder (gone
/// at the next login, when the GPU starts afresh anyway).
const STUCK_FILE: &str = "omasim-stuck";
const STUCK_FILE_MAX: u64 = 64 << 10;
/// Waits over `vk::SLOW_WAIT` before a formation is taken out of the rotation: one could
/// be the machine busy elsewhere, two in one formation's run is the formation.
const SLOW_WAITS: u32 = 2;
/// ...and the second has to come within this long of the first (two resumes a day apart
/// aren't a heavy formation).
const SLOW_WINDOW: Duration = Duration::from_secs(30);
/// How long a plain status may be handed out again rather than built afresh.
const STATUS_REUSE: Duration = Duration::from_millis(250);
/// The most formation files a theme's live/ folder has looked at (each is checked and
/// listed in every status); files past it, by name, are listed as left out.
pub const MAX_FORMATION_FILES: usize = 500;

/// A formation file's name and what's in it: changing it gives it another chance, but the
/// same file copied again (Omarchy setting the theme anew) doesn't.
fn file_mark(path: &Path) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let text = export::read_theme_capped(path, export::MAX_CODE).ok()?;
    // Fixed keys: the same in every run, so a mark made before a restart still matches.
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    Some(format!("{}\t{:016x}", path.file_name()?.to_string_lossy(), h.finish()))
}

/// Files by name, with each one's size and change time (ns).
type Listing = BTreeMap<String, (u64, u128)>;

/// The files directly in a theme's live/ folder that Omasim reads (formations, their
/// frames, omasim.toml), with each one's size and change time.
fn live_listing(dir: &Path) -> Listing {
    let Ok(rd) = std::fs::read_dir(dir) else { return BTreeMap::new() };
    rd.flatten()
        .take(10 * MAX_FORMATION_FILES)
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            // Nor names no theme file has (a new line would forge lines in the log).
            if name.starts_with('.') || name.contains(".omasim-tmp") || name.chars().any(char::is_control) {
                return None;
            }
            // Only the files themselves: a link is never followed (or copied).
            let m = std::fs::symlink_metadata(e.path()).ok().filter(|m| m.is_file())?;
            let t = m.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos();
            Some((name, (m.len(), t)))
        })
        .collect()
}

/// The stuck file's records: a formation's mark, and when (seconds since 1970).
fn stuck_records() -> Vec<(String, u64)> {
    let Ok(dir) = crate::paths::private_dir() else { return vec![] };
    stuck_tail(&dir.join(STUCK_FILE))
        .map(|b| {
            String::from_utf8_lossy(&b)
                .lines()
                .filter_map(|l| {
                    let (mark, at) = l.rsplit_once('\t')?;
                    Some((mark.to_owned(), at.parse().ok()?))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The stuck file's last `STUCK_FILE_MAX` bytes from a whole line on: the newest
/// records, however long the file has grown. Never through a link or blocking on a pipe.
fn stuck_tail(path: &Path) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(0o400000 | 0o4000) // O_NOFOLLOW | O_NONBLOCK
        .open(path)
        .ok()?;
    let len = f.metadata().ok().filter(|m| m.is_file())?.len();
    let from = len.saturating_sub(STUCK_FILE_MAX);
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut b = Vec::new();
    f.take(STUCK_FILE_MAX).read_to_end(&mut b).ok()?;
    if from > 0 {
        let cut = b.iter().position(|&c| c == b'\n').map_or(b.len(), |i| i + 1);
        b.drain(..cut);
    }
    Some(b)
}

fn stuck_marks() -> std::collections::HashSet<String> {
    stuck_records().into_iter().map(|(m, _)| m).collect()
}

/// Times the GPU may get stuck within `STUCK_SPAN` before Omasim stops for good: by then
/// it's the GPU, not one formation, and restarting would only hang it again.
const STUCK_TIMES: usize = 3;
const STUCK_SPAN: u64 = 600;

unsafe extern "C" {
    fn _exit(code: i32) -> !;
}

/// Whether the panel may run `path` as this user: an absolute path whose file and every
/// folder above it belong to root or to us and can't be written by anyone else. A daemon
/// run from a build in a shared folder (/tmp) is then never named for the panel to run,
/// where another user could have put a program in its place.
fn trusted_program(path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(me) = std::fs::metadata("/proc/self").map(|m| m.uid()) else {
        return false;
    };
    let overflow = std::fs::read_to_string("/proc/sys/kernel/overflowuid").ok().and_then(|s| s.trim().parse().ok()).unwrap_or(65534);
    // A sticky folder others may write (/tmp) is fine above it: nobody but the owner of
    // what's in it (root or this user, checked one step down) can rename or replace that.
    path.is_absolute()
        && path.ancestors().all(|p| {
            std::fs::metadata(p).is_ok_and(|m| {
                owner_ok(m.uid(), me, overflow, path) && (m.mode() & 0o022 == 0 || (p != path && m.is_dir() && m.mode() & 0o1000 != 0))
            })
        })
}

/// Root, or this user. The service runs in a user namespace mapping only this user
/// (systemd's sandbox for a user's services), where root's files show as owned by the
/// overflow id: counted as root's for a system program (under /usr, which ProtectSystem
/// keeps read-only), not elsewhere (another user's files show as that id too).
fn owner_ok(uid: u32, me: u32, overflow: u32, program: &Path) -> bool {
    uid == 0 || uid == me || (uid == overflow && program.starts_with("/usr/"))
}

/// What the daemon does when the GPU has been stuck for `vk::STUCK_WAIT`: it records the
/// formation it was drawing, so the service's restart leaves it out, and ends at once
/// (`_exit`: nothing that could wait on the GPU again runs on the way out).
pub fn install_stuck_handler() {
    let _ = crate::vk::ON_STUCK.set(Box::new(|blame| {
        let drawing = DRAWING.lock().ok().and_then(|d| d.clone());
        // "?" when it isn't the formation's doing: counted, but leaves nothing out.
        let mark = drawing.as_deref().filter(|_| blame).and_then(file_mark).unwrap_or_else(|| "?".into());
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let records = stuck_records();
        let recent = records.iter().filter(|(_, at)| now.saturating_sub(*at) < STUCK_SPAN).count() + 1;
        if let Ok(dir) = crate::paths::private_dir() {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            const O_NOFOLLOW: i32 = 0o400000;
            const O_NONBLOCK: i32 = 0o4000;
            let path = dir.join(STUCK_FILE);
            // Grown full: start it again from its newest records, so it keeps working.
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() >= STUCK_FILE_MAX) {
                let keep: String = records.iter().rev().take(200).rev().map(|(m, at)| format!("{}\t{}\n", m, at)).collect();
                let _ = crate::paths::replace(&path, keep.as_bytes());
            }
            // Never through a link, never stuck opening a pipe left at its name.
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600)
                .custom_flags(O_NOFOLLOW | O_NONBLOCK)
                .open(&path)
                && f.metadata().is_ok_and(|m| m.is_file() && m.len() < STUCK_FILE_MAX)
            {
                let _ = writeln!(f, "{}\t{}", mark, now);
            }
        }
        let what = drawing
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| format!(" drawing {}", n.to_string_lossy()))
            .unwrap_or_default();
        if recent >= STUCK_TIMES {
            // Exit 0: the service (Restart=on-failure) stays stopped.
            eprintln!(
                "omasim: the GPU stopped responding {} times in {} minutes{}; Omasim has stopped (systemctl --user restart omasim to try again)",
                recent,
                STUCK_SPAN / 60,
                what
            );
            unsafe { _exit(0) }
        }
        if blame {
            eprintln!(
                "omasim: the GPU has been stuck{}; restarting without that formation",
                what
            );
        } else {
            eprintln!("omasim: the GPU was reset{}; restarting", what);
        }
        unsafe { _exit(1) }
    }));
}

/// The control socket: in the session's runtime folder, or without one a folder of the
/// user's own in /tmp (never a socket in /tmp itself, which every user could reach or
/// take first).
pub fn socket_path() -> PathBuf {
    crate::paths::runtime_dir().join("omasim.sock")
}

pub use crate::paths::{is_private, private_dir};

/// The screensaver's fade, driven by frame time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Saver {
    /// Fading in since `since`.
    In { since: Instant },
    /// Fading out from `from` opacity since `since`.
    Out { since: Instant, from: f64 },
    /// The lock taking hold (Omasim's lock field opened at `since`): the wallpaper covers
    /// the windows in `LOCK_FADE_IN` (10 ms: in effect a cut, which looked best), so the
    /// lock comes up on the wallpaper rather than on the windows. No tracker
    /// window (it isn't Omarchy's screensaver) and input doesn't end it; the lock coming
    /// up does (`State::lock_surface_up`), or `LOCK_FADE_MAX` if it never does.
    Lock { since: Instant },
}

/// How long the wallpaper takes to cover the windows as a lock takes hold: a 10 ms cut,
/// done long before the lock is up, about 0.7 s after its field opens (Omarchy's lock
/// waits for the screens to settle first). Still called the lock's fade in the code.
pub const LOCK_FADE_IN: f64 = 0.01;
/// A lock fade whose lock never came up gives the windows back after this long.
pub const LOCK_FADE_MAX: f64 = 3.0;

pub const FADE_IN: f64 = 2.5;
/// Waking should be immediate: the screensaver and the wallpaper are the same simulation,
/// so there's nothing to catch up, only the overlay to remove.
pub const FADE_OUT: f64 = 0.2;
/// Pointer movement only dismisses after this long (the pointer often drifts as the
/// screensaver starts).
pub const ARM_AFTER: f64 = 1.5;

/// The wallpaper's fade in from black when it first appears: the daemon starting (at
/// login, the shell's own black cover lifts onto it) or a live theme being switched to.
pub const WALL_FADE_IN: f64 = 1.5;

/// The wallpaper's opacity `elapsed` seconds into its fade in from black.
pub fn wall_fade(elapsed: f64) -> f64 {
    ease_in_out_sine(elapsed / WALL_FADE_IN)
}

fn ease_in_out_sine(t: f64) -> f64 {
    -(std::f64::consts::PI * t.clamp(0.0, 1.0)).cos() / 2.0 + 0.5
}

impl Saver {
    /// Current overlay opacity, and whether the fade-out has finished.
    pub fn opacity(&self, now: Instant) -> (f64, bool) {
        match *self {
            Saver::In { since } => (
                ease_in_out_sine((now - since).as_secs_f64() / FADE_IN),
                false,
            ),
            Saver::Out { since, from } => {
                let t = (now - since).as_secs_f64() / (FADE_OUT * from.max(0.05));
                (from * (1.0 - t.clamp(0.0, 1.0)), t >= 1.0)
            }
            Saver::Lock { since } => {
                let t = (now - since).as_secs_f64();
                (ease_in_out_sine(t / LOCK_FADE_IN), t >= LOCK_FADE_MAX)
            }
        }
    }

    /// Omarchy's screensaver (not the lock's fade): it has the tracker window Omarchy's
    /// idle service watches, and input ends it.
    pub fn is_screensaver(&self) -> bool {
        !matches!(self, Saver::Lock { .. })
    }

    /// The lock's fade, carrying on from wherever the screensaver had got to (the idle
    /// timeout locking over it), so it never dips.
    pub fn into_lock(self, now: Instant) -> Saver {
        let (a, _) = self.opacity(now);
        let t = LOCK_FADE_IN * (1.0 - 2.0 * a.clamp(0.0, 1.0)).acos() / std::f64::consts::PI;
        Saver::Lock { since: now - Duration::from_secs_f64(t) }
    }
}

#[derive(Default, Clone, Copy)]
pub struct Cadence {
    pub refresh: f64,
    pub every: u32,
    /// Refreshes per frame on average (a rate that doesn't divide the refresh alternates
    /// whole intervals).
    pub rate: f64,
}

pub struct State {
    state_dir: PathBuf,
    theme_dir: PathBuf,
    /// Where installed themes live (~/.config/omarchy/themes): saves and imports go there
    /// as well as to the active copy.
    pub themes_dir: PathBuf,
    pub theme: String,
    /// Exports the native renderer can draw, in rotation order (file names).
    pub exports: Vec<String>,
    /// Exports it can't, with the reason.
    pub unsupported: Vec<(String, String)>,
    /// Formations that kept the GPU busy for over `vk::SLOW_WAIT` a frame (file marks),
    /// and the slow waits seen since the current one was loaded.
    slow: std::collections::HashSet<String>,
    slow_waits: u32,
    /// The formation (stem) the last slow wait was in, and when.
    slow_last: Option<(String, Instant)>,
    /// The last plain status and when it was built (see `command`).
    status_cache: Option<(Instant, String)>,
    /// Every formation file, supported or not, in rotation order (for the selector).
    ordered: Vec<String>,
    /// Each formation file's `// @name`, where it has one (for the selector).
    titles: HashMap<String, String>,
    pub index: usize,
    file_config: Config,
    pub config: Config,
    live_global: BTreeMap<String, f64>,
    /// Every formation and the panel's own settings back at their defaults, not yet
    /// saved (see `reset_all`): the live settings sit on that rather than the files.
    defaulted: bool,
    /// The particle share the current formation was loaded with.
    /// The formation showing's `seed`, picked from the clock each time one is shown.
    seed: f64,
    /// Reloading the same formation (a setting changed): it keeps its seed and clock.
    reloading: bool,
    /// Hyprland's blur, off while the wallpaper moves.
    blur: crate::blur::Blur,
    live_export: BTreeMap<String, BTreeMap<String, f64>>,
    /// Unsaved settings of each monitor's own, by layer ("DP-3", "DP-3.1-ocean-grid"; see
    /// Config::screen_layers), until saved to config.toml.
    live_screen: BTreeMap<String, BTreeMap<String, f64>>,
    rotation_start: Instant,
    /// The rotation is held: seconds of the countdown left for when it resumes.
    held: Option<f64>,
    /// ~/.config/omasim/config.toml: the global settings.
    config_path: PathBuf,
    /// The GPUs Omasim could draw with, and the one it does (its id), as the renderer
    /// last opened the device: kept while performance mode has it closed.
    pub gpus: Vec<crate::vk::GpuInfo>,
    pub gpu_in_use: Option<String>,
    owe_reason: String,
    pub saver: Option<Saver>,
    pub saver_started: Option<Instant>,
    /// Bumped whenever the formation itself changes (export or const.* overrides).
    pub export_gen: u64,
    /// Frames to reuse while formations reload for a constant's change.
    reuse: export::Decoded,
    loaded: Option<Export>,
    pub backlight: Option<f64>,
    backlight_dev: Option<PathBuf>,
    /// Each screen's density as drawn (`Export::density_of`), set by the renderer.
    pub drawn_density: HashMap<String, f64>,
    signature: String,
    pending_reload: bool,
    /// The installed theme's live/ files as last seen (see `mirror_installed`): the theme's
    /// name, and each file's size and change time.
    installed: Option<(String, Listing)>,
    still: String,
    children: Vec<std::process::Child>,
    pub anim_ms: f64,
    /// Each monitor's formation clock, in seconds (the `time` its formation is drawn at):
    /// the renderer keeps it, for Turn's clock (see `turn_clock`).
    pub screen_anim: HashMap<String, f64>,
    pub cadence: Cadence,
    /// Performance mode: nothing drawn, the GPU renderer released, housekeeping at a minimum.
    pub performance: bool,
    /// What Omasim last sent to Hyprland and the shell: None while the theme's own colours
    /// are untouched, Some(None) after restoring them, Some(Some(p)) for a palette.
    colors_applied: Option<Option<crate::colors::Palette>>,
    /// Monitors whose windows were given their own formation's palette (independent
    /// screens), as last painted; a window event since (`windows_changed`) repaints.
    screen_colors: Vec<(String, crate::colors::Palette)>,
    windows_dirty: bool,
    last_paint: Instant,
    /// Palettes sampled from formations that have none in omasim.toml (None: no colour
    /// worth using, keep the theme's).
    sampled: HashMap<String, Option<crate::colors::Palette>>,
    /// The palette read from the wallpaper as it runs, for the formation named, once it
    /// has drifted from the colours applied.
    live_palette: Option<(String, crate::colors::Palette)>,
    /// A change seen once; it applies if the next reading agrees.
    live_candidate: Option<crate::colors::Palette>,
    last_probe: Instant,
    /// Each window's border coloured by what's behind it (behind.rs): the thread doing
    /// it, started when first needed, and when each screen was last read for it.
    behind: Option<crate::behind::Worker>,
    last_behind: HashMap<String, Instant>,
    /// The screen is locked (owe says so), and whether Hyprland has been told to draw the
    /// wallpaper above the lock screen (None: not told either way since it last loaded
    /// its config).
    locked: bool,
    above_lock: Option<bool>,
    /// The window see-through last given Hyprland (`sync_window_alpha`): None not yet, or
    /// since Hyprland reloaded (which drops runtime rules).
    window_alpha_sent: Option<Option<f64>>,
    /// The lock's surface is up (the plugin's omasim-lock-ready layer opened): see
    /// `lock_rule_wanted`. Cleared with `lock_field_seen`.
    lock_up: bool,
    /// Each screen makes a still of its frame for the lock (see `lock_still_wanted`):
    /// asked for as the lock's field opens, numbered so each screen makes it once.
    lock_still_seq: u64,
    lock_still_at: Option<Instant>,
    /// How many of the lock screen plugin's field panels are open, one per monitor: a
    /// lock is starting or on, with the displays on (they open as a lock is asked for and
    /// as the lock screen wakes, and close as the displays blank and on unlocking).
    /// Hyprland's layer events bring them at once, where owe is asked only every 2 s; the
    /// events don't say which monitor, so they're counted, and a monitor dropping off
    /// while locked (a DisplayPort one asleep) closes its own without closing the rest.
    lock_fields: u32,
    /// A field panel opened during this lock: the lock plugin is Omasim's, so the
    /// wallpaper may go over the lock (see `sync_lock_screen`). Kept through blanking and
    /// monitors coming and going, until owe sees the screen unlocked.
    lock_field_seen: bool,
    /// The shell's lock is Omasim's plugin, as last asked (it alone answers
    /// `omasim.lock borderOn`), and when that was: see `lock_rule_wanted`.
    lock_plugin_ok: bool,
    lock_plugin_asked: Option<Instant>,
    /// When the panel last opened (owe takes a moment to see the displays come on), and
    /// until when owe is asked every half second rather than every 2 s.
    lock_woke: Option<Instant>,
    owe_fast_until: Option<Instant>,
    loaded_at: Instant,
    /// After a theme switch, Omarchy is still recolouring Hyprland and the shell itself.
    colors_hold_until: Instant,
    /// Some once frozen performance mode has put the formation's still up.
    performance_still_path: Option<String>,
    /// The `omasim palette` process working out a formation's colours ahead of time.
    presampling: Option<(String, std::process::Child)>,
    /// The `omasim still` process rendering a still for a formation that has none:
    /// (formation, the PNG it writes, child).
    stilling: Option<(String, PathBuf, std::process::Child)>,
    /// Formations whose still couldn't be rendered (not retried until Omasim restarts).
    no_still: std::collections::HashSet<String>,
    /// The first screen's size in pixels, for generated stills.
    pub screen: (u32, u32),
    /// The monitors' names, in the Wayland side's order (set by it).
    pub outputs: Vec<String>,
    /// Formations given to particular screens (independent screens), compiled: file →
    /// (generation, export).
    pinned: HashMap<String, (u64, Export)>,
    next_gen: u64,
    /// The apps that turned performance mode on by themselves (None: off, or turned on
    /// by hand, which auto mode leaves alone).
    auto_started: Option<Vec<String>>,
    /// Performance mode was turned off by hand while listed apps ran: it stays off until
    /// they have all closed.
    auto_held_off: bool,
    /// Listed apps running at the last scan (switched on, and all of them), and when.
    running_apps: Vec<String>,
    running_listed: Vec<String>,
    last_scan: Option<Instant>,
    /// The processes seen, kept between scans (see apps::Processes).
    procs: crate::apps::Processes,
    /// The battery (None without one), whether it's low, and whether that turned
    /// performance mode on, or the user turned it off by hand while low.
    battery: Option<crate::battery::Reading>,
    battery_low: bool,
    battery_started: bool,
    battery_held_off: bool,
}

/// What the borders and the bar's accent should show.
#[derive(Debug, PartialEq)]
pub enum Wanted {
    Theme,
    Palette(crate::colors::Palette),
    /// The formation has no palette yet: sample one from a frame.
    Sample,
}

fn mtime(p: &Path) -> String {
    std::fs::metadata(p)
        .ok()
        .and_then(|m| m.modified().ok().map(|t| (t, m.len())))
        .map(|(t, len)| {
            format!(
                "{:?}/{}",
                t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default(),
                len
            )
        })
        .unwrap_or_default()
}

fn pick_backlight() -> Option<PathBuf> {
    // The same device the shell's brightness keys use, if omarchy-hw-display names one.
    if let Ok(out) = std::process::Command::new("omarchy-hw-display").output() {
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let p = PathBuf::from("/sys/class/backlight").join(&name);
        if out.status.success() && !name.is_empty() && p.join("brightness").exists() {
            return Some(p);
        }
    }
    let mut all: Vec<_> = std::fs::read_dir("/sys/class/backlight")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    all.sort();
    all.into_iter().next()
}

/// The `gpu` setting as config.toml has it, for opening the first device before the
/// daemon's state (and its theme) is read.
pub fn configured_gpu() -> String {
    let text = export::read_code(&global_config_path()).unwrap_or_default();
    Config::default().with_global(&text, &mut vec![]).gpu
}

/// ~/.config/omasim, or under $XDG_CONFIG_HOME.
pub fn config_dir() -> PathBuf {
    global_config_path().parent().map(Path::to_path_buf).unwrap_or_default()
}

/// ~/.config/omasim/config.toml, or under $XDG_CONFIG_HOME.
fn global_config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_default();
    base.join("omasim/config.toml")
}

fn read_num(p: &Path) -> Option<f64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

impl State {
    pub fn new(state_dir: PathBuf) -> State {
        let theme_dir = state_dir.join("theme");
        let mut s = State {
            state_dir,
            theme_dir,
            themes_dir: std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".config/omarchy/themes"))
                .unwrap_or_default(),
            theme: String::new(),
            slow: Default::default(),
            slow_waits: 0,
            slow_last: None,
            status_cache: None,
            exports: vec![],
            unsupported: vec![],
            ordered: vec![],
            titles: HashMap::new(),
            index: 0,
            file_config: Config::default(),
            gpus: vec![],
            gpu_in_use: None,
            config: Config::default(),
            live_global: BTreeMap::new(),
            defaulted: false,
            seed: 0.0,
            reloading: false,
            blur: Default::default(),
            live_export: BTreeMap::new(),
            live_screen: BTreeMap::new(),
            rotation_start: Instant::now(),
            held: None,
            config_path: if cfg!(test) {
                PathBuf::new()
            } else {
                global_config_path()
            },
            owe_reason: String::new(),
            saver: None,
            saver_started: None,
            export_gen: 0,
            reuse: export::Decoded::new(),
            loaded: None,
            backlight: None,
            backlight_dev: pick_backlight(),
            drawn_density: HashMap::new(),
            signature: String::new(),
            installed: None,
            pending_reload: false,
            still: String::new(),
            children: vec![],
            anim_ms: 0.0,
            screen_anim: HashMap::new(),
            cadence: Cadence::default(),
            performance: false,
            colors_applied: None,
            screen_colors: vec![],
            windows_dirty: false,
            last_paint: Instant::now(),
            sampled: HashMap::new(),
            live_palette: None,
            live_candidate: None,
            last_probe: Instant::now(),
            behind: None,
            last_behind: HashMap::new(),
            locked: false,
            above_lock: None,
            window_alpha_sent: None,
            lock_fields: 0,
            lock_field_seen: false,
            lock_plugin_ok: false,
            lock_plugin_asked: None,
            lock_up: false,
            lock_still_seq: 0,
            lock_still_at: None,
            lock_woke: None,
            owe_fast_until: None,
            loaded_at: Instant::now(),
            colors_hold_until: Instant::now(),
            performance_still_path: None,
            presampling: None,
            stilling: None,
            no_still: Default::default(),
            screen: (1920, 1200),
            outputs: vec![],
            pinned: HashMap::new(),
            next_gen: 1 << 32,
            auto_started: None,
            auto_held_off: false,
            running_apps: vec![],
            running_listed: vec![],
            last_scan: None,
            procs: Default::default(),
            battery: None,
            battery_low: false,
            battery_started: false,
            battery_held_off: false,
        };
        if cfg!(test) {
            // Tests never touch the real ~/.config.
            s.config_path = s.state_dir.join("omasim-config.toml");
        }
        s.signature = s.compute_signature();
        s.reload();
        if s.config.hold {
            s.held = Some(if s.config.hold_left >= 0.0 {
                s.config.hold_left.min(s.config.interval as f64)
            } else {
                s.config.interval as f64
            });
        }
        s.poll_backlight();
        s
    }

    /// The theme's omasim.toml with config.toml over it.
    fn read_config(&mut self) {
        let mut warnings = vec![];
        let theme = export::read_theme_code(&self.live_dir().join("omasim.toml"))
            .map(|t| Config::parse_theme(&t, &mut warnings))
            .unwrap_or_default();
        let global = export::read_code(&self.config_path).unwrap_or_default();
        self.file_config = theme.with_global(&global, &mut warnings);
        for w in warnings {
            eprintln!("omasim: {}", w);
        }
        self.apply_overrides();
    }

    /// Writes config.toml atomically.
    fn write_global(&mut self, edit: impl Fn(String) -> String) -> Result<(), String> {
        let path = self.config_path.clone();
        // Capped and never blocking (a FIFO left at its name would hang the daemon); a
        // file that's there but can't be read is refused, never replaced by an empty one.
        let text = match export::read_code(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("{}: {}", path.display(), e)),
        };
        let text = edit(text);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("couldn't make {}: {}", dir.display(), e))?;
        }
        crate::paths::replace(&path, text.as_bytes())
            .map_err(|e| format!("couldn't write {}: {}", path.display(), e))?;
        self.read_config();
        self.signature = self.compute_signature();
        Ok(())
    }

    /// Holds the rotation on the current formation, or resumes the countdown where it
    /// stopped. Kept in config.toml, so a hold survives restarts.
    fn hold(&mut self, on: bool) -> Result<(), String> {
        if on == self.held.is_some() {
            return Ok(());
        }
        let interval = self.config.interval as f64;
        if on {
            let left = (interval - self.rotation_start.elapsed().as_secs_f64())
                .clamp(0.0, interval)
                .ceil();
            self.held = Some(left);
            self.write_global(|t| {
                Config::update_text(
                    &Config::update_text(&t, "", "hold", "true"),
                    "",
                    "hold_left",
                    &format!("{}", left as i64),
                )
            })
        } else {
            let left = self.held.take().unwrap_or(interval).min(interval);
            self.rotation_start = Instant::now()
                .checked_sub(Duration::from_secs_f64(interval - left))
                .unwrap_or_else(Instant::now);
            self.write_global(|t| Config::update_text(&t, "", "hold", "false"))
        }
    }

    /// A formation chosen by hand while held starts a fresh countdown for when it resumes.
    fn rehold(&mut self) {
        if self.held.is_some() {
            let left = self.config.interval as f64;
            self.held = Some(left);
            let _ = self.write_global(|t| {
                Config::update_text(&t, "", "hold_left", &format!("{}", left as i64))
            });
        }
    }

    fn live_dir(&self) -> PathBuf {
        self.theme_dir.join("live")
    }

    pub fn active(&self) -> bool {
        !self.exports.is_empty()
    }

    fn enabled(&self, file: &str) -> bool {
        !self.config.disabled.contains(export::stem(&file))
    }

    /// Indices of the formations in the rotation.
    fn rotation(&self) -> Vec<usize> {
        (0..self.exports.len())
            .filter(|&i| self.enabled(&self.exports[i]))
            .collect()
    }

    /// A formation by file stem ("4-star-tunnel") or by name without its number
    /// ("star-tunnel"), case-insensitively.
    fn resolve(&self, name: &str) -> Option<String> {
        let want = export::stem(&name).to_lowercase();
        let bare = |f: &str| {
            export::stem(&f)
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .trim_start_matches(['-', '_'])
                .to_lowercase()
        };
        let all = self
            .exports
            .iter()
            .chain(self.unsupported.iter().map(|(f, _)| f));
        // By file name, then without its number, then by the name the panel shows
        // ("Ocean Grid", any case).
        let title = |f: &str| {
            self.titles
                .get(f)
                .cloned()
                .unwrap_or_else(|| export::name_from_stem(export::stem(&f)))
                .to_lowercase()
        };
        let named = name.trim().to_lowercase();
        let slugged = export::slug(name);
        if let Some(f) = all.clone().find(|f| export::stem(&f).to_lowercase() == want) {
            return Some(f.clone());
        }
        // A shown name two formations share (a hand-made copy keeping its @name) is no name
        // at all: `delete` and `rename` mustn't guess, even where one file's name fits.
        // (The command line sends a name with spaces as its slug: star-tunnel.)
        let titled: Vec<&String> = all
            .clone()
            .filter(|f| title(f) == named || (!slugged.is_empty() && export::slug(&title(f)) == slugged))
            .collect();
        if titled.len() > 1 {
            return None;
        }
        // Without its number, likewise only when one file fits (0-halo and 8-halo don't).
        let bared: Vec<&String> = all.clone().filter(|f| bare(f) == want).collect();
        if bared.len() > 1 {
            return None;
        }
        bared
            .first()
            .copied()
            .or(titled.first().copied())
            .or_else(|| all.clone().find(|f| !slugged.is_empty() && bare(f) == slugged))
            .cloned()
    }

    /// Why `resolve` found nothing for `name`: no such formation, or more than one by
    /// that shown name.
    fn not_found(&self, name: &str) -> String {
        let named = name.trim().to_lowercase();
        let twins: Vec<&str> = self
            .exports
            .iter()
            .chain(self.unsupported.iter().map(|(f, _)| f))
            .filter(|f| {
                let bare = export::stem(f).trim_start_matches(|c: char| c.is_ascii_digit()).trim_start_matches(['-', '_']).to_lowercase();
                let title = self.titles.get(*f).cloned().unwrap_or_else(|| export::name_from_stem(export::stem(f)));
                bare == named
                    || title.to_lowercase() == named
                    || (!export::slug(name).is_empty() && export::slug(&title) == export::slug(name))
            })
            .map(export::stem)
            .collect();
        let name = export::shorten(name, 80);
        if twins.len() > 1 {
            format!("more than one formation is called {}: use its file name ({})", name, twins.join(", "))
        } else {
            format!("no formation called {}", name)
        }
    }

    pub fn current_name(&self) -> String {
        self.exports
            .get(self.index)
            .map(|f| export::stem(&f).to_string())
            .unwrap_or_default()
    }

    /// A formation's settings (by stem), with the unsaved adjustments.
    /// A formation's settings as a monitor draws it: with the monitor's own over them while
    /// screens are independent (the same as `options_for` when mirrored).
    pub fn options_on(&self, screen: &str, stem: &str) -> ExportOptions {
        self.config.for_screen(screen, stem)
    }

    pub fn current_options(&self) -> ExportOptions {
        self.config.for_export(&self.current_name())
    }

    /// One simulation for every monitor (the default), or one each.
    pub fn mirrored(&self) -> bool {
        self.config.mirror
    }

    /// The formation file given to a screen of its own, if it has one that isn't simply
    /// the rotation's current one (independent screens only).
    fn pinned_file(&self, screen: &str) -> Option<String> {
        if self.config.mirror || !self.active() {
            return None;
        }
        let (_, name) = self
            .config
            .screen_formations
            .iter()
            .find(|(s, _)| s == screen)?;
        let file = self.resolve(name).filter(|f| self.exports.contains(f))?;
        (Some(&file) != self.exports.get(self.index)).then_some(file)
    }

    /// Compiles the formations given to particular screens (the Wayland side calls this
    /// before drawing); the rotation's own is already loaded.
    pub fn prepare_views(&mut self) {
        let want: Vec<(String, String, String)> = self
            .outputs
            .clone()
            .iter()
            .filter_map(|o| self.view_key(o).map(|(k, f)| (k, f, o.clone())))
            .collect();
        self.pinned.retain(|k, _| want.iter().any(|(w, _, _)| w == k));
        for (key, file, screen) in want {
            if self.pinned.contains_key(&key) {
                continue;
            }
            let stem = export::stem(&file).to_string();
            let consts: HashMap<String, f64> =
                self.config.for_screen(&screen, &stem).consts.into_iter().collect();
            let loaded =
                export::load_file_reusing(&self.live_dir().join(&file), &consts, &self.reuse)
                    .map_err(|e| e.0);
            match loaded.map(|e| self.thinned(e)) {
                Ok(e) => {
                    self.next_gen += 1;
                    self.pinned.insert(key, (self.next_gen, e));
                }
                Err(e) => eprintln!("omasim: {}: {}", file, e),
            }
        }
    }

    /// What a screen shows: its formation, that formation's settings, and a generation
    /// that changes whenever the formation does (a new one flies the particles over).
    pub fn view(&self, screen: &str) -> Option<(u64, &Export, ExportOptions)> {
        let opts = self.config.for_screen(screen, &self.shown_on(screen));
        if let Some((key, _)) = self.view_key(screen)
            && let Some((g, e)) = self.pinned.get(&key)
        {
            return Some((*g, e, opts));
        }
        Some((self.export_gen, self.loaded.as_ref()?, opts))
    }

    /// The settings a monitor has of its own (while screens are independent): its drawing
    /// settings, and its view settings for the formation it shows.
    fn custom_keys(&self, screen: &str, shown: &str) -> Vec<String> {
        if self.config.mirror {
            return vec![];
        }
        [screen.to_string(), format!("{}.{}", screen, shown)]
            .iter()
            .filter_map(|l| self.config.screen_layers.get(l))
            .flat_map(|m| m.keys().cloned())
            .collect()
    }

    /// Sets a setting for one monitor, while screens are independent: one of its drawing
    /// settings (SCREEN_KEYS), or a view setting of the formation it shows, there only. A
    /// machine-wide setting (performance mode, battery, colours) is set for every monitor.
    fn set_screen_option(&mut self, screen: &str, key: &str, value: &str) -> Result<(), String> {
        let key = config::canonical(key);
        if !self.active() {
            return Err("the current theme isn't live".into());
        }
        if !self.outputs.iter().any(|o| o == screen) {
            return Err(format!("no monitor called {} (see omasim status)", shown_name(screen)));
        }
        let drawing = config::SCREEN_KEYS.contains(&key);
        if !drawing && !ExportOptions::default().set(key, 0.0) {
            return self.set_option(key, value);
        }
        // Refused out of range, as the machine-wide one is (a saved value is clamped).
        if key == "fps" && config::number(value).is_some_and(|v| !(1.0..=240.0).contains(&v)) {
            return Err(fps_range_error(key));
        }
        let v = config::screen_value(key, value, drawing)
            .ok_or_else(|| format!("{} can't be {}", key, value))?;
        let shown = self.shown_on(screen);
        // A constant the formation on it declares, or it would change nothing.
        if let Some(c) = key.strip_prefix("const.") {
            let code = self
                .resolve(&shown)
                .and_then(|f| export::read_theme_code(&self.live_dir().join(f)).ok())
                .unwrap_or_default();
            if !crate::image::upgrade(&code).contains(&format!("const {} = ", c)) {
                return Err(format!("{} has no constant {}", shown, c));
            }
        }
        let layer = if drawing { screen.to_string() } else { format!("{}.{}", screen, shown) };
        if key == "const.turning" {
            let clock = self.turn_clock(&self.config.for_screen(screen, &shown), v, self.anim_on(screen));
            self.live_screen.entry(layer.clone()).or_default().insert("const.turn_clock".into(), clock);
        }
        // Constants of its own are compiled into a copy for this monitor (prepare_views,
        // before the next frame); the one it drew before is dropped there once unused.
        let trails_before = self.config.adds_trails(&shown);
        self.live_screen.entry(layer).or_default().insert(key.to_string(), v);
        self.apply_overrides();
        if self.config.adds_trails(&shown) != trails_before {
            self.reload_formations();
        }
        Ok(())
    }

    /// Drops one monitor's unsaved settings of its own (its saved ones stay).
    fn reset_screen(&mut self, screen: &str) {
        let trails = self.trail_frames();
        let prefix = format!("{}.", screen);
        self.live_screen.retain(|l, _| l != screen && !l.starts_with(&prefix));
        self.apply_overrides();
        if self.trail_frames() != trails {
            self.reload_formations();
        }
    }

    /// For each formation on screen (the rotation's, and any monitor's own), whether it's
    /// given trails it doesn't have (`Config::adds_trails`): a change after a reset means
    /// their trails frames come or go, a reload.
    fn trail_frames(&self) -> Vec<bool> {
        let mut stems = vec![self.current_name()];
        stems.extend(self.outputs.iter().map(|o| self.shown_on(o)));
        stems.iter().map(|s| self.config.adds_trails(s)).collect()
    }

    /// The formation a screen shows (its stem): its own, or the rotation's.
    pub fn shown_on(&self, screen: &str) -> String {
        self.pinned_file(screen)
            .map(|f| export::stem(&f).to_string())
            .unwrap_or_else(|| self.current_name())
    }

    /// A screen's own compiled copy of a formation, when it needs one: its own formation,
    /// or the rotation's with constants of its own (they're compiled into the shader).
    /// Screens with the same file and constants share one. None: the rotation's own.
    fn view_key(&self, screen: &str) -> Option<(String, String)> {
        let file = match self.pinned_file(screen) {
            Some(f) => f,
            None if !self.config.mirror && self.active() => {
                let file = self.exports.get(self.index)?.clone();
                let stem = export::stem(&file);
                if self.config.for_screen(screen, stem).consts == self.config.for_export(stem).consts {
                    return None;
                }
                file
            }
            None => return None,
        };
        let consts = self.config.for_screen(screen, export::stem(&file)).consts;
        let sig: Vec<String> = consts.iter().map(|(k, v)| format!("{}={}", k, v)).collect();
        Some((format!("{}#{}", file, sig.join(",")), file))
    }

    /// A monitor's formation clock in seconds: its own while screens are independent, the
    /// shared simulation's when mirrored.
    fn anim_on(&self, screen: &str) -> f64 {
        match self.screen_anim.get(screen) {
            Some(&t) if !self.config.mirror => t,
            _ => self.anim_ms / 1000.0,
        }
    }

    /// A picture's `turn_clock` for Turn set to `turning` (0 holds), from its settings
    /// before, at formation time `anim`: the turn holds at the moment it has reached, and
    /// turning again, carries on from it (it never jumps to where it would have been).
    fn turn_clock(&self, before: &ExportOptions, turning: f64, anim: f64) -> f64 {
        let was = before.consts.get("turning").copied().unwrap_or(1.0) != 0.0;
        let clock = before.consts.get("turn_clock").copied().unwrap_or(0.0);
        let now = turning != 0.0;
        // The turn's own time now: counting while it turned, held while it didn't.
        let reached = if was { anim - clock } else { clock };
        match (was, now) {
            (true, true) | (false, false) => clock,
            (true, false) => reached,
            (false, true) => anim - reached,
        }
    }

    /// A monitor's particle shape: its own while screens are independent, else the global.
    pub fn square_for(&self, screen: &str) -> bool {
        self.config
            .screen_setting(screen, "particle_shape")
            .map(|v| v != 0.0)
            .unwrap_or(self.config.square)
    }

    /// How much of the wallpaper is hidden behind windows on a monitor: its own while screens
    /// are independent. Locked, no windows show: shading where they are would draw their
    /// layout over the lock screen. Only once the lock is up, though: in the 0.7 s from
    /// Omasim's lock field opening to the lock taking hold the windows still show, and
    /// unshaded there the wallpaper brightened behind them just before the lock.
    pub fn window_shade_for(&self, screen: &str) -> f64 {
        let lock_showing = self.locked && (self.lock_up || self.above_lock == Some(true) || !self.lock_field_seen);
        if self.saver.is_some_and(|s| s.is_screensaver()) || lock_showing {
            return 0.0;
        }
        self.config
            .screen_setting(screen, "window_opacity")
            .unwrap_or(self.config.window_shade)
            .clamp(0.0, 1.0)
    }

    /// A monitor's frame-rate cap: its own while screens are independent, within
    /// performance mode's.
    pub fn fps_for(&self, screen: &str) -> f64 {
        let fps = self.config.screen_setting(screen, "fps").unwrap_or(self.config.fps);
        if self.lightened() {
            fps.min(self.config.performance_fps)
        } else {
            fps
        }
    }

    /// Gives a screen its own formation, or (None) puts it back on the rotation. Kept in
    /// config.toml; it applies while screens are independent.
    fn set_screen(&mut self, screen: &str, formation: Option<&str>) -> Result<(), String> {
        // A monitor that's plugged in, or (to put it back) one given a formation before.
        let pinned = self.config.screen_formations.iter().any(|(s, _)| s == screen);
        // A monitor's name as Wayland gives them (eDP-1, HDMI-A-1): it goes into a quoted
        // config.toml line, so nothing that could end or split it.
        if screen.is_empty()
            || screen.len() > 64
            || !screen.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
        {
            return Err(format!("no monitor called {}", shown_name(screen)));
        }
        if !self.outputs.is_empty()
            && !self.outputs.iter().any(|o| o == screen)
            && !(formation.is_none() && pinned)
        {
            return Err(format!("no monitor called {} (there's {})", shown_name(screen), self.outputs.join(", ")));
        }
        let mut list = self.config.screen_formations.clone();
        list.retain(|(s, _)| s != screen);
        if let Some(f) = formation {
            let file = self
                .resolve(f)
                .ok_or_else(|| self.not_found(f))?;
            if !self.exports.contains(&file) {
                return Err(format!("{} can't be drawn by omasim", f));
            }
            list.push((screen.to_string(), export::stem(&file).to_string()));
        }
        let value = format!("\"{}\"", config::format_screens(&list));
        self.write_global(|t| Config::update_text(&t, "", "screen_formations", &value))
    }

    /// Each monitor for the panel: its name, what it shows, and whether that's its own.
    fn screens(&self) -> Vec<Value> {
        self.outputs
            .iter()
            .map(|o| {
                let own = self.pinned_file(o);
                let shown = own
                    .clone()
                    .map(|f| export::stem(&f).to_string())
                    .unwrap_or_else(|| self.current_name());
                // The colours this screen's windows take (see screen_palettes), for the
                // panel to wear the same when it opens there.
                let hex = crate::colors::hex;
                let palette = self
                    .palette_of(&shown)
                    .flatten()
                    .filter(|_| self.config.follow_colors)
                    .map(|p| json!({ "border": p.border.iter().map(|c| hex(*c)).collect::<Vec<_>>(), "accent": hex(p.accent) }));
                // Its formation's settings, for the panel's sliders when it's set to this
                // screen.
                let options = options_json(&self.config.for_screen(o, &shown));
                // A picture's frames' resolution, as the status's `picture` gives it.
                let full = match self.view_key(o) {
                    Some((k, _)) => self.pinned.get(&k).and_then(|(_, e)| e.full),
                    None => self.loaded.as_ref().and_then(|e| e.full),
                };
                let picture = full.map(|f| json!({ "full": f }));
                // Whether its formation has trails of its own (the Trails slider's 100%).
                let ex = match self.view_key(o) {
                    Some((k, _)) => self.pinned.get(&k).map(|(_, e)| e),
                    None => self.loaded.as_ref(),
                };
                let trails = ex.is_some_and(|e| e.trails.is_some() && !e.trails_added);
                let orbit_own = ex.map(own_orbit).unwrap_or(0.0);
                json!({
                    "name": o, "formation": shown, "own": own.is_some(), "palette": palette,
                    "options": options, "picture": picture, "trails": trails, "orbit_own": orbit_own,
                    "drawn_density": self.drawn_density.get(o.as_str()),
                    // Its drawing settings, and which of them (and of its formation's) are
                    // its own rather than shared.
                    "particle_shape": if self.square_for(o) { "square" } else { "circle" },
                    "window_opacity": self.window_shade_for(o),
                    // As set (performance mode's cap is the status's effective_fps).
                    "fps": self.config.screen_setting(o, "fps").unwrap_or(self.config.fps),
                    "custom": self.custom_keys(o, &shown),
                })
            })
            .collect()
    }

    /// The loaded formation, if the theme is live.
    pub fn export(&self) -> Option<&Export> {
        self.loaded.as_ref()
    }

    pub fn paused(&self) -> bool {
        self.performance_still() || !self.owe_reason.is_empty()
    }

    /// Performance mode with the wallpaper frozen as a still (nothing drawn, GPU released).
    /// Whether the wallpaper should read its colours after this frame: every 3 s while
    /// colours follow it, once the formation has settled, unless it has colours of its
    /// own in omasim.toml.
    pub fn want_probe(&self) -> bool {
        self.config.follow_colors
            && self.live_colors()
            && self.active()
            && !self.paused()
            && self.saver.is_none()
            && self.loaded.is_some()
            && self.last_probe.elapsed() >= Duration::from_secs(3)
            && self.loaded_at.elapsed() >= Duration::from_secs(4)
            && !self
                .config
                .palettes
                .get(&self.current_name())
                .is_some_and(|p| p.palette().is_some())
    }

    /// Live colours, as set, but never in performance mode: reading the screen behind every
    /// window is the heaviest thing Omasim does besides drawing. The setting is kept, and
    /// comes back with it as performance mode ends; it can't be changed meanwhile.
    fn live_colors(&self) -> bool {
        self.config.live_colors && !self.performance
    }

    /// Whether windows' borders follow what's behind each of them: with live colours on,
    /// while the wallpaper draws, unless the formation has colours of its own in
    /// omasim.toml.
    fn behind_wanted(&self) -> bool {
        self.config.follow_colors
            && self.live_colors()
            && self.active()
            && self.loaded.is_some()
            && !self
                .config
                .palettes
                .get(&self.current_name())
                .is_some_and(|p| p.palette().is_some())
    }

    /// Whether this screen's wallpaper should be read for the borders with this frame:
    /// every `behind_interval`.
    pub fn want_behind(&self, head: &str) -> bool {
        // Locked, only while the wallpaper is drawn over the lock: then the lock screen's
        // password field takes the colours.
        let on_lock = self.locked
            && self.lock_fields > 0
            && self.config.lock_screen
            && self.above_lock == Some(true);
        self.behind_wanted()
            && !self.paused()
            && (!self.locked || on_lock)
            && self.saver.is_none()
            && self
                .last_behind
                .get(head)
                .is_none_or(|t| t.elapsed() >= behind_interval())
    }

    /// A screen's wallpaper, read for the borders of the windows on it.
    pub fn behind(&mut self, head: &str, px: Option<(Vec<u8>, u32, u32)>) {
        self.last_behind.insert(head.to_string(), Instant::now());
        let Some((px, w, h)) = px else { return };
        if cfg!(test) {
            return;
        }
        // The accent of what this screen shows, for the focused window's border where
        // nothing behind lights it (None: Hyprland's own active colour, see behind.rs).
        let shown = self
            .pinned_file(head)
            .map(|f| export::stem(&f).to_string())
            .unwrap_or_else(|| self.current_name());
        let accent = self.palette_of(&shown).flatten().map(|p| p.accent);
        self.behind
            .get_or_insert_with(crate::behind::Worker::start)
            .send(crate::behind::Job::Frame {
                head: head.to_string(),
                px,
                w,
                h,
                locked: self.locked,
                focus: self.config.focus_borders.then_some(accent),
                unfocused: self.config.unfocused_share(),
            });
    }

    /// Hyprland draws the wallpaper (and the lock screen plugin's password field, which
    /// goes above it) over the lock screen while `lock_screen` is on and the theme is
    /// live, through a named layer rule switched on and off at runtime. Nothing else
    /// shows through: windows, the bar and notifications stay under the lock, and if
    /// Omasim stops, the lock screen is there as before.
    ///
    /// Only while the lock plugin's field panel is open, too: it opens as a lock is asked
    /// for, before the lock takes hold. With no such plugin (Omarchy's own lock, or one
    /// that failed to load after an update) it never opens, so the wallpaper stays under
    /// the lock and its own password field shows: the lock never goes fieldless.
    fn sync_lock_screen(&mut self) {
        // Every 5 s (a socket call; a restarted shell has forgotten), the lock plugin is
        // told Omasim draws the lock screen and the id its layers are named with, so it
        // opens them. It lapses 15 s after the last call, and `lock_screen` turned off says
        // so at once. Only Omasim's plugin answers the call (and only when Omarchy's lock
        // in it has what its field reads), which also says whether the lock is it.
        //
        // Both calls go to their own threads (see `LockCalls`): the frame loop never waits
        // on the shell, which is busiest just as the lock is made, when it held a frame for
        // up to a quarter of a second. The answer to the shell's call arrives a moment
        // later, for the next look; the rule is taken as set, and tried again if it wasn't.
        let refresh = self.lock_plugin_asked.is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
        if self.config.lock_screen && !cfg!(test) && refresh {
            self.lock_plugin_asked = Some(Instant::now());
            let on = if self.active() { "1" } else { "0" };
            LockCalls::get().drawing(on);
        } else if !self.config.lock_screen && !cfg!(test) && self.lock_plugin_asked.take().is_some() {
            LockCalls::get().drawing("0");
        }
        if !cfg!(test) {
            self.lock_plugin_ok = LockCalls::get().plugin_ok();
            if LockCalls::get().rule_failed() {
                self.above_lock = None;
            }
        }
        let want = self.lock_rule_wanted();
        if self.above_lock == Some(want) || cfg!(test) {
            return;
        }
        LockCalls::get().rule(want);
        self.above_lock = Some(want);
    }

    /// The wallpaper goes over the lock once the lock plugin says the lock's surface is up, showing the
    /// still of the wallpaper made as it locked (see `lock_still_wanted`). Not before:
    /// between the session locking and the lock surface's first frame, Hyprland draws the
    /// desktop without the layers lifted over the lock, so lifted early the wallpaper went
    /// missing for that frame (the background, or black, flashed); not lifted, it's drawn
    /// as ever. A plugin that never says it's up (an older one) has it 1.5 s after
    /// its field opened; a lock without that field (the stock one) never.
    ///
    /// Or as soon as the lock's fade covers the windows: the fade's overlay hides that
    /// missing frame, and lifted ahead of the lock the live wallpaper is over its very
    /// first frame (lifted only once the lock was up, that first frame showed the still,
    /// a frame or two behind, and the wallpaper hitched there).
    fn lock_rule_wanted(&self) -> bool {
        self.config.lock_screen
            && self.active()
            && (self.lock_up
                || (self.locked && self.lock_fade_covering())
                || (self.lock_field_seen
                    && self.lock_woke.is_none_or(|t| t.elapsed() >= Duration::from_millis(1500))))
    }

    /// The lock's fade (`Saver::Lock`) has the windows covered.
    pub fn lock_fade_covering(&self) -> bool {
        matches!(self.saver, Some(Saver::Lock { since }) if since.elapsed().as_secs_f64() >= LOCK_FADE_IN)
    }

    /// Each frame while a lock is about: the wallpaper goes over the lock as the lock's
    /// fade covers the windows (see `lock_rule_wanted`), and back if the fade gave up.
    /// Costs nothing unless that changes (the calls themselves go to their own threads).
    pub fn lock_frame(&mut self) {
        if self.config.lock_screen
            && (self.saver.is_some_and(|s| !s.is_screensaver()) || self.above_lock == Some(true) || self.lock_field_seen)
        {
            self.sync_lock_screen();
        }
    }

    /// The lock's surface is up (the plugin's ready layer opened): the wallpaper goes over it.
    pub fn lock_surface_up(&mut self) {
        if self.lock_field_seen {
            self.lock_up = true;
            self.sync_lock_screen();
            // The lock is up over the fade's overlay, and the wallpaper goes over the lock.
            // At once: the overlay, under the lock, gets no frame callbacks from Hyprland,
            // and it paces the frames, so kept on it froze the wallpaper until it went.
            if self.saver.is_some_and(|s| !s.is_screensaver()) {
                self.end_screensaver();
            }
        }
    }

    /// Whether a screen, having made still `made` last, should make one of this frame for
    /// the lock, and its number. The field opens about half a second before the lock takes
    /// hold, and Hyprland draws the lock's first frame with only the lock surface (none of
    /// the layers lifted above it): the lock plugin shows this still on a layer its own
    /// rule keeps over the lock from the start, so that frame is the wallpaper as it was
    /// rather than a flash of the lock's own picture. Asked for 2 s,
    /// so a screen that comes back later doesn't make one for a lock long taken.
    ///
    /// The lock takes hold about 0.7 s after its field opens, and the wallpaper moves on
    /// meanwhile: a still made only as the field opened put the formation back where it
    /// was for a moment. So until the lock is up a fresh one comes every
    /// `LOCK_STILL_EVERY`, each numbered apart (the lock's number times 100, plus the step).
    pub fn lock_still_wanted(&self, _screen: &str, made: u64) -> Option<u64> {
        let at = self.lock_still_at?;
        let elapsed = at.elapsed();
        if !(self.lock_plugin_ok && self.config.lock_screen && self.active())
            || self.lock_up
            || elapsed >= Duration::from_secs(2)
        {
            return None;
        }
        let step = (elapsed.as_millis() / LOCK_STILL_EVERY.as_millis()) as u64;
        let seq = self.lock_still_seq * 100 + step;
        (made != seq).then_some(seq)
    }

    /// One of the lock screen plugin's field panels opened or closed (see `lock_fields`). Opening:
    /// the screen is locking or the lock screen woke, so the wallpaper draws at once (no
    /// window shading, no screensaver). Closing: the displays blanked or the screen
    /// unlocked; owe says which, asked now and every half second for a few seconds.
    pub fn lock_panel_changed(&mut self, open: bool) {
        let first = open && self.lock_fields == 0;
        self.lock_fields = if open { self.lock_fields + 1 } else { self.lock_fields.saturating_sub(1) };
        if open {
            // The wallpaper goes over the lock with the field, and stays until unlocked.
            self.lock_field_seen = true;
            if first {
                self.lock_still_seq += 1;
                self.lock_still_at = Some(Instant::now());
            }
            self.sync_lock_screen();
        }
        self.owe_fast_until = Some(Instant::now() + Duration::from_secs(4));
        if first {
            self.lock_woke = Some(Instant::now());
            self.locked = true;
            // Omasim's lock: the wallpaper covers the windows (a 10 ms cut) as the lock takes hold
            // (going on from the screensaver if it was up). Any other lock: as before, the
            // screensaver ends at once.
            let fade = self.config.lock_screen && self.lock_plugin_ok && self.active() && !self.performance_still();
            if fade && !self.lock_up {
                let now = Instant::now();
                self.saver = Some(match self.saver {
                    Some(s) => s.into_lock(now),
                    None => Saver::Lock { since: now },
                });
                self.saver_started = None;
            } else if self.saver.is_some() {
                self.end_screensaver();
            }
            if self.config.lock_screen
                && (self.above_lock == Some(true) || self.lock_plugin_ok)
                && matches!(
                    self.owe_reason.as_str(),
                    "locked" | "display-off" | "fullscreen"
                )
            {
                self.owe_reason.clear();
            }
        }
        self.poll_owe();
    }

    /// Borders stop following what's behind them (live colours off, the theme no longer
    /// live, a formation with its own colours): every window gets Hyprland's own back.
    fn sync_behind(&mut self) {
        if !self.behind_wanted()
            && !self.last_behind.is_empty()
            && let Some(w) = &self.behind
        {
            w.send(crate::behind::Job::Reset);
            self.last_behind.clear();
        }
    }

    /// The colours read from the running wallpaper. They apply only when they have moved
    /// well away from the ones on screen (the accent's hue by 24° or more, or the
    /// border's colours changing) in two readings in a row, 3 s apart, so a passing
    /// flicker never recolours the desktop.
    pub fn probed(&mut self, pixels: Option<Vec<u8>>) {
        self.last_probe = Instant::now();
        let Some(px) = pixels else { return };
        let Some(p) = crate::colors::from_pixels(&px) else {
            return;
        };
        let name = self.current_name();
        let current = match self.wanted_colors() {
            Wanted::Palette(c) => c,
            _ => {
                // Nothing worked out yet: this is as good as a presample.
                self.sampled.insert(name, Some(p));
                self.sync_colors();
                return;
            }
        };
        if !crate::colors::moved(&current, &p) {
            self.live_candidate = None;
            return;
        }
        match self.live_candidate.take() {
            Some(c) if !crate::colors::moved(&c, &p) => {
                self.live_palette = Some((name, p));
                self.sync_colors();
            }
            _ => self.live_candidate = Some(p),
        }
    }

    /// Whether the session should stay awake: media playing with `video_force_wake` on.
    /// Not once locked: a video left playing behind the lock doesn't keep the screens on.
    pub fn stay_awake(&self, playing: bool) -> bool {
        self.config.video_force_wake && playing && !self.locked
    }

    pub fn performance_still(&self) -> bool {
        self.performance && !self.config.performance_motion
    }

    /// Performance mode with the wallpaper still moving: capped frame rate, fewer particles.
    pub fn performance_lite(&self) -> bool {
        self.performance && self.config.performance_motion
    }

    /// The screensaver's overlay draws on every display refresh only for the 0.2 s fade
    /// back to work. The lock's "fade" is a 10 ms cut over the windows and then the
    /// wallpaper as it is until the lock is up (up to 3 s), so it keeps the wallpaper's
    /// frame rate (performance mode's included): at the display's, trails (Star Tunnel's
    /// streaks) drew two to four times as densely for that moment, longer and running
    /// together, as if there were more particles.
    pub fn saver_at_full_rate(&self) -> bool {
        matches!(self.saver, Some(Saver::Out { .. }))
    }

    /// Light performance mode's reductions (frame rate, particles, resolution) apply to the
    /// screensaver too: performance mode may be on for the battery, not a game.
    fn lightened(&self) -> bool {
        self.performance_lite()
    }

    /// The share of each formation's particles drawn: `particles`, or performance mode's
    /// own share while it keeps the wallpaper moving (the screensaver included). Either
    /// way the formation is loaded with that many particles, so every percentage is a
    /// real count, spread over the whole shape.
    pub fn particle_share(&self) -> f64 {
        if self.performance_lite() {
            self.config.performance_particles.clamp(0.02, 1.0)
        } else {
            config::PARTICLES
        }
    }

    /// How much sparser than usual the particles are (1 normally), for drawing them larger
    /// so a thinned formation still reads.
    pub fn sparseness(&self) -> f64 {
        (config::PARTICLES / self.particle_share()).max(1.0)
    }

    /// The wallpaper is moving (the screensaver included): Hyprland's blur goes off.
    pub fn sync_blur(&mut self) {
        let moving = self.config.pause_blur && self.active() && !self.paused();
        self.blur.sync(moving);
    }

    /// Hyprland reloaded its config: its blur and border colours are the config's again,
    /// so both are applied afresh.
    pub fn hyprland_reloaded(&mut self) {
        self.blur.reloaded();
        self.sync_blur();
        // Reloading drops rules added at runtime.
        self.above_lock = None;
        self.window_alpha_sent = None;
        self.sync_window_alpha();
        self.sync_lock_screen();
        // A theme switch reloads Hyprland after Omasim has seen it: windows whose borders
        // were put back before the reload get the new theme's colours.
        if !self.behind_wanted()
            && let Some(w) = &self.behind
        {
            w.send(crate::behind::Job::Reset);
        }
        if self.colors_applied.is_some() {
            self.colors_applied = Some(None);
            self.sync_colors();
        }
    }

    /// The share of the screen's resolution rendered.
    pub fn render_scale(&self) -> f64 {
        if self.lightened() {
            self.config.performance_scale
        } else {
            1.0
        }
    }

    /// The frame-rate cap in effect.
    pub fn fps(&self) -> f64 {
        if self.lightened() {
            self.config.fps.min(self.config.performance_fps)
        } else {
            self.config.fps
        }
    }

    pub fn wants_performance_still(&self) -> bool {
        self.performance_still() && self.performance_still_path.is_none()
    }

    /// Frozen performance mode shows the formation's own still from the theme's backgrounds/
    /// (the same one owe shows whenever Omasim isn't drawing), set afresh in case
    /// something else changed the background meanwhile.
    pub fn show_performance_still(&mut self) {
        self.performance_still_path = Some(String::new());
        self.still.clear();
        self.sync_still();
    }

    /// Out of the frozen still: owe goes back to the formation's own still.
    fn end_performance_still(&mut self) {
        if !self.performance_still() && self.performance_still_path.take().is_some() {
            self.still.clear();
            self.sync_still();
        }
    }

    fn pause_reason(&self) -> &str {
        if self.performance_still() {
            "performance"
        } else {
            &self.owe_reason
        }
    }

    /// A formation's palette as far as it's known: Some(None) for none (the theme's
    /// colours), None while it's still to be sampled.
    fn palette_of(&self, name: &str) -> Option<Option<crate::colors::Palette>> {
        if let Some(p) = self.config.palettes.get(name).and_then(|p| p.palette()) {
            return Some(Some(p));
        }
        if let Some((n, p)) = &self.live_palette
            && n == name
        {
            return Some(Some(p.clone()));
        }
        self.sampled.get(name).cloned()
    }

    /// Independent screens showing a formation of their own: each with that formation's
    /// palette, for the windows on it (the global colours, the bar's accent and the
    /// shell follow the rotation). Empty while live colours colour each window.
    fn screen_palettes(&self) -> Vec<(String, crate::colors::Palette)> {
        if !self.config.follow_colors || self.loaded.is_none() || self.behind_wanted() {
            return vec![];
        }
        self.outputs
            .iter()
            .filter_map(|o| {
                let file = self.pinned_file(o)?;
                let p = self.palette_of(export::stem(&file))??;
                Some((o.clone(), p))
            })
            .collect()
    }

    /// A window opened, closed or moved (Hyprland's events): with monitors coloured on
    /// their own, its border is painted again at the next tick.
    pub fn windows_changed(&mut self) {
        self.windows_dirty = true;
    }

    pub fn wanted_colors(&self) -> Wanted {
        if !self.config.follow_colors || !self.active() || self.loaded.is_none() {
            return Wanted::Theme;
        }
        let name = self.current_name();
        if let Some(p) = self.config.palettes.get(&name).and_then(|p| p.palette()) {
            return Wanted::Palette(p);
        }
        if let Some((n, p)) = &self.live_palette
            && *n == name
        {
            return Wanted::Palette(p.clone());
        }
        match self.sampled.get(&name) {
            Some(Some(p)) => Wanted::Palette(p.clone()),
            Some(None) => Wanted::Theme,
            None => Wanted::Sample,
        }
    }

    /// Works out formations' palettes ahead of time, so their colours apply the moment
    /// they come on screen: the current one first, then the rest of the rotation, one at a
    /// time, each in a `omasim palette` process (its own GPU context: the wallpaper's frames
    /// never wait on it). Called every housekeeping tick.
    fn presample(&mut self) {
        if let Some((name, child)) = self.presampling.as_mut() {
            match child.try_wait() {
                Ok(None) => return,
                Ok(Some(_)) => {
                    let mut out = String::new();
                    if let Some(mut so) = child.stdout.take() {
                        use std::io::Read;
                        let _ = so.read_to_string(&mut out);
                    }
                    let name = name.clone();
                    self.presampling = None;
                    let p = serde_json::from_str::<Value>(out.trim())
                        .ok()
                        .and_then(|v| {
                            let border: Option<Vec<[u8; 3]>> = v
                                .get("border")?
                                .as_array()?
                                .iter()
                                .map(|c| crate::colors::parse_hex(c.as_str()?))
                                .collect();
                            Some(crate::colors::Palette {
                                border: border?,
                                accent: crate::colors::parse_hex(v.get("accent")?.as_str()?)?,
                            })
                        });
                    self.sampled.insert(name, p);
                    self.sync_colors();
                }
                Err(_) => self.presampling = None,
            }
        }
        // Frozen performance mode (paused) starts no GPU work at all; light performance mode may.
        if cfg!(test) || !self.config.follow_colors || self.paused() || !self.active() {
            return;
        }
        // The current formation, the rotation in order, then the rest (a disabled one can
        // still be shown from the panel).
        let order: Vec<usize> = std::iter::once(self.index)
            .chain(self.rotation())
            .chain(0..self.exports.len())
            .collect();
        for i in order {
            let Some(file) = self.exports.get(i).cloned() else {
                continue;
            };
            let name = export::stem(&file).to_string();
            if self.sampled.contains_key(&name)
                || self
                    .config
                    .palettes
                    .get(&name)
                    .and_then(|p| p.palette())
                    .is_some()
            {
                continue;
            }
            let o = self.config.for_export(&name);
            let mut args: Vec<String> = vec![
                "palette".into(),
                self.live_dir().join(&file).to_string_lossy().into_owned(),
            ];
            for (k, v) in [
                ("--distance", o.distance),
                ("--height", o.height),
                ("--move-x", o.shift[0]),
                ("--move-y", o.shift[1]),
                ("--camera-x", o.eye[0]),
                ("--camera-y", o.eye[1]),
                ("--camera-z", o.eye[2]),
                // No tilt of its own: left out, and the still takes the tilt its distance
                // and height make (as `omasim still` does without --tilt).
                ("--tilt", o.tilt.unwrap_or(f64::NAN)),
                ("--roll", o.roll),
                ("--zoom", o.zoom),
                ("--speed", o.speed),
                ("--brightness", o.brightness),
                ("--highlights", o.highlights),
                ("--saturation", o.saturation),
                ("--red", o.rgb[0]),
                ("--green", o.rgb[1]),
                ("--blue", o.rgb[2]),
            ] {
                if v.is_finite() {
                    args.extend([k.to_string(), v.to_string()]);
                }
            }
            for (k, v) in &o.consts {
                args.extend(["--const".to_string(), format!("{}={}", k, v)]);
            }
            if self.config.square {
                args.extend(["--shape".to_string(), "square".to_string()]);
            }
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("omasim"));
            // Its own group, killed with the daemon: a slow render never outlives it.
            match crate::paths::own_group(&mut std::process::Command::new(exe))
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(c) => self.presampling = Some((name, c)),
                Err(_) => {
                    self.sampled.insert(name, None);
                }
            }
            return;
        }
    }

    /// Sends Hyprland and the shell new colours when what they should show has changed.
    /// Nothing happens while performance, during a theme switch, or while a palette is still
    /// being sampled (the last colours stay until then).
    pub fn sync_colors(&mut self) {
        self.sync_behind();
        self.sync_lock_screen();
        // Performance mode recolours too (the still or the lighter wallpaper is still that
        // formation), from palettes already worked out.
        if Instant::now() < self.colors_hold_until {
            return;
        }
        let want = match self.wanted_colors() {
            Wanted::Sample => return,
            Wanted::Theme => None,
            Wanted::Palette(p) => Some(p),
        };
        let unchanged = match (&self.colors_applied, &want) {
            // The theme's colours were never touched: nothing to restore.
            (None, None) => true,
            (Some(a), w) => a == w,
            _ => false,
        };
        // Windows take colours one by one unless live colours do it: the monitors with a
        // formation of their own, painted again when those change or a window moves
        // (at most four times a second).
        let windows = !self.behind_wanted();
        let screens = self.screen_palettes();
        let repaint = windows
            && (screens != self.screen_colors
                || (self.windows_dirty
                    && !screens.is_empty()
                    && self.last_paint.elapsed() >= Duration::from_millis(250)));
        if unchanged && !repaint {
            return;
        }
        self.windows_dirty = false;
        self.last_paint = Instant::now();
        if cfg!(test) {
            // Tests never recolour the desktop they run on.
            self.colors_applied = Some(want);
            self.screen_colors = screens;
            return;
        }
        if unchanged {
            let own = screens.clone();
            std::thread::spawn(move || crate::behind::paint_windows(&own));
            self.screen_colors = screens;
        } else if let Some(theme) = crate::colors::Theme::load(&self.theme_dir) {
            theme.apply(want.as_ref(), windows.then(|| screens.clone()));
            self.colors_applied = Some(want);
            self.screen_colors = screens;
        }
    }

    pub fn gain(&self) -> f64 {
        self.gain_of(&self.current_options())
    }

    /// Brightness for settings as drawn (a monitor's own, see `options_on`), with the
    /// backlight's dimming.
    pub fn gain_of(&self, o: &ExportOptions) -> f64 {
        o.brightness * self.config.backlight_scale(self.backlight)
    }

    fn compute_signature(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.theme_name(),
            mtime(&self.theme_dir),
            mtime(&self.live_dir()),
            mtime(&self.live_dir().join("omasim.toml")),
            mtime(&self.config_path)
        )
    }

    /// A formation with room for its density setting (100% at least) at the usual
    /// particle share. The renderer uses as many as the density and the share in effect
    /// ask for, live (see `Export::count_for`): performance mode's share and the density
    /// slider change only what's drawn, never reloading the formation. It grows its room
    /// when more are asked for, so a formation pays for 200% only once it's drawn at it.
    fn thinned(&self, mut e: export::Export) -> export::Export {
        e.seed = self.seed;
        e.share = config::PARTICLES;
        e.uncapped = self.config.uncapped_now();
        // Trails for a formation without its own, once its Trails setting asks for them:
        // its trails frames are made with it (see `Renderer`), so turning them on or off
        // reloads it (`set_option`); moving the slider after that is live.
        if e.trails.is_none() && self.config.adds_trails(&e.stem) {
            e.trails = Some(export::ADDED_TRAILS);
            e.trails_added = true;
        }
        let r = self.config.for_export(&e.stem).density.max(100.0);
        e.count = e.at_resolution(r);
        e.count = e.thinned_count(e.share);
        e
    }

    fn load_current(&mut self) {
        self.loaded = None;
        self.live_palette = None;
        self.live_candidate = None;
        let Some(file) = self.exports.get(self.index) else {
            return;
        };
        let path = self.live_dir().join(file);
        if let Ok(mut d) = DRAWING.lock() {
            *d = Some(path.clone());
        }
        self.slow_waits = 0;
        if !self.reloading {
            self.seed = clock_seed();
        }
        let opts = self.current_options();
        let consts: HashMap<String, f64> = opts.consts.clone().into_iter().collect();
        match export::load_file_reusing(&path, &consts, &self.reuse).map_err(|e| e.0) {
            Ok(e) => self.loaded = Some(self.thinned(e)),
            Err(e) => eprintln!("omasim: {}: {}", file, e),
        }
        self.export_gen += 1;
        self.anim_ms = 0.0;
        self.loaded_at = Instant::now();
        self.sync_still();
        self.sync_colors();
    }

    /// Points owe at the still matching the formation (backgrounds/<same name>.*), so what
    /// shows whenever Omasim isn't drawing is the formation you were watching.
    fn sync_still(&mut self) {
        let base = self.current_name();
        if base.is_empty() {
            return;
        }
        let Some(path) = still_in(&self.theme_dir.join("backgrounds"), &base) else {
            return;
        };
        let path = path.to_string_lossy().into_owned();
        if path == self.still {
            return;
        }
        self.still = path.clone();
        if cfg!(test) {
            return;
        }
        // owe moves the background link; the shell, which draws stills, is told directly
        // (nothing watches the link: this is what `omarchy theme bg set` does too).
        if crate::broker::active() {
            crate::broker::set_background(Path::new(&path));
            return;
        }
        for args in [
            vec!["/usr/bin/owe", "set", &path],
            vec!["omarchy-shell", "-q", "background", "set", &path],
        ] {
            if let Ok(c) = std::process::Command::new(args[0])
                .args(&args[1..])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                self.children.push(c);
            }
        }
    }

    pub fn reload(&mut self) {
        self.pinned.clear();
        let theme = self.theme_name();
        let previous = self.exports.get(self.index).cloned();
        let before = (self.current_options(), previous.clone());
        if theme != self.theme {
            self.live_global.clear();
            self.live_export.clear();
            // The new theme's colours are being applied by Omarchy right now.
            if !self.theme.is_empty() {
                self.colors_applied = None;
                self.sampled.clear();
                self.colors_hold_until = Instant::now() + Duration::from_secs(4);
            }
        }
        self.read_config();

        // A live/ that's a link (to anywhere) isn't followed: no links in a theme at all.
        let linked = std::fs::symlink_metadata(self.live_dir()).is_ok_and(|m| m.file_type().is_symlink());
        if linked {
            eprintln!("omasim: {} is a link; a theme's live/ must be the folder itself", self.live_dir().display());
        }
        let mut files: Vec<String> = (!linked)
            .then(|| std::fs::read_dir(self.live_dir()))
            .and_then(Result::ok)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| export::is_formation_file(n))
                    .collect()
            })
            .unwrap_or_default();
        files.sort_by(|a, b| by_number(a, b));
        let past: Vec<String> = files.split_off(files.len().min(MAX_FORMATION_FILES));
        // Rotation order: `order` from omasim.toml, else the file's place by name.
        let rank: HashMap<String, f64> = files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let stem = export::stem(&f);
                (
                    f.clone(),
                    self.config.order.get(stem).copied().unwrap_or(i as f64),
                )
            })
            .collect();
        files.sort_by(|a, b| rank[a].total_cmp(&rank[b]).then_with(|| by_number(a, b)));
        self.ordered = files.clone();
        self.titles = files
            .iter()
            .filter_map(|f| {
                let text = export::read_theme_code(&self.live_dir().join(f)).ok()?;
                Some((f.clone(), export::native_header(&text)?.0.name?))
            })
            .collect();
        // Check each formation translates; ones that don't stay out of the rotation.
        self.exports.clear();
        self.unsupported.clear();
        // Files named so they can't have a table in omasim.toml are listed with the reason,
        // rather than left out without a word.
        if !linked && let Ok(rd) = std::fs::read_dir(self.live_dir()) {
            for e in rd.flatten().take(10 * MAX_FORMATION_FILES) {
                let n = e.file_name().to_string_lossy().into_owned();
                if self.unsupported.len() < 50
                    && export::has_formation_ext(&n)
                    && !export::is_formation_file(&n)
                {
                    self.unsupported.push((
                        export::shorten(&n.escape_debug().to_string(), 80),
                        "rename it with only letters, digits, - and _ before the extension".into(),
                    ));
                }
            }
        }
        if !past.is_empty() {
            self.unsupported.push((
                format!("{} more files", past.len()),
                format!("a theme can have {} formations; the rest are left out", MAX_FORMATION_FILES),
            ));
        }
        let stuck = stuck_marks();
        for f in files {
            let name = export::stem(&f);
            let consts: HashMap<String, f64> =
                self.config.for_export(name).consts.into_iter().collect();
            let mark = file_mark(&self.live_dir().join(&f)).unwrap_or_default();
            let gpu = if stuck.contains(&mark) {
                Some("the GPU got stuck drawing it, so Omasim restarted without it (change the file to try it again)".to_string())
            } else if self.slow.contains(&mark) {
                Some(format!("it kept the GPU busy for over {} s a frame (change the file to try it again)", crate::vk::SLOW_WAIT.as_secs()))
            } else {
                None
            };
            if let Some(why) = gpu {
                eprintln!("omasim: {} left out: {}", f, why);
                self.unsupported.push((f, why));
                continue;
            }
            match export::check_file(&self.live_dir().join(&f), &consts) {
                Ok(_) => self.exports.push(f),
                Err(e) => {
                    eprintln!("omasim: {} can't be drawn natively: {}", f, e);
                    // A reason can quote the file: kept short, as it goes into every status.
                    self.unsupported.push((f, export::shorten(&e.0, 300)));
                }
            }
        }
        let same = theme == self.theme
            && previous
                .as_ref()
                .is_some_and(|p| self.exports.contains(p) && self.enabled(p));
        let first = self.rotation().first().copied().unwrap_or(0);
        self.index = if same {
            self.exports
                .iter()
                .position(|e| Some(e) == previous.as_ref())
                .unwrap_or(first)
        } else {
            first
        };
        if !same {
            self.rotation_start = Instant::now();
        }
        self.theme = theme;
        eprintln!(
            "omasim: theme \"{}\" {}",
            self.theme,
            if self.active() {
                format!("live, {} formations", self.exports.len())
            } else {
                "has no live formations; idle".into()
            }
        );
        // Recompile only when the formation would come out different.
        let now = self.current_options();
        if !same || now.consts != before.0.consts || self.loaded.is_none() {
            self.load_current();
        }
    }

    fn apply_overrides(&mut self) {
        self.config = if self.defaulted {
            self.default_config()
        } else {
            self.file_config.clone()
        };
        for (k, v) in &self.live_global {
            match k.as_str() {
                "fps" => self.config.fps = *v,
                "interval" => self.config.interval = *v as u64,
                "dim_with_brightness" => self.config.follow_brightness = *v != 0.0,
                "match_window_colors" => self.config.follow_colors = *v != 0.0,
                "live_colors" => self.config.live_colors = *v != 0.0,
                "pause_blur" => self.config.pause_blur = *v != 0.0,
                "focus_borders" => self.config.focus_borders = *v != 0.0,
                "uncapped" => self.config.uncapped = *v != 0.0,
                "unfocused_brightness" => self.config.unfocused_brightness = *v,
                "video_force_wake" => self.config.video_force_wake = *v != 0.0,
                "lock_screen" => self.config.lock_screen = *v != 0.0,
                "window_opacity" => self.config.window_shade = *v,
                "window_alpha" => self.config.window_alpha = *v,
                "particle_shape" => self.config.square = *v != 0.0,
                "performance_keep_moving" => self.config.performance_motion = *v != 0.0,
                "performance_fps" => self.config.performance_fps = *v,
                "performance_particles" => self.config.performance_particles = *v,
                "performance_sharpness" => self.config.performance_scale = *v,
                "brightness_floor" => self.config.brightness_floor = *v,
                _ => {}
            }
        }
        for (name, opts) in &self.live_export {
            let mut o = self.config.for_export(name);
            for (k, v) in opts {
                o.set(k, *v);
            }
            self.config.exports.insert(name.clone(), o);
        }
        for (layer, opts) in &self.live_screen {
            let l = self.config.screen_layers.entry(layer.clone()).or_default();
            for (k, v) in opts {
                l.insert(k.clone(), *v);
            }
        }
    }

    /// The formation file a screen is about to draw (by stem), for the record made if the
    /// GPU gets stuck on it.
    pub fn drawing(&self, stem: &str) {
        let path = self.exports.iter().find(|f| export::stem(f) == stem).map(|f| self.live_dir().join(f));
        if let Ok(mut d) = DRAWING.lock()
            && *d != path
        {
            *d = path;
        }
    }

    /// `n` GPU waits over `vk::SLOW_WAIT` in a frame of the formation `stem`. After
    /// `SLOW_WAITS` of them in a row, each within `SLOW_WINDOW` of the last, it's taken
    /// out of the rotation until its file changes. True when the rotation changed.
    pub fn gpu_waits(&mut self, stem: &str, n: u32) -> bool {
        if n == 0 {
            return false;
        }
        let now = Instant::now();
        let same = self
            .slow_last
            .as_ref()
            .is_some_and(|(s, t)| s == stem && now.duration_since(*t) < SLOW_WINDOW);
        self.slow_waits = if same { self.slow_waits.saturating_add(n) } else { n };
        self.slow_last = Some((stem.to_string(), now));
        if self.slow_waits < SLOW_WAITS {
            return false;
        }
        let Some(mark) = self
            .exports
            .iter()
            .find(|f| export::stem(f) == stem)
            .and_then(|f| file_mark(&self.live_dir().join(f)))
        else {
            return false;
        };
        self.slow_waits = 0;
        self.slow_last = None;
        self.slow.insert(mark);
        self.reload();
        true
    }

    /// Moves through the rotation, skipping disabled formations. From a disabled one it
    /// lands on the nearest enabled one in that direction.
    pub fn next(&mut self, step: i64) {
        let rot = self.rotation();
        if rot.is_empty() || (rot.len() == 1 && rot[0] == self.index) {
            return;
        }
        let n = self.exports.len() as i64;
        let dir = if step < 0 { -1 } else { 1 };
        let mut i = self.index as i64;
        let mut left = step.abs().max(1);
        while left > 0 {
            i = (i + dir).rem_euclid(n);
            if self.enabled(&self.exports[i as usize]) {
                left -= 1;
            }
        }
        self.index = i as usize;
        self.rotation_start = Instant::now();
        self.load_current();
    }

    /// `next`/`prev` from the user (the panel or the command line), not the rotation.
    fn step(&mut self, n: i64) {
        self.next(n);
        self.rehold();
    }

    fn goto(&mut self, name: &str) -> Result<(), String> {
        let file = self
            .resolve(name)
            .ok_or_else(|| self.not_found(name))?;
        let i = self
            .exports
            .iter()
            .position(|f| *f == file)
            .ok_or_else(|| format!("{} can't be drawn by omasim", name))?;
        if i != self.index {
            self.index = i;
            self.load_current();
        }
        self.rotation_start = Instant::now();
        self.rehold();
        Ok(())
    }

    /// Writes omasim.toml to the theme and the active copy, each atomically: the change
    /// survives the next `omarchy theme set` and is what Omasim reads now.
    fn write_toml(&mut self, edit: impl Fn(String) -> String) -> Result<(), String> {
        let source = self.source_toml().ok_or_else(|| self.no_source("there's no omasim.toml to save to"))?;
        // As the theme has it, capped, never through a link or blocking on a FIFO; a file
        // that can't be read that way is refused, never replaced by an empty one.
        let text = match export::read_theme_code(&source) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("{}: {}", source.display(), e)),
        };
        let text = edit(text);
        for path in [source, self.live_dir().join("omasim.toml")] {
            crate::broker::write(&path, text.as_bytes())
                .map_err(|e| format!("couldn't write {}: {}", path.display(), e))?;
        }
        self.read_config();
        // Don't treat our own write as an external change.
        self.signature = self.compute_signature();
        Ok(())
    }

    /// Moves a formation one place earlier or later in the rotation, writing every
    /// formation's `order` so the file stays unambiguous.
    fn move_formation(&mut self, name: &str, dir: &str) -> Result<(), String> {
        let file = self
            .resolve(name)
            .ok_or_else(|| self.not_found(name))?;
        let mut list = self.ordered.clone();
        let i = list
            .iter()
            .position(|f| *f == file)
            .ok_or("not in the theme")?;
        let j = match dir {
            "up" | "earlier" => i.checked_sub(1),
            "down" | "later" => (i + 1 < list.len()).then_some(i + 1),
            "first" => Some(0),
            "last" => Some(list.len() - 1),
            _ => return Err("move up, down, first or last".into()),
        };
        let Some(j) = j else { return Ok(()) };
        let f = list.remove(i);
        list.insert(j, f);
        self.write_toml(|mut t| {
            for (n, f) in list.iter().enumerate() {
                t = Config::update_text(&t, export::stem(&f), "order", &n.to_string());
            }
            t
        })?;
        self.reload();
        self.signature = self.compute_signature();
        Ok(())
    }

    /// Puts a formation in or out of the rotation, in the theme's omasim.toml.
    fn set_enabled(&mut self, name: &str, on: bool) -> Result<(), String> {
        let file = self
            .resolve(name)
            .ok_or_else(|| self.not_found(name))?;
        let stem = export::stem(&file).to_string();
        if !on && self.enabled(&file) && self.exports.contains(&file) && self.rotation().len() <= 1
        {
            return Err("at least one formation has to stay on".into());
        }
        self.write_toml(|t| {
            Config::update_text(&t, &stem, "enabled", if on { "true" } else { "false" })
        })?;
        if !on && self.exports.get(self.index) == Some(&file) {
            self.next(1);
        }
        Ok(())
    }

    /// Adds a formation to the theme: an Omasim formation file, bare formation code (which
    /// gets Omasim's default settings and `@compat casberry`), or an export from
    /// particles.casberry.in (page or module), kept for the user's own use.
    fn import(&mut self, path: &str) -> Result<String, String> {
        let text = export::read_code(Path::new(path)).map_err(|e| format!("{}: {}", path, e))?;
        let native = export::native_header(&text).map(|(h, _)| h);
        let is_export = native.is_none()
            && (export::user_code(&text).is_some() || export::from_module(&text).is_some());
        // Formation code always places its particle through `target`; anything else on
        // the clipboard (a URL, a sentence) would otherwise become an empty formation.
        if !text.contains("target.") {
            return Err(format!(
                "that isn't formation code or a picture: copy formation code, a .formation.js file, or {}",
                crate::picture::READS
            ));
        }
        // An image formation's frames come from beside the file it was given (`omasim
        // image` makes both in a private folder), checked before anything is written.
        let frames = match native.as_ref().and_then(|h| h.frames.clone()) {
            Some(name) => {
                let name = export::frames_name(&name).map_err(|e| e.0)?.to_string();
                let from = Path::new(path)
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join(&name);
                // The file itself beside it, never a link to somewhere else.
                let bytes = export::read_theme_capped(&from, export::MAX_FRAMES)
                    .map_err(|e| format!("{}: {}", name, e))?;
                sheet::read(&bytes).map_err(|e| format!("{}: {}", name, e))?;
                Some((name, bytes))
            }
            None => None,
        };
        // Kept as it came: export pages as .html, everything else as a formation file.
        let (mut body, ext) = if is_export {
            (
                export::from_module(&text).unwrap_or_else(|| text.clone()),
                ".html",
            )
        } else if native.is_some() {
            (text.clone(), export::NATIVE_EXT)
        } else {
            (
                format!(
                    "// @name Imported formation\n// @compat casberry\n{}",
                    text.trim_start()
                ),
                export::NATIVE_EXT,
            )
        };
        export::load(&body, &HashMap::new())
            .map_err(|e| format!("omasim can't draw this formation: {}", e))?;

        // Its name: a formation file's @name, setInfo's title, else the "// Simulation:"
        // comment, else generic.
        let title = native
            .as_ref()
            .and_then(|h| h.name.clone())
            .unwrap_or_else(|| {
                let after = |key: &str| text.find(key).map(|i| &text[i + key.len()..]);
                // The first setInfo with a quoted title (the module export also has a stub
                // `const setInfo = () => {};`).
                text.match_indices("setInfo(")
                    .find_map(|(i, _)| {
                        let r = text[i + 8..].trim_start();
                        let q = r.chars().next().filter(|c| *c == '"' || *c == '\'')?;
                        r[1..]
                            .split(q)
                            .next()
                            .filter(|t| !t.is_empty())
                            .map(String::from)
                    })
                    .or_else(|| {
                        after("// Simulation:").map(|r| r.lines().next().unwrap_or("").to_string())
                    })
                    .unwrap_or_else(|| "Imported formation".into())
            });
        // Short enough for the bar widget's list, and only letters, digits and hyphens in
        // the file name.
        let mut title = export::fit_name(&title);
        let slug = |t: &str| Some(export::slug(t)).filter(|s| !s.is_empty()).unwrap_or_else(|| "imported".into());
        // The same formation again (pasted twice) is refused; another with a name the
        // theme has already (a second picture called pic) is numbered as a duplicate's
        // is: Pic_1.
        if self.resolve(&slug(&title)).is_some() {
            let code = |t: &str| {
                t.lines()
                    .filter(|l| !l.starts_with("// @name") && !l.starts_with("// @frames"))
                    .collect::<Vec<_>>()
                    .join("\n")
                    .trim()
                    .to_string()
            };
            // Against the name and its numbered copies (Pic, Pic_1, Pic_2…): any of them.
            let base = slug(&title);
            let family = |f: &String| {
                let bare = export::stem(f).trim_start_matches(|c: char| c.is_ascii_digit()).trim_start_matches(['-', '_']);
                bare == base
                    || bare
                        .strip_prefix(&base)
                        .and_then(|r| r.strip_prefix('-'))
                        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            };
            let same = self.exports.iter().chain(self.unsupported.iter().map(|(f, _)| f)).filter(|f| family(f)).find(|existing| {
                let old = export::read_theme_code(&self.live_dir().join(existing)).unwrap_or_default();
                let old_frames = export::native_header(&old)
                    .and_then(|(h, _)| h.frames)
                    .filter(|n| export::frames_name(n).is_ok())
                    .and_then(|n| export::read_theme_capped(&self.live_dir().join(n), export::MAX_FRAMES).ok());
                code(&old) == code(&body) && frames.as_ref().map(|f| &f.1) == old_frames.as_ref()
            });
            if let Some(existing) = same {
                return Err(format!("the theme already has this formation: {}", export::stem(existing)));
            }
            title = export::copy_name(&title, |t| self.resolve(&slug(t)).is_some());
        }
        if native.is_some() {
            body = set_name_line(&body, &title);
        }
        let slug = slug(&title);
        let number = self.next_number();
        let file = format!("{}-{}{}", number, slug, ext);
        // The frames file is named after the formation, and the formation names it.
        let frames = frames.map(|(old, bytes)| {
            let new = format!("{}{}", slug, sheet::EXT);
            body = body
                .lines()
                .map(|l| {
                    if l.trim() == format!("// @frames {}", old) {
                        format!("// @frames {}", new)
                    } else {
                        l.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            (new, bytes)
        });

        let source = self.themes_dir.join(&self.theme).join("live");
        if !std::fs::symlink_metadata(&source).is_ok_and(|m| m.is_dir()) {
            return Err(self.no_source("there's nowhere to keep the formation"));
        }
        if let Some((name, _)) = &frames
            && source.join(name).exists()
        {
            return Err(format!(
                "the theme already has a frames file called {}",
                name
            ));
        }
        for dir in [source, self.live_dir()] {
            // The frames first, so the formation never appears without them.
            let mut files: Vec<(&str, &[u8])> = vec![];
            if let Some((name, bytes)) = &frames {
                files.push((name, bytes));
            }
            files.push((&file, body.as_bytes()));
            for (f, data) in files {
                let dest = dir.join(f);
                crate::broker::write(&dest, data)
                    .map_err(|e| format!("couldn't write {}: {}", dest.display(), e))?;
            }
        }
        let stem = export::stem(&file).to_string();
        // A formation file's suggested camera (and a picture's starting jitter and
        // resolution) becomes its omasim.toml table.
        if let Some(h) = &native {
            let cam: Vec<(&str, f64)> = [
                ("distance", h.distance),
                ("height", h.height),
                ("jitter", h.jitter),
                ("density", h.start_density),
            ]
            .into_iter()
            .filter_map(|(k, v)| Some((k, v?)))
            .collect();
            if !cam.is_empty() {
                self.write_toml(|mut t| {
                    for (k, v) in &cam {
                        t = Config::update_text(&t, &stem, k, &config::toml_value(k, *v));
                    }
                    t
                })?;
            }
        }
        self.reload();
        self.signature = self.compute_signature();
        self.goto(&stem)?;
        Ok(stem)
    }

    /// The source theme's folder in ~/.config/omarchy/themes (the current one in
    /// ~/.local/state is a copy `omarchy theme set` replaces).
    /// Why there's no `source_dir`, ending with what that stops (`so …`).
    fn no_source(&self, so: &str) -> String {
        let dir = self.themes_dir.join(&self.theme);
        let link = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
        if link(&dir) || link(&dir.join("live")) {
            format!(
                "~/.config/omarchy/themes/{} (or its live/) is a link, and Omasim doesn't follow links in a theme, so {}",
                self.theme, so
            )
        } else {
            format!("theme {} isn't in ~/.config/omarchy/themes, so {}", self.theme, so)
        }
    }

    fn source_dir(&self) -> Option<PathBuf> {
        let dir = self.themes_dir.join(&self.theme);
        // Both the theme's folder and its live/ themselves, never links.
        let real = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
        (real(&dir) && real(&dir.join("live"))).then_some(dir)
    }

    /// Renders a still for each formation that has none in the theme's backgrounds/
    /// (newly imported ones), one at a time in a `omasim still` process, so frozen performance
    /// mode and anything else that shows the theme's stills has one. Not while performance:
    /// rendering one is a second or two of GPU work.
    fn make_stills(&mut self) {
        if let Some((name, png, child)) = self.stilling.as_mut() {
            match child.try_wait() {
                Ok(None) => return,
                Ok(Some(status)) => {
                    let (name, png) = (name.clone(), png.clone());
                    self.stilling = None;
                    let done = status.success() && self.install_still(&name, &png).is_ok();
                    let _ = std::fs::remove_file(&png);
                    if !done {
                        self.no_still.insert(name);
                    } else if name == self.current_name() {
                        self.still.clear();
                        self.sync_still();
                    }
                }
                Err(_) => self.stilling = None,
            }
        }
        if cfg!(test)
            || self.performance
            || self.paused()
            || !self.active()
            || self.saver.is_some()
            || self.presampling.is_some()
        {
            return;
        }
        let Some(source) = self.source_dir() else {
            return;
        };
        let order: Vec<usize> = std::iter::once(self.index)
            .chain(0..self.exports.len())
            .collect();
        // Each folder read once a tick, not once a formation (this runs twice a second).
        let have: Vec<String> = [
            self.theme_dir.join("backgrounds"),
            source.join("backgrounds"),
        ]
        .iter()
        .flat_map(|d| stills(d))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
        for i in order {
            let Some(file) = self.exports.get(i).cloned() else {
                continue;
            };
            let name = export::stem(&file).to_string();
            if self.no_still.contains(&name) || have.contains(&name) {
                continue;
            }
            // The daemon runs only with a private runtime folder (the socket needs one).
            let Ok(dir) = private_dir() else {
                return;
            };
            let png = dir.join(format!("omasim-still-{}-{}.png", std::process::id(), name));
            let _ = std::fs::remove_file(&png);
            let o = self.config.for_export(&name);
            let mut args: Vec<String> = vec![
                "still".into(),
                self.live_dir().join(&file).to_string_lossy().into_owned(),
                png.to_string_lossy().into_owned(),
            ];
            args.extend([
                "--size".to_string(),
                format!("{}x{}", self.screen.0.max(64), self.screen.1.max(64)),
            ]);
            for (k, v) in [
                ("--distance", o.distance),
                ("--height", o.height),
                ("--move-x", o.shift[0]),
                ("--move-y", o.shift[1]),
                ("--camera-x", o.eye[0]),
                ("--camera-y", o.eye[1]),
                ("--camera-z", o.eye[2]),
                // No tilt of its own: left out, and the still takes the tilt its distance
                // and height make (as `omasim still` does without --tilt).
                ("--tilt", o.tilt.unwrap_or(f64::NAN)),
                ("--roll", o.roll),
                ("--zoom", o.zoom),
                ("--speed", o.speed),
                ("--brightness", o.brightness),
                ("--highlights", o.highlights),
                ("--saturation", o.saturation),
                ("--red", o.rgb[0]),
                ("--green", o.rgb[1]),
                ("--blue", o.rgb[2]),
            ] {
                if v.is_finite() {
                    args.extend([k.to_string(), v.to_string()]);
                }
            }
            for (k, v) in &o.consts {
                args.extend(["--const".to_string(), format!("{}={}", k, v)]);
            }
            if self.config.square {
                args.extend(["--shape".to_string(), "square".to_string()]);
            }
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("omasim"));
            // Its own group, killed with the daemon: a slow render never outlives it.
            match crate::paths::own_group(&mut std::process::Command::new(exe))
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(c) => self.stilling = Some((name, png, c)),
                Err(_) => {
                    self.no_still.insert(name);
                }
            }
            return;
        }
    }

    /// Puts a rendered still into the theme's backgrounds/, in the source theme and the
    /// current copy, as `<formation>.png`.
    fn install_still(&self, name: &str, png: &Path) -> Result<(), String> {
        let source = self.source_dir().ok_or("no source theme")?;
        for dir in [
            source.join("backgrounds"),
            self.theme_dir.join("backgrounds"),
        ] {
            crate::broker::mkdir(&dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
            // Never through a linked backgrounds/ (see `stills`).
            if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
                return Err(format!("{} is a link, not the theme's own folder", dir.display()));
            }
            let dest = dir.join(format!("{}.png", name));
            std::fs::read(png)
                .and_then(|data| crate::broker::write(&dest, &data))
                .map_err(|e| format!("{}: {}", dest.display(), e))?;
        }
        Ok(())
    }

    /// Deletes a formation from the theme: its page, its still and its omasim.toml table,
    /// moved to the trash (`paths::trash`) so a mistake can be undone.
    fn delete_formation(&mut self, name: &str) -> Result<(), String> {
        let file = self
            .resolve(name)
            .ok_or_else(|| self.not_found(name))?;
        let stem = export::stem(&file).to_string();
        let total = self.exports.len() + self.unsupported.len();
        if total <= 1 {
            return Err("the theme's last formation can't be deleted".into());
        }
        if self.exports.contains(&file) && self.enabled(&file) && self.rotation().len() <= 1 {
            return Err("at least one formation has to stay on: turn another on first".into());
        }
        let source = self.source_dir().ok_or_else(|| self.no_source("omasim can't change it"))?;
        if self.exports.get(self.index) == Some(&file) {
            self.next(1);
        }
        // The source theme's files go to the trash; the current copy's are just removed
        // (they are the same files, and `omarchy theme set` would replace them anyway).
        let mut trash: Vec<PathBuf> = vec![source.join("live").join(&file)];
        trash.extend(still_in(&source.join("backgrounds"), &stem));
        // An image formation's frames go with it.
        let frames = export::read_theme_code(&source.join("live").join(&file))
            .ok()
            .and_then(|t| export::native_header(&t).and_then(|(h, _)| h.frames))
            .filter(|n| export::frames_name(n).is_ok());
        if let Some(n) = &frames {
            let f = source.join("live").join(n);
            if f.exists() {
                trash.push(f);
            }
        }
        crate::broker::trash(&trash).map_err(|e| format!("couldn't move the formation to the trash: {}", e))?;
        let _ = crate::broker::remove(self.live_dir().join(&file));
        if let Some(n) = &frames {
            let _ = crate::broker::remove(self.live_dir().join(n));
        }
        if let Some(p) = still_in(&self.theme_dir.join("backgrounds"), &stem) {
            let _ = crate::broker::remove(p);
        }
        self.write_toml(|t| Config::remove_section(&t, &stem))?;
        self.sampled.remove(&stem);
        self.reload();
        self.signature = self.compute_signature();
        Ok(())
    }

    /// The number in front of a new formation's file name: one past the highest.
    fn next_number(&self) -> u32 {
        self.exports
            .iter()
            .chain(self.unsupported.iter().map(|(f, _)| f))
            .filter_map(|f| f.split(['-', '_']).next()?.parse::<u32>().ok())
            .max()
            // A file numbered at the very top can't make the next one wrap round to 0.
            .map(|n| n.saturating_add(1))
            .unwrap_or(0)
    }

    /// Duplicates a formation: a copy under a name of its own (see `export::copy_name`:
    /// "Star Tunnel" gives "Star Tunnel_1"), with its frames, still and settings (saved
    /// and not yet saved), placed just after it in the rotation, in the installed theme
    /// and the current copy. Returns the copy's name (its file's stem).
    fn duplicate_formation(&mut self, name: &str) -> Result<String, String> {
        let file = self
            .resolve(name)
            .ok_or_else(|| self.not_found(name))?;
        let source = self.source_dir().ok_or_else(|| self.no_source("omasim can't change it"))?;
        let stem = export::stem(&file).to_string();
        let ext = file[stem.len()..].to_string();
        // Only a formation that is a file itself: a theme can hold links, and copying one
        // would copy whatever it points to into the theme.
        if !std::fs::symlink_metadata(source.join("live").join(&file)).is_ok_and(|m| m.is_file()) {
            return Err(format!(
                "{} isn't a plain file in the theme, so it isn't copied",
                file
            ));
        }
        let text = export::read_theme_code(&source.join("live").join(&file))
            .map_err(|e| format!("{}: {}", file, e))?;
        let native = ext == export::NATIVE_EXT;
        let header = if native {
            export::native_header(&text).map(|(h, _)| h)
        } else {
            None
        };
        let title = header
            .as_ref()
            .and_then(|h| h.name.as_deref())
            .map(export::fit_name)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| export::name_from_stem(&stem));
        let frames = header
            .as_ref()
            .and_then(|h| h.frames.clone())
            .filter(|n| export::frames_name(n).is_ok());
        let dirs = [source.join("live"), self.live_dir()];
        let number = self.next_number();
        let new_title = export::copy_name(&title, |c| {
            let slug = export::slug(c);
            self.resolve(&slug).is_some()
                || dirs.iter().any(|d| {
                    d.join(format!("{}-{}{}", number, slug, ext)).exists()
                        || frames.is_some() && d.join(format!("{}{}", slug, sheet::EXT)).exists()
                })
        });
        let slug = export::slug(&new_title);
        let new_stem = format!("{}-{}", number, slug);
        let new_file = format!("{}{}", new_stem, ext);
        let new_frames = frames.as_ref().map(|_| format!("{}{}", slug, sheet::EXT));
        let mut body = if !native {
            text.clone()
        } else if header.as_ref().is_some_and(|h| h.name.is_some()) {
            set_name_line(&text, &new_title)
        } else {
            format!("// @name {}\n{}", new_title, text)
        };
        if let (Some(old), Some(new)) = (&frames, &new_frames) {
            body = body
                .split('\n')
                .map(|l| {
                    if l.trim() == format!("// @frames {}", old) {
                        format!("// @frames {}", new)
                    } else {
                        l.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
        for dir in &dirs {
            if !dir.join(&file).exists() && dir != &dirs[0] {
                continue;
            }
            // The frames first, so the copy never appears without them.
            if let (Some(old), Some(new)) = (&frames, &new_frames)
                && dir.join(old).exists()
            {
                read_plain(&dir.join(old))
                    .and_then(|data| crate::broker::write(&dir.join(new), &data))
                    .map_err(|e| format!("{}: {}", new, e))?;
            }
            crate::broker::write(&dir.join(&new_file), body.as_bytes())
                .map_err(|e| format!("{}: {}", new_file, e))?;
        }
        for bg in [
            source.join("backgrounds"),
            self.theme_dir.join("backgrounds"),
        ] {
            if let Some(p) = still_in(&bg, &stem) {
                let e = p
                    .extension()
                    .map(|e| e.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let to = bg.join(format!("{}.{}", new_stem, e));
                if let (Ok(data), Err(_)) = (read_plain(&p), std::fs::symlink_metadata(&to)) {
                    let _ = crate::broker::write(&to, &data);
                }
            }
        }
        // Every setting, as the original has them now: its table (on/off, colours), then
        // each of its settings written out, unsaved changes and the theme's [defaults]
        // included, so the copy looks as the original does and stays that way.
        let now = self
            .config
            .exports
            .get(&stem)
            .cloned()
            .unwrap_or_else(|| self.config.defaults.clone());
        self.write_toml(|t| {
            let mut t = Config::copy_section(&t, &stem, &new_stem, &["order"]);
            for (k, v) in now.pairs() {
                t = Config::update_text(&t, &new_stem, &k, &config::toml_value(&k, v));
            }
            t
        })?;
        if let Some(v) = self.sampled.get(&stem).cloned() {
            self.sampled.insert(new_stem.clone(), v);
        }
        self.reload();
        // Just after the original and the copies made of it before: Name, Name_1, Name_2.
        let mut list: Vec<String> = self
            .ordered
            .iter()
            .filter(|f| **f != new_file)
            .cloned()
            .collect();
        let bare = |f: &str| {
            export::stem(f)
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .trim_start_matches(['-', '_'])
                .to_string()
        };
        let base = bare(&file);
        let copy_of_it = |f: &str| {
            bare(f)
                .strip_prefix(base.as_str())
                .and_then(|r| r.strip_prefix('-'))
                .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
        };
        let mut at = list
            .iter()
            .position(|f| *f == file)
            .map(|i| i + 1)
            .unwrap_or(list.len());
        while at < list.len() && copy_of_it(&list[at]) {
            at += 1;
        }
        list.insert(at, new_file);
        self.write_toml(|mut t| {
            for (n, f) in list.iter().enumerate() {
                t = Config::update_text(&t, export::stem(f), "order", &n.to_string());
            }
            t
        })?;
        self.reload();
        self.signature = self.compute_signature();
        Ok(new_stem)
    }

    /// Renames a formation: its name (`// @name`), and its files after it, in the installed
    /// theme and the current copy, with its frames file and still, its settings section,
    /// and any screen showing it. It keeps its place in the rotation and stays on screen
    /// if it's showing. Returns its new name (the file's stem).
    fn rename_formation(&mut self, name: &str, new_name: &str) -> Result<String, String> {
        let file = self
            .resolve(name)
            .ok_or_else(|| self.not_found(name))?;
        let title = export::clean_name(new_name);
        if title.is_empty() {
            return Err("the new name is empty".into());
        }
        if title.chars().count() > export::NAME_MAX {
            return Err(format!(
                "names can be up to {} characters",
                export::NAME_MAX
            ));
        }
        let slug = export::slug(&title);
        if slug.is_empty() {
            return Err("the name needs a letter or a digit (A to Z, 0 to 9)".into());
        }
        let source = self.source_dir().ok_or_else(|| self.no_source("omasim can't change it"))?;
        let stem = export::stem(&file).to_string();
        let ext = file[stem.len()..].to_string();
        // The rotation number stays in front, if it has one.
        let number = stem
            .split(['-', '_'])
            .next()
            .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        let new_stem = match number {
            Some(n) => format!("{}-{}", n, slug),
            None => slug.clone(),
        };
        let new_file = format!("{}{}", new_stem, ext);
        if new_file != file
            && let Some(other) = self.resolve(&new_stem).or_else(|| self.resolve(&slug))
            && other != file
        {
            return Err(format!("the theme already has {}", export::stem(&other)));
        }
        let text = export::read_theme_code(&source.join("live").join(&file))
            .map_err(|e| format!("{}: {}", file, e))?;
        let native = ext == export::NATIVE_EXT;
        // An image formation's frames are renamed with it.
        let frames = native
            .then(|| export::native_header(&text).and_then(|(h, _)| h.frames))
            .flatten()
            .filter(|n| export::frames_name(n).is_ok());
        let new_frames = frames.as_ref().map(|_| format!("{}{}", slug, sheet::EXT));
        let mut body = if native {
            set_name_line(&text, &title)
        } else {
            text.clone()
        };
        if let (Some(old), Some(new)) = (&frames, &new_frames) {
            body = body
                .split('\n')
                .map(|l| {
                    if l.trim() == format!("// @frames {}", old) {
                        format!("// @frames {}", new)
                    } else {
                        l.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
        let dirs = [source.join("live"), self.live_dir()];
        if new_file != file {
            for dir in &dirs {
                if dir.join(&new_file).exists() {
                    return Err(format!("{} is already there", new_file));
                }
            }
        }
        if let (Some(old), Some(new)) = (&frames, &new_frames)
            && old != new
            && dirs.iter().any(|d| d.join(new).exists())
        {
            return Err(format!(
                "the theme already has a frames file called {}",
                new
            ));
        }
        // The frames file itself in each copy, never a link moved along with it.
        if let Some(old) = &frames
            && dirs.iter().any(|d| std::fs::symlink_metadata(d.join(old)).is_ok_and(|m| !m.is_file()))
        {
            return Err(format!("{}: is a link (files in a theme must be the files themselves)", old));
        }
        for dir in &dirs {
            // Frames first, then the formation that names them, then the old file goes.
            if let (Some(old), Some(new)) = (&frames, &new_frames)
                && old != new
                && dir.join(old).exists()
            {
                crate::broker::rename(dir.join(old), dir.join(new))
                    .map_err(|e| format!("{}: {}", old, e))?;
            }
            if !dir.join(&file).exists() {
                continue;
            }
            crate::broker::write(&dir.join(&new_file), body.as_bytes())
                .map_err(|e| format!("{}: {}", new_file, e))?;
            if new_file != file {
                let _ = crate::broker::remove(dir.join(&file));
            }
        }
        if new_stem != stem {
            for bg in [
                source.join("backgrounds"),
                self.theme_dir.join("backgrounds"),
            ] {
                if let Some(p) = still_in(&bg, &stem) {
                    let e = p
                        .extension()
                        .map(|e| e.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    // Not over a picture already there (a theme's own wallpaper of that name).
                    let to = bg.join(format!("{}.{}", new_stem, e));
                    if std::fs::symlink_metadata(&to).is_err() {
                        let _ = crate::broker::rename(&p, to);
                    }
                }
            }
            self.write_toml(|t| Config::rename_section(&t, &stem, &new_stem))?;
            if self
                .config
                .screen_formations
                .iter()
                .any(|(_, f)| *f == stem)
            {
                let list: Vec<(String, String)> = self
                    .config
                    .screen_formations
                    .iter()
                    .map(|(s, f)| {
                        (
                            s.clone(),
                            if *f == stem {
                                new_stem.clone()
                            } else {
                                f.clone()
                            },
                        )
                    })
                    .collect();
                let value = format!("\"{}\"", config::format_screens(&list));
                self.write_global(|t| Config::update_text(&t, "", "screen_formations", &value))?;
            }
            if let Some(v) = self.sampled.remove(&stem) {
                self.sampled.insert(new_stem.clone(), v);
            }
            if let Some(v) = self.live_export.remove(&stem) {
                self.live_export.insert(new_stem.clone(), v);
            }
            // Under its new name it's the same formation: it stays where it is and, if
            // it's showing, on screen.
            for f in self.exports.iter_mut().chain(self.ordered.iter_mut()) {
                if *f == file {
                    f.clone_from(&new_file);
                }
            }
            for (f, _) in self.unsupported.iter_mut() {
                if *f == file {
                    f.clone_from(&new_file);
                }
            }
        }
        self.reload();
        self.signature = self.compute_signature();
        Ok(new_stem)
    }

    /// Adds, removes, switches on or off one of the apps that turn performance mode on.
    fn edit_apps(&mut self, op: &str, name: &str) -> Result<(), String> {
        let name = crate::apps::valid_name(name)?;
        let mut apps = self.config.performance_apps.clone();
        let at = apps.iter().position(|a| a.name.eq_ignore_ascii_case(&name));
        match (op, at) {
            ("add", Some(_)) => return Err(format!("{} is already listed", name)),
            ("add", None) if apps.len() >= crate::apps::MAX_APPS => {
                return Err(format!("at most {} programs can be listed", crate::apps::MAX_APPS));
            }
            ("add", None) => apps.push(crate::apps::App { name, on: true }),
            ("remove", Some(i)) => {
                apps.remove(i);
            }
            ("enable" | "disable", Some(i)) => apps[i].on = op == "enable",
            ("remove" | "enable" | "disable", None) => {
                return Err(format!("{} isn't listed", name));
            }
            _ => return Err("app add, remove, enable or disable NAME".into()),
        }
        let value = format!("\"{}\"", crate::apps::format(&apps));
        self.write_global(|t| Config::update_text(&t, "", "performance_apps", &value))?;
        self.last_scan = None;
        self.scan_apps();
        Ok(())
    }

    /// Auto performance mode: on when a listed, switched-on app starts, off once the apps
    /// that turned it on have all closed. Scans every two seconds.
    fn scan_apps(&mut self) {
        if self
            .last_scan
            .is_some_and(|t| t.elapsed() < Duration::from_millis(1900))
        {
            return;
        }
        self.last_scan = Some(Instant::now());
        if cfg!(test) {
            return;
        }
        self.apply_battery(crate::battery::read());
        // Every listed app is looked for, so the panel can show a switched-off one running.
        let all: Vec<crate::apps::App> = self
            .config
            .performance_apps
            .iter()
            .map(|a| crate::apps::App {
                on: true,
                ..a.clone()
            })
            .collect();
        self.running_listed = if self.config.auto_performance && self.active() {
            self.procs.scan();
            crate::apps::running(&all, self.procs.list())
        } else {
            vec![]
        };
        self.running_apps = self
            .config
            .performance_apps
            .iter()
            .filter(|a| a.on && self.running_listed.contains(&a.name))
            .map(|a| a.name.clone())
            .collect();
        if self.running_apps.is_empty() {
            self.auto_held_off = false;
            // Off once nothing else is keeping it on (a low battery).
            if self.auto_started.take().is_some() && !self.battery_started {
                self.set_performance(false);
            }
            return;
        }
        if self.auto_held_off {
            return;
        }
        if !self.performance {
            self.set_performance(true);
            self.auto_started = Some(self.running_apps.clone());
        } else if self.auto_started.is_some() || self.battery_started {
            // (Taking over from a low battery, so the charger doesn't end it mid-game.)
            self.auto_started = Some(self.running_apps.clone());
        }
    }

    /// Low battery: performance mode on at or below the level while on battery, off again
    /// on the charger or 5 points above the level (unless an app is keeping it on). Turned
    /// off by hand while low, it stays off until the battery recovers.
    fn apply_battery(&mut self, r: Option<crate::battery::Reading>) {
        self.battery = r;
        let level = self.config.low_battery_level;
        self.battery_low = match r {
            Some(r) if r.discharging => {
                r.percent <= level || (self.battery_low && r.percent < level + 5.0)
            }
            _ => false,
        };
        if !self.battery_low || !self.config.low_battery {
            if !self.battery_low {
                self.battery_held_off = false;
            }
            if std::mem::take(&mut self.battery_started) && self.auto_started.is_none() {
                self.set_performance(false);
            }
            return;
        }
        if !self.battery_held_off && !self.performance && self.active() {
            self.set_performance(true);
            self.battery_started = true;
        }
    }

    pub fn next_in_s(&self) -> i64 {
        if self.config.interval == 0 || self.rotation().len() < 2 {
            return -1;
        }
        let left = self.held.unwrap_or_else(|| {
            self.config.interval as f64 - self.rotation_start.elapsed().as_secs_f64()
        });
        left.max(0.0) as i64
    }

    fn set_option(&mut self, key: &str, value: &str) -> Result<(), String> {
        let name = self.current_name();
        self.set_option_on(key, value, &name)
    }

    /// The formation a command names (`set KEY VALUE FORMATION`, `reset FORMATION`): the
    /// panel names the one a screen shows when it's set to that screen.
    fn formation_named(&self, name: &str) -> Result<String, String> {
        self.resolve(name)
            .map(|f| export::stem(&f).to_string())
            .ok_or_else(|| format!("no formation called {}", name))
    }

    /// Sets one setting: a global one, or one of formation `name`'s.
    fn set_option_on(&mut self, key: &str, value: &str, name: &str) -> Result<(), String> {
        let key = config::canonical(key);
        if !self.active() {
            return Err("the current theme isn't live".into());
        }
        let v = match (key, value) {
            ("particle_shape", "circle") => 0.0,
            ("particle_shape", "square") => 1.0,
            ("particle_shape", _) => return Err("particle_shape is circle or square".into()),
            (
                "dim_with_brightness"
                | "match_window_colors"
                | "live_colors"
                | "pause_blur"
                | "focus_borders"
                | "uncapped"
                | "video_force_wake"
                | "lock_screen"
                | "performance_keep_moving",
                "true",
            ) => 1.0,
            (
                "dim_with_brightness"
                | "match_window_colors"
                | "live_colors"
                | "pause_blur"
                | "focus_borders"
                | "uncapped"
                | "video_force_wake"
                | "lock_screen"
                | "performance_keep_moving",
                "false",
            ) => 0.0,
            (
                "dim_with_brightness"
                | "match_window_colors"
                | "live_colors"
                | "pause_blur"
                | "focus_borders"
                | "uncapped"
                | "video_force_wake"
                | "lock_screen"
                | "performance_keep_moving",
                _,
            ) => return Err(format!("{} is true or false", key)),
            _ => config::number(value).ok_or_else(|| format!("not a number: {}", value))?,
        };
        let consts_before = self.config.for_export(name).consts;
        let trails_before = self.config.adds_trails(name);
        match key {
            "fps" | "performance_fps" if !(1.0..=240.0).contains(&v) => {
                return Err(fps_range_error(key));
            }
            // Whole frames a second, as Save and the per-screen tables keep it.
            "fps" => {
                self.live_global.insert(key.into(), v.trunc());
            }
            "interval" => {
                self.live_global.insert(key.into(), v.max(0.0));
            }
            "brightness_floor" => {
                self.live_global.insert(key.into(), v.clamp(0.0, 1.0));
            }
            "live_colors" if self.performance => {
                return Err("live colours are off in performance mode: they can be changed again once it ends".into());
            }
            "dim_with_brightness"
            | "match_window_colors"
            | "live_colors"
            | "pause_blur"
            | "focus_borders"
            | "uncapped"
            | "video_force_wake"
            | "lock_screen"
            | "performance_keep_moving" => {
                self.live_global
                    .insert(key.into(), if v != 0.0 { 1.0 } else { 0.0 });
            }
            "performance_fps" => {
                self.live_global
                    .insert(key.into(), v.clamp(1.0, 240.0).trunc());
            }
            "performance_particles" => {
                self.live_global.insert(key.into(), v.clamp(0.02, 1.0));
            }
            "window_opacity" => {
                self.live_global.insert(key.into(), v.clamp(0.0, 1.0));
            }
            "unfocused_brightness" => {
                self.live_global.insert(key.into(), v.clamp(0.0, 1.0));
            }
            "window_alpha" => {
                // A share (0.85) or a percentage (85); refused out of range rather than
                // held to it, where 85 would quietly have become opaque.
                let a = if v > 1.0 && v <= 100.0 { v / 100.0 } else { v };
                if !crate::colors::window_alpha_ok(a) {
                    return Err("window_alpha is 0.3 to 1 (or 30 to 100, as a percentage)".into());
                }
                self.live_global.insert(key.into(), a);
            }
            "particle_shape" => {
                self.live_global.insert(key.into(), v);
            }
            "performance_sharpness" => {
                self.live_global.insert(key.into(), v.clamp(0.25, 1.0));
            }
            _ => {
                if !ExportOptions::default().set(key, v) {
                    return Err(format!("unknown setting: {}", key));
                }
                // A constant the formation's code declares (`const NAME = …;`), or it
                // would change nothing.
                // (The formation named, as it loads: an older picture gains Turn's.)
                if let Some(c) = key.strip_prefix("const.") {
                    let code = self
                        .resolve(name)
                        .and_then(|f| export::read_theme_code(&self.live_dir().join(f)).ok())
                        .unwrap_or_default();
                    if !crate::image::upgrade(&code).contains(&format!("const {} = ", c)) {
                        return Err(format!("{} has no constant {}", name, c));
                    }
                }
                if key == "const.turning" {
                    // The clock of a monitor showing it, or the rotation's.
                    let anim = match self.outputs.iter().find(|o| self.shown_on(o) == name) {
                        Some(o) => self.anim_on(o),
                        None => self.anim_ms / 1000.0,
                    };
                    let clock = self.turn_clock(&self.config.for_export(name), v, anim);
                    self.live_export.entry(name.to_string()).or_default().insert("const.turn_clock".into(), clock);
                }
                self.live_export
                    .entry(name.to_string())
                    .or_default()
                    .insert(key.into(), v);
            }
        }
        self.apply_overrides();
        if self.config.for_export(name).consts != consts_before || self.config.adds_trails(name) != trails_before {
            // Constants are compiled into the formation's shader, and trails given to one
            // without its own need their frames.
            self.reload_formations();
        }
        // The particle count sizes its buffers.
        Ok(())
    }

    /// The settings with every formation at its own defaults (Omasim's, and what its file
    /// suggests: camera, and a picture's jitter and density), the theme's `[defaults]`
    /// dropped, and the panel's own global settings (frame rate, window opacity,
    /// particle shape, dimming and window colours) at Omasim's. The rotation's order,
    /// what's on, and colours stay as the theme has them.
    fn default_config(&self) -> Config {
        let d = Config::default();
        let mut c = self.file_config.clone();
        c.defaults = d.defaults.clone();
        c.exports = self
            .ordered
            .iter()
            .map(|f| (export::stem(f).to_string(), self.own_defaults(f)))
            .collect();
        // Every setting the panel shows, and the rotation's interval, as `save` then writes
        // them (`default_globals`). Ones it doesn't show (the lock screen, blur, live
        // colours, the brightness floor) stay as they are.
        c.fps = d.fps;
        c.interval = d.interval;
        c.window_shade = d.window_shade;
        c.square = d.square;
        c.screen_layers.clear();
        c.follow_brightness = d.follow_brightness;
        c.follow_colors = d.follow_colors;
        c.performance_motion = d.performance_motion;
        c.performance_fps = d.performance_fps;
        c.performance_particles = d.performance_particles;
        c.performance_scale = d.performance_scale;
        c
    }

    /// Omasim's own value of every setting `default_config` resets, by its config.toml key.
    fn default_globals() -> Vec<(&'static str, f64)> {
        let d = Config::default();
        let b = |x: bool| if x { 1.0 } else { 0.0 };
        vec![
            ("fps", d.fps),
            ("interval", d.interval as f64),
            ("window_opacity", d.window_shade),
            ("particle_shape", b(d.square)),
            ("dim_with_brightness", b(d.follow_brightness)),
            ("match_window_colors", b(d.follow_colors)),
            ("performance_keep_moving", b(d.performance_motion)),
            ("performance_fps", d.performance_fps),
            ("performance_particles", d.performance_particles),
            ("performance_sharpness", d.performance_scale),
        ]
    }

    /// A formation file's own settings: Omasim's defaults with what its header suggests.
    fn own_defaults(&self, file: &str) -> ExportOptions {
        let mut o = Config::default().defaults;
        for (k, v) in self.suggested(file) {
            o.set(k, v);
        }
        o
    }

    /// What a formation file's header suggests (written to its table when it's added).
    fn suggested(&self, file: &str) -> Vec<(&'static str, f64)> {
        let Some(h) = export::read_theme_code(&self.live_dir().join(file))
            .ok()
            .and_then(|t| export::native_header(&t).map(|(h, _)| h))
        else {
            return vec![];
        };
        [
            ("distance", h.distance),
            ("height", h.height),
            ("jitter", h.jitter),
            ("density", h.start_density),
        ]
        .into_iter()
        .filter_map(|(k, v)| Some((k, v?)))
        .collect()
    }

    /// Drops every unsaved change, for every formation (`reset all`): the theme as saved.
    /// With `defaults`, everything goes back to its defaults instead (`default_config`),
    /// unsaved until it's saved to the theme.
    fn reset_all(&mut self, defaults: bool) {
        let before = self.current_options();
        let trails = self.trail_frames();
        self.live_global.clear();
        self.live_export.clear();
        self.live_screen.clear();
        self.defaulted = defaults;
        self.apply_overrides();
        if self.current_options().consts != before.consts || self.trail_frames() != trails {
            self.reload_formations();
        }
    }

    fn reset(&mut self) {
        let name = self.current_name();
        self.reset_on(&name);
    }

    /// Drops the unsaved global settings and formation `name`'s.
    fn reset_on(&mut self, name: &str) {
        let before = self.config.for_export(name);
        let trails = self.trail_frames();
        self.live_global.clear();
        self.live_export.remove(name);
        self.apply_overrides();
        let now = self.config.for_export(name);
        if now.consts != before.consts || self.trail_frames() != trails {
            self.reload_formations();
        }
    }

    /// Reloads the current formation and any screen's own, keeping the animation's place.
    fn reload_formations(&mut self) {
        // The frames are the same (only constants changed): keep them rather than decode
        // them again, many times a second while a slider moves.
        let mut reuse = export::Decoded::new();
        for ex in self
            .loaded
            .iter()
            .chain(self.pinned.values().map(|(_, e)| e))
        {
            if let (Some(name), Some(s)) = (&ex.frames, &ex.sheet) {
                reuse.insert(self.live_dir().join(name), s.clone());
            }
        }
        self.reuse = reuse;
        let t = self.anim_ms;
        self.reloading = true;
        self.load_current();
        self.reloading = false;
        self.anim_ms = t;
        self.pinned.clear();
        self.prepare_views();
        self.reuse.clear();
    }

    /// Hand edits to the installed theme's live/ folder (~/.config/omarchy/themes/<t>/live)
    /// reach the active copy Omasim draws from (Omarchy makes that copy only when the
    /// theme is set): a file added or changed there is copied over, one removed there is
    /// removed. Omasim's own saves write both, so their copies change nothing.
    fn mirror_installed(&mut self) {
        let Some(src) = self.source_toml().and_then(|p| p.parent().map(Path::to_path_buf)) else {
            self.installed = None;
            return;
        };
        let now = live_listing(&src);
        let before = self.installed.replace((self.theme.clone(), now.clone()));
        let Some((_, before)) = before.filter(|b| b.0 == self.theme && b.1 != now) else {
            return;
        };
        let dst = self.live_dir();
        // Neither side through a link: no links in a theme at all.
        let link = |p: &Path| std::fs::symlink_metadata(p).map_or(true, |m| !m.is_dir());
        if link(&src) || link(&dst) {
            return;
        }
        for (name, stamp) in &now {
            if before.get(name) == Some(stamp) {
                continue;
            }
            let Ok(data) = export::read_theme_capped(&src.join(name), export::MAX_FRAMES.max(export::MAX_CODE)) else {
                continue;
            };
            let to = dst.join(name);
            if export::read_theme_capped(&to, export::MAX_FRAMES.max(export::MAX_CODE)).is_ok_and(|d| d == data) {
                continue;
            }
            match crate::broker::write(&to, &data) {
                Ok(()) => eprintln!("omasim: {} changed in the installed theme; copied to the active one", name),
                Err(e) => eprintln!("omasim: {}: {}", to.display(), e),
            }
        }
        for name in before.keys().filter(|n| !now.contains_key(*n)) {
            let to = dst.join(name);
            if std::fs::symlink_metadata(&to).is_ok_and(|m| !m.is_dir()) && crate::broker::remove(&to).is_ok() {
                eprintln!("omasim: {} is gone from the installed theme (or is no longer a plain file there); removed from the active one", name);
            }
        }
    }

    /// The active theme's name, as Omarchy records it, if it's a name: one folder in
    /// ~/.config/omarchy/themes, never a path (`../x` would reach outside it).
    fn theme_name(&self) -> String {
        let name = export::read_theme_capped(&self.state_dir.join("theme.name"), 4096)
            .map(|b| String::from_utf8_lossy(&b).trim().to_string())
            .unwrap_or_default();
        let ok = !name.is_empty()
            && name.len() <= 255
            && !name.starts_with('.')
            && !name.contains(['/', '\\'])
            && !name.chars().any(char::is_control);
        if ok { name } else { String::new() }
    }

    fn source_toml(&self) -> Option<PathBuf> {
        // The theme as installed: ~/.local/state/omarchy/current/theme is a copy that
        // `omarchy theme set` replaces.
        // The theme's folder and its live/ themselves, never links (see `source_dir`).
        self.source_dir().map(|d| d.join("live").join("omasim.toml"))
    }

    fn save(&mut self) -> Result<(), String> {
        if self.defaulted {
            // Every formation's table down to its place, whether it's on and its colours,
            // with what its file suggests; the panel's global settings at Omasim's.
            let tables: Vec<(String, Vec<(&str, f64)>)> = self
                .ordered
                .iter()
                .map(|f| (export::stem(f).to_string(), self.suggested(f)))
                .collect();
            self.write_toml(|mut t| {
                t = Config::clear_settings(&t, "defaults", &[]);
                for (name, keys) in &tables {
                    t = Config::clear_settings(&t, name, &["order", "enabled", "border", "accent"]);
                    for (k, v) in keys {
                        t = Config::update_text(&t, name, k, &config::toml_value(k, *v));
                    }
                }
                t
            })?;
            let globals = Self::default_globals();
            self.write_global(|mut t| {
                for &(k, v) in &globals {
                    t = Config::update_text(&t, "", k, &config::toml_value(k, v));
                }
                // Every monitor shares the defaults too.
                let tables: Vec<String> = t
                    .lines()
                    .filter_map(|l| {
                        let l = l.trim();
                        let name = l.strip_prefix('[')?.strip_suffix(']')?.trim().trim_matches('"');
                        name.starts_with("screen.").then(|| name.to_string())
                    })
                    .collect();
                for name in tables {
                    t = Config::remove_section(&t, &name);
                }
                t
            })?;
            self.defaulted = false;
        }
        if self.live_global.is_empty() && self.live_export.is_empty() && self.live_screen.is_empty() {
            self.apply_overrides();
            return Ok(());
        }
        // Each monitor's own settings to config.toml's [screen.MONITOR(.FORMATION)] tables.
        if !self.live_screen.is_empty() {
            let layers = self.live_screen.clone();
            self.write_global(|mut text| {
                for (layer, opts) in &layers {
                    for (k, v) in opts {
                        text = Config::update_text(&text, &format!("screen.{}", layer), k, &config::toml_value(k, *v));
                    }
                }
                text
            })?;
            self.live_screen.clear();
        }
        let (global, per) = (self.live_global.clone(), self.live_export.clone());
        // Formation settings to the theme, global ones to config.toml.
        if !per.is_empty() {
            self.write_toml(|mut text| {
                for (name, opts) in &per {
                    for (k, v) in opts {
                        text = Config::update_text(&text, name, k, &config::toml_value(k, *v));
                    }
                }
                text
            })?;
        }
        if !global.is_empty() {
            self.write_global(|mut text| {
                for (k, v) in &global {
                    text = Config::update_text(&text, "", k, &config::toml_value(k, *v));
                }
                text
            })?;
        }
        self.live_global.clear();
        self.live_export.clear();
        self.apply_overrides();
        Ok(())
    }

    /// Every formation in the theme's live/ folder, in order, for the panel's selector.
    fn formations(&self) -> Vec<Value> {
        self.ordered
            .iter()
            .map(|f| {
                let reason = self
                    .unsupported
                    .iter()
                    .find(|(u, _)| u == f)
                    .map(|(_, e)| e);
                let stem = export::stem(&f);
                json!({
                    "name": stem,
                    "title": self.titles.get(f).cloned().unwrap_or_else(|| export::name_from_stem(stem)),
                    "enabled": self.enabled(f),
                    "supported": reason.is_none(),
                    "reason": reason,
                    "current": self.exports.get(self.index) == Some(f),
                })
            })
            .collect()
    }

    pub fn status(&self) -> Value {
        let o = self.current_options();
        let file = self
            .exports
            .get(self.index)
            .map(|f| self.live_dir().join(f).to_string_lossy().into_owned())
            .unwrap_or_default();
        let refresh = if self.cadence.refresh > 0.0 {
            self.cadence.refresh
        } else {
            60.0
        };
        let every = self.cadence.every.max(1);
        // The daemon's own program, for the panel to send its commands through: one that
        // knows every command this daemon does, where `omasim` on the PATH may be another
        // version (an older package under a newer build, or the other way round). Not
        // there once a package upgrade has replaced it ("… (deleted)").
        // This program, for the panel to run commands with (not whatever `omasim` PATH finds,
        // which may be another version). Rebuilt or upgraded while running, the kernel
        // reports it as "PATH (deleted)": the file now at that path is the new one.
        let client = std::env::current_exe()
            .ok()
            .map(|p| {
                let s = p.to_string_lossy();
                std::path::PathBuf::from(s.strip_suffix(" (deleted)").unwrap_or(&s))
            })
            .filter(|p| p.is_file() && trusted_program(p))
            .map(|p| p.to_string_lossy().into_owned());
        json!({
            "theme": self.theme,
            "client": client,
            "active": self.active(),
            "current": self.current_name(),
            "file": file,
            "index": self.rotation().iter().position(|&i| i == self.index).unwrap_or(0),
            "count": self.rotation().len(),
            "formations": self.formations(),
            "paused": self.paused(),
            "pause_reason": self.pause_reason(),
            "performance": self.performance,
            "auto_performance": self.config.auto_performance,
            "performance_auto": self.auto_started.is_some() || self.battery_started,
            "performance_battery": self.battery_started,
            "battery": self.battery.map(|b| b.percent),
            "on_battery": self.battery.is_some_and(|b| b.discharging),
            "battery_low": self.battery_low,
            "low_battery": self.config.low_battery,
            "low_battery_level": self.config.low_battery_level,
            "performance_trigger": self.auto_started.clone().unwrap_or_default(),
            "performance_apps": self.config.performance_apps.iter().map(|a| json!({ "name": a.name, "on": a.on, "running": self.running_listed.contains(&a.name) })).collect::<Vec<_>>(),
            "performance_keep_moving": self.config.performance_motion,
            "performance_fps": self.config.performance_fps,
            "performance_particles": self.config.performance_particles,
            "performance_sharpness": self.config.performance_scale,
            "match_window_colors": self.config.follow_colors,
            "live_colors": self.config.live_colors,
            "live_colors_locked": self.performance,
            "pause_blur": self.config.pause_blur,
            "focus_borders": self.config.focus_borders,
            "uncapped": self.config.uncapped,
            // The share in use: held to 75% outside experimental mode.
            "unfocused_brightness": self.config.unfocused_share(),
            "video_force_wake": self.config.video_force_wake,
            "media_playing": MediaWatch::get().playing(),
            "lock_screen": self.config.lock_screen,
            // The shell's lock is Omasim's plugin (omasim lock-screen on).
            "lock_plugin": self.lock_plugin_ok,
            // The daemon's own sandbox (wl.rs `confine`): "sockets and files" with a kernel
            // whose Landlock covers sockets, "files" with an older one, "no" without.
            "confined": match crate::paths::CONFINED.load(std::sync::atomic::Ordering::Relaxed) {
                n if n >= 9 => "sockets and files",
                n if n >= 1 => "files",
                _ => "no",
            },
            "experimental": self.config.experimental,
            "locked": self.locked,
            "window_opacity": self.config.window_shade,
            "particle_shape": if self.config.square { "square" } else { "circle" },
            "screensaver": self.saver.is_some_and(|s| s.is_screensaver()),
            "window_alpha": self.config.window_alpha,
            // Whether Omarchy's idle starts Omasim's screensaver now, or why not.
            "screensaver_takeover": if cfg!(test) { "off: tests" } else { crate::saver::Watch::get().state() },
            "elapsed_ms": self.anim_ms,
            "interval": self.config.interval,
            "held": self.held.is_some(),
            "screens_mode": if self.config.mirror { "mirror" } else { "independent" },
            "screens": self.screens(),
            "next_in_s": self.next_in_s(),
            "fps": self.config.fps,
            // What the screen gets: the cap (performance mode's, while it's on), snapped to
            // a whole share of the refresh rate.
            "effective_fps": refresh / self.cadence.rate.max(1.0),
            "dim_with_brightness": self.config.follow_brightness,
            "backlight": self.backlight.unwrap_or(-1.0),
            "gain": self.gain(),
            "brightness_floor": self.config.brightness_floor,
            "unsaved": self.defaulted || !self.live_global.is_empty() || !self.live_export.is_empty() || !self.live_screen.is_empty(),
            "cadence": { "refresh": refresh, "every": every, "effectiveFps": refresh / self.cadence.rate.max(1.0) },
            "renderer": "native",
            "gpu": self.config.gpu,
            "gpus": self.gpus.iter().map(|g| json!({
                "id": g.id, "name": g.name, "type": g.kind, "model": g.model,
                "displays": g.displays,
                "current": self.gpu_in_use.as_deref() == Some(g.id.as_str()),
            })).collect::<Vec<_>>(),
            // A picture's frames' resolution: the most its resolution reaches.
            "picture": self.loaded.as_ref().and_then(|e| e.full).map(|f| json!({"full": f})),
            // The formation has trails of its own (`@trails`): the Trails slider's 100%.
            "trails": self.loaded.as_ref().is_some_and(|e| e.trails.is_some() && !e.trails_added),
            // Its own orbit (`@spin`; 0 when it doesn't spin): what Orbit's -1 means.
            "orbit_own": self.loaded.as_ref().map(own_orbit).unwrap_or(0.0),
            // The density as drawn (the most of any screen's), when it's known.
            "drawn_density": self.drawn_density.values().copied().fold(None, |a: Option<f64>, d| Some(a.map_or(d, |a| a.max(d)))),
            // A backlight to follow: Dim with screen brightness does something.
            "has_backlight": self.backlight_dev.is_some(),
            // The formation has its own colours in omasim.toml: live colours leave it be.
            "colors_fixed": self.config.palettes.get(&self.current_name()).is_some_and(|p| p.palette().is_some()),
            "unsupported": self.unsupported.iter().map(|(f, e)| json!({"file": f, "reason": e})).collect::<Vec<_>>(),
            "options": options_json(&o),
        })
    }

    /// Handles one socket command line; returns the reply line.
    pub fn command(&mut self, line: &str) -> String {
        let words: Vec<&str> = line.split_whitespace().collect();
        // A plain status is built at most every `STATUS_REUSE`: a client asking for it
        // over and over costs the frame loop no more than that. Any other command changes
        // things, so the next status is built afresh.
        if words.as_slice() == ["status"] {
            if let Some((at, text)) = &self.status_cache
                && at.elapsed() < STATUS_REUSE
            {
                return text.clone();
            }
            let text = self.status().to_string();
            self.status_cache = Some((Instant::now(), text.clone()));
            return text;
        }
        self.status_cache = None;
        let result = |r: Result<(), String>, s: &State| match r {
            Ok(()) => s.status().to_string(),
            Err(e) => json!({ "error": e }).to_string(),
        };
        match words.as_slice() {
            ["status"] => self.status().to_string(),
            ["next"] => {
                self.step(1);
                self.status().to_string()
            }
            ["prev"] => {
                self.step(-1);
                self.status().to_string()
            }
            ["hold", v @ ("on" | "off" | "toggle")] => {
                let on = match *v {
                    "on" => true,
                    "off" => false,
                    _ => self.held.is_none(),
                };
                let r = self.hold(on);
                result(r, self)
            }
            ["screens", m @ ("mirror" | "independent")] => {
                let m = m.to_string();
                let r = self.write_global(|t| {
                    Config::update_text(&t, "", "screens", &format!("\"{}\"", m))
                });
                result(r, self)
            }
            ["gpu", choice] => {
                // Kept at once, like the screens: it's this machine's, not the theme's.
                let Some(g) = config::valid_gpu(choice) else {
                    return json!({ "error": format!("not a GPU: {}", choice) }).to_string();
                };
                if g != crate::vk::AUTO
                    && !self.gpus.is_empty()
                    && !self.gpus.iter().any(|x| x.id == g || x.model == g)
                {
                    return json!({ "error": format!("no GPU {} here (omasim gpu lists them)", g) }).to_string();
                }
                let r = self.write_global(|t| Config::update_text(&t, "", "gpu", &format!("\"{}\"", g)));
                result(r, self)
            }
            ["screen", screen, "follow"] => {
                let r = self.set_screen(screen, None);
                result(r, self)
            }
            ["screen", screen, formation] => {
                let r = self.set_screen(screen, Some(formation));
                result(r, self)
            }
            ["hold"] => {
                let r = self.hold(self.held.is_none());
                result(r, self)
            }
            ["reload"] => {
                self.reload();
                self.status().to_string()
            }
            ["set", "experimental", v @ ("true" | "false")] => {
                // A mode rather than a setting to try out: kept at once, no Save needed.
                let r = self.write_global(|t| Config::update_text(&t, "", "experimental", v));
                result(r, self)
            }
            // Kept at once too: Uncapped belongs to experimental mode, and the lock screen
            // is switched as a whole (`omasim lock-screen`, which writes it as well), so
            // neither shows as an unsaved change, nor goes with Reset or Defaults.
            ["set", k @ ("uncapped" | "lock_screen"), v @ ("true" | "false")] => {
                let r = self.write_global(|t| Config::update_text(&t, "", k, v));
                result(r, self)
            }
            ["set", "low_battery", v @ ("true" | "false")] => {
                let r = self.write_global(|t| Config::update_text(&t, "", "low_battery", v));
                if r.is_ok() {
                    self.battery_held_off = false;
                    self.apply_battery(if cfg!(test) {
                        self.battery
                    } else {
                        crate::battery::read()
                    });
                }
                result(r, self)
            }
            ["set", "low_battery_level", v] => {
                let Some(n) = config::number(v) else {
                    return json!({ "error": format!("not a number: {}", v) }).to_string();
                };
                let n = n.clamp(1.0, 99.0);
                let r = self.write_global(|t| {
                    Config::update_text(&t, "", "low_battery_level", &format!("{}", n))
                });
                if r.is_ok() {
                    self.apply_battery(if cfg!(test) {
                        self.battery
                    } else {
                        crate::battery::read()
                    });
                }
                result(r, self)
            }
            ["set", "auto_performance", v @ ("true" | "false")] => {
                let on = *v == "true";
                let r = self.write_global(|t| {
                    Config::update_text(
                        &t,
                        "",
                        "auto_performance",
                        if on { "true" } else { "false" },
                    )
                });
                if r.is_ok() {
                    self.last_scan = None;
                    self.scan_apps();
                }
                result(r, self)
            }
            // The switches above take only true or false: anything else says so, rather
            // than "unknown setting" or "not a number" from the formation settings below.
            ["set", k @ ("experimental" | "uncapped" | "lock_screen" | "low_battery" | "auto_performance"), _] => {
                json!({ "error": format!("{} is true or false", k) }).to_string()
            }
            // Machine-wide: no formation's or screen's own.
            ["set", k @ ("experimental" | "uncapped" | "lock_screen" | "low_battery" | "low_battery_level" | "auto_performance"), _, _]
            | ["set-screen", _, k @ ("experimental" | "uncapped" | "lock_screen" | "low_battery" | "low_battery_level" | "auto_performance"), _] => {
                json!({ "error": format!("{} is machine-wide: omasim set {} VALUE", k, k) }).to_string()
            }
            ["set", k, v] => {
                let r = self.set_option(k, v);
                result(r, self)
            }
            ["set", k, v, name] => {
                let r = self
                    .formation_named(name)
                    .and_then(|n| self.set_option_on(k, v, &n));
                result(r, self)
            }
            ["save"] => {
                let r = self.save();
                result(r, self)
            }
            ["reset"] => {
                self.reset();
                self.status().to_string()
            }
            ["reset", "all"] => {
                self.reset_all(false);
                self.status().to_string()
            }
            ["set-screen", screen, k, v] => {
                let r = self.set_screen_option(screen, k, v);
                result(r, self)
            }
            ["reset-screen", screen] => {
                self.reset_screen(screen);
                self.status().to_string()
            }
            ["reset", name] => match self.formation_named(name) {
                Ok(n) => {
                    self.reset_on(&n);
                    self.status().to_string()
                }
                Err(e) => json!({ "error": e }).to_string(),
            },
            ["defaults"] => {
                self.reset_all(true);
                self.status().to_string()
            }
            ["screensaver"] => {
                let r = self.start_screensaver();
                result(r, self)
            }
            ["enable", name @ ..] if !name.is_empty() => {
                let r = self.set_enabled(&name.join(" "), true);
                result(r, self)
            }
            ["disable", name @ ..] if !name.is_empty() => {
                let r = self.set_enabled(&name.join(" "), false);
                result(r, self)
            }
            ["move", name, dir] => {
                let r = self.move_formation(name, dir);
                result(r, self)
            }
            ["goto", name @ ..] if !name.is_empty() => {
                let r = self.goto(&name.join(" "));
                result(r, self)
            }
            ["delete", name @ ..] if !name.is_empty() => {
                let r = self.delete_formation(&name.join(" "));
                result(r, self)
            }
            ["duplicate", name @ ..] if !name.is_empty() => match self.duplicate_formation(&name.join(" ")) {
                Ok(n) => {
                    let mut st = self.status();
                    st["duplicated"] = json!(n);
                    st.to_string()
                }
                Err(e) => json!({ "error": e }).to_string(),
            },
            ["rename", name, new @ ..] if !new.is_empty() => {
                match self.rename_formation(name, &new.join(" ")) {
                    Ok(n) => {
                        let mut st = self.status();
                        st["renamed"] = json!(n);
                        st.to_string()
                    }
                    Err(e) => json!({ "error": e }).to_string(),
                }
            }
            ["import", path] => match self.import(path) {
                Ok(name) => {
                    let mut st = self.status();
                    st["imported"] = json!(name);
                    st.to_string()
                }
                Err(e) => json!({ "error": e }).to_string(),
            },
            ["performance", arg, rest @ ..] if rest.is_empty() || rest == ["--always"] => {
                let on = match *arg {
                    "on" => true,
                    "off" => false,
                    "toggle" => !self.performance,
                    _ => return json!({ "error": "performance on, off or toggle" }).to_string(),
                };
                // By hand: auto mode neither turns this off later nor, while the apps that
                // would turn it on are still running, back on.
                self.auto_started = None;
                self.auto_held_off = !on && !self.running_apps.is_empty();
                // The same for a low battery, until it recovers.
                self.battery_started = false;
                self.battery_held_off = !on && self.battery_low;
                self.set_performance(on);
                // --always (or shift-click): low battery's switch follows this choice for
                // good, remembered in the config: off never turns performance mode on by
                // itself again, on brings the low-battery switch back.
                if rest == ["--always"]
                    && self.config.low_battery != on
                    && let Err(e) = self.write_global(|t| {
                        Config::update_text(
                            &t,
                            "",
                            "low_battery",
                            if on { "true" } else { "false" },
                        )
                    })
                {
                    return json!({ "error": e }).to_string();
                }
                self.status().to_string()
            }
            ["app", op, name @ ..] if !name.is_empty() => {
                let r = self.edit_apps(op, &name.join(" "));
                result(r, self)
            }
            ["screensaver", "stop"] => {
                self.dismiss_screensaver();
                self.status().to_string()
            }
            _ => json!({ "error": "unknown command" }).to_string(),
        }
    }

    /// Performance mode stops the wallpaper outright (owe's still shows instead) and drops the
    /// owe and backlight polling; leaving it picks up where the formation would be now.
    fn set_performance(&mut self, on: bool) {
        if on == self.performance {
            return;
        }
        self.performance = on;
        if on {
            if !self.config.performance_motion {
                self.end_screensaver();
            }
            // Live colours stop with it (see `live_colors`): borders get Hyprland's own back.
            self.sync_behind();
        } else {
            self.end_performance_still();
            self.poll_owe();
            self.poll_backlight();
            self.rotation_start = Instant::now();
            self.sync_colors();
        }
    }

    /// The windows Omarchy opts in to transparency are see-through (`window_alpha`) while the
    /// wallpaper is live, through Omasim's own rule; otherwise Omarchy's opaque mode, which
    /// `omasim init` sets, applies (colors::window_alpha_lua). Sent only when it changes.
    fn sync_window_alpha(&mut self) {
        if cfg!(test) {
            return;
        }
        let a = self.config.window_alpha;
        let want = (self.active() && a < 1.0).then_some(a);
        if self.window_alpha_sent != Some(want) && crate::colors::hypr(&crate::colors::HyprOp::WindowAlpha(want)) {
            self.window_alpha_sent = Some(want);
        }
    }

    /// Omarchy's idle starts the screensaver; while live, Omasim holds Omarchy's
    /// screensaver switch so Omarchy's draws nothing, and starts its own (saver.rs). One
    /// that can't start (not live after all) has Omarchy's instead, past the switch; not
    /// while locked or the displays are off, when the idle wouldn't have one either.
    fn watch_idle(&mut self) {
        if cfg!(test) {
            return;
        }
        let w = crate::saver::Watch::get();
        w.want(self.active());
        if w.take_launch()
            && let Err(e) = self.start_screensaver()
            && !e.starts_with("not while")
        {
            std::thread::spawn(crate::saver::stock_saver);
        }
    }

    fn start_screensaver(&mut self) -> Result<(), String> {
        if !self.active() {
            return Err("the current theme isn't live".into());
        }
        // Frozen performance mode leaves the still on screen: nothing starts, and the idle
        // service's lock timer carries on. Light performance mode runs the screensaver as usual,
        // with its lighter settings.
        if self.performance_still() {
            return Ok(());
        }
        if self.owe_reason == "locked" || self.owe_reason == "display-off" {
            return Err(format!("not while {}", self.owe_reason));
        }
        if self.saver.is_none() {
            let now = Instant::now();
            self.saver = Some(Saver::In { since: now });
            self.saver_started = Some(now);
        }
        Ok(())
    }

    /// Any input: fade the overlay out from wherever it is.
    pub fn dismiss_screensaver(&mut self) {
        if let Some(s) = self.saver
            && let Saver::In { .. } = s
        {
            let (from, _) = s.opacity(Instant::now());
            self.saver = Some(Saver::Out {
                since: Instant::now(),
                from,
            });
        }
    }

    /// Pointer movement counts as input only once the screensaver has settled in.
    pub fn saver_armed(&self) -> bool {
        self.saver_started
            .is_some_and(|t| t.elapsed() > Duration::from_secs_f64(ARM_AFTER))
    }

    pub fn end_screensaver(&mut self) {
        self.saver = None;
        self.saver_started = None;
    }

    /// Every half second: backlight, theme changes, rotation, and (every other call
    /// pair) owe's pause policy.
    pub fn tick(&mut self, n: u64) {
        MediaWatch::get().want(self.config.video_force_wake);
        self.watch_idle();
        self.sync_window_alpha();
        self.children
            .retain_mut(|c| !matches!(c.try_wait(), Ok(Some(_))));
        self.scan_apps();
        self.sync_blur();
        self.end_performance_still();
        self.presample();
        self.make_stills();
        self.sync_colors();
        if self.active() && !self.paused() && self.config.follow_brightness {
            self.poll_backlight();
        }
        if n.is_multiple_of(2) {
            self.mirror_installed();
            let sig = self.compute_signature();
            if sig != self.signature {
                // A theme switch replaces files in a burst: settle for one more check.
                self.signature = sig;
                self.pending_reload = true;
            } else if self.pending_reload {
                self.pending_reload = false;
                self.reload();
            }
        }
        if self.config.interval > 0
            && self.held.is_none()
            && self.rotation().len() > 1
            && self.rotation_start.elapsed().as_secs() >= self.config.interval
            && !self.paused()
        {
            self.next(1);
        }
        // Performance mode spawns nothing: no owe status every 2 s. Around a lock or a
        // wake, every half second.
        let fast = self.owe_fast_until.is_some_and(|t| Instant::now() < t);
        if (fast || n.is_multiple_of(4)) && !self.performance_still() {
            self.poll_owe();
        }
    }

    fn poll_backlight(&mut self) {
        let Some(dev) = &self.backlight_dev else {
            return;
        };
        if let (Some(b), Some(m)) = (
            read_num(&dev.join("brightness")),
            read_num(&dev.join("max_brightness")),
        ) && m > 0.0
        {
            self.backlight = Some((b / m).clamp(0.0, 1.0));
        }
    }

    /// owe already tracks fullscreen windows, the lock screen, display power and battery;
    /// asking it keeps Omasim's pause rules identical to the video wallpaper's.
    fn poll_owe(&mut self) {
        // Tests don't ask the desktop: a locked screen or a fullscreen window there would
        // change what they see.
        if cfg!(test) {
            return;
        }
        // It runs on the frame loop: an owe that hangs costs a second, never the wallpaper,
        // and then isn't asked again for half a minute.
        static QUIET_UNTIL: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
        if QUIET_UNTIL.lock().is_ok_and(|q| q.is_some_and(|t| Instant::now() < t)) {
            return;
        }
        let status = if crate::broker::active() {
            crate::broker::owe_status().ok_or(())
        } else {
            crate::picture::run_tool(
                std::process::Command::new("/usr/bin/owe").arg("status").stdin(std::process::Stdio::null()),
                Duration::from_secs(1),
            )
            .map(|(out, _, finished)| (out, finished))
            .map_err(|_| ())
        };
        let Ok((stdout, finished)) = status else {
            return;
        };
        if !finished {
            if let Ok(mut q) = QUIET_UNTIL.lock() {
                *q = Some(Instant::now() + Duration::from_secs(30));
            }
            return;
        }
        let Ok(s) = serde_json::from_slice::<Value>(&stdout) else {
            return;
        };
        let b = |k: &str| s.get(k).and_then(Value::as_bool).unwrap_or(false);
        // The panel opens half a second before the lock takes hold, and owe sees the
        // displays come back on a moment after the lock screen wakes them.
        // Any program may open a layer by the panel's name, so the panel alone counts
        // only for its first 3 s, until owe confirms the lock.
        let fresh = self.lock_fields > 0
            && self
                .lock_woke
                .is_some_and(|t| t.elapsed() < Duration::from_secs(3));
        let owe_locked = b("locked");
        self.locked = owe_locked || fresh;
        // Unlocked: the wallpaper goes back under the lock. Only once the fields have
        // closed too: a lock slow to take hold (monitors reconfiguring) keeps its fields
        // open past the 3 s owe trusts them alone, and no new one opens when it lands.
        // After 30 s owe is believed regardless, so a close that went missing can't leave
        // the count stuck.
        let fields_gone = self.lock_fields == 0
            || self.lock_woke.is_none_or(|t| t.elapsed() > Duration::from_secs(30));
        if !self.locked && fields_gone {
            self.lock_fields = 0;
            self.lock_field_seen = false;
            self.lock_up = false;
            self.sync_lock_screen();
            // The lock's stills are done with: tens of megabytes of /run, which is memory.
            if self.lock_still_at.take().is_some() && !cfg!(test) {
                std::thread::spawn(remove_lock_stills);
            }
        }
        let waking = fresh && owe_locked;
        let b = |k: &str| b(k) && !(waking && k == "monitors_off");
        // With the wallpaper drawn above the lock screen, locking doesn't pause it (nor
        // does a fullscreen window, hidden under the lock); displays going off still do.
        // That includes the 0.7 s from Omasim's lock field opening to the lock taking
        // hold: the desktop still shows meanwhile, and paused there the wallpaper froze
        // just before the lock came up (and made no fresh stills for it).
        let drawn_on_lock = self.locked
            && self.config.lock_screen
            && (self.above_lock == Some(true) || (self.lock_field_seen && self.lock_plugin_ok));
        self.owe_reason = if self.locked && !drawn_on_lock {
            "locked"
        } else if b("monitors_off") {
            "display-off"
        } else if drawn_on_lock {
            if self.config.pause_on_battery && b("on_battery") {
                "battery"
            } else {
                ""
            }
        } else if b("fullscreen") {
            "fullscreen"
        } else if self.config.pause_on_battery && b("on_battery") {
            "battery"
        } else {
            ""
        }
        .into();
        // Locking or turning the displays off ends the screensaver at once.
        let lock_fade = self.saver.is_some_and(|s| !s.is_screensaver());
        if self.saver.is_some()
            && (self.owe_reason == "display-off"
                || (!lock_fade && (self.locked || self.owe_reason == "locked"))
                || (lock_fade && !self.locked))
        {
            self.end_screensaver();
        }
    }
}

/// File names in order of their leading number, so "10-x" comes after "2-y"; names
/// without one follow, alphabetically.
fn by_number(a: &str, b: &str) -> std::cmp::Ordering {
    let num = |s: &str| {
        s.split('-')
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(u64::MAX)
    };
    num(a).cmp(&num(b)).then_with(|| a.cmp(b))
}

/// A formation's still in a backgrounds/ folder: the first file named after it, any
/// image type (`4-star-tunnel.webp`, `5-hypernova.png`).
/// A formation's text with its `// @name` line saying `name` (which `export::clean_name`
/// has made one line). Text with no such line in its header is left as it is.
fn set_name_line(text: &str, name: &str) -> String {
    let mut done = false;
    let out: Vec<String> = text
        .split('\n')
        .map(|l| {
            if !done && l.trim_start().starts_with("// @name") {
                done = true;
                format!("// @name {}", name)
            } else {
                l.to_string()
            }
        })
        .collect();
    out.join("\n")
}

/// A file's bytes, if it's a plain file and not a link (see `duplicate_formation`).
fn read_plain(path: &Path) -> std::io::Result<Vec<u8>> {
    export::read_theme_capped(path, crate::picture::MAX_FILE)
}

fn still_in(dir: &Path, base: &str) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = stills(dir)
        .filter(|p| p.file_stem().is_some_and(|s| s.to_string_lossy() == base))
        .collect();
    found.sort();
    found.into_iter().next()
}

/// The pictures in a backgrounds/ folder that can be a formation's still: plain files in
/// a real folder. A theme's backgrounds/ that's a link (a theme can ship one) is no
/// folder of the theme's, so nothing in it is a still: delete, rename and duplicate then
/// never reach files outside the theme through it.
fn stills(dir: &Path) -> impl Iterator<Item = PathBuf> {
    let real = std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir());
    real.then(|| std::fs::read_dir(dir))
        .and_then(Result::ok)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|e| {
                ["webp", "png", "jpg", "jpeg"]
                    .contains(&e.to_string_lossy().to_lowercase().as_str())
            })
        })
}

/// 0 to 1 from the date and time, to the nanosecond (splitmix64's mix of it).
fn clock_seed() -> f64 {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut z = n.wrapping_add(0x9e3779b97f4a7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}

/// The layer rule that draws the wallpaper, and the lock screen plugin's password field
/// above it, over the lock screen (`above_lock = 1`: drawn, never given input), or turns
/// it off. Named, so switching it again replaces it rather than adding another.
/// How often a screen makes a fresh still for the lock while it takes hold (see
/// `State::lock_still_wanted`): each costs well under 10 ms of the frame loop.
const LOCK_STILL_EVERY: Duration = Duration::from_millis(100);

/// The lock screen's socket calls, made off the frame loop (see `State::sync_lock_screen`),
/// each kind on its own thread so a slow shell never holds up the rule: Hyprland's
/// above-lock rule, in the order asked; and the lock plugin's `drawingAs`, whose
/// answer says the lock is Omasim's.
struct LockCalls {
    drawing: std::sync::mpsc::Sender<&'static str>,
    rule: std::sync::mpsc::Sender<bool>,
    plugin_ok: std::sync::Arc<std::sync::atomic::AtomicBool>,
    rule_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl LockCalls {
    fn get() -> &'static LockCalls {
        static CALLS: std::sync::OnceLock<LockCalls> = std::sync::OnceLock::new();
        CALLS.get_or_init(|| {
            use std::sync::atomic::{AtomicBool, Ordering};
            let plugin_ok = std::sync::Arc::new(AtomicBool::new(false));
            let rule_failed = std::sync::Arc::new(AtomicBool::new(false));
            let (drawing, rx) = std::sync::mpsc::channel::<&'static str>();
            let ok = plugin_ok.clone();
            std::thread::spawn(move || {
                let mut known = PluginOk::default();
                for on in rx {
                    // With the layer id: the plugin names its layers with it. 1.2.6's
                    // patched lock doesn't answer on this target, and so isn't drawn on.
                    let answer = crate::colors::shell_answer(&["omasim.lock", "drawingAs", on, layer_id()]);
                    ok.store(known.answer(answer), Ordering::Relaxed);
                }
            });
            let (rule, rx) = std::sync::mpsc::channel::<bool>();
            let failed = rule_failed.clone();
            std::thread::spawn(move || {
                for want in rx {
                    let op = crate::colors::HyprOp::LockRule { on: want, id: Some(layer_id().to_string()) };
                    if !crate::colors::hypr(&op) {
                        failed.store(true, Ordering::Relaxed);
                    } else if want {
                        // The wallpaper is over the lock: the lock's still layers can go.
                        crate::colors::shell_call(&["omasim.lock", "lifted"]);
                    }
                }
            });
            LockCalls { drawing, rule, plugin_ok, rule_failed }
        })
    }
    fn drawing(&self, on: &'static str) {
        let _ = self.drawing.send(on);
    }
    fn rule(&self, want: bool) {
        let _ = self.rule.send(want);
    }
    fn plugin_ok(&self) -> bool {
        self.plugin_ok.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Whether a rule call failed since last asked (the next look sets it again).
    fn rule_failed(&self) -> bool {
        self.rule_failed.swap(false, std::sync::atomic::Ordering::Relaxed)
    }
}

/// A name as an error message shows it: cut at 64 characters, so a long one doesn't fill
/// the answer.
fn shown_name(name: &str) -> String {
    match name.char_indices().nth(64) {
        Some((i, _)) => format!("{}…", &name[..i]),
        None => name.to_string(),
    }
}

fn fps_range_error(key: &str) -> String {
    format!("{} is from 1 to 240 (it's a cap: frames follow the display, so 60 Hz gives 60, 30, 20, 15 …)", key)
}

/// What the `drawingAs` answers say: the last real answer, so one the shell was too
/// busy to give in time (it's busiest just as a lock is made) doesn't read as "not
/// Omasim's lock"; two missed in a row (10 s: the shell gone) do.
#[derive(Default)]
struct PluginOk {
    ok: bool,
    missed: u32,
}

impl PluginOk {
    fn answer(&mut self, answer: Option<bool>) -> bool {
        match answer {
            Some(ok) => {
                self.ok = ok;
                self.missed = 0;
            }
            None => {
                self.missed += 1;
                if self.missed >= 2 {
                    self.ok = false;
                }
            }
        }
        self.ok
    }
}

/// Whether media is playing (`portal::MediaBus`), looked at every 3 s on its own thread
/// while `video_force_wake` wants it, so the event loop never waits on the bus or a
/// player. Not looking, it reads as not playing.
pub struct MediaWatch {
    want: std::sync::Arc<std::sync::atomic::AtomicBool>,
    playing: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl MediaWatch {
    pub fn get() -> &'static MediaWatch {
        static WATCH: std::sync::OnceLock<MediaWatch> = std::sync::OnceLock::new();
        WATCH.get_or_init(|| {
            use std::sync::atomic::{AtomicBool, Ordering};
            let want = std::sync::Arc::new(AtomicBool::new(false));
            let playing = std::sync::Arc::new(AtomicBool::new(false));
            let (w, p) = (want.clone(), playing.clone());
            if !cfg!(test) {
                std::thread::spawn(move || {
                    // One connection kept between looks; none held while it isn't wanted.
                    let mut bus = None;
                    let mut asked = false;
                    loop {
                        let now = if crate::broker::active() {
                            // The broker holds the bus (the daemon can't reach it).
                            let want = w.load(Ordering::Relaxed);
                            let r = if want || asked { crate::broker::media(want) } else { false };
                            asked = want;
                            r
                        } else if w.load(Ordering::Relaxed) {
                            // Answers come from any program on the bus: should reading one
                            // ever panic, it counts as not playing, on a new connection,
                            // rather than leaving the last answer (perhaps playing) stuck.
                            let b = bus.get_or_insert_with(crate::portal::MediaBus::new);
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| b.playing())) {
                                Ok(r) => r.unwrap_or(false),
                                Err(_) => {
                                    bus = None;
                                    false
                                }
                            }
                        } else {
                            bus = None;
                            false
                        };
                        p.store(now, Ordering::Relaxed);
                        std::thread::sleep(Duration::from_secs(3));
                    }
                });
            }
            MediaWatch { want, playing }
        })
    }
    fn want(&self, on: bool) {
        self.want.store(on, std::sync::atomic::Ordering::Relaxed);
        if !on {
            self.playing.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }
    pub fn playing(&self) -> bool {
        self.playing.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The rule that lifts the wallpaper, and the lock plugin's field and its backdrop, over
/// the lock: by their names with this daemon's layer id (`layer_id`) in them, so a program
/// that doesn't know the id can't open a layer the rule lifts over the lock (to draw a
/// lock screen of its own there). Off with no id: a namespace nothing has.
///
/// With it, a second rule, on whenever there's an id: the lock plugin's still layers,
/// which show a still of the wallpaper only while a lock takes hold, over the lock from
/// its first frame (lifted then, the wallpaper itself would go missing from the desktop
/// Hyprland draws until that frame; the stills have nothing to lose there), until the
/// wallpaper is lifted.
pub fn lock_rule(on: bool, id: Option<&str>) -> String {
    let (ns, still) = match id {
        Some(id) => (format!("^omasim-(lock-field-|lock-focus-)?{id}$"), format!("^omasim-lock-still-{id}$")),
        None => ("^omasim-none$".into(), "^omasim-none$".into()),
    };
    let has_id = id.is_some();
    // `eval` puts `return` before its code: two statements go in a function called at once.
    format!(
        "(function() hl.layer_rule({{ name = 'omasim-above-lock', enabled = {on}, match = {{ namespace = '{ns}' }}, above_lock = 1 }}) \
         hl.layer_rule({{ name = 'omasim-lock-still', enabled = {has_id}, match = {{ namespace = '{still}' }}, above_lock = 1 }}) end)()"
    )
}

/// This daemon's layer id: a random UUID, new at each start, in the names of its layers
/// (`omasim-ID`) and of the lock plugin's (told it with `drawingAs`), and nowhere
/// else but the lock rule. A sandboxed app with a Wayland connection can't learn it.
pub fn layer_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        use std::io::Read;
        let mut b = [0u8; 16];
        if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
            // No /dev/urandom: the clock and the process, never all zeros.
            let t = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
            b = (t ^ ((std::process::id() as u128) << 64)).to_le_bytes();
        }
        b[6] = (b[6] & 0x0f) | 0x40;
        b[8] = (b[8] & 0x3f) | 0x80;
        let h: String = b.iter().map(|x| format!("{:02x}", x)).collect();
        format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
    })
}

/// How often each screen is read for the border colours: the read rides on a frame and
/// nothing waits for it. Measured against an orbiting formation (behind.rs's `replay`),
/// borders follow particles closest at this rate; the send rules there keep Hyprland's
/// share small. OMASIM_BEHIND_MS overrides it, for measuring.
fn behind_interval() -> Duration {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    Duration::from_millis(*MS.get_or_init(|| {
        std::env::var("OMASIM_BEHIND_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|ms| (20..=10_000).contains(ms))
            .unwrap_or(50)
    }))
}

/// A formation's own orbit, as Orbit's -1 draws it (see wl.rs): its `@spin` rate, or 0.
fn own_orbit(e: &export::Export) -> f64 {
    if e.spins { e.spin_rate } else { 0.0 }
}

/// A formation's settings as the panel reads them.
fn options_json(o: &ExportOptions) -> Value {
    json!({
        "brightness": o.brightness, "soften_highlights": o.highlights, "distance": o.distance, "zoom": o.zoom,
        "height": o.height, "orbit": o.orbit, "speed": o.speed, "consts": o.consts,
        "density": o.density, "jitter": o.jitter, "trails": o.trails,
        "move_x": o.shift[0], "move_y": o.shift[1],
        "camera_x": o.eye[0], "camera_y": o.eye[1], "camera_z": o.eye[2],
        "tilt": o.tilt.unwrap_or_else(|| crate::camera::Camera::tilt_of(o.distance, o.height)),
        "roll": o.roll,
        "saturation": o.saturation, "red": o.rgb[0], "green": o.rgb[1], "blue": o.rgb[2],
    })
}

/// An uncompressed 32-bit BMP of BGRA8 pixels, top row first as the GPU gives them
/// (written bottom row first, as BMP keeps them).
fn write_bmp(mut out: impl std::io::Write, bgra: &[u8], w: u32, h: u32) -> std::io::Result<()> {
    let row = w as usize * 4;
    if bgra.len() != row * h as usize {
        return Err(std::io::Error::other("wrong size"));
    }
    // A BMP's sizes are 32-bit: a picture past them is refused, never written wrong.
    let too_big = || std::io::Error::other("too big for a BMP");
    let data = u32::try_from(row * h as usize).map_err(|_| too_big())?;
    let total = data.checked_add(54).ok_or_else(too_big)?;
    let (wi, hi) = (i32::try_from(w).map_err(|_| too_big())?, i32::try_from(h).map_err(|_| too_big())?);
    let mut head = Vec::with_capacity(54);
    head.extend_from_slice(b"BM");
    head.extend_from_slice(&total.to_le_bytes());
    head.extend_from_slice(&0u32.to_le_bytes());
    head.extend_from_slice(&54u32.to_le_bytes());
    head.extend_from_slice(&40u32.to_le_bytes());
    head.extend_from_slice(&wi.to_le_bytes());
    head.extend_from_slice(&hi.to_le_bytes());
    head.extend_from_slice(&1u16.to_le_bytes());
    head.extend_from_slice(&32u16.to_le_bytes());
    head.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB: Qt reads it opaque
    head.extend_from_slice(&data.to_le_bytes());
    head.extend_from_slice(&[0u8; 16]);
    out.write_all(&head)?;
    for r in bgra.chunks_exact(row).rev() {
        out.write_all(r)?;
    }
    out.flush()
}

/// Where the lock's stills go: `$XDG_RUNTIME_DIR/omasim` (the lock plugin takes them only
/// from there), made 0700 if it isn't there, and used only if it's this user's alone: a
/// link, someone else's folder or one others can reach is refused.
fn lock_still_dir() -> Option<std::path::PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let run = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty())?);
    if !is_private(&run) {
        return None;
    }
    let dir = run.join("omasim");
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    is_private(&dir).then_some(dir)
}

/// Writes a screen's lock still (BGRA8, see `State::lock_still_wanted`) to the session's
/// runtime folder and hands it to the lock plugin. Runs on its own thread.
pub fn send_lock_still(screen: &str, seq: u64, px: &[u8], w: u32, h: u32) {
    use std::os::unix::fs::OpenOptionsExt;
    let Some(dir) = lock_still_dir() else {
        return;
    };
    let safe: String = screen.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    // Stills come every 100 ms while the lock takes hold, each written on its own thread:
    // one finishing after a newer one is dropped, and each writes its own temporary file.
    // The check that it's still the newest and its rename into place are done together.
    static LATEST: std::sync::Mutex<BTreeMap<String, u64>> = std::sync::Mutex::new(BTreeMap::new());
    let newest = || LATEST.lock().is_ok_and(|m| m.get(&safe).is_none_or(|&last| seq >= last));
    if !newest() {
        return;
    }
    // An uncompressed BMP: the GPU's pixels are already in its byte order, so it's written
    // in a few milliseconds and the lock reads it as fast. A PNG took a few hundred to
    // compress and decode, and the lock came up on a still that far behind the wallpaper.
    let path = dir.join(format!("lock-{}.bmp", safe));
    let tmp = dir.join(format!(".lock-{}-{}.bmp.tmp", safe, seq));
    const O_NOFOLLOW: i32 = 0o400000;
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(&tmp)
        .ok()
        .is_some_and(|f| write_bmp(std::io::BufWriter::with_capacity(1 << 20, f), px, w, h).is_ok())
        && LATEST.lock().is_ok_and(|mut m| {
            if m.get(&safe).is_some_and(|&last| seq < last) {
                return false;
            }
            m.insert(safe.clone(), seq);
            std::fs::rename(&tmp, &path).is_ok()
        });
    if written {
        let url = format!("file://{}?v={}", path.display(), seq);
        crate::colors::shell_call(&["omasim.lock", "still", screen, &url]);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Removes the lock's stills once it's unlocked: tens of megabytes in /run, which is
/// memory. The next lock writes fresh ones before it's up. Only Omasim's own still files
/// (regular files, by name), never what a link points to.
pub fn remove_lock_stills() {
    let Some(dir) = lock_still_dir() else {
        return;
    };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    for e in rd.flatten().take(1000) {
        let name = e.file_name().to_string_lossy().into_owned();
        let ours = (name.starts_with("lock-") && name.ends_with(".bmp"))
            || (name.starts_with(".lock-") && name.ends_with(".bmp.tmp"));
        if ours && std::fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_file()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Media playing keeps the session awake, unless turned off or once locked.
    #[test]
    fn playing_media_keeps_the_session_awake() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        assert!(s.config.video_force_wake, "on by default");
        assert!(s.stay_awake(true));
        assert!(!s.stay_awake(false), "nothing playing");
        s.locked = true;
        assert!(!s.stay_awake(true), "not behind the lock");
        s.locked = false;
        s.set_option("video_force_wake", "false").unwrap();
        assert!(!s.stay_awake(true), "turned off");
        assert!(s.set_option("video_force_wake", "maybe").is_err());
    }

    #[test]
    fn unfocused_borders_keep_their_usual_reach_outside_experimental_mode() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        assert_eq!(s.config.unfocused_share(), 0.75, "the default");
        // window_alpha: a share or a percentage; out of range, refused, not held to it.
        s.set_option("window_alpha", "0.85").unwrap();
        assert_eq!(s.status()["window_alpha"], 0.85);
        s.set_option("window_alpha", "75").unwrap();
        assert_eq!(s.status()["window_alpha"], 0.75);
        for bad in ["0.1", "20", "150", "-1"] {
            assert!(s.set_option("window_alpha", bad).unwrap_err().contains("0.3 to 1"), "{bad}");
        }
        assert_eq!(s.status()["window_alpha"], 0.75, "unchanged by a refused value");
        s.set_option("unfocused_brightness", "0").unwrap();
        assert_eq!(s.config.unfocused_share(), 0.0, "down to 0 in any mode");
        s.set_option("unfocused_brightness", "0.9").unwrap();
        assert_eq!(s.config.unfocused_brightness, 0.9, "kept as set");
        assert_eq!(s.config.unfocused_share(), 0.75, "held to 75% outside experimental mode");
        s.config.experimental = true;
        assert_eq!(s.config.unfocused_share(), 0.9);
        // (Setting it rebuilds the configuration from what's saved, experimental mode too.)
        s.set_option("unfocused_brightness", "1.5").unwrap();
        s.config.experimental = true;
        assert_eq!(s.config.unfocused_share(), 1.0, "kept to 0..1");
        s.config.experimental = false;
        assert_eq!(s.config.unfocused_share(), 0.75);
    }

    /// Performance mode turns live colours off and keeps them from being changed; the
    /// setting itself is kept and comes back as it ends.
    #[test]
    fn trails_are_a_formation_setting_like_jitter() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        // Star Tunnel (trails of its own), then a formation without.
        let mut seen = vec![];
        for _ in 0..s.exports.len() {
            let own = s.loaded.as_ref().is_some_and(|e| e.trails.is_some());
            if !seen.contains(&own) {
                seen.push(own);
                let name = s.current_name();
                let st = s.status();
                assert_eq!(st["options"]["trails"], -1.0, "{name}: its own by default");
                assert_eq!(st["trails"], own, "{name}: says whether it has trails of its own");
                let st: Value = serde_json::from_str(&s.command("set trails 50")).unwrap();
                assert_eq!(st["options"]["trails"], 50.0, "{}", st["options"]);
                let e = s.loaded.as_ref().unwrap();
                assert!(e.trails.is_some(), "{name}: every formation can have trails");
                assert_eq!(e.trails_added, !own, "{name}: given to one without its own");
                assert_eq!(st["trails"], own, "{name}: still its own trails only");
                // Moving the slider on from there is drawn, not a reload.
                let was = s.export_gen;
                s.command("set trails 120");
                assert_eq!(s.export_gen, was, "{name}: drawn, not compiled in");
                let st: Value = serde_json::from_str(&s.command("set trails 300")).unwrap();
                assert_eq!(st["options"]["trails"], 200.0, "200% outside experimental mode");
                // Off again: a formation that was only given trails drops their frames.
                s.command("set trails 0");
                assert_eq!(s.loaded.as_ref().unwrap().trails.is_some(), own, "{name}");
            }
            s.command("next");
        }
        assert_eq!(seen.len(), 2, "formations with and without trails of their own");
        let st: Value = serde_json::from_str(&s.command("set uncapped true")).unwrap();
        assert_eq!(st["uncapped"], true, "{st}");
        assert!(!s.config.uncapped_now(), "but only counts in experimental mode");
        assert!(!s.live_global.contains_key("uncapped"), "kept at once, like experimental mode");
        assert!(std::fs::read_to_string(&s.config_path).unwrap().contains("uncapped = true"));
        s.command("set lock_screen false");
        assert!(!s.live_global.contains_key("lock_screen"), "the lock screen too");
    }

    /// Reset brings back trails a formation was only given (and their frames with them),
    /// and drops them again: as Trails moving across 0 does.
    #[test]
    fn reset_reloads_for_trails_a_formation_was_given() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        for _ in 0..s.exports.len() {
            if s.loaded.as_ref().is_some_and(|e| e.trails.is_none()) {
                break;
            }
            s.command("next");
        }
        assert!(s.loaded.as_ref().unwrap().trails.is_none(), "a formation without trails");
        s.command("set trails 50");
        assert!(s.loaded.as_ref().unwrap().trails_added);
        s.command("reset");
        assert!(s.loaded.as_ref().unwrap().trails.is_none(), "reset drops the frames");
        s.command("set trails 60");
        s.command("reset all");
        assert!(s.loaded.as_ref().unwrap().trails.is_none(), "reset all too");
    }

    /// The status gives the panel what's in use: the formation's own orbit for Orbit's
    /// default, and Unfocused borders as held outside experimental mode.
    #[test]
    fn status_gives_the_values_in_use() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        let st = s.status();
        let e = s.loaded.as_ref().unwrap();
        assert_eq!(st["orbit_own"], if e.spins { e.spin_rate } else { 0.0 });
        s.config.experimental = true;
        s.set_option("unfocused_brightness", "0.9").unwrap();
        s.config.experimental = false;
        assert_eq!(s.status()["unfocused_brightness"], 0.75, "held to 75%");
        let st = s.status();
        assert!(st["has_backlight"].is_boolean() && st["colors_fixed"].is_boolean());
        assert!(st["drawn_density"].is_null(), "unknown until a screen draws");
        s.drawn_density.insert("DP-1".into(), 120.0);
        s.drawn_density.insert("DP-2".into(), 180.0);
        assert_eq!(s.status()["drawn_density"], 180.0, "the most of any screen's");
    }

    #[test]
    fn the_lock_keeps_the_wallpapers_frame_rate() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        s.saver = Some(Saver::Lock { since: Instant::now() });
        assert!(!s.saver_at_full_rate(), "the wallpaper's own rate while it locks");
        s.set_performance(true);
        s.saver = Some(Saver::Lock { since: Instant::now() });
        assert!(s.config.performance_motion && !s.saver_at_full_rate(), "performance mode's rate while it locks");
        s.saver = Some(Saver::Out { since: Instant::now(), from: 1.0 });
        assert!(s.saver_at_full_rate(), "the 0.2 s fade back stays smooth");
        s.saver = None;
        assert!(!s.saver_at_full_rate());
    }

    #[test]
    fn performance_mode_locks_live_colors_off() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        s.config.live_colors = true;
        assert!(s.live_colors());
        s.set_performance(true);
        assert!(!s.live_colors(), "off in performance mode");
        assert!(!s.behind_wanted() && !s.want_probe());
        let err = s.set_option("live_colors", "false").expect_err("locked meanwhile");
        assert!(err.contains("performance mode"), "{err}");
        assert!(s.config.live_colors, "the setting is kept");
        s.set_performance(false);
        assert!(s.live_colors(), "back as it ends");
    }

    /// The lock's still is a BMP Qt reads: its header, and rows bottom first.
    #[test]
    fn lock_stills_are_bmps() {
        // 2x2: top row blue then green, bottom row red then white (BGRA).
        let px = [255, 0, 0, 0, 0, 255, 0, 0, 0, 0, 255, 0, 255, 255, 255, 0];
        let mut out = vec![];
        write_bmp(&mut out, &px, 2, 2).unwrap();
        assert_eq!(out.len(), 54 + 16);
        assert_eq!(&out[..2], b"BM");
        assert_eq!(u32::from_le_bytes(out[2..6].try_into().unwrap()), 70);
        assert_eq!(u32::from_le_bytes(out[10..14].try_into().unwrap()), 54);
        assert_eq!(i32::from_le_bytes(out[18..22].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(out[28..30].try_into().unwrap()), 32);
        assert_eq!(&out[54..62], &px[8..16], "bottom row first");
        assert_eq!(&out[62..70], &px[0..8]);
        assert!(write_bmp(&mut vec![], &px[..12], 2, 2).is_err(), "short: refused");
    }

    #[test]
    fn files_sort_by_number() {
        let mut v = vec!["10-b.html", "2-a.html", "x.html", "0-c.html"];
        v.sort_by(|a, b| by_number(a, b));
        assert_eq!(v, ["0-c.html", "2-a.html", "10-b.html", "x.html"]);
    }

    #[test]
    fn wallpaper_fades_in_from_black() {
        assert_eq!(wall_fade(0.0), 0.0, "the first frame is black");
        assert!((wall_fade(WALL_FADE_IN) - 1.0).abs() < 1e-9);
        assert!((wall_fade(WALL_FADE_IN * 0.5) - 0.5).abs() < 1e-9);
        let mut last = 0.0;
        for i in 1..=30 {
            let a = wall_fade(WALL_FADE_IN * i as f64 / 30.0);
            assert!(a > last, "brightens every frame");
            last = a;
        }
    }

    #[test]
    fn saver_fades() {
        let t0 = Instant::now();
        let s = Saver::In { since: t0 };
        assert!(s.opacity(t0).0 < 0.01);
        assert!((s.opacity(t0 + Duration::from_secs_f64(FADE_IN)).0 - 1.0).abs() < 1e-9);
        let o = Saver::Out {
            since: t0,
            from: 1.0,
        };
        assert_eq!(
            o.opacity(t0 + Duration::from_secs_f64(FADE_OUT)),
            (0.0, true)
        );
        // A half-faded overlay leaves in half the time.
        let h = Saver::Out {
            since: t0,
            from: 0.5,
        };
        assert!(h.opacity(t0 + Duration::from_secs_f64(FADE_OUT * 0.5)).1);
    }

    /// Locking with Omasim's lock fades the wallpaper in over the windows: quickly (done
    /// before the lock takes hold), going on from the screensaver without a dip, and
    /// giving the windows back if the lock never comes.
    #[test]
    fn the_lock_fades_in_like_the_screensaver() {
        let t0 = Instant::now();
        let l = Saver::Lock { since: t0 };
        assert!(l.opacity(t0).0 < 0.01);
        assert!((l.opacity(t0 + Duration::from_secs_f64(LOCK_FADE_IN)).0 - 1.0).abs() < 1e-9);
        assert!(!l.opacity(t0 + Duration::from_secs(1)).1, "kept while the lock comes up");
        assert!(l.opacity(t0 + Duration::from_secs_f64(LOCK_FADE_MAX)).1, "no lock: given up");
        assert!(!l.is_screensaver() && Saver::In { since: t0 }.is_screensaver());
        // The screensaver halfway in carries on from there.
        let half = Saver::In { since: t0 };
        let now = t0 + Duration::from_secs_f64(FADE_IN / 2.0);
        let (a, _) = half.opacity(now);
        let (b, _) = half.into_lock(now).opacity(now);
        assert!((a - b).abs() < 1e-6, "no dip: {a} -> {b}");
    }

    /// The lock's fade starts with Omasim's lock field, keeps the windows shaded (the
    /// overlay covers them), and ends as the lock comes up.
    #[test]
    fn the_lock_fade_ends_when_the_lock_is_up() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        s.config.lock_screen = true;
        s.lock_plugin_ok = true;
        s.lock_panel_changed(true);
        assert!(matches!(s.saver, Some(Saver::Lock { .. })), "fading in over the windows");
        assert!(!s.lock_rule_wanted(), "not over the lock while the windows still show");
        s.saver = Some(Saver::Lock { since: Instant::now() - Duration::from_secs_f64(LOCK_FADE_IN) });
        assert!(s.lock_rule_wanted(), "the fade covers the windows: over the lock ahead of it");
        s.saver = None;
        s.lock_woke = Some(Instant::now());
        assert!(!s.lock_rule_wanted(), "the fade gave up with no lock: back under");
        s.saver = Some(Saver::Lock { since: Instant::now() });
        s.lock_surface_up();
        assert!(s.saver.is_none(), "the lock is up: the fade is done with");
        // Not Omasim's lock: no fade.
        s.lock_field_seen = false;
        s.lock_up = false;
        s.lock_fields = 0;
        s.lock_plugin_ok = false;
        s.lock_panel_changed(true);
        assert!(s.saver.is_none());
    }

    /// After unlock, or a lock cancelled before its surface, the
    /// wallpaper must not be lifted over the desktop by a Lock fade still on the books.
    /// State as poll_owe's unlock block leaves it just before it calls sync_lock_screen.
    #[test]
    fn unlock_puts_the_wallpaper_back_under() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        s.config.lock_screen = true;
        s.lock_plugin_ok = true;
        s.lock_panel_changed(true);
        s.saver = Some(Saver::Lock { since: Instant::now() - Duration::from_secs_f64(LOCK_FADE_IN) });
        assert!(s.lock_rule_wanted(), "locking, fade covers: lifted (as designed)");
        // Unlock during the fade: fields close, owe says unlocked.
        s.lock_panel_changed(false);
        s.locked = false;
        s.lock_fields = 0;
        s.lock_field_seen = false;
        s.lock_up = false;
        assert!(!s.lock_rule_wanted(), "unlocked: the rule must be off (saver still Lock: {:?})", s.saver);
    }

    /// One timed-out `drawingAs` answer keeps the last good one, so the lock
    /// still fades and makes stills; two missed in a row, or a real "no", don't.
    #[test]
    fn one_slow_shell_answer_keeps_the_lock_handling() {
        let tmp = tempdir::TempDir::new();
        let sock = tmp.0.join("s.sock");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let h = std::thread::spawn(move || {
            let c = l.accept();
            std::thread::sleep(Duration::from_secs(3));
            drop(c);
        });
        let answer = crate::colors::shell_answer_at(&sock, &["omasim.lock", "stopDrawing"]);
        h.join().unwrap();
        assert_eq!(answer, None, "timed out: no answer, not a no");
        let mut known = PluginOk::default();
        assert!(known.answer(Some(true)));
        let ok = known.answer(answer);
        assert!(ok, "one missed answer keeps the last good one");
        let Some((_t, mut s)) = theme_state() else {
            return;
        };
        s.config.lock_screen = true;
        s.lock_plugin_ok = ok;
        s.lock_panel_changed(true);
        assert!(matches!(s.saver, Some(Saver::Lock { .. })), "fades");
        assert!(s.lock_still_wanted("DP-1", 0).is_some(), "makes stills");
        assert!(!known.answer(None), "two missed in a row: the shell's gone");
        assert!(known.answer(Some(true)));
        assert!(!known.answer(Some(false)), "a real no is believed at once");
    }

    #[test]
    fn private_folders_are_checked() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempdir::TempDir::new();
        let d = tmp.0.join("mine");
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(is_private(&d));
        // Others can enter it, it's a link to a private folder, or it isn't there.
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!is_private(&d));
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&d, tmp.0.join("link")).unwrap();
        assert!(!is_private(&tmp.0.join("link")));
        assert!(!is_private(&tmp.0.join("missing")));
        // Never /tmp/omasim.sock itself.
        assert_ne!(socket_path(), std::env::temp_dir().join("omasim.sock"));
    }

    /// A live theme laid out from Omasim's own formations, as `omasim init` makes one.
    fn theme_state() -> Option<(tempdir::TempDir, State)> {
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../formations");
        let tmp = tempdir::TempDir::new();
        let live = tmp.0.join("theme/live");
        crate::lay_out(&src, &live).unwrap();
        std::fs::write(tmp.0.join("theme.name"), "test-theme").unwrap();
        // The "installed" theme, a second copy, as ~/.config/omarchy/themes would hold.
        let installed = tmp.0.join("themes/test-theme/live");
        std::fs::create_dir_all(&installed).unwrap();
        for e in std::fs::read_dir(&live).unwrap().flatten() {
            std::fs::copy(e.path(), installed.join(e.file_name())).unwrap();
        }
        let mut s = State::new(tmp.0.clone());
        s.themes_dir = tmp.0.join("themes");
        Some((tmp, s))
    }

    #[test]
    fn a_shown_name_two_formations_share_picks_neither() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        s.reload();
        let star = s.exports.iter().find(|f| export::stem(f).ends_with("star-tunnel")).cloned().unwrap();
        // A hand-made copy keeping its @name.
        std::fs::copy(s.live_dir().join(&star), s.live_dir().join("90-my-copy.formation.js")).unwrap();
        s.reload();
        let title = s.titles[&star].clone();
        for name in [title.clone(), title.to_lowercase(), export::slug(&title)] {
            assert_eq!(s.resolve(&name), None, "{}", name);
        }
        let e: Value = serde_json::from_str(&s.command(&format!("delete {}", export::slug(&title)))).unwrap();
        assert!(e["error"].as_str().unwrap().contains("more than one formation is called"), "{}", e);
        assert!(s.live_dir().join(&star).exists() && s.live_dir().join("90-my-copy.formation.js").exists());
        // Each still goes by its file name.
        assert_eq!(s.resolve(export::stem(&star)).as_deref(), Some(star.as_str()));
        assert_eq!(s.resolve("90-my-copy").as_deref(), Some("90-my-copy.formation.js"));
    }

    #[test]
    fn a_theme_name_or_folder_never_reaches_outside_the_themes() {
        let Some((tmp, mut s)) = theme_state() else { return };
        for bad in ["../../x", "..", ".hidden", "a/b", "a\\b", "x\u{1b}y", ""] {
            std::fs::write(tmp.0.join("theme.name"), bad).unwrap();
            assert_eq!(s.theme_name(), "", "{:?}", bad);
        }
        std::fs::write(tmp.0.join("theme.name"), "test-theme\n").unwrap();
        assert_eq!(s.theme_name(), "test-theme");
        s.reload();
        assert!(s.source_toml().is_some());
        // The installed theme's folder a link (to a real theme elsewhere): nothing is
        // written through it.
        let real = tmp.0.join("elsewhere");
        std::fs::rename(tmp.0.join("themes/test-theme"), &real).unwrap();
        std::os::unix::fs::symlink(&real, tmp.0.join("themes/test-theme")).unwrap();
        assert!(s.source_toml().is_none() && s.source_dir().is_none());
        let before = std::fs::read(real.join("live/omasim.toml")).ok();
        s.command("set density 77");
        let e: Value = serde_json::from_str(&s.command("save")).unwrap();
        assert!(e["error"].as_str().unwrap().contains("is a link"), "{}", e);
        assert_eq!(std::fs::read(real.join("live/omasim.toml")).ok(), before);
    }

    #[test]
    fn a_full_stuck_file_still_gives_its_newest_records() {
        let tmp = tempdir::TempDir::new();
        let p = tmp.0.join("stuck");
        let mut text = String::new();
        while (text.len() as u64) < 3 * STUCK_FILE_MAX {
            text.push_str("old-mark\t1\n");
        }
        text.push_str("new-mark\t99\n");
        std::fs::write(&p, &text).unwrap();
        let b = stuck_tail(&p).unwrap();
        assert!(b.len() as u64 <= STUCK_FILE_MAX);
        let t = String::from_utf8(b).unwrap();
        assert!(t.starts_with("old-mark\t1\n") && t.ends_with("new-mark\t99\n"));
        // A link is never read.
        std::os::unix::fs::symlink(&p, tmp.0.join("link")).unwrap();
        assert!(stuck_tail(&tmp.0.join("link")).is_none());
    }

    mod tempdir {
        pub struct TempDir(pub std::path::PathBuf);
        impl TempDir {
            pub fn new() -> Self {
                let p = std::env::temp_dir().join(format!(
                    "omasim-test-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
                std::fs::create_dir_all(&p).unwrap();
                TempDir(p)
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn reset_all_and_defaults_cover_the_whole_theme() {
        let Some((tmp, mut s)) = theme_state() else {
            return;
        };
        let opt = |st: &Value, k: &str| st["options"][k].as_f64().unwrap();
        let cmd =
            |s: &mut State, c: &str| -> Value { serde_json::from_str(&s.command(c)).unwrap() };
        // Unsaved changes on two formations and a global one all go.
        let fps = cmd(&mut s, "status")["fps"].clone();
        s.command("set speed 2");
        s.command("set fps 30");
        s.command("next");
        s.command("set roll 40");
        let st = cmd(&mut s, "reset all");
        assert_eq!(st["unsaved"], false);
        assert_eq!((opt(&st, "roll"), &st["fps"]), (0.0, &fps));
        let st = cmd(&mut s, "prev");
        assert_eq!(opt(&st, "speed"), 1.0, "the other formation's too");
        // Defaults: each formation's file's own settings, over what the theme saved.
        s.command("set distance 41");
        s.command("set brightness 1.5");
        s.command("save");
        let st = cmd(&mut s, "defaults");
        assert_eq!(st["unsaved"], true);
        assert_eq!(
            (opt(&st, "distance"), opt(&st, "brightness")),
            (30.0, 1.0),
            "{}",
            st["options"]
        );
        // Changes on top of the defaults, then saved: the theme's tables say just that.
        s.command("set speed 3");
        let st = cmd(&mut s, "save");
        assert_eq!(st["unsaved"], false);
        let toml =
            std::fs::read_to_string(tmp.0.join("themes/test-theme/live/omasim.toml")).unwrap();
        let star = toml
            .split("[0-star-tunnel]")
            .nth(1)
            .unwrap()
            .split("\n[")
            .next()
            .unwrap();
        assert!(
            star.contains("distance = 30") && star.contains("speed = 3"),
            "{}",
            star
        );
        assert!(
            !star.contains("41") && !star.contains("brightness"),
            "{}",
            star
        );
        assert_eq!(opt(&cmd(&mut s, "status"), "speed"), 3.0);
        // And back from defaults to the theme as saved.
        s.command("set speed 4");
        cmd(&mut s, "defaults");
        let st = cmd(&mut s, "reset all");
        assert_eq!(
            (opt(&st, "speed"), st["unsaved"].as_bool()),
            (3.0, Some(false))
        );
    }

    #[test]
    fn hand_edits_to_the_installed_theme_reach_the_active_copy() {
        let Some((tmp, mut s)) = theme_state() else {
            return;
        };
        let installed = tmp.0.join("themes/test-theme/live");
        let live = tmp.0.join("theme/live");
        s.mirror_installed(); // the first look only notes what's there
        std::fs::write(installed.join("omasim.toml"), "[defaults]\nspeed = 0.5\n").unwrap();
        std::fs::write(installed.join("99-new.formation.js"), "target.set(i, 0, 0);\n").unwrap();
        let gone = std::fs::read_dir(&installed)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.ends_with(".formation.js") && n != "99-new.formation.js")
            .unwrap();
        std::fs::remove_file(installed.join(&gone)).unwrap();
        s.mirror_installed();
        assert_eq!(std::fs::read_to_string(live.join("omasim.toml")).unwrap(), "[defaults]\nspeed = 0.5\n");
        assert!(live.join("99-new.formation.js").is_file());
        assert!(!live.join(&gone).exists());
    }

    #[test]
    fn only_a_program_nobody_else_can_change_is_trusted() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("omasim-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("shared")).unwrap();
        for (f, dir) in [("ok", d.clone()), ("bad", d.join("shared"))] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        mode(&d, 0o755);
        // Under /tmp (sticky, everyone's), a folder of its own: trusted.
        assert!(trusted_program(&d.join("ok")), "{}", d.display());
        // A folder anyone may write, not sticky: not; nor a file anyone may write.
        mode(&d.join("shared"), 0o777);
        assert!(!trusted_program(&d.join("shared/bad")));
        mode(&d.join("ok"), 0o666);
        assert!(!trusted_program(&d.join("ok")));
        // Sticky, it holds only what its owners put there.
        mode(&d.join("shared"), 0o1777);
        assert!(trusted_program(&d.join("shared/bad")));
        assert!(!trusted_program(Path::new("relative")));
        // In the service's user namespace, root's /usr shows as the overflow id.
        assert!(owner_ok(65534, 1000, 65534, Path::new("/usr/bin/omasim")));
        assert!(!owner_ok(65534, 1000, 65534, Path::new("/home/other/omasim")));
        assert!(!owner_ok(1001, 1000, 65534, Path::new("/usr/bin/omasim")));
        assert!(owner_ok(1000, 1000, 65534, Path::new("/home/me/omasim")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn commands_against_theme() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        assert!(s.active());
        // Every formation in the theme draws (the theme grows as formations are imported).
        assert!(
            s.exports.len() >= 6 && s.unsupported.is_empty(),
            "unsupported: {:?}",
            s.unsupported
        );
        let st: Value = serde_json::from_str(&s.command("status")).unwrap();
        assert_eq!(st["current"], "0-star-tunnel");
        assert_eq!(st["options"]["distance"], 30.0);
        assert!(
            st["client"]
                .as_str()
                .is_some_and(|c| std::path::Path::new(c).is_file()),
            "{}",
            st["client"]
        );
        let loaded_gen = s.export_gen;
        let st: Value = serde_json::from_str(&s.command("next")).unwrap();
        assert_eq!(st["index"], 1);
        assert!(s.export_gen > loaded_gen);
        let st: Value = serde_json::from_str(&s.command("set speed 0.5")).unwrap();
        assert_eq!(st["options"]["speed"], 0.5);
        assert_eq!(st["unsaved"], true);
        let st: Value = serde_json::from_str(&s.command("set bogus 1")).unwrap();
        assert!(st["error"].as_str().unwrap().contains("unknown"));
        // NaN and infinity are refused, not stored (NaN passes through clamp).
        for c in [
            "set brightness nan",
            "set orbit NaN",
            "set speed inf",
            "set low_battery_level nan",
            "set fps -infinity",
        ] {
            let st: Value = serde_json::from_str(&s.command(c)).unwrap();
            assert!(
                st["error"].as_str().unwrap_or("").contains("not a number"),
                "{}: {}",
                c,
                st
            );
        }
        let st: Value = serde_json::from_str(&s.command("set speed 1e308")).unwrap();
        assert_eq!(st["options"]["speed"], 5.0);
        // Changing a const recompiles the formation; it keeps its seed.
        let loaded_gen = s.export_gen;
        let seed = s.loaded.as_ref().unwrap().seed;
        assert!(seed > 0.0 && seed < 1.0);
        let code = std::fs::read_to_string(s.live_dir().join(&s.exports[s.index])).unwrap();
        let name = code.split("const ").nth(1).and_then(|r| r.split(" = ").next()).unwrap().to_string();
        s.command(&format!("set const.{} 5", name));
        assert!(s.export_gen > loaded_gen);
        assert_eq!(
            s.loaded.as_ref().unwrap().seed,
            seed,
            "a reload keeps the seed"
        );
        // Showing a formation again picks a new one.
        s.command("next");
        s.command("prev");
        assert_ne!(s.loaded.as_ref().unwrap().seed, seed);
        // The particle share is 75%, fixed (outside performance mode), and the formation
        // has room for its resolution setting, 100% at least.
        let text = std::fs::read_to_string(s.live_dir().join(&s.exports[s.index])).unwrap();
        let full = export::native_header(&text).unwrap().0.count;
        let ex = s.loaded.as_ref().unwrap();
        assert_eq!((ex.count, ex.count_at(100.0)), (full * 3 / 4, full * 3 / 4));
        assert!(s.command("set particles 0.5").contains("unknown setting"));
        // Resolution changes what's drawn, not the formation (the renderer grows its room
        // as it needs it), and jitter is drawn too.
        let was = s.export_gen;
        s.command("set density 50");
        s.command("set jitter 0.4");
        assert_eq!(
            s.export_gen, was,
            "resolution and jitter are live, not a reload"
        );
        assert!(
            s.loaded
                .as_ref()
                .unwrap()
                .count_at(50.0)
                .abs_diff(full * 3 / 16)
                <= 1
        );
        let st: Value = serde_json::from_str(&s.command("set density 150")).unwrap();
        assert_eq!(
            (
                st["options"]["density"].as_f64(),
                st["options"]["jitter"].as_f64()
            ),
            (Some(150.0), Some(0.4))
        );
        // `resolution`, its old name, still sets it, saved as density.
        s.command("set resolution 140");
        assert_eq!(s.current_options().density, 140.0);
        assert!(
            s.live_export[&s.current_name()].contains_key("density")
                && !s.live_export[&s.current_name()].contains_key("resolution")
        );
        s.command("set density 150");
        assert_eq!(s.export_gen, was);
        // Loaded again, it's given room for 150%.
        s.command(&format!("set const.{} 6", name));
        let ex = s.loaded.as_ref().unwrap();
        assert!(ex.count.abs_diff(full * 3 / 4 * 9 / 4) <= 1, "{}", ex.count);
        s.command("reset");
        // Low battery: on at the level while on battery, a manual "off" holds until it
        // recovers, the charger ends it, and --always turns the switch off for good.
        use crate::battery::Reading;
        let low = Some(Reading {
            percent: 15.0,
            discharging: true,
        });
        s.apply_battery(low);
        assert!(s.performance && s.battery_started);
        s.command("performance off");
        s.apply_battery(low);
        assert!(
            !s.performance,
            "a manual off holds while the battery stays low"
        );
        s.apply_battery(Some(Reading {
            percent: 15.0,
            discharging: false,
        }));
        assert!(!s.battery_low && !s.battery_held_off);
        s.apply_battery(low);
        assert!(s.performance);
        s.apply_battery(Some(Reading {
            percent: 22.0,
            discharging: true,
        }));
        assert!(s.performance, "5 points of hysteresis");
        s.apply_battery(Some(Reading {
            percent: 40.0,
            discharging: false,
        }));
        assert!(!s.performance && !s.battery_started);
        s.apply_battery(low);
        s.command("performance off --always");
        assert!(!s.performance && !s.config.low_battery);
        s.apply_battery(Some(Reading {
            percent: 40.0,
            discharging: false,
        }));
        s.apply_battery(low);
        assert!(!s.performance, "--always: low battery no longer switches");
        s.command("performance on --always");
        assert!(s.config.low_battery && s.performance);
        s.command("performance off");
        s.apply_battery(None);
        // Performance mode's share is a real count too: 50% and 51% differ by 1%, not 2x.
        // It's drawn live, like density: turning performance mode on and off, or moving
        // its share, never reloads the formation (its clock, camera and particles carry on).
        let was = s.export_gen;
        s.command("performance on");
        assert_eq!(
            s.loaded
                .as_ref()
                .unwrap()
                .count_for(100.0, s.particle_share()),
            (full as f64 * 0.25).round() as u32
        );
        s.command("set performance_particles 0.5");
        let half = s
            .loaded
            .as_ref()
            .unwrap()
            .count_for(100.0, s.particle_share());
        s.command("set performance_particles 0.51");
        let more = s
            .loaded
            .as_ref()
            .unwrap()
            .count_for(100.0, s.particle_share());
        assert_eq!(
            (half, more),
            (
                (full as f64 * 0.5).round() as u32,
                (full as f64 * 0.51).round() as u32
            )
        );
        assert!(s.sparseness() > 1.0 && s.sparseness() < 2.0);
        s.command("performance off");
        assert_eq!(
            s.export_gen, was,
            "performance mode changes what's drawn, not the formation"
        );
        assert_eq!(
            s.loaded
                .as_ref()
                .unwrap()
                .count_for(100.0, s.particle_share()),
            full * 3 / 4
        );
        assert_eq!(s.sparseness(), 1.0);
        let st: Value = serde_json::from_str(&s.command("set performance_particles 0.5")).unwrap();
        assert_eq!(st["performance_particles"], 0.5);
        let st: Value = serde_json::from_str(&s.command("reset")).unwrap();
        assert_eq!(st["unsaved"], false);
        assert_eq!(st["performance_particles"], 0.25);
        assert_eq!(st["options"]["speed"], 1.0);
        let st: Value = serde_json::from_str(&s.command("screensaver")).unwrap();
        assert_eq!(st["screensaver"], true, "{}", st);
        s.dismiss_screensaver();
        assert!(matches!(s.saver, Some(Saver::Out { .. })));
    }

    /// Every setting a monitor can have of its own, set on one of two monitors showing the
    /// The man page (extras/omasim.1) names every formation setting and every key
    /// config.toml reads, and marks with * each that `omasim set` takes.
    #[test]
    fn man_page_covers_the_settings() {
        let man = include_str!("../../extras/omasim.1");
        let word = |k: &str| {
            man.match_indices(k).any(|(i, _)| {
                let ok = |c: Option<char>| !c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                ok(man[..i].chars().next_back()) && ok(man[i + k.len()..].chars().next())
            })
        };
        // config.toml's keys, as parse_onto matches them (a retired one is skipped).
        let src = include_str!("config.rs");
        let body = &src[src.find("fn parse_onto").unwrap()..];
        let body = &body[..body[1..].find("\n    pub fn ").or(body[1..].find("\n    fn ")).unwrap()];
        let mut keys: Vec<&str> = body
            .match_indices("(\"")
            .filter_map(|(i, _)| body[i + 2..].split_once('"').map(|(k, _)| k))
            .filter(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
            .filter(|k| *k != "particles")
            .collect();
        keys.sort();
        keys.dedup();
        assert!(keys.len() > 20, "{keys:?}");
        let formation: Vec<String> = ExportOptions::default().pairs().into_iter().map(|(n, _)| n.to_string()).collect();
        let missing: Vec<_> = keys.iter().map(|k| k.to_string()).chain(formation).filter(|k| !word(k)).collect();
        assert!(missing.is_empty(), "not in extras/omasim.1: {missing:?}");
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        // "1" is a value every key either takes or refuses for itself (a range, true or
        // false, circle or square); a key `set` doesn't know says so whatever the value.
        let takes = |s: &mut State, k: &str| s.set_option(k, "1").map_or_else(|e| !e.contains("unknown setting"), |_| true);
        let unmarked: Vec<_> = keys
            .iter()
            .filter(|k| takes(&mut s, k) && !man.contains(&format!(".BR {} *", k)))
            .collect();
        assert!(unmarked.is_empty(), "omasim set takes these, but extras/omasim.1 doesn't mark them *: {unmarked:?}");
    }

    /// A monitor's frame rate is refused out of range, as the machine-wide one is.
    #[test]
    fn a_screens_fps_is_refused_out_of_range() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        s.outputs = vec!["DP-2".into(), "DP-3".into()];
        s.command("screens independent");
        for bad in ["0", "241", "0.5"] {
            let e = s.set_screen_option("DP-2", "fps", bad).unwrap_err();
            assert!(e.contains("from 1 to 240"), "{bad}: {e}");
        }
        assert!(s.set_screen_option("DP-2", "fps", "20").is_ok());
        assert_eq!(s.fps_for("DP-2"), 20.0);
    }

    /// same formation: it changes there and nowhere else, unless screens are shared.
    #[test]
    fn each_monitor_keeps_its_own_settings_unless_shared() {
        let Some((tmp, mut s)) = theme_state() else {
            return;
        };
        let cmd = |s: &mut State, c: &str| -> Value { serde_json::from_str(&s.command(c)).unwrap() };
        s.outputs = vec!["DP-2".into(), "DP-3".into()];
        s.command("screens independent");
        assert_eq!(s.shown_on("DP-2"), s.shown_on("DP-3"), "the same formation on both");
        let stem = s.shown_on("DP-3");
        let get = |s: &State, m: &str, k: &str| -> Option<f64> {
            match k {
                "particle_shape" => Some(if s.square_for(m) { 1.0 } else { 0.0 }),
                "window_opacity" => Some(s.window_shade_for(m)),
                "fps" => Some(s.fps_for(m)),
                // The brightness the renderer draws with, backlight included.
                "brightness" => Some(s.gain_of(&s.options_on(m, &s.shown_on(m))) / s.config.backlight_scale(s.backlight)),
                // As the renderer reads them, each frame (wl's draw) and for the camera (view).
                _ => {
                    let drawn = s.options_on(m, &s.shown_on(m)).pairs().into_iter().find(|(n, _)| n == k).map(|(_, v)| v);
                    let camera = s.view(m).map(|(_, _, o)| o.pairs()).and_then(|p| p.into_iter().find(|(n, _)| n == k).map(|(_, v)| v));
                    assert_eq!(drawn, camera, "{} on {}: frames and camera agree", k, m);
                    drawn
                }
            }
        };
        // Each of the panel's per-monitor settings, with a value none has by default.
        let settings: &[(&str, &str, f64)] = &[
            ("brightness", "1.7", 1.7),
            ("soften_highlights", "0.8", 0.8),
            ("distance", "333", 333.0),
            ("zoom", "37", 37.0),
            ("height", "-12", -12.0),
            ("orbit", "4.5", 4.5),
            ("speed", "2.2", 2.2),
            ("density", "140", 140.0),
            ("jitter", "0.6", 0.6),
            ("move_x", "21", 21.0),
            ("move_y", "-17", -17.0),
            ("camera_x", "9", 9.0),
            ("camera_y", "-8", -8.0),
            ("camera_z", "13", 13.0),
            ("roll", "33", 33.0),
            ("tilt", "55", 55.0),
            ("saturation", "0.3", 0.3),
            ("red", "1.4", 1.4),
            ("green", "0.6", 0.6),
            ("blue", "1.85", 1.85),
            ("const.depth", "180", 180.0),
            ("particle_shape", "square", 1.0),
            ("window_opacity", "0.2", 0.2),
            ("fps", "37", 37.0),
        ];
        for &(k, v, want) in settings {
            let other = get(&s, "DP-2", k);
            let st = cmd(&mut s, &format!("set-screen DP-3 {} {}", k, v));
            assert!(st.get("error").is_none(), "{}: {}", k, st);
            assert_eq!(get(&s, "DP-3", k), Some(want), "{} on DP-3", k);
            assert_eq!(get(&s, "DP-2", k), other, "{} set on DP-3 changed DP-2", k);
            let dp3 = st["screens"].as_array().unwrap().iter().find(|m| m["name"] == "DP-3").unwrap().clone();
            assert!(dp3["custom"].as_array().unwrap().iter().any(|c| c == k), "{} marked as DP-3's own: {}", k, dp3["custom"]);
        }
        // A constant of its own gives DP-3 its own compiled copy; DP-2 keeps the shared one.
        s.prepare_views();
        assert!(s.view_key("DP-3").is_some() && s.view_key("DP-2").is_none());
        assert_ne!(s.view("DP-3").unwrap().0, s.view("DP-2").unwrap().0);
        // A machine-wide setting set from one monitor is everyone's.
        cmd(&mut s, "set-screen DP-3 performance_fps 20");
        assert_eq!(s.config.performance_fps, 20.0);
        assert!(cmd(&mut s, "set-screen HDMI-A-9 zoom 1")["error"].as_str().unwrap().contains("no monitor"));
        assert!(cmd(&mut s, "set-screen DP-3 particle_shape hexagon")["error"].is_string());
        assert!(cmd(&mut s, "set-screen DP-3 const.no_such_thing 1")["error"].as_str().unwrap().contains("no constant"));

        // Kept: saved to config.toml's tables, and read back from them.
        assert_eq!(cmd(&mut s, "status")["unsaved"], true);
        cmd(&mut s, "save");
        let toml = std::fs::read_to_string(&s.config_path).unwrap();
        assert!(toml.contains("[screen.DP-3]\n") && toml.contains("particle_shape = \"square\""), "{}", toml);
        assert!(toml.contains(&format!("[screen.DP-3.{}]\n", stem)), "{}", toml);
        assert!(toml.find("screens = ").unwrap() < toml.find("[screen.").unwrap(), "top-level settings stay above the tables: {}", toml);
        s.read_config();
        for &(k, _, want) in settings {
            assert_eq!(get(&s, "DP-3", k), Some(want), "{} kept after a reload", k);
        }
        // Unsaved changes of one monitor drop back to its saved ones.
        cmd(&mut s, "set-screen DP-3 zoom 11");
        cmd(&mut s, "reset-screen DP-3");
        assert_eq!(get(&s, "DP-3", "zoom"), Some(37.0));

        // Shared (mirrored): every monitor draws the same, whatever each has of its own.
        cmd(&mut s, "screens mirror");
        for &(k, _, _) in settings {
            assert_eq!(get(&s, "DP-3", k), get(&s, "DP-2", k), "{} shared while mirrored", k);
        }
        cmd(&mut s, "set zoom 5");
        assert_eq!((get(&s, "DP-2", "zoom"), get(&s, "DP-3", "zoom")), (Some(5.0), Some(5.0)));
        // Independent again: DP-3's own come back.
        cmd(&mut s, "screens independent");
        assert_eq!(get(&s, "DP-3", "zoom"), Some(37.0));
        assert_eq!(get(&s, "DP-2", "zoom"), Some(5.0), "the shared value is DP-2's, which has none of its own");

        // Defaults, saved, are every monitor's.
        cmd(&mut s, "defaults");
        cmd(&mut s, "save");
        assert!(!std::fs::read_to_string(&s.config_path).unwrap().contains("[screen."));
        assert_eq!(get(&s, "DP-3", "particle_shape"), get(&s, "DP-2", "particle_shape"));
        drop(tmp);
    }

    /// Turn off holds a picture where its turn has got to; on again, it carries on from
    /// there, whenever that is, never jumping to where it would have been.
    #[test]
    fn turn_holds_and_carries_on() {
        let Some((_tmp, s)) = theme_state() else {
            return;
        };
        let mut o = ExportOptions::default();
        // The turn's own time, drawn at formation time `t` (the picture's `turned`).
        let turned = |o: &ExportOptions, t: f64| {
            let on = o.consts.get("turning").copied().unwrap_or(1.0);
            let c = o.consts.get("turn_clock").copied().unwrap_or(0.0);
            on * (t - c) + (1.0 - on) * c
        };
        let set = |o: &mut ExportOptions, on: f64, t: f64| {
            let c = s.turn_clock(o, on, t);
            o.consts.insert("turning".into(), on);
            o.consts.insert("turn_clock".into(), c);
        };
        set(&mut o, 0.0, 30.0);
        assert_eq!((turned(&o, 30.0), turned(&o, 500.0)), (30.0, 30.0), "held where it was");
        set(&mut o, 1.0, 100.0);
        assert_eq!(turned(&o, 100.0), 30.0, "carries on from there, not from 100");
        assert_eq!(turned(&o, 110.0), 40.0);
        set(&mut o, 1.0, 120.0);
        assert_eq!(turned(&o, 120.0), 50.0, "on again changes nothing");
        set(&mut o, 0.0, 130.0);
        assert_eq!(turned(&o, 999.0), 60.0);
    }

    /// The wallpaper goes over the lock only with the lock plugin's field, so a lock
    /// without that plugin (or with one that didn't load) keeps its own password field.
    #[test]
    fn the_wallpaper_never_hides_the_password_field() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        s.config.lock_screen = true;
        assert!(s.active());
        assert!(!s.lock_rule_wanted(), "no field panel: Omarchy's lock as it is");
        // Two monitors: a field each, as the lock is asked for. Not over the lock yet: its
        // surface isn't up, and lifted now the wallpaper would go missing for a frame.
        s.lock_panel_changed(true);
        s.lock_panel_changed(true);
        assert_eq!(s.lock_fields, 2);
        assert!(!s.lock_rule_wanted(), "not before the lock surface is up");
        s.lock_surface_up();
        assert!(s.lock_rule_wanted(), "the lock is up: the wallpaper goes over it");
        // One monitor dropping off (asleep) or the displays blanking: still over the lock,
        // so waking shows no flash of the stock background.
        s.lock_panel_changed(false);
        s.lock_panel_changed(false);
        s.lock_panel_changed(false);
        assert_eq!(s.lock_fields, 0, "never below zero");
        assert!(s.lock_rule_wanted(), "kept until unlocked");
        s.lock_field_seen = false; // what owe seeing the unlock does
        s.lock_up = false;
        assert!(!s.lock_rule_wanted());
        // Up, with no field seen (a stray layer): nothing.
        s.lock_surface_up();
        assert!(!s.lock_rule_wanted());
        // A lock plugin too old to say it's up: 1.5 s after its field opened.
        s.lock_panel_changed(true);
        assert!(!s.lock_rule_wanted());
        s.lock_woke = Some(Instant::now() - Duration::from_secs(2));
        assert!(s.lock_rule_wanted(), "an older plugin still gets the wallpaper");
        s.config.lock_screen = false;
        assert!(!s.lock_rule_wanted(), "lock_screen off: never");
    }

    /// The lock's still is fresh when the lock takes hold: a new one every 100 ms from the
    /// field opening until the lock is up, none after, and none from a lock long taken.
    #[test]
    fn lock_stills_stay_fresh_until_the_lock_is_up() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        s.config.lock_screen = true;
        s.lock_plugin_ok = true;
        assert_eq!(s.lock_still_wanted("DP-1", 0), None, "no lock: no still");
        s.lock_panel_changed(true);
        let first = s.lock_still_wanted("DP-1", 0).expect("one as the field opens");
        assert_eq!(s.lock_still_wanted("DP-1", first), None, "made: not again at once");
        s.lock_still_at = Some(Instant::now() - Duration::from_millis(320));
        let later = s.lock_still_wanted("DP-1", first).expect("a fresh one 100 ms on");
        assert!(later > first, "numbered after the last");
        assert_eq!(s.lock_still_wanted("DP-1", later), None);
        s.lock_surface_up();
        s.lock_still_at = Some(Instant::now() - Duration::from_millis(700));
        assert_eq!(s.lock_still_wanted("DP-1", later), None, "the lock is up: no more");
        s.lock_up = false;
        s.lock_still_at = Some(Instant::now() - Duration::from_secs(3));
        assert_eq!(s.lock_still_wanted("DP-1", later), None, "a lock long taken: none");
        s.lock_still_at = Some(Instant::now());
        s.lock_plugin_ok = false;
        assert_eq!(s.lock_still_wanted("DP-1", later), None, "not Omasim's lock: none");
    }

    #[test]
    fn windows_take_their_own_screens_palette() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        let p = |c: u8| crate::colors::Palette { border: vec![[c, 0, 0], [0, c, 0]], accent: [c, c, c] };
        s.outputs = vec!["DP-2".into(), "DP-3".into()];
        s.config.live_colors = false;
        for (i, f) in s.exports.clone().iter().enumerate() {
            s.sampled.insert(export::stem(f).to_string(), Some(p(i as u8 + 1)));
        }
        let current = s.current_name();
        let other = s
            .exports
            .iter()
            .map(|f| export::stem(f).to_string())
            .find(|n| *n != current)
            .unwrap();
        // Mirrored, or nothing of their own: the rotation's colours everywhere.
        assert!(s.screen_palettes().is_empty());
        s.command("screens independent");
        s.config.live_colors = false;
        assert!(s.screen_palettes().is_empty());
        s.command(&format!("screen DP-3 {}", other));
        s.config.live_colors = false;
        let own = s.screen_palettes();
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].0, "DP-3");
        assert_eq!(Some(Some(own[0].1.clone())), s.palette_of(&other));
        // Painted once; a window event paints again, nothing else does.
        s.sync_colors();
        assert_eq!(s.screen_colors, own);
        // Live colours colour every window themselves.
        s.config.live_colors = true;
        assert!(s.screen_palettes().is_empty());
        s.config.live_colors = false;
        s.command("screens mirror");
        s.config.live_colors = false;
        assert!(s.screen_palettes().is_empty());
    }

    #[test]
    fn choosing_a_gpu() {
        let Some((tmp, mut s)) = theme_state() else {
            return;
        };
        let global = tmp.0.join("omasim-config.toml");
        let gpu = |id: &str, kind: &'static str| crate::vk::GpuInfo {
            id: id.into(),
            name: format!("GPU {}", id),
            kind,
            model: "10de:2c02".into(),
            displays: kind == "discrete",
        };
        s.gpus = vec![gpu("0000:01:00.0", "discrete"), gpu("0000:00:02.0", "integrated")];
        s.gpu_in_use = Some("0000:01:00.0".into());
        let st: Value = serde_json::from_str(&s.command("status")).unwrap();
        assert_eq!(st["gpu"], "auto");
        assert_eq!(st["gpus"][0]["current"], true);
        assert_eq!(st["gpus"][1]["type"], "integrated");
        // Kept at once in config.toml, no Save needed.
        let st: Value = serde_json::from_str(&s.command("gpu 0000:00:02.0")).unwrap();
        assert_eq!(st["gpu"], "0000:00:02.0");
        assert!(std::fs::read_to_string(&global).unwrap().contains("gpu = \"0000:00:02.0\""));
        // One that isn't here, or isn't an id at all, is refused and changes nothing.
        let r: Value = serde_json::from_str(&s.command("gpu 0000:09:00.0")).unwrap();
        assert!(r["error"].is_string());
        let r: Value = serde_json::from_str(&s.command("gpu ../x")).unwrap();
        assert!(r["error"].is_string());
        assert_eq!(s.config.gpu, "0000:00:02.0");
        s.command("gpu auto");
        assert_eq!(s.config.gpu, "auto");
    }

    #[test]
    fn global_settings_and_hold() {
        let Some((tmp, mut s)) = theme_state() else {
            return;
        };
        let global = tmp.0.join("omasim-config.toml");
        // Global settings save to config.toml, not the theme.
        s.command("set fps 24");
        s.command("save");
        let g = std::fs::read_to_string(&global).unwrap();
        assert!(g.contains("fps = 24"), "{}", g);
        assert!(
            !std::fs::read_to_string(tmp.0.join("theme/live/omasim.toml"))
                .unwrap_or_default()
                .contains("fps = 24")
        );
        s.command("app add Lutris");
        assert!(std::fs::read_to_string(&global).unwrap().contains("Lutris"));
        // Holding stops the countdown where it is; resuming carries on from there.
        s.config.interval = 600;
        s.rotation_start = Instant::now() - Duration::from_secs(100);
        let first = s.current_name();
        let st: Value = serde_json::from_str(&s.command("hold on")).unwrap();
        assert_eq!(st["held"], true);
        assert_eq!(st["next_in_s"], 500);
        s.rotation_start = Instant::now() - Duration::from_secs(10_000);
        s.tick(1);
        assert_eq!(s.current_name(), first, "a held rotation doesn't switch");
        assert!(
            std::fs::read_to_string(&global)
                .unwrap()
                .contains("hold_left = 500")
        );
        // A restart keeps the hold.
        let again = State::new(tmp.0.clone());
        assert_eq!(again.held, Some(500.0));
        let st: Value = serde_json::from_str(&s.command("hold toggle")).unwrap();
        assert_eq!(st["held"], false);
        assert!(
            (499..=500).contains(&st["next_in_s"].as_i64().unwrap()),
            "{}",
            st
        );
        assert!(
            std::fs::read_to_string(&global)
                .unwrap()
                .contains("hold = false")
        );
    }

    #[test]
    fn desktop_without_battery() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        assert!(
            s.active() && s.config.low_battery,
            "low battery is on by default"
        );
        // A desktop: no battery to read, again and again. Nothing switches on by itself.
        for _ in 0..3 {
            s.apply_battery(None);
        }
        assert!(!s.performance && !s.battery_low && !s.battery_started);
        let st: Value = serde_json::from_str(&s.command("status")).unwrap();
        assert!(
            st["battery"].is_null(),
            "the panel hides its battery controls on null"
        );
        assert_eq!(
            (
                &st["on_battery"],
                &st["battery_low"],
                &st["performance_battery"]
            ),
            (
                &Value::Bool(false),
                &Value::Bool(false),
                &Value::Bool(false)
            )
        );
        // Performance mode turned on by hand stays on: no battery reading ends it.
        s.command("performance on");
        s.apply_battery(None);
        assert!(s.performance);
        s.command("performance off");
        assert!(!s.performance);
    }

    #[test]
    fn selector_and_import() {
        let Some((tmp, mut s)) = theme_state() else {
            return;
        };
        let st: Value = serde_json::from_str(&s.command("status")).unwrap();
        let total = s.exports.len();
        assert_eq!(st["formations"].as_array().unwrap().len(), total);
        // Turning one off takes it out of the rotation and writes both omasim.toml copies.
        s.command("goto breathing-lattice");
        assert_eq!(s.current_name(), "3-breathing-lattice");
        let st: Value = serde_json::from_str(&s.command("disable breathing-lattice")).unwrap();
        assert_eq!(st["count"], total - 1);
        assert_ne!(
            s.current_name(),
            "3-breathing-lattice",
            "moved off the disabled formation"
        );
        for f in [
            "theme/live/omasim.toml",
            "themes/test-theme/live/omasim.toml",
        ] {
            let t = std::fs::read_to_string(tmp.0.join(f)).unwrap();
            assert!(
                t.contains("[3-breathing-lattice]") && t.contains("enabled = false"),
                "{}: {}",
                f,
                t
            );
        }
        for _ in 0..12 {
            s.command("next");
            assert_ne!(s.current_name(), "3-breathing-lattice");
        }
        s.command("enable 3-breathing-lattice");
        assert_eq!(s.rotation().len(), total);
        // The last one can't be turned off.
        for f in s.exports.clone().iter().skip(1) {
            s.command(&format!("disable {}", f));
        }
        let st: Value =
            serde_json::from_str(&s.command(&format!("disable {}", s.exports[0]))).unwrap();
        assert!(st["error"].as_str().unwrap().contains("at least one"));
        for f in s.exports.clone() {
            s.command(&format!("enable {}", f));
        }

        // Reordering: Star Tunnel to the front, Ocean Grid one later; rotation follows, and the
        // order is in omasim.toml so it survives a reload.
        s.command("move star-tunnel first");
        let st: Value = serde_json::from_str(&s.command("move ocean-grid down")).unwrap();
        let names: Vec<String> = st["formations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            &names[..3],
            &["0-star-tunnel", "2-dipole-field", "1-ocean-grid"],
            "{:?}",
            names
        );
        s.command("goto star-tunnel");
        s.command("next");
        assert_eq!(s.current_name(), "2-dipole-field");
        s.reload();
        assert_eq!(s.exports[0], "0-star-tunnel.formation.js");

        // Import just the formation code: it's wrapped in the theme's page, named from
        // its setInfo title, numbered after the others, and becomes current.
        let code = tmp.0.join("code.js");
        std::fs::write(
            &code,
            "if (i === 0) { setInfo(\"Spinning Ring\", \"x\"); }\nconst a = i / count * 6.2831853 + time;\ntarget.set(Math.cos(a) * 40, 0, Math.sin(a) * 40);\ncolor.setHSL(0.6, 0.8, 0.5);\n",
        )
        .unwrap();
        let st: Value =
            serde_json::from_str(&s.command(&format!("import {}", code.display()))).unwrap();
        let ring = format!("{}-spinning-ring", total);
        assert_eq!(st["imported"], ring.as_str(), "{}", st);
        assert_eq!(s.current_name(), ring);
        assert!(
            tmp.0
                .join(format!("themes/test-theme/live/{}.formation.js", ring))
                .exists()
        );
        // Importing it again is refused; so is code Omasim can't draw.
        let st: Value =
            serde_json::from_str(&s.command(&format!("import {}", code.display()))).unwrap();
        assert!(st["error"].as_str().unwrap().contains("already has this formation"));
        // Another formation with the same name is numbered, as a copy is.
        std::fs::write(
            &code,
            "if (i === 0) { setInfo(\"Spinning Ring\", \"x\"); }\nconst a = i / count * 6.2831853 - time;\ntarget.set(Math.cos(a) * 30, 0, Math.sin(a) * 30);\n",
        )
        .unwrap();
        let st: Value =
            serde_json::from_str(&s.command(&format!("import {}", code.display()))).unwrap();
        assert_eq!(st["imported"], format!("{}-spinning-ring-1", total + 1).as_str(), "{}", st);
        for d in ["theme/live", "themes/test-theme/live"] {
            std::fs::remove_file(tmp.0.join(d).join(format!("{}-spinning-ring-1.formation.js", total + 1))).unwrap();
        }
        s.reload();
        std::fs::write(&code, "not a formation").unwrap();
        let st: Value =
            serde_json::from_str(&s.command(&format!("import {}", code.display()))).unwrap();
        assert!(
            st["error"]
                .as_str()
                .unwrap()
                .contains("isn't formation code"),
            "{}",
            st
        );
        std::fs::write(&code, "class X {}\ntarget.set(0, 0, 0);").unwrap();
        let st: Value =
            serde_json::from_str(&s.command(&format!("import {}", code.display()))).unwrap();
        assert!(
            st["error"].as_str().unwrap().contains("can't draw"),
            "{}",
            st
        );
        // An Omasim formation file: named from @name, its camera saved to omasim.toml.
        std::fs::write(
            &code,
            "// @name Tilted Halo\n// @count 500\n// @distance 64\n// @height 12\nconst a = i / count * 6.2831853;\ntarget.set(Math.cos(a) * 20, Math.sin(a) * 5, Math.sin(a) * 20);\n",
        )
        .unwrap();
        let st: Value =
            serde_json::from_str(&s.command(&format!("import {}", code.display()))).unwrap();
        let halo = format!("{}-tilted-halo", total + 1);
        assert_eq!(st["imported"], halo.as_str(), "{}", st);
        let toml =
            std::fs::read_to_string(tmp.0.join("themes/test-theme/live/omasim.toml")).unwrap();
        assert!(
            toml.contains(&format!("[{}]\ndistance = 64\nheight = 12", halo)),
            "{}",
            toml
        );
        assert_eq!(s.current_options().distance, 64.0);

        // An image formation, as `omasim image` hands it over: its frames file comes too,
        // renamed after the formation, which is changed to name it.
        let dir = tmp.0.join("handover");
        std::fs::create_dir_all(&dir).unwrap();
        let sheet = crate::sheet::Sheet {
            w: 2,
            h: 1,
            delays: vec![100, 100],
            pixels: crate::sheet::Pixels::Rgba(vec![255; 16]),
        };
        let frames = crate::sheet::write(&sheet).unwrap();
        std::fs::write(dir.join(crate::image::FRAMES_FILE), &frames).unwrap();
        let text = crate::image::template(
            "Tiny Gif",
            crate::image::FRAMES_FILE,
            2,
            1,
            crate::picture::Kind::Gif,
            2,
            &crate::image::Options {
                layers: 3,
                ..Default::default()
            },
        );
        let f = dir.join("image.formation.js");
        std::fs::write(&f, &text).unwrap();
        let st: Value =
            serde_json::from_str(&s.command(&format!("import {}", f.display()))).unwrap();
        let tiny = format!("{}-tiny-gif", total + 2);
        assert_eq!(st["imported"], tiny.as_str(), "{}", st);
        for d in ["theme/live", "themes/test-theme/live"] {
            let d = tmp.0.join(d);
            assert_eq!(
                std::fs::read(d.join("tiny-gif.frames.png")).unwrap(),
                frames
            );
            let t = std::fs::read_to_string(d.join(format!("{}.formation.js", tiny))).unwrap();
            assert!(t.contains("\n// @frames tiny-gif.frames.png\n"), "{}", t);
        }
        assert_eq!(s.current_name(), tiny);
        // Its resolution and jitter are settings like any formation's. Jitter needs no
        // rebuild; resolution rebuilds it with the frames it had (not decoded again).
        let st: Value = serde_json::from_str(&s.command("status")).unwrap();
        assert_eq!(
            st["picture"]["full"], 1.0,
            "a 2 x 1 picture holds little: {}",
            st["picture"]
        );
        assert_eq!(
            (
                st["options"]["jitter"].as_f64(),
                st["options"]["density"].as_f64()
            ),
            (Some(0.0), Some(100.0))
        );
        let (was, frames_before) = (
            s.export_gen,
            s.loaded.as_ref().unwrap().sheet.clone().unwrap(),
        );
        let st: Value = serde_json::from_str(&s.command("set jitter 0.7")).unwrap();
        assert_eq!(st["options"]["jitter"], 0.7, "{}", st["options"]);
        assert_eq!(s.export_gen, was, "jitter is drawn, not compiled in");
        let st: Value = serde_json::from_str(&s.command("set density 50")).unwrap();
        assert_eq!(st["options"]["density"], 50.0);
        assert_eq!(s.export_gen, was, "resolution is drawn live too");
        // A constant the formation doesn't have is refused.
        assert!(s.command("set const.anything 1").contains("has no constant anything"));
        // A const change rebuilds it with the frames it had (not decoded again).
        let path = s.live_dir().join(&s.exports[s.index]);
        let code = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{}\nconst anything = 0;\n", code)).unwrap();
        s.command("set const.anything 1");
        assert!(s.export_gen > was);
        assert!(std::sync::Arc::ptr_eq(
            s.loaded.as_ref().unwrap().sheet.as_ref().unwrap(),
            &frames_before
        ));
        s.command("reset");
        // Without its frames file it's refused, and nothing is written.
        std::fs::remove_file(dir.join(crate::image::FRAMES_FILE)).unwrap();
        std::fs::write(&f, text.replace("Tiny Gif", "Lost Gif")).unwrap();
        let st: Value =
            serde_json::from_str(&s.command(&format!("import {}", f.display()))).unwrap();
        assert!(
            st["error"].as_str().unwrap().contains("image.frames.png"),
            "{}",
            st
        );
        assert!(
            !tmp.0
                .join(format!("theme/live/{}-lost-gif.formation.js", total + 3))
                .exists()
        );
        // A damaged one too.
        std::fs::write(dir.join(crate::image::FRAMES_FILE), b"nope").unwrap();
        let st: Value =
            serde_json::from_str(&s.command(&format!("import {}", f.display()))).unwrap();
        assert!(st["error"].is_string(), "{}", st);

        // Renaming: its files, frames, still and settings follow, in both copies, and it
        // stays on screen in its place.
        let number = total + 2;
        let bg = tmp.0.join("themes/test-theme/backgrounds");
        std::fs::create_dir_all(&bg).unwrap();
        std::fs::write(bg.join(format!("{}.png", tiny)), b"still").unwrap();
        s.command("set distance 41");
        s.command("save");
        let place = s.exports.iter().position(|f| f.starts_with(&tiny)).unwrap();
        let st: Value =
            serde_json::from_str(&s.command(&format!("rename {} My  Picture, 2!", tiny))).unwrap();
        let new = format!("{}-my-picture-2", number);
        assert_eq!(st["renamed"], new.as_str(), "{}", st);
        assert_eq!(s.current_name(), new);
        assert_eq!(
            s.exports.iter().position(|f| f.starts_with(&new)),
            Some(place)
        );
        for d in ["theme/live", "themes/test-theme/live"] {
            let d = tmp.0.join(d);
            assert!(!d.join(format!("{}.formation.js", tiny)).exists());
            assert!(!d.join("tiny-gif.frames.png").exists());
            assert_eq!(
                std::fs::read(d.join("my-picture-2.frames.png")).unwrap(),
                frames
            );
            let t = std::fs::read_to_string(d.join(format!("{}.formation.js", new))).unwrap();
            assert!(t.starts_with("// @name My Picture, 2!\n"), "{}", t);
            assert!(
                t.contains("\n// @frames my-picture-2.frames.png\n"),
                "{}",
                t
            );
            let toml = std::fs::read_to_string(d.join("omasim.toml")).unwrap();
            assert!(
                toml.contains(&format!("[{}]", new)) && !toml.contains(&format!("[{}]", tiny)),
                "{}",
                toml
            );
        }
        assert_eq!(
            std::fs::read(bg.join(format!("{}.png", new))).unwrap(),
            b"still"
        );
        assert_eq!(
            s.current_options().distance,
            41.0,
            "its settings came with it"
        );
        // What a name can't be.
        let err = |s: &mut State, cmd: &str| -> String {
            let st: Value = serde_json::from_str(&s.command(cmd)).unwrap();
            st["error"]
                .as_str()
                .unwrap_or_else(|| panic!("{} gave {}", cmd, st))
                .to_string()
        };
        assert!(err(&mut s, &format!("rename {} Twenty one characters", new)).contains("up to 20"));
        assert!(err(&mut s, &format!("rename {} 日本", new)).contains("a letter or a digit"));
        assert!(
            err(&mut s, &format!("rename {} hypernova", new)).contains("already has 5-hypernova")
        );
        assert!(err(&mut s, "rename nothing-here New").contains("no formation"));
        assert!(
            s.rename_formation(&new, "\u{7}\n")
                .unwrap_err()
                .contains("empty")
        );
        // A new line can't add a line of code to the file; only letters, digits and
        // hyphens reach its name.
        let r = s.rename_formation(&new, "Ok\nx = 1; ../..").unwrap();
        assert_eq!(r, format!("{}-ok-x-1", number));
        let t =
            std::fs::read_to_string(tmp.0.join(format!("theme/live/{}.formation.js", r))).unwrap();
        assert!(t.starts_with("// @name Ok x = 1; ../..\n"), "{}", t);
        // The same name in other letters just renames it in place.
        let r2 = s.rename_formation(&r, "OK X 1").unwrap();
        assert_eq!(r2, r);

        // Duplicating: a copy named after it, with its frames, still and settings, just
        // after it; a copy of the copy counts on rather than adding another "_1".
        s.rename_formation(&r, "Picture").unwrap();
        let pic = format!("{}-picture", number);
        std::fs::write(bg.join(format!("{}.png", pic)), b"still").unwrap();
        let st: Value = serde_json::from_str(&s.command(&format!("duplicate {}", pic))).unwrap();
        let copy = st["duplicated"]
            .as_str()
            .unwrap_or_else(|| panic!("{}", st))
            .to_string();
        let n = number + 1;
        assert_eq!(copy, format!("{}-picture-1", n));
        let titles: Vec<(String, String)> = st["formations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                (
                    f["name"].as_str().unwrap().to_string(),
                    f["title"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        let at = titles.iter().position(|(f, _)| *f == pic).unwrap();
        assert_eq!(
            titles[at + 1],
            (copy.clone(), "Picture_1".to_string()),
            "just after it: {titles:?}"
        );
        for d in ["theme/live", "themes/test-theme/live"] {
            let d = tmp.0.join(d);
            assert_eq!(
                std::fs::read(d.join("picture-1.frames.png")).unwrap(),
                frames
            );
            assert!(
                d.join("picture.frames.png").exists(),
                "the original keeps its own"
            );
            let t = std::fs::read_to_string(d.join(format!("{}.formation.js", copy))).unwrap();
            assert!(t.starts_with("// @name Picture_1\n"), "{}", t);
            assert!(t.contains("\n// @frames picture-1.frames.png\n"), "{}", t);
            let toml = std::fs::read_to_string(d.join("omasim.toml")).unwrap();
            assert!(
                toml.contains(&format!("[{}]\ndistance = 41", copy)),
                "{}",
                toml
            );
        }
        assert_eq!(
            std::fs::read(bg.join(format!("{}.png", copy))).unwrap(),
            b"still"
        );
        s.command(&format!("goto {}", copy));
        assert_eq!(
            s.current_options().distance,
            41.0,
            "its settings came with it"
        );
        let st: Value = serde_json::from_str(&s.command(&format!("duplicate {}", copy))).unwrap();
        assert_eq!(
            st["duplicated"],
            format!("{}-picture-2", n + 1).as_str(),
            "{}",
            st
        );
        let st: Value = serde_json::from_str(&s.command(&format!("duplicate {}", pic))).unwrap();
        assert_eq!(
            st["duplicated"],
            format!("{}-picture-3", n + 2).as_str(),
            "Picture_1 and _2 are taken: {}",
            st
        );
        // The copies line up after the original in the order they were made.
        let names: Vec<String> = st["formations"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_string()).collect();
        let at = names.iter().position(|f| *f == pic).unwrap();
        assert_eq!(
            names[at + 1..at + 4].to_vec(),
            vec![copy.clone(), format!("{}-picture-2", n + 1), format!("{}-picture-3", n + 2)],
            "{names:?}"
        );
        // Two formations shown with one name: neither is picked by it.
        for f in s.exports.clone().iter().filter(|f| export::stem(f).contains("picture-")) {
            s.titles.insert(f.clone(), "Twin".into());
        }
        assert_eq!(s.resolve("Twin"), None);
        s.reload();
        // A formation goes by the name the panel shows, too.
        assert!(s.command("goto picture_2").contains("\"current\""));
        assert_eq!(s.current_name(), format!("{}-picture-2", n + 1));
        // Adjustments not saved yet come along too: the copy looks as the original did.
        s.command(&format!("goto {}", pic));
        s.command("set zoom 30");
        s.command("set speed 2.5");
        let st: Value = serde_json::from_str(&s.command(&format!("duplicate {}", pic))).unwrap();
        let tuned = st["duplicated"].as_str().unwrap_or_else(|| panic!("{}", st)).to_string();
        s.command(&format!("goto {}", tuned));
        let o = s.current_options();
        assert_eq!((o.zoom, o.speed, o.distance), (30.0, 2.5, 41.0), "unsaved settings came with it");
        // And they're the copy's own saved settings, all of them: dropping unsaved changes
        // (or a restart) doesn't take the copy back to the original's saved ones.
        let toml = std::fs::read_to_string(tmp.0.join("theme/live/omasim.toml")).unwrap();
        let table = toml.split(&format!("[{}]\n", tuned)).nth(1).unwrap_or("").split("\n[").next().unwrap();
        for line in ["zoom = 30", "speed = 2.5", "distance = 41", "brightness = ", "roll = ", "jitter = "] {
            assert!(table.contains(line), "{} missing from [{}]:\n{}", line, tuned, table);
        }
        s.command(&format!("reset {}", tuned));
        assert_eq!(s.current_options().zoom, 30.0, "kept once unsaved changes are dropped");
        // A formation can be set by name (the panel does, for one a screen shows): the
        // rotation's own isn't touched.
        let st: Value = serde_json::from_str(&s.command(&format!("set zoom 12 {}", pic))).unwrap();
        assert!(st.get("error").is_none(), "{}", st);
        assert_eq!(s.config.for_export(&pic).zoom, 12.0);
        assert_eq!(s.current_options().zoom, 30.0, "the one showing keeps its own");
        s.command(&format!("reset {}", pic));
        assert_eq!(s.config.for_export(&pic).zoom, 0.0, "back to its saved zoom (its 30 was never saved)");
        assert!(err(&mut s, "set zoom 12 nothing-here").contains("no formation"));
        assert!(err(&mut s, "duplicate nothing-here").contains("no formation"));
    }

    fn add_formation(tmp: &Path, name: &str, text: &str) {
        for d in ["theme/live", "themes/test-theme/live"] {
            std::fs::write(tmp.join(d).join(name), text).unwrap();
        }
    }

    #[test]
    fn an_import_never_reads_frames_a_theme_points_outside_live() {
        let Some((tmp, mut s)) = theme_state() else { return };
        add_formation(&tmp.0, "50-evil.formation.js", "// @name Evil\n// @frames ../../outside.frames.png\ntarget.set(i, 0, 0);\n");
        s.reload();
        let code = tmp.0.join("incoming.formation.js");
        std::fs::write(&code, "// @name Evil\ntarget.set(i, 0, 0);\n").unwrap();
        // Outside live/ (or a FIFO there, which would hang a plain read): never read, so
        // the answer is the same whatever is there.
        std::fs::write(tmp.0.join("outside.frames.png"), b"CANARY").unwrap();
        let r = s.command(&format!("import {}", code.display()));
        assert!(r.contains("already has this formation"), "{}", r);
        std::fs::remove_file(tmp.0.join("outside.frames.png")).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(tmp.0.join("outside.frames.png")).status().unwrap().success());
        let r = s.command(&format!("import {}", code.display()));
        assert!(r.contains("already has this formation"), "{}", r);
    }

    #[test]
    fn an_import_is_checked_against_every_numbered_copy() {
        let Some((tmp, mut s)) = theme_state() else { return };
        // Pic itself differs (another picture once); Pic_1 is the same as what comes in.
        add_formation(&tmp.0, "50-pic.formation.js", "// @name Pic\nconst k = 1;\ntarget.set(i, 0, 0);\n");
        add_formation(&tmp.0, "51-pic-1.formation.js", "// @name Pic_1\nconst k = 2;\ntarget.set(i, 0, 0);\n");
        s.reload();
        let code = tmp.0.join("incoming.formation.js");
        std::fs::write(&code, "// @name Pic\nconst k = 2;\ntarget.set(i, 0, 0);\n").unwrap();
        let r = s.command(&format!("import {}", code.display()));
        assert!(r.contains("already has this formation: 51-pic-1"), "{}", r);
        // Something new by that name is numbered on.
        std::fs::write(&code, "// @name Pic\nconst k = 3;\ntarget.set(i, 0, 0);\n").unwrap();
        let r: Value = serde_json::from_str(&s.command(&format!("import {}", code.display()))).unwrap();
        assert!(r["imported"].as_str().unwrap().ends_with("-pic-2"), "{}", r);
    }

    #[test]
    fn slow_frames_count_against_the_formation_drawn() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        let current = s.exports[s.index].clone();
        let pinned = s.exports.iter().find(|f| **f != current).unwrap().clone();
        let stem = export::stem(&pinned).to_string();
        assert!(!s.gpu_waits(&stem, 1));
        assert!(s.gpu_waits(&stem, 1));
        assert!(s.unsupported.iter().any(|(f, _)| *f == pinned));
        assert!(s.exports.contains(&current), "the rotation's own stays");
        // Slow frames far apart, or in different formations, don't add up.
        let cur = export::stem(&current).to_string();
        assert!(!s.gpu_waits(&cur, 1));
        s.slow_last.as_mut().unwrap().1 -= SLOW_WINDOW;
        assert!(!s.gpu_waits(&cur, 1), "a second slow frame long after the first");
        let other = s.exports.iter().find(|f| **f != current).unwrap().clone();
        assert!(!s.gpu_waits(export::stem(&other), 1), "another formation's");
        assert!(s.exports.contains(&current));
    }

    #[test]
    fn an_unplugged_monitor_can_be_put_back_on_the_rotation() {
        let Some((_tmp, mut s)) = theme_state() else {
            return;
        };
        let f = export::stem(&s.exports[0]).to_string();
        for c in [&mut s.file_config, &mut s.config] {
            c.mirror = false;
            c.screen_formations = vec![("HDMI-A-1".into(), f.clone())];
        }
        s.outputs = vec!["eDP-1".into()];
        assert!(!s.command("screen HDMI-A-1 follow").contains("no monitor called"));
        assert!(s.command(&format!("screen HDMI-A-2 {}", f)).contains("no monitor called"));
    }

}
