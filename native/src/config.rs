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
    pub distance: f64, // <= 0: the export's own (100)
    pub height: f64,
    pub orbit: f64, // < 0: the export's own
    pub speed: f64,
    /// Percent of the formation's dots each way, 25 to 200 (a picture's go
    /// as far as its frames hold).
    pub density: f64,
    /// How much the particles shake, 0 (still) to 10.
    pub jitter: f64,
    pub consts: BTreeMap<String, f64>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            brightness: 1.0,
            highlights: 0.0,
            distance: -1.0,
            height: 0.0,
            orbit: -1.0,
            speed: 1.0,
            density: 100.0,
            jitter: 0.0,
            consts: BTreeMap::new(),
        }
    }
}

impl ExportOptions {
    /// Sets one option, clamped to its range. False for an unknown key.
    pub fn set(&mut self, key: &str, v: f64) -> bool {
        match canonical(key) {
            "brightness" => self.brightness = v.clamp(0.05, 2.0),
            "soften_highlights" => self.highlights = v.clamp(0.0, 4.0),
            "distance" => self.distance = v.clamp(5.0, 2000.0),
            "height" => self.height = v.clamp(-2000.0, 2000.0),
            "orbit" => self.orbit = if v < 0.0 { -1.0 } else { v.clamp(0.0, 30.0) },
            "speed" => self.speed = v.clamp(0.0, 5.0),
            "density" => self.density = v.clamp(25.0, 200.0),
            "jitter" => self.jitter = v.clamp(0.0, 10.0),
            _ => match key.strip_prefix("const.") {
                Some(name) if !name.is_empty() => {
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
    /// Performance mode comes on by itself when the battery runs low (at or below
    /// `low_battery_level` percent, on battery), and goes off again on the charger.
    pub low_battery: bool,
    pub low_battery_level: f64,
    /// How much of the wallpaper is hidden behind windows, 0 to 1 (see windows.rs).
    pub window_shade: f64,
    /// Particles drawn as squares (`particle_shape = "square"`) rather than discs.
    pub square: bool,
    /// Several monitors show one simulation (false: each runs its own, `screens =
    /// "independent"`), and in that case, the formations given to particular screens
    /// (`screen_formations = "HDMI-A-1=2-aurora-curtains, DP-1=4-fourfold"`). A screen not
    /// listed follows the rotation.
    pub mirror: bool,
    pub screen_formations: Vec<(String, String)>,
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
            low_battery: true,
            low_battery_level: 20.0,
            window_shade: 0.5,
            square: false,
            mirror: true,
            screen_formations: vec![],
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
        self.exports.get(name).cloned().unwrap_or_else(|| self.defaults.clone())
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

    pub fn parse(text: &str, warnings: &mut Vec<String>) -> Config {
        Config::parse_onto(Config::default(), text, warnings)
    }

    /// The global settings file over this config: its top-level settings win. It has no
    /// formation tables; anything from the first [section] on is ignored.
    pub fn with_global(self, text: &str, warnings: &mut Vec<String>) -> Config {
        let mut top = vec![];
        for l in text.lines() {
            if section_name(strip_comment(l).trim()).is_some() {
                warnings.push("config.toml: formation tables belong in a theme's omasim.toml; ignored from here on".into());
                break;
            }
            top.push(l);
        }
        Config::parse_onto(self, &top.join("\n"), warnings)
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
                    // Settings from earlier versions, now fixed: the particle share
                    // (PARTICLES) and 1.1's experimental mode.
                    ("particles" | "experimental", _) => {}
                    ("performance_particles", Some(v)) => {
                        c.performance_particles = v.clamp(0.02, 1.0)
                    }
                    ("performance_sharpness", Some(v)) => c.performance_scale = v.clamp(0.25, 1.0),
                    ("brightness_floor", Some(v)) => c.brightness_floor = v.clamp(0.0, 1.0),
                    ("hold", _) => c.hold = value == "true",
                    ("live_colors", _) => c.live_colors = value == "true",
                    ("pause_blur", _) => c.pause_blur = value == "true",
                    ("low_battery", _) => c.low_battery = value == "true",
                    ("low_battery_level", Some(v)) => c.low_battery_level = v.clamp(1.0, 99.0),
                    ("window_opacity", Some(v)) => c.window_shade = v.clamp(0.0, 1.0),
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
            if k.trim() != key {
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
        "dim_with_brightness" | "match_window_colors" | "performance_keep_moving" | "enabled" | "hold"
        | "auto_performance" | "live_colors" | "pause_blur" => {
            (if v != 0.0 { "true" } else { "false" }).into()
        }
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
        assert_eq!((c.window_shade, c.follow_brightness, c.follow_colors, c.performance_scale, c.performance_motion), (0.2, false, false, 0.75, false));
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
        let c = Config::parse("fps = nan\nlow_battery_level = NaN\n[a]\nbrightness = inf\norbit = nan\n", &mut w);
        let d = Config::parse("", &mut vec![]);
        assert_eq!((c.fps, c.low_battery_level), (d.fps, d.low_battery_level));
        assert!(c.for_export("a").brightness.is_finite() && c.for_export("a").orbit.is_finite());
        assert_eq!(number("1e308"), Some(1e308));
        assert_eq!((number("nan"), number("-inf"), number("infinity")), (None, None, None));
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
}
