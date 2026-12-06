//! Two files, one format. ~/.config/omasim/config.toml holds the global settings
//! (rotation, frame rate, brightness and colour following, performance mode, the rotation
//! hold), top level only. A theme's live/omasim.toml holds a table per formation
//! (`[0-pinwheel]`) for camera, motion, brightness, colours and order; `[defaults]` seeds
//! every table after it. Top-level settings in a theme's omasim.toml still count, but
//! config.toml overrides them. A deliberately small TOML subset, parsed line by line, so `save`
//! can rewrite single values and keep the file's comments and layout.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct ExportOptions {
    pub brightness: f64,
    pub highlights: f64,
    /// How far the camera is: the formation's own framing (from its file, kept in the
    /// theme's omasim.toml).
    pub distance: f64,
    /// Zoom from there: 0 as the formation is framed, up to 100 in (each 50 halves the
    /// distance), down to -100 out (each 50 doubles it); in experimental mode, 255 each
    /// way. See `zoomed`.
    pub zoom: f64,
    pub height: f64,
    pub orbit: f64, // < 0: the export's own
    pub speed: f64,
    /// Percent of the formation's dots each way, 25 to 200, 500 in experimental mode (a
    /// picture's go as far as its frames hold).
    pub density: f64,
    /// How much the particles shake, 0 (still) to 10.
    pub jitter: f64,
    /// How long a formation's trails last, in percent of its own (`@trails`): 0 none,
    /// 100 as drawn, up to 200 (500 in experimental mode); below 0, its own (none for a
    /// formation without trails, which then has `export::ADDED_TRAILS` as its 100%).
    pub trails: f64,
    /// The formation slid across the screen (`move_x`, `move_y`: right, up), and the
    /// camera moved from where it orbits (`camera_x`, `camera_y`, `camera_z`: right, up,
    /// back; see `Camera::eye`). Each -100 to 100 (in experimental mode, -255 to 255), in
    /// the formation's own units, along the camera's own directions.
    pub shift: [f64; 2],
    pub eye: [f64; 3],
    /// The camera's tilt and roll in degrees, -180 to 180 (see `Camera`); no tilt set
    /// takes the one distance and height make.
    pub tilt: Option<f64>,
    pub roll: f64,
    /// Colour: the simulation's saturation (0 grey, 1 as drawn, 2 twice as vivid) and how
    /// much of its red, green and blue light shows (0 to 2, 1 as drawn). The theme's
    /// background stays as it is.
    pub saturation: f64,
    pub rgb: [f64; 3],
    pub consts: BTreeMap<String, f64>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            brightness: 1.0,
            highlights: 0.0,
            distance: 100.0,
            zoom: 0.0,
            height: 0.0,
            orbit: -1.0,
            speed: 1.0,
            density: 100.0,
            jitter: 0.0,
            trails: -1.0,
            shift: [0.0; 2],
            eye: [0.0; 3],
            tilt: None,
            roll: 0.0,
            saturation: 1.0,
            rgb: [1.0; 3],
            consts: BTreeMap::new(),
        }
    }
}

/// How far `move_*` and `camera_*` go each way: in experimental mode, and otherwise.
pub const MOVE: f64 = 255.0;
pub const MOVE_USUAL: f64 = 100.0;
/// How a zoom scales the camera's distance: halved for each 50 in, doubled for each 50 out.
pub fn zoom_factor(zoom: f64) -> f64 {
    (-zoom / 50.0).exp2()
}

/// Jitter's reach outside experimental mode (in it, 10).
pub const JITTER_USUAL: f64 = 1.0;
/// Trails' most outside experimental mode, in percent (in it, `TRAILS`).
pub const TRAILS_USUAL: f64 = 200.0;
pub const TRAILS: f64 = 500.0;
/// Density's most outside experimental mode, in percent (in it, `export::MAX_DENSITY`).
pub const DENSITY_USUAL: f64 = 200.0;
/// `unfocused_brightness`'s most outside experimental mode (in it, 1).
pub const UNFOCUSED_USUAL: f64 = 0.75;

impl ExportOptions {
    /// The camera's distance and height with the zoom applied: both scaled alike, so the
    /// tilt they make stays.
    pub fn zoomed(&self) -> (f64, f64) {
        let f = zoom_factor(self.zoom);
        (self.distance * f, self.height * f)
    }

    /// How far the camera is before the zoom: what jitter is scaled to, so it stays
    /// the same against the formation however far it zooms (scaled to the zoomed
    /// distance it would grow out of all proportion zoomed out, and swell and settle
    /// as the zoom moved).
    pub fn framing(&self) -> f64 {
        self.distance.hypot(self.height).max(0.5)
    }

