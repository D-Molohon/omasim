//! Omasim's screensaver, started by Omarchy's own idle service, unchanged.
//!
//! Omarchy's idle decides when the screensaver starts (its timeouts, the apps holding idle
//! off, stay-awake, the lock) and launches Omarchy's screensaver, which draws nothing
//! while Omarchy's own switch, `~/.local/state/omarchy/toggles/screensaver-off`, is there.
//! While the wallpaper is live Omasim holds that switch, marked as its own (Omarchy's
//! toggle makes it empty), so Omarchy's screensaver can never show first. It watches the
//! idle's status, and when the idle starts the screensaver Omasim starts its own.
//!
//! Everything falls back to Omarchy's screensaver: the switch is let go whenever the
//! wallpaper isn't live, the idle's status can't be read, or the daemon stops (its
//! ExecStopPost, crashes included). A switch that's the user's own (empty) is theirs: no
//! screensaver at all, Omasim's included. One switched back on while Omasim held it (the
//! menu's "Screensaver On") means Omarchy's screensaver until the wallpaper restarts.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// What Omasim writes in the switch it holds.
const MARK: &[u8] = b"omasim\n";

/// The switch as found: Omasim's, the user's own (or anything that isn't a plain file
/// holding Omasim's mark), or not there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Toggle {
    Ours,
    User,
    None,
}

impl Toggle {
    pub fn word(self) -> &'static str {
        match self {
            Toggle::Ours => "ours",
            Toggle::User => "user",
            Toggle::None => "none",
        }
    }
    pub fn from_word(w: &str) -> Option<Toggle> {
        Some(match w {
            "ours" => Toggle::Ours,
            "user" => Toggle::User,
            "none" => Toggle::None,
            _ => return None,
        })
    }
}

/// What to do with the switch: look, hold it (only if it isn't there), or let go of
/// Omasim's (never the user's).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Want {
    Look,
    Hold,
    Release,
}

impl Want {
    pub fn word(self) -> &'static str {
        match self {
            Want::Look => "look",
            Want::Hold => "hold",
            Want::Release => "release",
        }
    }
    pub fn from_word(w: &str) -> Option<Want> {
        Some(match w {
            "look" => Want::Look,
            "hold" => Want::Hold,
            "release" => Want::Release,
            _ => return None,
        })
    }
}

fn toggle_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    Some(PathBuf::from(home).join(".local/state/omarchy/toggles/screensaver-off"))
}

/// The switch, in this process (the broker, restore-colors, uninstall).
pub fn toggle_here(want: Want) -> Option<Toggle> {
    toggle_at(&toggle_path()?, want)
}

/// The switch, from the daemon: through the broker when it's confined.
pub fn toggle(want: Want) -> Option<Toggle> {
    if crate::broker::active() {
        crate::broker::saver_toggle(want)
    } else {
        toggle_here(want)
    }
}

pub fn toggle_at(path: &Path, want: Want) -> Option<Toggle> {
    let now = look(path)?;
    match (want, now) {
        (Want::Hold, Toggle::None) => {
            std::fs::create_dir_all(path.parent()?).ok()?;
            // Never through a link, never over anything that's appeared meanwhile.
            let made = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .custom_flags(libc_o_nofollow())
                .open(path);
            match made {
                Ok(mut f) => {
                    if f.write_all(MARK).is_err() {
                        drop(f);
                        let _ = std::fs::remove_file(path);
                        return look(path);
                    }
                    Some(Toggle::Ours)
                }
                Err(_) => look(path),
            }
        }
        (Want::Release, Toggle::Ours) => {
            let _ = std::fs::remove_file(path);
            look(path)
        }
        _ => Some(now),
    }
}

fn libc_o_nofollow() -> i32 {
    // O_NOFOLLOW on Linux (asm-generic and x86).
    #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
    return 0o100000;
    #[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
    return 0o400000;
}

fn look(path: &Path) -> Option<Toggle> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Toggle::None),
        Err(_) => None,
        Ok(m) if !m.is_file() || m.len() != MARK.len() as u64 => Some(Toggle::User),
        Ok(_) => {
            let mut f = std::fs::OpenOptions::new().read(true).custom_flags(libc_o_nofollow()).open(path).ok()?;
            let mut b = vec![];
            Read::by_ref(&mut f).take(64).read_to_end(&mut b).ok()?;
            Some(if b == MARK { Toggle::Ours } else { Toggle::User })
        }
    }
}

/// Omarchy's own screensaver, for once (Omasim's couldn't start): `force`, past the switch.
pub fn stock_saver_here() {
    if let Ok(mut c) = std::process::Command::new("omarchy-launch-screensaver")
        .arg("force")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || c.wait());
    }
}

