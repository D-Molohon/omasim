//! Hyprland's blur, switched off while the wallpaper moves.
//!
//! Hyprland keeps the blur of what's behind a see-through surface (Omarchy's Glassy bar,
//! glassy windows and terminals) cached while the wallpaper is still, but a moving
//! wallpaper invalidates it on every frame, and re-blurring the screen costs several times
//! what Omasim's own drawing does (on Iris Xe, about 30% of the GPU against Omasim's 5%).
//! So while the wallpaper moves, Omasim turns the blur off at runtime, and turns it back on
//! when the wallpaper stops (paused, frozen, locked, Omasim stopped). The config is never
//! written: a config reload puts Hyprland's own value back, and Omasim takes that as the
//! value to restore.
//!
//! A marker file in the runtime directory says Omasim turned the blur off, so `omasim
//! restore-colors` (run when the service stops, even after a crash) can turn it back on.

use crate::colors::{HyprOp, hyprland_eval, hyprland_socket, request};
use std::path::PathBuf;

#[derive(Default)]
pub struct Blur {
    /// Omasim turned the blur off and owes turning it back on.
    disabled: bool,
    /// The blur was found already off (the user's setting), so Omasim leaves it alone until
    /// the config is reloaded.
    found_off: bool,
}

/// In Omasim's private runtime folder, which the daemon's sandbox lets it write.
fn marker() -> Option<PathBuf> {
    crate::paths::private_dir().ok().map(|d| d.join("blur-off"))
}

/// Where Omasim 1.2.5 and earlier left it.
fn old_marker() -> Option<PathBuf> {
    crate::colors::runtime_dir().map(|d| d.join("omasim-blur-off"))
}

/// Hyprland's blur setting right now, or None without Hyprland.
fn enabled() -> Option<bool> {
    let reply = crate::colors::hypr_query("getoption decoration:blur:enabled")?;
    serde_json::from_slice::<serde_json::Value>(&reply)
        .ok()?
        .get("bool")?
        .as_bool()
}

fn set(on: bool) -> bool {
    crate::colors::hypr(&HyprOp::Blur(on))
}

pub fn lua(on: bool) -> String {
    format!("hl.config({{ decoration = {{ blur = {{ enabled = {} }} }} }})", on)
}

/// Sets it in this process (the broker, or a command).
pub fn set_here(on: bool) -> bool {
    let v = if on { "true" } else { "false" };
    // Lua configs take `eval`; hyprlang ones (older Hyprland) take `keyword`.
    hyprland_eval(&lua(on)) || hyprland_socket(".socket.sock")
        .and_then(|p| {
            request(
                &p,
                format!("/keyword decoration:blur:enabled {}", v).as_bytes(),
            )
        })
        .is_some_and(|r| r.starts_with(b"ok"))
}

impl Blur {
    /// Turns the blur off while `moving`, and back on (if Omasim turned it off) otherwise.
    pub fn sync(&mut self, moving: bool) {
        if cfg!(test) {
            return;
        }
        if moving && !self.disabled && !self.found_off {
            match enabled() {
                Some(true) => {
                    if set(false) {
                        self.disabled = true;
                        if let Some(m) = marker() {
                            let _ = std::fs::write(m, "");
                        }
                    }
                }
                Some(false) => self.found_off = true,
                None => {}
            }
        } else if !moving && self.disabled {
            restore();
            self.disabled = false;
        }
    }

    /// Hyprland reloaded its config, which sets the blur to the config's value: that's the
    /// value to work from now (the next sync turns it off again if the wallpaper moves).
    pub fn reloaded(&mut self) {
        self.disabled = false;
        self.found_off = false;
        if let Some(m) = marker() {
            let _ = std::fs::remove_file(m);
        }
    }
}

/// Turns the blur back on if Omasim turned it off (the marker says so).
pub fn restore() {
    for m in [marker(), old_marker()].into_iter().flatten() {
        if m.exists() {
            set(true);
            let _ = std::fs::remove_file(m);
        }
    }
}