    /// Every option as omasim.toml names it, with its value: what a formation's table
    /// holds when all of them are written (a duplicate's copy, say). The tilt only when
    /// it's set (otherwise distance and height make it).
    pub fn pairs(&self) -> Vec<(String, f64)> {
        let mut out: Vec<(String, f64)> = [
            ("brightness", self.brightness),
            ("soften_highlights", self.highlights),
            ("distance", self.distance),
            ("zoom", self.zoom),
            ("height", self.height),
            ("orbit", self.orbit),
            ("speed", self.speed),
            ("density", self.density),
            ("jitter", self.jitter),
            ("trails", self.trails),
            ("move_x", self.shift[0]),
            ("move_y", self.shift[1]),
            ("camera_x", self.eye[0]),
            ("camera_y", self.eye[1]),
            ("camera_z", self.eye[2]),
            ("roll", self.roll),
            ("saturation", self.saturation),
            ("red", self.rgb[0]),
            ("green", self.rgb[1]),
            ("blue", self.rgb[2]),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        if let Some(t) = self.tilt {
            out.push(("tilt".into(), t));
        }
        for (k, v) in &self.consts {
            out.push((format!("const.{}", k), *v));
        }
        out
    }

    /// Sets one option, clamped to its range. False for an unknown key.
    pub fn set(&mut self, key: &str, v: f64) -> bool {
        match canonical(key) {
            "brightness" => self.brightness = v.clamp(0.05, 2.0),
            "soften_highlights" => self.highlights = v.clamp(0.0, 4.0),
            "distance" => self.distance = v.clamp(0.5, 2000.0),
            "zoom" => self.zoom = v.clamp(-MOVE, MOVE),
            "height" => self.height = v.clamp(-2000.0, 2000.0),
            "orbit" => self.orbit = if v < 0.0 { -1.0 } else { v.clamp(0.0, 30.0) },
            "speed" => self.speed = v.clamp(0.0, 5.0),
            "density" => self.density = v.clamp(25.0, crate::export::MAX_DENSITY),
            "jitter" => self.jitter = v.clamp(0.0, 10.0),
            "trails" => self.trails = if v < 0.0 { -1.0 } else { v.clamp(0.0, TRAILS) },
            "move_x" => self.shift[0] = v.clamp(-MOVE, MOVE),
            "move_y" => self.shift[1] = v.clamp(-MOVE, MOVE),
            "camera_x" => self.eye[0] = v.clamp(-MOVE, MOVE),
            "camera_y" => self.eye[1] = v.clamp(-MOVE, MOVE),
            "camera_z" => self.eye[2] = v.clamp(-MOVE, MOVE),
            "tilt" => self.tilt = Some(v.clamp(-180.0, 180.0)),
            "roll" => self.roll = v.clamp(-180.0, 180.0),
            "saturation" => self.saturation = v.clamp(0.0, 2.0),
            "red" => self.rgb[0] = v.clamp(0.0, 2.0),
            "green" => self.rgb[1] = v.clamp(0.0, 2.0),
            "blue" => self.rgb[2] = v.clamp(0.0, 2.0),
            _ => match key.strip_prefix("const.") {
                // A JavaScript name, which is also a bare TOML key: written to omasim.toml
                // as `const.NAME = …`, a quote or bracket would break the file.
                Some(name)
                    if name.len() <= 64
                        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
                {
                    self.consts.insert(name.to_string(), v);
                }
                _ => return false,
            },
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub interval: u64,
    pub fps: f64,
    pub pause_on_battery: bool,
    pub follow_brightness: bool,
    pub brightness_floor: f64,
    pub defaults: ExportOptions,
    pub exports: BTreeMap<String, ExportOptions>,
    /// Each monitor's own settings, while screens are independent (config.toml's
    /// `[screen.MONITOR]` and `[screen.MONITOR.FORMATION]` tables): keyed "MONITOR" for its
    /// drawing settings (SCREEN_KEYS), "MONITOR.FORMATION" for a formation's view settings
    /// there, over the formation's own. Ignored while mirrored (shared).
    pub screen_layers: BTreeMap<String, BTreeMap<String, f64>>,
    /// Formations left out of the rotation (`enabled = false` in their table).
    pub disabled: std::collections::BTreeSet<String>,
    /// Rotation order (`order = N` in a formation's table); formations without one keep
    /// their place by file name.
    pub order: BTreeMap<String, f64>,
    /// Window borders and the bar's accent follow the formation on screen.
    pub follow_colors: bool,
    /// Performance mode keeps the wallpaper moving, lighter (true), or freezes the moment it
    /// was turned on as a still and releases the GPU (false).
    pub performance_motion: bool,
    /// Performance mode's frame-rate cap and the share of particles it keeps.
    pub performance_fps: f64,
    pub performance_particles: f64,
    /// Performance mode renders at this share of the screen's resolution; the compositor
    /// scales it up. The full-screen passes (bloom, blur, compositing) shrink with it.
    pub performance_scale: f64,
    /// A formation's colours for that (`border = "#a #b"`, `accent = "#c"`); formations
    /// without them get colours sampled from the formation itself.
    pub palettes: BTreeMap<String, PaletteSpec>,
    /// Performance mode turns itself on while one of `performance_apps` runs, and off
    /// once the ones that turned it on have all closed.
    pub auto_performance: bool,
    pub performance_apps: Vec<crate::apps::App>,
    /// The rotation is held on the current formation, with `hold_left` seconds of the
    /// countdown left for when it resumes (< 0: a whole interval).
    pub hold: bool,
    pub hold_left: f64,
    /// Window colours keep following the wallpaper as it changes, not only when the
    /// formation does.
    pub live_colors: bool,
    /// Hyprland's blur is turned off while the wallpaper moves (see blur.rs).
    pub pause_blur: bool,
    /// The focused window's border stands out from the rest (see behind.rs).
    pub focus_borders: bool,
    /// Experimental mode's Uncapped switch: density past 200% isn't held to 2 million
    /// particles or the frame's work limit (see `uncapped_now`). Off by default.
    pub uncapped: bool,
    /// With `focus_borders`, the share of the live colours' brightness the other windows'
    /// borders keep, as set (0 to 1; see `unfocused_share`).
    pub unfocused_brightness: f64,
    /// How see-through the windows Omarchy opts in to transparency are while the wallpaper
    /// is live (`window_alpha`, 0.3 to 1; 1 opaque). Omarchy's opaque mode is the fallback.
    pub window_alpha: f64,
    /// Media playing (MPRIS) keeps the session from going idle: no screensaver, no idle lock.
    pub video_force_wake: bool,
    /// The wallpaper keeps moving on the lock screen, drawn above it (with Omasim's lock
    /// screen plugin, which shows the password field above the wallpaper).
    pub lock_screen: bool,
    /// Performance mode comes on by itself when the battery runs low (at or below
    /// `low_battery_level` percent, on battery), and goes off again on the charger.
    pub low_battery: bool,
    pub low_battery_level: f64,
    /// How much of the wallpaper is hidden behind windows, 0 to 1 (see windows.rs).
    pub window_shade: f64,
    /// Particles drawn as squares (`particle_shape = "square"`) rather than discs.
    pub square: bool,
    /// Experimental mode (`experimental = true`, turned on and off by six quick clicks on
    /// the panel): the camera's moves reach `MOVE` each way instead of `MOVE_USUAL`.
    pub experimental: bool,
    /// Several monitors show one simulation (false: each runs its own, `screens =
    /// "independent"`), and in that case, the formations given to particular screens
    /// (`screen_formations = "HDMI-A-1=2-aurora-curtains, DP-1=4-fourfold"`). A screen not
    /// listed follows the rotation.
    pub mirror: bool,
    pub screen_formations: Vec<(String, String)>,
    /// The GPU to draw with (`gpu = "0000:01:00.0"`, an id from `omasim gpu`), or "auto"
    /// (see vk::choose).
    pub gpu: String,
}

/// A `gpu` value, if it can be one: "auto", or an id as vk::GpuInfo gives them (a PCI
/// address or vendor:device, hex digits, colons and dots).
pub fn valid_gpu(s: &str) -> Option<String> {
    let s = s.trim();
    let id = !s.is_empty()
        && s.len() <= 32
        && s.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.');
    (s == crate::vk::AUTO || id).then(|| s.to_ascii_lowercase())
}

/// `screen_formations` in, and back out.
pub fn parse_screens(s: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for part in s.split(',') {
        if let Some((screen, f)) = part.split_once('=') {
            let (screen, f) = (screen.trim(), f.trim());
            if !screen.is_empty() && !f.is_empty() {
                out.retain(|(s, _)| s != screen);
                out.push((screen.to_string(), f.to_string()));
            }
        }
    }
    out
}

pub fn format_screens(list: &[(String, String)]) -> String {
    list.iter()
        .map(|(s, f)| format!("{}={}", s, f))
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PaletteSpec {
    pub border: Vec<[u8; 3]>,
    pub accent: Option<[u8; 3]>,
}

impl PaletteSpec {
    /// The full palette, filling in what's missing: no accent takes the first border
    /// colour; no border uses the accent alone.
    pub fn palette(&self) -> Option<crate::colors::Palette> {
        let accent = self.accent.or_else(|| self.border.first().copied())?;
        let border = if self.border.is_empty() {
            vec![accent, accent]
        } else if self.border.len() == 1 {
            vec![self.border[0], self.border[0]]
        } else {
            self.border.clone()
        };
        Some(crate::colors::Palette { border, accent })
    }
}

/// The line without its comment; a `#` inside quotes (a colour) isn't one.
fn strip_comment(line: &str) -> &str {
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted => return &line[..i],
            _ => {}
        }
    }
    line
}

impl Default for Config {
    fn default() -> Self {
        Config {
            interval: 900,
            fps: 30.0,
            pause_on_battery: false,
            follow_brightness: true,
            brightness_floor: 0.3,
            defaults: ExportOptions::default(),
            exports: BTreeMap::new(),
            screen_layers: BTreeMap::new(),
            disabled: Default::default(),
            order: BTreeMap::new(),
            follow_colors: true,
            performance_motion: true,
            performance_fps: 15.0,
            performance_particles: 0.25,
            performance_scale: 0.5,
            palettes: BTreeMap::new(),
            auto_performance: true,
            performance_apps: crate::apps::parse(crate::apps::DEFAULT),
            hold: false,
            hold_left: -1.0,
            live_colors: true,
            pause_blur: true,
            focus_borders: true,
            uncapped: false,
            unfocused_brightness: 0.75,
            window_alpha: 0.85,
            video_force_wake: true,
            lock_screen: false,
            low_battery: true,
            low_battery_level: 20.0,
            window_shade: 0.5,
            square: false,
            experimental: false,
            mirror: true,
            screen_formations: vec![],
            gpu: crate::vk::AUTO.into(),
        }
    }
}

fn section_name(line: &str) -> Option<&str> {
    let inner = line
        .trim()
        .strip_prefix('[')?
        .strip_suffix(']')?
        .trim()
        .trim_matches('"');
    if !inner.is_empty()
        && inner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        Some(inner)
    } else {
        None
    }
}

/// The settings each monitor can have of its own, beside a formation's view settings.
pub const SCREEN_KEYS: [&str; 3] = ["particle_shape", "window_opacity", "fps"];

/// The layer a config.toml table is: "screen.DP-3" is monitor DP-3's drawing settings
/// ("DP-3"), "screen.DP-3.1-ocean-grid" Ocean Grid's settings on it ("DP-3.1-ocean-grid").
fn screen_layer(section: &str) -> Option<String> {
    let rest = section.strip_prefix("screen.")?;
    let ok = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c));
    match rest.split_once('.') {
        None if ok(rest) => Some(rest.to_string()),
        Some((m, f)) if ok(m) && ok(f) => Some(rest.to_string()),
        _ => None,
    }
}