pub fn stock_saver() {
    if crate::broker::active() {
        crate::broker::stock_saver()
    } else {
        stock_saver_here()
    }
}

/// Whether the idle's status says it has started the screensaver this idle cycle; None
/// if it isn't its status (the shell's changed, or isn't answering).
pub fn started(status: &str) -> Option<bool> {
    serde_json::from_str::<serde_json::Value>(status).ok()?.get("screensaverStarted")?.as_bool()
}

/// Half-second looks this many times in a row with no status: Omarchy's screensaver
/// instead (3 s; a shell restarting takes about that, and has no idle meanwhile).
const UNREADABLE: u32 = 6;

/// The watcher's state, one step every half second (see `step`).
#[derive(Default)]
pub struct Machine {
    /// Omasim holds the switch (as last seen).
    held: bool,
    /// The switch was taken away while held: Omarchy's screensaver from then on.
    stood_down: bool,
    /// The idle's last answer: whether it had started the screensaver.
    started: Option<bool>,
    /// Looks in a row without a status.
    bad: u32,
    pub state: &'static str,
}

impl Machine {
    /// One look. `want`: the wallpaper is live. True when the idle has just started the
    /// screensaver while Omasim held the switch: Omasim's starts now.
    pub fn step(
        &mut self,
        want: bool,
        mut toggle: impl FnMut(Want) -> Option<Toggle>,
        mut status: impl FnMut() -> Option<String>,
    ) -> bool {
        let st = if want { status().and_then(|s| started(&s)) } else { None };
        if st.is_some() || !want {
            self.bad = 0;
        } else {
            self.bad = self.bad.saturating_add(1);
        }
        let readable = self.bad < UNREADABLE;
        let t = if want && !self.stood_down && readable {
            match toggle(Want::Look) {
                Some(Toggle::None) if self.held => {
                    self.stood_down = true;
                    Some(Toggle::None)
                }
                Some(Toggle::None) => toggle(Want::Hold),
                t => t,
            }
        } else {
            toggle(Want::Release)
        };
        self.held = t == Some(Toggle::Ours);
        let launched = self.held && st == Some(true) && self.started == Some(false);
        self.started = st;
        self.state = if !want {
            "off: the theme isn't live"
        } else if self.stood_down {
            "off: Omarchy's screensaver was switched back on, so it's used until the wallpaper restarts"
        } else if !readable {
            "off: Omarchy's idle status can't be read, so its own screensaver shows"
        } else {
            match t {
                Some(Toggle::Ours) => "on",
                Some(Toggle::User) => "off: screensavers are switched off (Omarchy's Screensaver toggle)",
                _ => "off: Omarchy's screensaver switch can't be set, so its own screensaver shows",
            }
        };
        launched
    }
}

/// The watcher: a thread of its own (an idle status or the switch that's slow to answer
/// never holds a frame). The daemon says each tick whether it's live, and takes launches.
pub struct Watch {
    want: AtomicBool,
    launched: AtomicBool,
    state: std::sync::Mutex<&'static str>,
}