/// A monitor table's value, clamped as the setting is: a drawing setting in a monitor's
/// own table (`drawing`), a formation's view setting in a monitor-and-formation table.
pub fn screen_value(key: &str, value: &str, drawing: bool) -> Option<f64> {
    let value = value.trim_matches('"');
    if drawing {
        return match key {
            "particle_shape" => match value {
                "circle" => Some(0.0),
                "square" => Some(1.0),
                _ => None,
            },
            "window_opacity" => number(value).map(|v| v.clamp(0.0, 1.0)),
            "fps" => number(value).map(|v| v.clamp(1.0, 240.0).trunc()),
            _ => None,
        };
    }
    let v = number(value)?;
    let mut o = ExportOptions::default();
    o.set(key, v).then_some(v)
}

fn valid_key(k: &str) -> bool {
    let mut parts = k.split('.');
    let ok = |p: &str| {
        !p.is_empty()
            && p.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let first = parts.next().is_some_and(ok);
    let rest: Vec<_> = parts.collect();
    first && rest.len() <= 1 && rest.iter().all(|p| ok(p))
}

impl Config {
    pub fn for_export(&self, name: &str) -> ExportOptions {
        let o = self
            .exports
            .get(name)
            .cloned()
            .unwrap_or_else(|| self.defaults.clone());
        self.within_reach(o)
    }

    /// The share the other windows' borders keep (see behind.rs): as set in experimental
    /// mode, otherwise up to `UNFOCUSED_USUAL`.
    pub fn unfocused_share(&self) -> f64 {
        let v = self.unfocused_brightness.clamp(0.0, 1.0);
        if self.experimental {
            v
        } else {
            v.min(UNFOCUSED_USUAL)
        }
    }

    /// Whether a formation (its stem) without trails of its own is given some: its Trails
    /// setting is above 0, shared or on any monitor of its own.
    pub fn adds_trails(&self, stem: &str) -> bool {
        let suffix = format!(".{}", stem);
        self.for_export(stem).trails > 0.0
            || (!self.mirror
                && self
                    .screen_layers
                    .iter()
                    .any(|(k, l)| k.ends_with(&suffix) && l.get("trails").is_some_and(|v| *v > 0.0)))
    }

    /// The Uncapped switch in effect: only in experimental mode (kept as set for when it's
    /// on again).
    pub fn uncapped_now(&self) -> bool {
        self.experimental && self.uncapped
    }

    /// Past the usual reach only in experimental mode (kept as set, for when it's on).
    fn within_reach(&self, mut o: ExportOptions) -> ExportOptions {
        if !self.experimental {
            for v in o.shift.iter_mut().chain(o.eye.iter_mut()) {
                *v = v.clamp(-MOVE_USUAL, MOVE_USUAL);
            }
            o.jitter = o.jitter.min(JITTER_USUAL);
            o.trails = o.trails.min(TRAILS_USUAL);
            o.density = o.density.min(DENSITY_USUAL);
            o.zoom = o.zoom.clamp(-MOVE_USUAL, MOVE_USUAL);
        }
        o
    }

    /// Gain from the backlight level (0..1): the floor at 0%, 1 at 100%.
    pub fn backlight_scale(&self, level: Option<f64>) -> f64 {
        match level {
            Some(l) if self.follow_brightness => {
                self.brightness_floor + (1.0 - self.brightness_floor) * l.clamp(0.0, 1.0)
            }
            _ => 1.0,
        }
    }

    #[cfg(test)]
    pub fn parse(text: &str, warnings: &mut Vec<String>) -> Config {
        Config::parse_onto(Config::default(), text, warnings)
    }

    /// Machine-wide settings a theme's omasim.toml may not set: a theme comes from
    /// anywhere (`omarchy-theme-install` clones it from GitHub), and these reach past its
    /// look: experimental mode and Uncapped lift the GPU work limit, and the rest decide
    /// the lock screen, the GPU, idle and performance mode. Only config.toml sets them.
    const NOT_FROM_A_THEME: &'static [&'static str] = &[
        "experimental", "uncapped", "lock_screen", "gpu", "video_force_wake", "screens",
        "screen_formations", "hold", "hold_left", "performance_apps", "auto_performance",
        "low_battery", "low_battery_level", "pause_on_battery",
    ];

    /// A theme's omasim.toml: as `parse`, without its top-level `NOT_FROM_A_THEME` keys.
    pub fn parse_theme(text: &str, warnings: &mut Vec<String>) -> Config {
        let mut top = true;
        let kept: Vec<&str> = text
            .lines()
            .filter(|l| {
                let line = strip_comment(l).trim();
                if section_name(line).is_some() {
                    top = false;
                }
                let refused = top
                    && line
                        .split_once('=')
                        .is_some_and(|(k, _)| Config::NOT_FROM_A_THEME.contains(&canonical(k.trim())));
                if refused {
                    warnings.push(format!("the theme's omasim.toml sets {}: only ~/.config/omasim/config.toml may; ignored", line.split('=').next().unwrap_or("").trim()));
                }
                !refused
            })
            .collect();
        Config::parse_onto(Config::default(), &kept.join("\n"), warnings)
    }

    /// The global settings file over this config: its top-level settings win. It has no
    /// formation tables; anything from the first [section] on is ignored.
    pub fn with_global(self, text: &str, warnings: &mut Vec<String>) -> Config {
        let mut top = vec![];
        let mut layers: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
        // The table being read: Some(layer) in a monitor's, None in one that isn't.
        let mut table: Option<Option<String>> = None;
        for (n, l) in text.lines().enumerate() {
            let line = strip_comment(l).trim();
            if let Some(s) = section_name(line) {
                let layer = screen_layer(s);
                if layer.is_none() {
                    warnings.push(format!("config.toml line {}: [{}]: formation tables belong in a theme's omasim.toml; ignored", n + 1, s));
                }
                table = Some(layer);
                continue;
            }
            match &table {
                None => top.push(l),
                Some(None) => {}
                Some(Some(layer)) => {
                    if line.is_empty() {
                        continue;
                    }
                    let parsed = line.split_once('=').and_then(|(k, v)| {
                        let k = canonical(k.trim());
                        screen_value(k, v.trim(), !layer.contains('.')).map(|v| (k.to_string(), v))
                    });
                    match parsed {
                        Some((k, v)) => {
                            layers.entry(layer.clone()).or_default().insert(k, v);
                        }
                        None => warnings.push(format!("config.toml line {}: not understood", n + 1)),
                    }
                }
            }
        }
        let mut c = Config::parse_onto(self, &top.join("\n"), warnings);
        c.screen_layers = layers;
        c
    }

    /// A formation's settings on a monitor: its own, with the monitor's (while screens are
    /// independent) over them.
    pub fn for_screen(&self, screen: &str, name: &str) -> ExportOptions {
        let mut o = self
            .exports
            .get(name)
            .cloned()
            .unwrap_or_else(|| self.defaults.clone());
        if !self.mirror
            && let Some(layer) = self.screen_layers.get(&format!("{}.{}", screen, name))
        {
            for (k, v) in layer {
                o.set(k, *v);
            }
        }
        self.within_reach(o)
    }

    /// One of a monitor's own drawing settings (SCREEN_KEYS), while screens are independent.
    pub fn screen_setting(&self, screen: &str, key: &str) -> Option<f64> {
        if self.mirror {
            return None;
        }
        self.screen_layers.get(screen)?.get(key).copied()
    }

    fn parse_onto(mut c: Config, text: &str, warnings: &mut Vec<String>) -> Config {
        let mut current: Option<String> = None;
        for (n, raw) in text.lines().enumerate() {
            let line = strip_comment(raw).trim();
            if line.is_empty() {
                continue;
            }
            if let Some(s) = section_name(line) {
                if s != "defaults" && !c.exports.contains_key(s) {
                    let d = c.defaults.clone();
                    c.exports.insert(s.to_string(), d);
                }
                current = Some(s.to_string());
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                warnings.push(format!("line {}: not understood", n + 1));
                continue;
            };
            let (key, value) = (canonical(key.trim()), value.trim());
            if !valid_key(key) || value.is_empty() {
                warnings.push(format!("line {}: not understood", n + 1));
                continue;
            }
            let num = number(value);
            match &current {
                None => match (key, num) {
                    ("interval", Some(v)) => c.interval = v.max(0.0) as u64,
                    ("fps", Some(v)) => c.fps = v.clamp(1.0, 240.0).trunc(),
                    ("pause_on_battery", _) => c.pause_on_battery = value == "true",
                    ("dim_with_brightness", _) => c.follow_brightness = value == "true",
                    ("match_window_colors", _) => c.follow_colors = value == "true",
                    ("performance_keep_moving", _) => c.performance_motion = value == "true",
                    ("auto_performance", _) => c.auto_performance = value == "true",
                    ("performance_apps", _) => {
                        c.performance_apps = crate::apps::parse(value.trim_matches('"'))
                    }
                    ("performance_fps", Some(v)) => c.performance_fps = v.clamp(1.0, 240.0).trunc(),
                    // A setting from earlier versions, now fixed: the particle share
                    // (PARTICLES).
                    ("particles", _) => {}
                    ("experimental", _) => c.experimental = value == "true",
                    ("performance_particles", Some(v)) => {
                        c.performance_particles = v.clamp(0.02, 1.0)
                    }
                    ("performance_sharpness", Some(v)) => c.performance_scale = v.clamp(0.25, 1.0),
                    ("brightness_floor", Some(v)) => c.brightness_floor = v.clamp(0.0, 1.0),
                    ("hold", _) => c.hold = value == "true",
                    ("live_colors", _) => c.live_colors = value == "true",
                    ("pause_blur", _) => c.pause_blur = value == "true",
                    ("focus_borders", _) => c.focus_borders = value == "true",
                    ("uncapped", _) => c.uncapped = value == "true",
                    ("unfocused_brightness", Some(v)) => c.unfocused_brightness = v.clamp(0.0, 1.0),
                    ("video_force_wake", _) => c.video_force_wake = value == "true",
                    ("lock_screen", _) => c.lock_screen = value == "true",
                    ("low_battery", _) => c.low_battery = value == "true",
                    ("low_battery_level", Some(v)) => c.low_battery_level = v.clamp(1.0, 99.0),
                    ("window_opacity", Some(v)) => c.window_shade = v.clamp(0.0, 1.0),
                    ("window_alpha", Some(v)) => c.window_alpha = v.clamp(0.3, 1.0),
                    ("particle_shape", _) => c.square = value.trim_matches('"') == "square",
                    ("screens", _) => match value.trim_matches('"') {
                        "mirror" => c.mirror = true,
                        "independent" => c.mirror = false,
                        _ => warnings.push(format!(
                            "line {}: screens is \"mirror\" or \"independent\"",
                            n + 1
                        )),
                    },
                    ("screen_formations", _) => {
                        c.screen_formations = parse_screens(value.trim_matches('"'))
                    }
                    ("hold_left", Some(v)) => c.hold_left = v.max(0.0).trunc(),
                    ("gpu", _) => match valid_gpu(value.trim_matches('"')) {
                        Some(g) => c.gpu = g,
                        None => warnings.push(format!(
                            "line {}: gpu is \"auto\" or an id from `omasim gpu`",
                            n + 1
                        )),
                    },
                    _ => warnings.push(format!("line {}: unknown setting {}", n + 1, key)),
                },
                Some(s) if key == "enabled" && s != "defaults" => match value {
                    "true" => {
                        c.disabled.remove(s);
                    }
                    "false" => {
                        c.disabled.insert(s.clone());
                    }
                    _ => warnings.push(format!("line {}: enabled is true or false", n + 1)),
                },
                Some(s) if (key == "border" || key == "accent") && s != "defaults" => {
                    let colours: Option<Vec<[u8; 3]>> = value
                        .trim_matches('"')
                        .split_whitespace()
                        .map(crate::colors::parse_hex)
                        .collect();
                    match colours {
                        Some(v) if !v.is_empty() => {
                            let p = c.palettes.entry(s.clone()).or_default();
                            if key == "border" {
                                p.border = v;
                            } else {
                                p.accent = v.first().copied();
                            }
                        }
                        _ => {
                            warnings.push(format!("line {}: {} is \"#rrggbb\" colours", n + 1, key))
                        }
                    }
                }
                Some(s) if key == "order" && s != "defaults" => match num {
                    Some(v) => {
                        c.order.insert(s.clone(), v);
                    }
                    None => warnings.push(format!("line {}: order is a number", n + 1)),
                },
                Some(s) => {
                    let o = if s == "defaults" {
                        &mut c.defaults
                    } else {
                        c.exports.get_mut(s).unwrap()
                    };
                    if !num.is_some_and(|v| o.set(key, v)) {
                        warnings.push(format!("line {}: bad value for {}", n + 1, key));
                    }
                }
            }
        }
        c
    }

    /// Sets `key = value` in `section` (empty: top level), keeping everything else in the
    /// file as it was: comments, order, blank lines, a trailing comment on the line.
    /// The text without one [section] (its header, settings and the blank lines after).
    pub fn remove_section(text: &str, section: &str) -> String {
        let mut out: Vec<&str> = vec![];
        let mut skipping = false;
        for l in text.split('\n') {
            if let Some(h) = section_name(strip_comment(l).trim()) {
                skipping = h == section;
            }
            if !skipping {
                out.push(l);
            }
        }
        let mut s = out.join("\n");
        while s.contains("\n\n\n") {
            s = s.replace("\n\n\n", "\n\n");
        }
        s
    }

    /// A section with its settings taken out, but for `keep` keys (comments and blank
    /// lines stay). Text without the section is left as it is.
    pub fn clear_settings(text: &str, section: &str, keep: &[&str]) -> String {
        let mut inside = false;
        text.split('\n')
            .filter(|l| {
                if let Some(h) = section_name(strip_comment(l).trim()) {
                    inside = h == section;
                    return true;
                }
                let body = strip_comment(l);
                !(inside
                    && body.contains('=')
                    && !keep.contains(&body.split('=').next().unwrap_or("").trim()))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Copies a section's settings to a new section `to` at the end (a duplicated
    /// formation's), leaving out `skip` keys. Text without the section is left as it is.
    pub fn copy_section(text: &str, from: &str, to: &str, skip: &[&str]) -> String {
        let mut body: Vec<&str> = vec![];
        let mut inside = false;
        for l in text.split('\n') {
            if let Some(h) = section_name(strip_comment(l).trim()) {
                inside = h == from;
                continue;
            }
            let key = strip_comment(l).split('=').next().unwrap_or("").trim();
            if inside && !skip.contains(&key) {
                body.push(l);
            }
        }
        while body.last().is_some_and(|l| l.trim().is_empty()) {
            body.pop();
        }
        if !text
            .split('\n')
            .any(|l| section_name(strip_comment(l).trim()) == Some(from))
        {
            return text.to_string();
        }
        let mut out = text.trim_end().to_string();
        out.push_str(&format!("\n\n[{}]\n", to));
        for l in body {
            out.push_str(l);
            out.push('\n');
        }
        out
    }

    /// Renames a section (a formation's settings, when the formation is renamed). Its
    /// header is rewritten in place, so its settings and comments stay as they were.
    pub fn rename_section(text: &str, from: &str, to: &str) -> String {
        text.split('\n')
            .map(|l| match section_name(strip_comment(l).trim()) {
                Some(h) if h == from => format!("[{}]", to),
                _ => l.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn update_text(text: &str, section: &str, key: &str, value: &str) -> String {
        let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
        if lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        let header = |l: &str| -> Option<String> {
            let body = strip_comment(l).trim();
            section_name(body).map(String::from)
        };
        let mut start: Option<usize> = if section.is_empty() { Some(0) } else { None };
        let mut end = lines.len();
        for (i, l) in lines.iter().enumerate() {
            let Some(h) = header(l) else { continue };
            if start.is_some() {
                end = i;
                break;
            }
            if h == section {
                start = Some(i + 1);
            }
        }
        let entry = format!("{} = {}", key, value);
        let Some(start) = start else {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("[{}]", section));
            lines.push(entry);
            return lines.join("\n") + "\n";
        };
        for line in lines.iter_mut().take(end).skip(start) {
            let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
            let rest = &line[indent.len()..];
            let Some((k, v)) = rest.split_once('=') else {
                continue;
            };
            // A setting under the name it had before counts, and takes the new name.
            if canonical(k.trim()) != canonical(key) {
                continue;
            }
            // Keep a trailing comment and the whitespace before it.
            let comment = v.find('#').map(|h| {
                let before = &v[..h];
                let ws = before.len() - before.trim_end().len();
                v[h - ws..].to_string()
            });
            *line = format!("{}{}{}", indent, entry, comment.unwrap_or_default());
            return lines.join("\n") + "\n";
        }
        // New key: after the section's last setting, before trailing blank lines.
        let mut at = end;
        while at > start && lines[at - 1].trim().is_empty() {
            at -= 1;
        }
        lines.insert(at, entry);
        lines.join("\n") + "\n"
    }
}

/// How a value is written back to omasim.toml.
/// A setting's name now, for one given by the name it had before 1.1 (each is named after
/// its control in the bar widget's panel), so saved settings and scripts keep working.
pub fn canonical(key: &str) -> &str {
    match key {
        "resolution" => "density",
        "highlights" => "soften_highlights",
        "window_shade" => "window_opacity",
        "follow_brightness" => "dim_with_brightness",
        "follow_colors" => "match_window_colors",
        "performance_scale" => "performance_sharpness",
        "performance_motion" => "performance_keep_moving",
        k => k,
    }
}

/// The share of each formation's particles drawn (outside performance mode). Formations
/// spread their particles over the shape by index, so fewer keeps the shape evenly filled,
/// sparser; resolution sets how many there are.
pub const PARTICLES: f64 = 0.75;

pub fn toml_value(key: &str, v: f64) -> String {
    match key {
        "dim_with_brightness"
        | "match_window_colors"
        | "performance_keep_moving"
        | "enabled"
        | "hold"
        | "auto_performance"
        | "live_colors"
        | "pause_blur"
        | "focus_borders"
        | "uncapped"
        | "video_force_wake"
        | "lock_screen"
        | "experimental" => (if v != 0.0 { "true" } else { "false" }).into(),
        "fps" | "performance_fps" | "interval" | "order" | "hold_left" => format!("{}", v as i64),
        "particle_shape" => (if v != 0.0 { "\"square\"" } else { "\"circle\"" }).into(),
        _ => {
            // Four significant digits, as the C++ version wrote them.
            let s = format!("{:.4}", v);
            let s = s.trim_end_matches('0').trim_end_matches('.');
            if s.is_empty() || s == "-" {
                "0".into()
            } else {
                s.to_string()
            }
        }
    }
}

/// A setting's number: finite only. Rust reads "nan" and "inf" as numbers, and NaN
/// passes straight through `clamp`, so either would reach the GPU and the saved files.
pub fn number(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_theme_cant_set_machine_wide_switches() {
        let mut w = vec![];
        let theme = "experimental = true\nuncapped = true\nlock_screen = true\ngpu = \"0000:01:00.0\"\ninterval = 60\n[defaults]\ndensity = 150\n";
        let c = Config::parse_theme(theme, &mut w);
        assert!(!c.experimental && !c.uncapped && !c.lock_screen && c.gpu == "auto", "{w:?}");
        assert_eq!(c.interval, 60, "a look setting still counts");
        assert_eq!(w.len(), 4, "{w:?}");
        // config.toml still sets them.
        let c = Config::parse_theme(theme, &mut w).with_global("experimental = true\n", &mut w);
        assert!(c.experimental);
    }

    #[test]
    fn const_names_are_javascript_names() {
        let mut o = ExportOptions::default();
        assert!(o.set("const.SPEED_2", 1.0));
        for bad in ["const.", "const.A\"]", "const.a b", "const.9x", "const.a.b", "const.\u{e9}"] {
            assert!(!o.set(bad, 1.0), "{}", bad);
        }
    }


    #[test]
    fn gpu_setting() {
        let mut w = vec![];
        assert_eq!(Config::parse("", &mut w).gpu, "auto");
        assert_eq!(Config::parse("gpu = \"0000:01:00.0\"\n", &mut w).gpu, "0000:01:00.0");
        assert_eq!(Config::parse("gpu = \"10DE:2C02\"\n", &mut w).gpu, "10de:2c02");
        assert!(w.is_empty());
        assert_eq!(Config::parse("gpu = \"rm -rf\"\n", &mut w).gpu, "auto");
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn screens_round_trip() {
        let l = parse_screens(
            "HDMI-A-1=2-aurora-curtains, DP-1 = 4-fourfold, bad, HDMI-A-1=0-pinwheel",
        );
        assert_eq!(
            l,
            vec![
                ("DP-1".to_string(), "4-fourfold".to_string()),
                ("HDMI-A-1".to_string(), "0-pinwheel".to_string())
            ]
        );
        assert_eq!(format_screens(&l), "DP-1=4-fourfold, HDMI-A-1=0-pinwheel");
        let c = Config::parse(
            "screens = \"independent\"\nscreen_formations = \"DP-1=4-fourfold\"\n",
            &mut vec![],
        );
        assert!(!c.mirror && c.screen_formations.len() == 1);
    }

    #[test]
    fn global_settings_win() {
        let theme = "interval = 600\nfps = 60  # smooth\n\n[0-a]\ndistance = 40\n";
        let global = "# omasim\nfps = 24\nhold = true\nhold_left = 120\n\n[0-a]\ndistance = 99\n";
        let mut w = vec![];
        let c = Config::parse(theme, &mut w).with_global(global, &mut w);
        assert_eq!(
            (c.interval, c.fps, c.hold, c.hold_left),
            (600, 24.0, true, 120.0)
        );
        assert_eq!(
            c.for_export("0-a").distance,
            40.0,
            "formation tables only come from the theme"
        );
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn removes_a_section() {
        let t =
            "fps = 30\n\n[1-a]\ndistance = 5\n\n[2-b]  # kept\nheight = 1\n\n[3-c]\norbit = 0\n";
        let r = Config::remove_section(t, "2-b");
        assert_eq!(r, "fps = 30\n\n[1-a]\ndistance = 5\n\n[3-c]\norbit = 0\n");
        assert_eq!(Config::remove_section(t, "9-none"), t);
    }

    use super::*;

    #[test]
    fn settings_keep_working_by_their_old_names() {
        let mut w = vec![];
        let c = Config::default().with_global("window_shade = 0.2\nfollow_brightness = false\nfollow_colors = false\nperformance_scale = 0.75\nperformance_motion = false\n", &mut w);
        assert!(w.is_empty(), "{:?}", w);
        assert_eq!(
            (
                c.window_shade,
                c.follow_brightness,
                c.follow_colors,
                c.performance_scale,
                c.performance_motion
            ),
            (0.2, false, false, 0.75, false)
        );
        let mut o = ExportOptions::default();
        assert!(o.set("highlights", 0.5) && o.set("resolution", 150.0));
        assert_eq!((o.highlights, o.density), (0.5, 150.0));
    }

    #[test]
    fn settings_from_earlier_versions_are_quietly_ignored() {
        let mut w = vec![];
        let c = Config::default().with_global("particles = 0.5\nexperimental = true\n", &mut w);
        assert!(w.is_empty(), "{:?}", w);
        assert_eq!(c.fps, Config::default().fps);
    }

    #[test]
    fn parse_sections_and_defaults() {
        let mut w = vec![];
        let c = Config::parse(
            "interval = 60\nfps = 20 # comment\n[defaults]\nbrightness = 0.5\n[a]\nspeed = 2\nconst.SPREAD = 16\n[\"b\"]\norbit = -3\n",
            &mut w,
        );
        assert!(w.is_empty(), "{:?}", w);
        assert_eq!(c.interval, 60);
        assert_eq!(c.fps, 20.0);
        let a = c.for_export("a");
        assert_eq!(
            (a.brightness, a.speed, a.consts["SPREAD"]),
            (0.5, 2.0, 16.0)
        );
        assert_eq!(c.for_export("b").orbit, -1.0);
        assert_eq!(c.for_export("missing").brightness, 0.5);
    }

    #[test]
    fn clamps_and_warnings() {
        let mut w = vec![];
        let c = Config::parse(
            "fps = 999\n[a]\nbrightness = 9\nbogus = 1\nspeed = fast\nnonsense\n",
            &mut w,
        );
        assert_eq!(c.fps, 240.0);
        assert_eq!(c.for_export("a").brightness, 2.0);
        assert_eq!(w.len(), 3);
        // NaN and infinity aren't numbers here (NaN would slip through clamp).
        let mut w = vec![];
        let c = Config::parse(
            "fps = nan\nlow_battery_level = NaN\n[a]\nbrightness = inf\norbit = nan\n",
            &mut w,
        );
        let d = Config::parse("", &mut vec![]);
        assert_eq!((c.fps, c.low_battery_level), (d.fps, d.low_battery_level));
        assert!(c.for_export("a").brightness.is_finite() && c.for_export("a").orbit.is_finite());
        assert_eq!(number("1e308"), Some(1e308));
        assert_eq!(
            (number("nan"), number("-inf"), number("infinity")),
            (None, None, None)
        );
    }

    #[test]
    fn update_keeps_comments() {
        let text = "# top\ninterval = 900\n\n[0-pinwheel]\ndistance = 200   # keep me\n\n[1-x]\nspeed = 1\n";
        let t = Config::update_text(text, "0-pinwheel", "distance", "150");
        assert!(t.contains("distance = 150   # keep me"), "{}", t);
        let t = Config::update_text(&t, "0-pinwheel", "orbit", "0");
        assert!(
            t.contains("distance = 150   # keep me\norbit = 0\n\n[1-x]"),
            "{}",
            t
        );
        let t = Config::update_text(&t, "", "fps", "20");
        assert!(t.starts_with("# top\ninterval = 900\nfps = 20\n"), "{}", t);
        let t = Config::update_text(&t, "2-new", "speed", "0.5");
        assert!(t.ends_with("speed = 1\n\n[2-new]\nspeed = 0.5\n"), "{}", t);
    }

    #[test]
    fn enabled_flags() {
        let mut w = vec![];
        let c = Config::parse(
            "[a]\nenabled = false\nspeed = 2\n[b]\nenabled = true\n",
            &mut w,
        );
        assert!(w.is_empty(), "{:?}", w);
        assert!(c.disabled.contains("a") && !c.disabled.contains("b"));
        assert_eq!(c.for_export("a").speed, 2.0);
    }

    #[test]
    fn backlight_scale() {
        let c = Config::default();
        assert_eq!(c.backlight_scale(Some(1.0)), 1.0);
        assert!((c.backlight_scale(Some(0.0)) - 0.3).abs() < 1e-12);
        assert_eq!(c.backlight_scale(None), 1.0);
    }

    #[test]
    fn values() {
        assert_eq!(toml_value("fps", 30.0), "30");
        assert_eq!(toml_value("speed", 0.5), "0.5");
        assert_eq!(toml_value("dim_with_brightness", 1.0), "true");
        assert_eq!(toml_value("height", -6.0), "-6");
    }

    #[test]
    fn palettes_and_quoted_hashes() {
        let mut w = vec![];
        let c = Config::parse(
            "follow_colors = false\n[0-a]\nborder = \"#3ee8b0 #2fb4f5\"  # teal to blue\naccent = \"#2fb4f5\"\n[1-b]\naccent = \"#ff0000\"\n",
            &mut w,
        );
        assert!(w.is_empty(), "{:?}", w);
        assert!(!c.follow_colors);
        let p = c.palettes["0-a"].palette().unwrap();
        assert_eq!(p.border, vec![[0x3e, 0xe8, 0xb0], [0x2f, 0xb4, 0xf5]]);
        assert_eq!(p.accent, [0x2f, 0xb4, 0xf5]);
        assert_eq!(c.palettes["1-b"].palette().unwrap().border.len(), 2);
    }

    #[test]
    fn trails_and_density_reach_500_only_in_experimental_mode() {
        let mut w = vec![];
        let mut c = Config::parse("[0-a]\ntrails = 350\ndensity = 450\n[1-b]\ntrails = 0\n", &mut w);
        assert_eq!(c.for_export("0-a").trails, 200.0, "200% outside experimental mode");
        assert_eq!(c.for_export("0-a").density, 200.0, "density too");
        assert_eq!(c.for_export("1-b").trails, 0.0, "0% is none");
        assert_eq!(c.for_export("2-c").trails, -1.0, "the formation's own by default");
        assert!(c.adds_trails("0-a") && !c.adds_trails("1-b") && !c.adds_trails("2-c"));
        c.experimental = true;
        assert_eq!(c.for_export("0-a").trails, 350.0, "kept as set, for experimental mode");
        assert_eq!(c.for_export("0-a").density, 450.0);
        let mut o = ExportOptions::default();
        assert!(o.set("trails", 900.0) && o.set("density", 900.0));
        assert_eq!((o.trails, o.density), (500.0, 500.0));
        // Uncapped counts only in experimental mode, and is kept as set outside it.
        let mut u = Config::parse("uncapped = true\n", &mut w);
        assert!(u.uncapped && !u.uncapped_now());
        u.experimental = true;
        assert!(u.uncapped_now());
    }

    #[test]
    fn camera_moves_reach_further_only_in_experimental_mode() {
        let mut w = vec![];
        let mut c = Config::parse(
            "[0-a]\nmove_x = 200\ncamera_y = -255\nmove_y = 50\n",
            &mut w,
        );
        let o = c.for_export("0-a");
        assert_eq!((o.shift, o.eye[1]), ([100.0, 50.0], -100.0));
        let mut z = c.clone();
        z.exports.get_mut("0-a").unwrap().zoom = -200.0;
        assert_eq!(z.for_export("0-a").zoom, -100.0);
        let mut j = c.clone();
        j.exports.get_mut("0-a").unwrap().jitter = 6.0;
        assert_eq!(j.for_export("0-a").jitter, 1.0);
        j.experimental = true;
        assert_eq!(j.for_export("0-a").jitter, 6.0);
        c = c.with_global("experimental = true\n", &mut w);
        let o = c.for_export("0-a");
        assert_eq!((o.shift, o.eye[1]), ([200.0, 50.0], -255.0));
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn zoom_is_from_the_formations_own_framing() {
        let mut o = ExportOptions {
            distance: 40.0,
            height: 10.0,
            ..Default::default()
        };
        assert_eq!(o.zoomed(), (40.0, 10.0));
        o.set("zoom", 50.0);
        assert_eq!(o.zoomed(), (20.0, 5.0), "in: closer, at the same tilt");
        o.set("zoom", -100.0);
        assert_eq!(o.zoomed(), (160.0, 40.0), "out: further");
        o.set("zoom", 900.0);
        assert_eq!(o.zoom, MOVE);
        assert_eq!(
            o.framing(),
            40f64.hypot(10.0),
            "jitter's scale doesn't zoom"
        );
    }
}