impl Watch {
    pub fn get() -> &'static Watch {
        static W: std::sync::OnceLock<Watch> = std::sync::OnceLock::new();
        W.get_or_init(|| {
            std::thread::spawn(|| {
                let w = Watch::get();
                let mut m = Machine::default();
                loop {
                    let want = w.want.load(Ordering::Relaxed);
                    if m.step(want, toggle, || crate::colors::shell_text(&["idle", "status"])) {
                        w.launched.store(true, Ordering::Relaxed);
                    }
                    if let Ok(mut s) = w.state.lock() {
                        *s = m.state;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            });
            Watch {
                want: AtomicBool::new(false),
                launched: AtomicBool::new(false),
                state: std::sync::Mutex::new("off: starting"),
            }
        })
    }
    pub fn want(&self, live: bool) {
        self.want.store(live, Ordering::Relaxed);
    }
    /// Whether the idle started the screensaver since the last call.
    pub fn take_launch(&self) -> bool {
        self.launched.swap(false, Ordering::Relaxed)
    }
    pub fn state(&self) -> &'static str {
        self.state.lock().map(|s| *s).unwrap_or("off")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("omasim-saver-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn the_switch_is_held_marked_and_only_omasims_is_let_go() {
        let d = dir("toggle");
        let f = d.join("toggles/screensaver-off");
        assert_eq!(toggle_at(&f, Want::Look), Some(Toggle::None));
        assert_eq!(toggle_at(&f, Want::Hold), Some(Toggle::Ours));
        assert_eq!(std::fs::read(&f).unwrap(), MARK);
        assert_eq!(toggle_at(&f, Want::Release), Some(Toggle::None));
        // Omarchy's toggle: an empty file, the user's. Held or let go, it stays.
        std::fs::write(&f, b"").unwrap();
        assert_eq!(toggle_at(&f, Want::Hold), Some(Toggle::User));
        assert_eq!(toggle_at(&f, Want::Release), Some(Toggle::User));
        assert!(f.exists());
        // A link is never Omasim's, nor followed.
        std::fs::remove_file(&f).unwrap();
        std::os::unix::fs::symlink(d.join("elsewhere"), &f).unwrap();
        assert_eq!(toggle_at(&f, Want::Hold), Some(Toggle::User));
        assert_eq!(toggle_at(&f, Want::Release), Some(Toggle::User));
        assert!(!d.join("elsewhere").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_idle_status_says_when_it_started_the_screensaver() {
        assert_eq!(started(r#"{"enabled":true,"screensaverStarted":true}"#), Some(true));
        assert_eq!(started(r#"{"screensaverStarted":false}"#), Some(false));
        assert_eq!(started(r#"{"screensaver":150}"#), None);
        assert_eq!(started("Target not found."), None);
    }

    /// A switch in memory, and an idle status to give.
    struct Desk {
        toggle: Toggle,
        status: Option<String>,
    }
    impl Desk {
        fn step(&mut self, m: &mut Machine, want: bool) -> bool {
            let status = self.status.clone();
            let t = &mut self.toggle;
            m.step(
                want,
                |w| {
                    *t = match (w, *t) {
                        (Want::Hold, Toggle::None) => Toggle::Ours,
                        (Want::Release, Toggle::Ours) => Toggle::None,
                        (_, x) => x,
                    };
                    Some(*t)
                },
                || status.clone(),
            )
        }
    }
    fn st(started: bool) -> Option<String> {
        Some(format!(r#"{{"screensaverStarted":{}}}"#, started))
    }

    #[test]
    fn omasims_starts_when_the_idle_starts_the_screensaver_while_held() {
        let mut m = Machine::default();
        let mut d = Desk { toggle: Toggle::None, status: st(false) };
        assert!(!d.step(&mut m, true));
        assert_eq!(d.toggle, Toggle::Ours);
        assert_eq!(m.state, "on");
        d.status = st(true);
        assert!(d.step(&mut m, true), "the idle started it: Omasim's starts");
        assert!(!d.step(&mut m, true), "once a cycle");
        d.status = st(false);
        assert!(!d.step(&mut m, true));
        d.status = st(true);
        assert!(d.step(&mut m, true), "the next cycle");
        // Not live: the switch goes, and a start isn't Omasim's.
        d.status = st(false);
        d.step(&mut m, false);
        assert_eq!(d.toggle, Toggle::None);
        d.status = st(true);
        assert!(!d.step(&mut m, false));
    }

    #[test]
    fn a_switch_taken_away_or_the_users_own_means_omarchys_way() {
        // Switched back on (the file removed) while held: Omarchy's screensaver from then on.
        let mut m = Machine::default();
        let mut d = Desk { toggle: Toggle::None, status: st(false) };
        d.step(&mut m, true);
        d.toggle = Toggle::None;
        d.step(&mut m, true);
        assert_eq!(d.toggle, Toggle::None, "not taken back");
        assert!(m.state.contains("switched back on"));
        d.status = st(true);
        assert!(!d.step(&mut m, true));
        // The user's own switch: no screensaver, Omasim's neither.
        let mut m = Machine::default();
        let mut d = Desk { toggle: Toggle::User, status: st(false) };
        d.step(&mut m, true);
        d.status = st(true);
        assert!(!d.step(&mut m, true));
        assert_eq!(d.toggle, Toggle::User);
    }

    #[test]
    fn an_idle_status_that_cant_be_read_lets_go_of_the_switch() {
        let mut m = Machine::default();
        let mut d = Desk { toggle: Toggle::None, status: st(false) };
        d.step(&mut m, true);
        d.status = None;
        for _ in 0..UNREADABLE - 1 {
            d.step(&mut m, true);
            assert_eq!(d.toggle, Toggle::Ours, "a moment's gap (a shell restart) keeps it");
        }
        d.step(&mut m, true);
        assert_eq!(d.toggle, Toggle::None, "Omarchy's screensaver shows");
        assert!(m.state.contains("can't be read"));
        d.status = st(false);
        d.step(&mut m, true);
        assert_eq!(d.toggle, Toggle::Ours, "held again once it answers");
        d.status = st(true);
        assert!(d.step(&mut m, true));
    }
}
