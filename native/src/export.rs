//! Reads formations: Omasim's own `.formation.js` files (a `// @key` header, then the
//! code), and, for the user's own use, particles.casberry.in exports (the Three.js HTML
//! page or module), whose formation code and settings Omasim maps onto its own renderer.

use crate::js;
use crate::sheet::{self, Sheet};
use crate::wgsl::{self, Compiled, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Physics {
    /// Straight to the target, no overshoot.
    Glide,
    /// A damped spring.
    Elastic,
    /// A spring, with particles pushing apart from their neighbours.
    Jostle,
    /// A spring, swept along a swirling flow.
    Flow,
}

#[derive(Debug, Clone)]
pub struct Export {
    /// Particles: at 100% resolution once loaded (see `at_resolution`).
    pub count: u32,
    /// The file's own count (`@count`).
    pub file_count: u32,
    /// The share of its particles the daemon thinned it to (1: all).
    pub share: f64,
    /// Its trails come from the Trails setting rather than its file: a formation without
    /// trails of its own given some (`ADDED_TRAILS` at 100%).
    pub trails_added: bool,
    /// Experimental mode's Uncapped switch: density goes past `MAX_PARTICLES` and the
    /// frame's work limit, as far as the GPU's memory goes (see `at_resolution`).
    pub uncapped: bool,
    /// The file it came from (its stem, as the theme's settings name it), when one.
    pub stem: String,
    /// Its `seed`, 0 to 1 (the daemon picks one each time it's shown; 0 elsewhere).
    pub seed: f64,
    pub speed: f64,
    pub spins: bool,
    pub spin_rate: f64,
    pub physics: Physics,
    pub stiffness: f64,
    pub damping: f64,
    pub noise: f64,
    pub bloom: Option<Bloom>,
    pub trails: Option<f64>,          // damp
    pub vignette: Option<(f64, f64)>, // offset, darkness
    pub bg: [f64; 3],                 // linear
    pub compiled: Compiled,
    /// An image formation's frames file (`// @frames`), beside the formation.
    pub frames: Option<String>,
    /// Its frames, once `load_file` has read them.
    pub sheet: Option<Arc<Sheet>>,
    /// A picture's frames' resolution (`// @resolution`), in percent: `@count` is that
    /// many dots, and 100% a share of them.
    pub full: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bloom {
    pub strength: f64,
    pub radius: f64,
    pub threshold: f64,
}

#[derive(Debug)]
pub struct Unsupported(pub String);

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn unsupported<T>(m: impl Into<String>) -> Result<T, Unsupported> {
    Err(Unsupported(m.into()))
}

/// The number in `const NAME = <number>;`.
fn const_num(html: &str, name: &str) -> Option<f64> {
    let key = format!("const {} = ", name);
    let at = html.find(&key)? + key.len();
    let end = html[at..].find(';')? + at;
    html[at..end].trim().parse().ok()
}

fn const_str<'a>(html: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("const {} = ", name);
    let at = html.find(&key)? + key.len();
    let end = html[at..].find(';')? + at;
    Some(html[at..end].trim().trim_matches(|c| c == '\'' || c == '"'))
}

/// The number assigned in `<prefix> = <number>;`, e.g. `bloomPass.strength = 0.5;`.
fn assigned(html: &str, prefix: &str) -> Option<f64> {
    let at = html.find(prefix)? + prefix.len();
    let rest = html[at..].trim_start().strip_prefix('=')?;
    let end = rest.find(';')?;
    rest[..end].trim().parse().ok()
}

fn hex_color(s: &str) -> Option<[f64; 3]> {
    let h = s.trim().trim_start_matches('#').trim_start_matches("0x");
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(wgsl::hex_to_linear(v))
}

/// The formation code between the template's injection markers.
pub fn user_code(html: &str) -> Option<&str> {
    let start = html.find("// USER CODE INJECTION START")?;
    let start = start + html[start..].find('\n')? + 1;
    let end = html[start..].find("// USER CODE INJECTION END")? + start;
    Some(&html[start..end])
}

/// Slider values: `const PARAMS = {"scale":45,...};`.
fn params(html: &str) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    let Some(at) = html.find("const PARAMS = ") else {
        return out;
    };
    let rest = &html[at + 15..];
    let Some(end) = rest.find("};") else {
        return out;
    };
    if let Ok(serde_json::Value::Object(m)) =
        serde_json::from_str::<serde_json::Value>(&rest[..end + 1])
    {
        for (k, v) in m {
            if let Some(n) = v.as_f64() {
                out.insert(k, n);
            }
        }
    }
    out
}

/// `consts` overrides numeric `const NAME = <number>;` lines in the formation code, as
/// omasim.toml's `const.NAME` does.
/// particles.casberry.in's other export, "Three.js" (a JavaScript module with a
/// `ParticlesSwarm` class), carries the same template as the HTML page: the formation code
/// between `// INJECTED CODE` and `// UPDATE` inside animate(), and the same constants and
/// passes, written with `this.`. This rewrites it into the shape `load` reads: the HTML
/// page's code markers, plus COUNT and SPEED_MULT, which the module keeps in the
/// constructor. None if the text isn't one.
pub fn from_module(text: &str) -> Option<String> {
    if !text.contains("class ParticlesSwarm") {
        return None;
    }
    let start = text.find("// INJECTED CODE")?;
    let end = start + text[start..].find("// UPDATE")?;
    let count = text
        .find("constructor(")
        .and_then(|at| {
            let sig = &text[at..at + text[at..].find(')')?];
            let v = sig
                .split("count")
                .nth(1)?
                .trim_start()
                .strip_prefix('=')?
                .trim();
            crate::config::number(v)
        })
        .unwrap_or(20000.0);
    let speed = assigned(text, "this.speedMult").unwrap_or(1.0);
    Some(format!(
        "<!-- omasim: converted from particles.casberry.in's Three.js module export. -->\n<script type=\"module\">\nconst COUNT = {};\nconst SPEED_MULT = {};\n{}// USER CODE INJECTION START\n{}// USER CODE INJECTION END\n{}\n</script>\n",
        count,
        speed,
        &text[..start],
        &text[start + "// INJECTED CODE".len()..end],
        &text[end + "// UPDATE".len()..]
    ))
}

/// An Omasim formation file's header: the `// @key value` comment lines at the top. See
/// the formations in formations/ for the keys.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub name: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
    pub count: u32,
    pub physics: String,
    pub stiffness: f64,
    pub damping: f64,
    pub noise: f64,
    pub speed: f64,
    /// Camera orbit speed, or None for a still camera.
    pub spin: Option<f64>,
    pub bloom: Option<Bloom>,
    pub trails: Option<f64>,
    pub vignette: Option<(f64, f64)>,
    pub background: String,
    /// Camera distance and height for omasim.toml, when the file suggests them.
    pub distance: Option<f64>,
    pub height: Option<f64>,
    /// Jitter and density to start at (`@jitter`, `@start-density`), for
    /// omasim.toml too.
    pub jitter: Option<f64>,
    pub start_density: Option<f64>,
    /// param() values, by id.
    pub params: Vec<(String, f64)>,
    /// `@compat casberry`: the code uses particles.casberry.in's names (an import).
    pub compat: bool,
    /// `@frames name.frames.png`: an image formation's frames file.
    pub frames: Option<String>,
    /// `@resolution N`: the resolution (percent) its frames hold. The `resolution`
    /// constant picks how much of it is drawn, by drawing that share of `@count`.
    pub resolution: Option<f64>,
}

impl Default for Header {
    fn default() -> Self {
        Header {
            name: None,
            description: None,
            author: None,
            count: 15000,
            physics: "elastic".into(),
            stiffness: 3.0,
            damping: 0.12,
            noise: 0.0,
            speed: 1.0,
            spin: None,
            bloom: Some(OMASIM_BLOOM),
            trails: None,
            vignette: None,
            background: "#000000".into(),
            distance: None,
            height: None,
            jitter: None,
            start_density: None,
            params: vec![],
            compat: false,
            frames: None,
            resolution: None,
        }
    }
}

/// Omasim's default glow, and the default spin for a bare `@spin`.
const OMASIM_BLOOM: Bloom = Bloom {
    strength: 0.7,
    radius: 0.5,
    threshold: 0.2,
};
const OMASIM_SPIN: f64 = 1.0;
/// An imported formation's defaults where its header is silent: what the site's exports
/// assume, so it looks as it did there.
const COMPAT_COUNT: u32 = 20000;
const COMPAT_BLOOM: Bloom = Bloom {
    strength: 0.8,
    radius: 0.4,
    threshold: 0.15,
};
const COMPAT_SPIN: f64 = 2.0;
const COMPAT_STIFFNESS: f64 = 2.0;
const COMPAT_DAMPING: f64 = 0.08;

/// The header of an Omasim formation file, and where its code starts. None unless the text
/// opens with comment lines including at least one `// @key`.
pub fn native_header(text: &str) -> Option<(Header, usize)> {
    if text.trim_start().starts_with('<') || text.contains("class ParticlesSwarm") {
        return None;
    }
    let mut h = Header::default();
    // An imported formation (`@compat casberry`, wherever it sits in the header) starts
    // from the site's defaults instead of Omasim's.
    let header_lines = text
        .lines()
        .map(str::trim)
        .take_while(|l| l.is_empty() || l.starts_with("//"));
    if header_lines.into_iter().any(|l| {
        l.trim_start_matches('/')
            .trim()
            .eq_ignore_ascii_case("@compat casberry")
    }) {
        h.compat = true;
        h.count = COMPAT_COUNT;
        h.physics = "spring".into();
        h.stiffness = COMPAT_STIFFNESS;
        h.damping = COMPAT_DAMPING;
        h.bloom = Some(COMPAT_BLOOM);
    }
    let bare_spin = if h.compat { COMPAT_SPIN } else { OMASIM_SPIN };
    let mut seen = false;
    let mut code_at = 0;
    for line in text.split_inclusive('\n') {
        let t = line.trim();
        if t.is_empty() {
            code_at += line.len();
            continue;
        }
        let Some(c) = t.strip_prefix("//") else { break };
        code_at += line.len();
        let Some(kv) = c.trim().strip_prefix('@') else {
            continue;
        };
        // A lone carriage return ends the line too, as editors show it.
        let kv = kv.split('\r').next().unwrap_or(kv);
        let (key, value) = kv
            .split_once(char::is_whitespace)
            .map(|(k, v)| (k, v.trim()))
            .unwrap_or((kv, ""));
        // Finite only: Rust reads "nan" and "inf" as numbers, and NaN passes `clamp`.
        let nums: Vec<f64> = value
            .split_whitespace()
            .filter_map(|n| n.parse::<f64>().ok())
            .filter(|n| n.is_finite())
            .collect();
        let off = value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("none");
        seen = true;
        match key.to_ascii_lowercase().as_str() {
            "name" => h.name = Some(shorten(&clean_name(value), TITLE_MAX)).filter(|n| !n.is_empty()),
            "description" => h.description = Some(value.to_string()),
            "author" => h.author = Some(value.to_string()),
            "count" => {
                h.count = nums
                    .first()
                    .map(|n| n.clamp(1.0, 1_000_000.0) as u32)
                    .unwrap_or(h.count)
            }
            "physics" => h.physics = value.to_ascii_lowercase(),
            "stiffness" => h.stiffness = nums.first().copied().unwrap_or(h.stiffness),
            "damping" => h.damping = nums.first().copied().unwrap_or(h.damping),
            "noise" => h.noise = nums.first().copied().unwrap_or(h.noise),
            "speed" => h.speed = nums.first().copied().unwrap_or(h.speed),
            "spin" => {
                h.spin = if off {
                    None
                } else {
                    nums.first().copied().or(Some(bare_spin))
                }
            }
            "bloom" => {
                h.bloom = if off {
                    None
                } else {
                    let d = h
                        .bloom
                        .unwrap_or(if h.compat { COMPAT_BLOOM } else { OMASIM_BLOOM });
                    Some(Bloom {
                        strength: *nums.first().unwrap_or(&d.strength),
                        radius: *nums.get(1).unwrap_or(&d.radius),
                        threshold: *nums.get(2).unwrap_or(&d.threshold),
                    })
                }
            }
            "trails" => {
                h.trails = if off {
                    None
                } else {
                    nums.first().map(|n| n.clamp(0.0, 0.995)).or(Some(0.9))
                }
            }
            "vignette" => {
                h.vignette = if off {
                    None
                } else {
                    Some((*nums.first().unwrap_or(&1.0), *nums.get(1).unwrap_or(&1.0)))
                }
            }
            "background" => h.background = value.to_string(),
            // Kept to ranges a camera or slider can use: they're written into omasim.toml
            // when the formation is added, and 1e300 would go in as a 300-digit number.
            "distance" => h.distance = nums.first().map(|v| v.clamp(0.0, HEADER_REACH)),
            "jitter" => {
                h.jitter = nums.first().copied().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, crate::image::MAX_JITTER))
            }
            "start-density" | "start-resolution" => {
                h.start_density = nums.first().copied().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, crate::image::MAX_RESOLUTION as f64))
            }
            "height" => h.height = nums.first().map(|v| v.clamp(-HEADER_REACH, HEADER_REACH)),
            "compat" => h.compat = value.eq_ignore_ascii_case("casberry"),
            "frames" => h.frames = Some(value.trim().to_string()),
            "resolution" => {
                h.resolution = nums.first().copied().filter(|v| v.is_finite() && *v > 0.0)
            }
            "param" => {
                let mut it = value.split_whitespace();
                if let (Some(id), Some(v)) = (it.next(), it.next().and_then(|v| v.parse().ok())) {
                    h.params.push((id.to_string(), v));
                }
            }
            _ => {}
        }
    }
    seen.then_some((h, code_at))
}

/// The extension of Omasim's own formation files.
pub const NATIVE_EXT: &str = ".formation.js";

/// Whether a file in a live folder is a formation: an Omasim formation file, or an export
/// page.
/// A formation file by its extension alone, whatever the rest of its name.
pub fn has_formation_ext(name: &str) -> bool {
    !name.starts_with('.') && (name.ends_with(NATIVE_EXT) || name.ends_with(".html"))
}

pub fn is_formation_file(name: &str) -> bool {
    // Its stem names its table in omasim.toml (`[8-star-tunnel]`), written as it is: only
    // letters, digits, - and _ (a TOML bare key), so a name holding a new line or a bracket
    // can't start a table of its own. Omasim names its files that way.
    let ext = if name.ends_with(NATIVE_EXT) {
        NATIVE_EXT
    } else if name.ends_with(".html") {
        ".html"
    } else {
        return false;
    };
    let stem = &name[..name.len() - ext.len()];
    !stem.is_empty() && stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// A formation file's name without its extension ("4-star-tunnel").
pub fn stem<S: AsRef<str> + ?Sized>(name: &S) -> &str {
    let name = name.as_ref();
    name.strip_suffix(NATIVE_EXT)
        .or_else(|| name.strip_suffix(".html"))
        .unwrap_or(name)
}

/// `const NAME = <number>;` lines in the code with the values omasim.toml's `const.NAME`
/// gives them.
fn with_consts(code: &str, consts: &HashMap<String, f64>) -> String {
    let mut code = code.to_string();
    for (name, v) in consts {
        let key = format!("const {} = ", name);
        if let Some(at) = code.find(&key) {
            let vstart = at + key.len();
            if let Some(end) = code[vstart..].find(';') {
                code.replace_range(vstart..vstart + end, &v.to_string());
            }
        }
    }
    code
}

/// A physics mode by name. Imports (`compat`) use particles.casberry.in's names.
fn physics_mode(name: &str, compat: bool) -> Result<Physics, Unsupported> {
    match (name, compat) {
        ("glide", _) | ("lerp", true) => Ok(Physics::Glide),
        ("elastic", _) | ("spring", true) => Ok(Physics::Elastic),
        ("jostle", _) | ("flocking", true) => Ok(Physics::Jostle),
        ("flow", _) | ("fluid", true) => Ok(Physics::Flow),
        (m, false) if OLD_PHYSICS.iter().any(|(o, _)| *o == m) => {
            let new = OLD_PHYSICS
                .iter()
                .find(|(o, _)| *o == m)
                .map(|(_, n)| *n)
                .unwrap_or("elastic");
            unsupported(format!(
                "physics mode '{}' is particles.casberry.in's name; Omasim's is '{}'",
                m, new
            ))
        }
        (m, _) => unsupported(format!(
            "physics mode '{}' (glide, elastic, jostle or flow)",
            m
        )),
    }
}

/// particles.casberry.in's physics mode names and Omasim's.
pub const OLD_PHYSICS: [(&str, &str); 4] = [
    ("lerp", "glide"),
    ("spring", "elastic"),
    ("flocking", "jostle"),
    ("fluid", "flow"),
];

/// Any formation text: an Omasim formation file, a Three.js module export, or a Three.js
/// HTML export.
pub fn load(text: &str, consts: &HashMap<String, f64>) -> Result<Export, Unsupported> {
    // A picture made before its Turn switch gets it, from the whole file: the note that
    // marks a picture is in the comments the header takes.
    let text = &*crate::image::upgrade(text);
    if let Some((h, at)) = native_header(text) {
        return load_native(&h, &text[at..], consts);
    }
    match from_module(text) {
        Some(page) => load_page(&page, consts),
        None => load_page(text, consts),
    }
}

/// An Omasim formation file: everything comes from its header.
fn load_native(
    h: &Header,
    code: &str,
    consts: &HashMap<String, f64>,
) -> Result<Export, Unsupported> {
    let code = with_consts(code, consts);
    let stmts = parse_code(&code)?;
    let params: HashMap<String, f64> = h.params.iter().cloned().collect();
    let names = HashMap::from([("COUNT".to_string(), h.count as f64)]);
    let compiled = wgsl::compile(&stmts, &params, &names, h.compat)
        .map_err(|e| Unsupported(format!("formation code: {}", e)))?;
    if compiled.uses_frames && h.frames.is_none() {
        return Err(Unsupported(
            "frame() and pixel() need an image formation's frames: a // @frames line".into(),
        ));
    }
    if let Some(name) = &h.frames {
        frames_name(name)?;
    }
    let mut ex = with_overrides(Export {
        count: h.count,
        file_count: h.count,
        share: 1.0,
        uncapped: false,
        trails_added: false,
        stem: String::new(),
        seed: 0.0,
        speed: h.speed,
        spins: h.spin.is_some(),
        spin_rate: h.spin.unwrap_or(0.0),
        physics: physics_mode(&h.physics, h.compat)?,
        stiffness: h.stiffness,
        damping: h.damping,
        noise: h.noise,
        bloom: h.bloom,
        trails: h.trails,
        vignette: h.vignette,
        bg: hex_color(&h.background).unwrap_or([0.0; 3]),
        compiled,
        frames: h.frames.clone(),
        sheet: None,
        full: h.frames.as_ref().and(h.resolution),
    })?;
    ex.count = ex.at_resolution(100.0);
    Ok(ex)
}

/// The most formation code parsed (an export page's own code, or a formation file's
/// after its header): 23 times Omasim's longest. Code within `wgsl::work::MAX_SIZE` is a
/// fraction of this; the rest is room for comments. Parsing is quick, but it happens for
/// every formation whenever the theme is listed, so megabytes of it would stall that.
pub const MAX_FORMATION_CODE: usize = 256 << 10;

fn parse_code(code: &str) -> Result<Vec<js::Stmt>, Unsupported> {
    if code.len() > MAX_FORMATION_CODE {
        return Err(Unsupported(format!(
            "formation code: {} KB of it, at most {} KB",
            code.len() >> 10,
            MAX_FORMATION_CODE >> 10
        )));
    }
    js::parse(code).map_err(|e| Unsupported(format!("formation code: {}", e)))
}

/// Constant setEffects() and setPhysics() calls in the formation code apply once, over
/// the file's own settings.
fn with_overrides(mut ex: Export) -> Result<Export, Unsupported> {
    for (k, v) in &ex.compiled.effects {
        match (k.as_str(), v) {
            ("glowIntensity", Value::Num(n)) => {
                if let Some(b) = ex.bloom.as_mut() {
                    b.strength = *n
                }
            }
            ("glowThreshold", Value::Num(n)) => {
                if let Some(b) = ex.bloom.as_mut() {
                    b.threshold = *n
                }
            }
            ("motionTrails", Value::Num(n)) => {
                if ex.trails.is_some() {
                    ex.trails = Some(*n)
                }
            }
            ("vignette", Value::Num(n)) => {
                if let Some(v) = ex.vignette.as_mut() {
                    v.1 = *n
                }
            }
            ("bgColor", Value::Str(s)) => {
                if let Some(c) = hex_color(s) {
                    ex.bg = c
                }
            }
            _ => {}
        }
    }
    for (k, v) in &ex.compiled.physics {
        match (k.as_str(), v) {
            ("stiffness", Value::Num(n)) => ex.stiffness = *n,
            ("drag", Value::Num(n)) => ex.damping = *n,
            ("turbulence", Value::Num(n)) => ex.noise = *n,
            ("gravity" | "shockwave", _) => return unsupported("setPhysics gravity/shockwave"),
            _ => {}
        }
    }
    // The shader's loop budget is fixed when it's compiled, and the particles change
    // live (density, up to 200%): it's set for the most there can be.
    ex.compiled.loop_budget = wgsl::work::frame_budget(
        ex.compiled.cost,
        ex.compiled.loop_budget,
        ex.at_resolution(200.0),
    );
    Ok(ex)
}

/// An export page: the formation code between its markers, and the settings the page
/// sets up, read from their declarations.
fn load_page(html: &str, consts: &HashMap<String, f64>) -> Result<Export, Unsupported> {
    let Some(code) = user_code(html) else {
        return unsupported(
            "no formation code (not an omasim formation file or a Three.js export)",
        );
    };
    let stmts = parse_code(&with_consts(code, consts))?;

    let count = const_num(html, "COUNT")
        .unwrap_or(20000.0)
        .clamp(1.0, 1_000_000.0) as u32;
    let mut template_consts = HashMap::new();
    template_consts.insert("COUNT".to_string(), count as f64);
    for name in [
        "SPEED_MULT",
        "STIFFNESS",
        "DAMPING",
        "NOISE_STRENGTH",
        "MOUSE_INFLUENCE",
    ] {
        if let Some(v) = const_num(html, name) {
            template_consts.insert(name.to_string(), v);
        }
    }
    let compiled = wgsl::compile(&stmts, &params(html), &template_consts, true)
        .map_err(|e| Unsupported(format!("formation code: {}", e)))?;

    let physics = physics_mode(const_str(html, "PHYSICS_MODE").unwrap_or("spring"), true)?;

    // Post-processing: only passes the template adds and the renderer reproduces.
    let setup = html.split("// SWARM OBJECTS").next().unwrap_or(html);
    for pass in [
        "FilmPass",
        "BokehPass",
        "GlitchPass",
        "HalftonePass",
        "DotScreenPass",
        "OutlinePass",
        "SMAAPass",
    ] {
        if setup.contains(&format!("new {}(", pass)) {
            return unsupported(format!("{} isn't supported", pass));
        }
    }
    for shader in [
        "hBlurPass",
        "radialBlurPass",
        "lmPass",
        "wavePass",
        "lensPass",
        "liquidGlassPass",
        "GeometricDistort",
        "ColorGradeComposite",
        "Twirl",
        "FluidChroma",
        "PixelMelt",
        "CrystalPrism",
        "CinematicArtifact",
    ] {
        // The HTML page declares passes with const, the module export as this.<name>.
        if setup.contains(&format!("const {} = new", shader))
            || setup.contains(&format!("this.{} = new", shader))
            || setup.contains(&format!("new ShaderPass({}Shader)", shader))
        {
            return unsupported(format!("{} isn't supported", shader));
        }
    }
    let bloom = setup.contains("new UnrealBloomPass(").then(|| Bloom {
        strength: assigned(setup, "bloomPass.strength").unwrap_or(1.5),
        radius: assigned(setup, "bloomPass.radius").unwrap_or(0.4),
        threshold: assigned(setup, "bloomPass.threshold").unwrap_or(0.85),
    });
    let mut trails = None;
    if let Some(at) = setup.find("new AfterimagePass(") {
        let rest = &setup[at + 19..];
        trails = Some(
            rest[..rest.find(')').unwrap_or(0)]
                .trim()
                .parse()
                .unwrap_or(0.96),
        );
    }
    let vignette = setup
        .contains("new ShaderPass(CustomVignetteShader)")
        .then(|| {
            (
                assigned(setup, "vignettePass.uniforms['offset'].value").unwrap_or(1.0),
                assigned(setup, "vignettePass.uniforms['darkness'].value").unwrap_or(1.0),
            )
        });
    let mut bg = [0.0; 3];
    const BG_KEY: &str = "\"bgColor\": { value: new THREE.Color('";
    if let Some(at) = setup.find(BG_KEY) {
        // Right after the key (a fixed offset past it could land inside a character, or
        // past the end, and panic).
        let rest = &setup[at + BG_KEY.len()..];
        if let Some(c) = rest.find('\'').and_then(|e| hex_color(&rest[..e])) {
            bg = c;
        }
    }

    let stiffness = const_num(html, "STIFFNESS").unwrap_or(2.0);
    let damping = const_num(html, "DAMPING").unwrap_or(0.08);
    let noise = const_num(html, "NOISE_STRENGTH").unwrap_or(0.0);
    let mut ex = with_overrides(Export {
        count,
        file_count: count,
        share: 1.0,
        uncapped: false,
        trails_added: false,
        stem: String::new(),
        seed: 0.0,
        speed: const_num(html, "SPEED_MULT").unwrap_or(1.0),
        spins: const_str(html, "AUTO_SPIN") != Some("false"),
        spin_rate: assigned(html, "controls.autoRotateSpeed").unwrap_or(2.0),
        physics,
        stiffness,
        damping,
        noise,
        bloom,
        trails,
        vignette,
        bg,
        compiled,
        frames: None,
        sheet: None,
        full: None,
    })?;
    // As for a formation file: never more particles than its code's work allows.
    ex.count = ex.at_resolution(100.0);
    Ok(ex)
}

/// Image formations this small are never thinned: there's little to save, and sampling
/// pixel art unevenly (27 dots for 32 pixels) makes it lopsided. (A 64 x 64 picture in
/// four layers.)
pub const KEEP_WHOLE: u32 = 64 * 64 * 4;

impl Export {
    /// The particles it runs with at `share` of them (the particles setting, performance
    /// mode).
    /// The particle count at `r` percent resolution (each way): the file's own count is
    /// 100%, or for a picture its frames' resolution; up to 200% usually (4 times the
    /// count) and 500% in experimental mode (25 times), or what a picture's frames hold.
    pub fn at_resolution(&self, r: f64) -> u32 {
        let r = if r.is_finite() {
            r.clamp(25.0, MAX_DENSITY) / 100.0
        } else {
            1.0
        };
        let file = self.file_count as f64;
        let (usual, most) = match self.full {
            Some(f) if f > 0.0 => (file * (100.0 / f).powi(2), file),
            _ => (file, file * (MAX_DENSITY / 100.0).powi(2)),
        };
        // Never more than its code's work allows (`wgsl::work::max_particles`), and
        // `MAX_PARTICLES`; uncapped, only `UNCAPPED_PARTICLES` past 200%.
        let cap = match self.compiled.max_particles {
            0 => MAX_PARTICLES,
            m => m.min(MAX_PARTICLES),
        };
        if self.uncapped && r > 2.0 {
            let at_200 = ((usual * 4.0).round().min(most) as u32).clamp(1, cap);
            return ((usual * r * r).round().min(most) as u32).clamp(at_200, UNCAPPED_PARTICLES);
        }
        let n = ((usual * r * r).round().min(most) as u32).clamp(1, cap);
        if r <= 2.0 {
            return n;
        }
        // Past 200% (experimental mode): the loop budget was set for 200%'s particles
        // (see `with_overrides`), so only as many more as keep the frame's work within
        // `MAX_FRAME_WORK` at that budget; a formation with loops may stop short of 500%.
        let c = self.compiled.cost;
        let each = c.once.saturating_add(c.per_iteration.saturating_mul(self.compiled.loop_budget as u64)).max(1);
        let by_work = (crate::wgsl::work::MAX_FRAME_WORK / each).min(u32::MAX as u64) as u32;
        n.min(by_work.max(((usual * 4.0).round().min(most) as u32).clamp(1, cap)))
    }

    /// The particles used at `r` percent resolution, with the `share` the formation was
    /// thinned to: what the renderer draws, live, out of its room for 200%.
    pub fn count_at(&self, r: f64) -> u32 {
        self.count_for(r, self.share)
    }

    /// The particles used at `r` percent resolution with `share` of them (performance
    /// mode's, or the usual 75%): both change what the renderer draws, live.
    pub fn count_for(&self, r: f64, share: f64) -> u32 {
        thin(self.at_resolution(r), self.frames.is_some(), share)
    }

    /// The density (percent each way) `n` particles at `share` amount to: what
    /// `count_for` would need to be asked for to give them, past every limit. Below the
    /// density set, it was held back (a picture's frames, the frame's work, 2 million,
    /// or the GPU's room).
    pub fn density_of(&self, n: u32, share: f64) -> f64 {
        let file = self.file_count.max(1) as f64;
        let usual = match self.full {
            Some(f) if f > 0.0 => file * (100.0 / f).powi(2),
            _ => file,
        };
        let raw = if self.frames.is_some() && n <= KEEP_WHOLE { n as f64 } else { n as f64 / share.max(1e-6) };
        (raw / usual).sqrt() * 100.0
    }

    pub fn thinned_count(&self, share: f64) -> u32 {
        thin(self.count, self.frames.is_some(), share)
    }
}

/// `share` of `n` particles; a small picture keeps all of them.
fn thin(n: u32, picture: bool, share: f64) -> u32 {
    if picture && n <= KEEP_WHOLE {
        return n;
    }
    ((n as f64 * share).round() as u32).max(1)
}

/// The most particles a formation is given, whatever its resolution.
pub const MAX_PARTICLES: u32 = 2_000_000;

/// The trails a formation without its own gets at 100% on the Trails slider: Star
/// Tunnel's (`@trails 0.75`), a streak that fades in about half a second.
pub const ADDED_TRAILS: f64 = 0.75;

/// The most particles with experimental mode's Uncapped switch on: past this the
/// particle buffers' sizes stop fitting the GPU's limits on any card.
pub const UNCAPPED_PARTICLES: u32 = 50_000_000;

/// Density's most, in percent each way: experimental mode's (usually 200,
/// `config::DENSITY_USUAL`).
pub const MAX_DENSITY: f64 = 500.0;

/// The longest name a formation may have, so it fits on one line of the bar widget's list.
pub const NAME_MAX: usize = 20;

/// At most `max` characters of `s`, with … where it was cut: for text from a file that
/// ends up in a message or the status (a reason, a title), so no file can make either huge.
pub fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max.saturating_sub(1)).chain(['…']).collect()
    }
}

/// The farthest a header may put the camera (`@distance`, `@height`): far past any
/// formation's framing (Omasim's own use 56 to 140).
pub const HEADER_REACH: f64 = 10_000.0;

/// The longest formation title (`// @name`) shown.
pub const TITLE_MAX: usize = 64;

/// A name as it may be written into a formation's `// @name` line: control characters
/// (new lines above all, which would start a line of code) dropped and runs of
/// whitespace made one space. Empty when nothing printable is left.
pub fn clean_name(name: &str) -> String {
    // Direction overrides and isolates (U+202A-E, U+2066-9) and the marks (U+200E-F)
    // would show a name reversed or let it reorder the text around it.
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    name.split(|c: char| c.is_whitespace() || hidden(c))
        .filter(|w| !w.is_empty())
        .map(|w| w.chars().filter(|&c| !hidden(c)).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A cleaned name cut to `NAME_MAX` characters, at a word break where there is one, for
/// a name that comes from somewhere long (a file name, an export's title).
pub fn fit_name(name: &str) -> String {
    let name = clean_name(name);
    if name.chars().count() <= NAME_MAX {
        return name;
    }
    let cut: String = name.chars().take(NAME_MAX + 1).collect();
    match cut.rfind(' ') {
        Some(i) if i > 0 => cut[..i].trim_end().to_string(),
        _ => cut.chars().take(NAME_MAX).collect(),
    }
}

/// The name for a copy of a formation called `name`: "_1" on the end, or the next number
/// if it ends in one already ("Halo" → "Halo_1", "Halo_1" → "Halo_2", never "Halo_1_1"),
/// the name cut short to keep the number within `NAME_MAX` (twenty characters keep their
/// first eighteen and end "_1"), and the number counted up while `taken` says a name is.
pub fn copy_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let name = clean_name(name);
    let (base, mut n) = match name.rsplit_once('_') {
        Some((b, d))
            if !b.is_empty()
                && (1..=4).contains(&d.len())
                && d.chars().all(|c| c.is_ascii_digit()) =>
        {
            (b.to_string(), d.parse::<u32>().unwrap_or(0) + 1)
        }
        _ => (name.clone(), 1),
    };
    loop {
        let tail = format!("_{}", n);
        let keep = NAME_MAX.saturating_sub(tail.chars().count());
        let cut: String = base.chars().take(keep).collect();
        let candidate = format!("{}{}", cut.trim_end(), tail);
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// A formation's name from its file name, as the panel shows one with no `// @name`
/// ("0-ocean-grid" → "Ocean Grid").
pub fn name_from_stem(stem: &str) -> String {
    let bare = stem.trim_start_matches(|c: char| c.is_ascii_digit());
    let bare = if bare.len() < stem.len() {
        bare.trim_start_matches(['-', '_'])
    } else {
        stem
    };
    bare.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The part of a formation's file name made from its name: lowercase ASCII letters and
/// digits, with single hyphens between words ("Sunset, 2!" → "sunset-2"). Nothing else
/// gets into a file name, so a name can't add a folder, a dot file or a quote. Empty when
/// the name has no letters or digits.
pub fn slug(name: &str) -> String {
    name.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// A frames file's name as a formation may give it: a plain `*.frames.png` beside the
/// formation, so a theme can't point at files elsewhere.
pub fn frames_name(name: &str) -> Result<&str, Unsupported> {
    let ok = name.ends_with(sheet::EXT)
        && name.len() > sheet::EXT.len()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0']);
    if ok {
        Ok(name)
    } else {
        Err(Unsupported(format!(
            "@frames must name a file beside the formation ending in {} (not {:?})",
            sheet::EXT,
            shorten(name, 60)
        )))
    }
}

/// A formation file. An image formation's frames are read from beside it, checked, and
/// kept with it for the GPU.
pub fn load_file(path: &Path, consts: &HashMap<String, f64>) -> Result<Export, Unsupported> {
    load_file_reusing(path, consts, &HashMap::new())
}

/// Frames already decoded, by their file's path: a formation reloaded because a constant
/// changed (a slider moving) takes its frames from here rather than reading them again.
pub type Decoded = HashMap<PathBuf, Arc<Sheet>>;

/// `load_file`, taking the frames from `reuse` when they're there.
pub fn load_file_reusing(
    path: &Path,
    consts: &HashMap<String, f64>,
    reuse: &Decoded,
) -> Result<Export, Unsupported> {
    if !reuse.is_empty() {
        let text =
            read_theme_code(path).map_err(|e| Unsupported(format!("{}: {}", path.display(), e)))?;
        if let Some(sheet) = frames_path(path, &text)?.and_then(|f| reuse.get(&f)) {
            let mut ex = load(&text, consts)?;
            ex.sheet = Some(sheet.clone());
            ex.stem = path
                .file_name()
                .map(|f| stem(&*f.to_string_lossy()).to_string())
                .unwrap_or_default();
            return Ok(ex);
        }
    }
    let (mut ex, bytes) = read_file(path, consts)?;
    if let (Some(name), Some(bytes)) = (&ex.frames, bytes) {
        let s = sheet::read(&bytes).map_err(|e| Unsupported(format!("{}: {}", name, e)))?;
        ex.sheet = Some(Arc::new(s));
    }
    ex.stem = path
        .file_name()
        .map(|f| stem(&*f.to_string_lossy()).to_string())
        .unwrap_or_default();
    Ok(ex)
}

/// Whether a formation file can be drawn, without decoding an image formation's frames
/// (only their file's frame list is checked): for listing formations, which happens
/// whenever the theme changes.
pub fn check_file(path: &Path, consts: &HashMap<String, f64>) -> Result<(), Unsupported> {
    let (ex, bytes) = read_file(path, consts)?;
    if let (Some(name), Some(bytes)) = (&ex.frames, bytes) {
        sheet::check(&bytes).map_err(|e| Unsupported(format!("{}: {}", name, e)))?;
    }
    Ok(())
}

/// The most of a formation file read: far more than any formation's code.
pub const MAX_CODE: u64 = 16 << 20;
/// The most of a frames file read: the sheet budget, with room for its header.
pub const MAX_FRAMES: u64 = (sheet::BUDGET as u64) + (1 << 20);

/// Reads standard input, at most `max` bytes: more is an error, not a fill of memory.
pub fn read_stdin_capped(max: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    std::io::stdin().take(max + 1).read_to_end(&mut out)?;
    if out.len() as u64 > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("over {} MB", max >> 20),
        ));
    }
    Ok(out)
}


/// A file's bytes, only if it is an ordinary file (after symlinks) of at most `max`
/// bytes. Files come from themes and downloads, which can hold symlinks: a pipe would
/// block and a device like /dev/zero never ends, so either would hang the daemon.
pub fn read_capped(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    read_capped_with(path, max, 0)
}

fn read_capped_with(path: &Path, max: u64, flags: i32) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind, Read};
    use std::os::unix::fs::OpenOptionsExt;
    // Opening a pipe without O_NONBLOCK waits for a writer; on a file it changes nothing.
    const O_NONBLOCK: i32 = 0o4000;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK | flags)
        .open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "isn't a file"));
    }
    if meta.len() > max {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!("over {} MB", max >> 20),
        ));
    }
    let mut out = Vec::with_capacity(meta.len() as usize);
    f.take(max + 1).read_to_end(&mut out)?;
    if out.len() as u64 > max {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!("over {} MB", max >> 20),
        ));
    }
    Ok(out)
}

/// `read_capped`, for a file in a theme: never through a link. A theme can come from
/// anywhere (a git clone keeps links), and a link there could point at any of the user's
/// files, whose text a rename, a duplicate or a save would then copy into the theme.
pub fn read_theme_capped(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    let link = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    // Nor through a live/ folder that is itself a link.
    let in_linked_live = path
        .parent()
        .is_some_and(|d| d.file_name().is_some_and(|n| n == "live") && link(d));
    if in_linked_live || std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "is a link (files in a theme must be the files themselves)",
        ));
    }
    // And opened so a link put there since the check above still isn't followed.
    const O_NOFOLLOW: i32 = 0o400000;
    read_capped_with(path, max, O_NOFOLLOW).map_err(|e| {
        if e.raw_os_error() == Some(40) {
            // ELOOP: it became a link.
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "is a link (files in a theme must be the files themselves)")
        } else {
            e
        }
    })
}

/// `read_theme_capped` for a theme's text: formation code, omasim.toml.
pub fn read_theme_code(path: &Path) -> std::io::Result<String> {
    as_code(read_theme_capped(path, MAX_CODE)?)
}

/// `read_capped` for formation code, as text.
pub fn read_code(path: &Path) -> std::io::Result<String> {
    as_code(read_capped(path, MAX_CODE)?)
}

/// A file's bytes as formation code, or why they aren't.
fn as_code(bytes: Vec<u8>) -> std::io::Result<String> {
    String::from_utf8(bytes).map_err(|e| {
        let why = if crate::picture::kind(e.as_bytes()).is_some() {
            "is a picture, not a formation (omasim image FILE makes one of it)"
        } else {
            "isn't formation code (it isn't text)"
        };
        std::io::Error::new(std::io::ErrorKind::InvalidData, why)
    })
}

/// The path of a formation's frames file, if it has one.
pub fn frames_path(path: &Path, text: &str) -> Result<Option<PathBuf>, Unsupported> {
    let Some((h, _)) = native_header(text) else {
        return Ok(None);
    };
    let Some(name) = h.frames else {
        return Ok(None);
    };
    let name = frames_name(&name)?;
    Ok(Some(path.parent().unwrap_or(Path::new(".")).join(name)))
}

fn read_file(
    path: &Path,
    consts: &HashMap<String, f64>,
) -> Result<(Export, Option<Vec<u8>>), Unsupported> {
    let text = read_theme_code(path).map_err(|e| Unsupported(format!("{}: {}", path.display(), e)))?;
    let ex = load(&text, consts)?;
    let Some(name) = &ex.frames else {
        return Ok((ex, None));
    };
    let name = frames_name(name)?;
    let file = path.parent().unwrap_or(Path::new(".")).join(name);
    let bytes =
        read_theme_capped(&file, MAX_FRAMES).map_err(|e| Unsupported(format!("{}: {}", name, e)))?;
    Ok((ex, Some(bytes)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_carriage_return_ends_a_header_line() {
        let (h, _) = native_header("// @name Line1\r// @name Injected\n// @count 4\ntarget.set(i, 0, 0);\n").unwrap();
        assert_eq!(h.name.as_deref(), Some("Line1"));
    }

    use super::*;

    /// Omasim's own formation files.
    fn theme_exports() -> Vec<(String, String)> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../formations");
        let mut out = Vec::new();
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if p.to_string_lossy().ends_with(".formation.js") {
                out.push((
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    std::fs::read_to_string(&p).unwrap(),
                ));
            }
        }
        out.sort();
        assert!(out.len() >= 6, "Omasim's formations are missing");
        out
    }

    const IMAGE: &str = "// @name Picture\n// @count 4\n// @frames pic.frames.png\nconst c = pixel(i % 2, Math.floor(i / 2), frame());\ntarget.set(i, 0, 0);\ncolor.setRGB(c[0], c[1], c[2]);\nsize(c[3]);\n";

    /// A folder of its own under the system's temp folder, removed when dropped.
    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let d =
                std::env::temp_dir().join(format!("omasim-test-{}-{}", tag, std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            TempDir(d)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn small_sheet() -> Sheet {
        Sheet {
            w: 2,
            h: 2,
            delays: vec![50, 50],
            pixels: sheet::Pixels::Rgba((0..32).map(|v| v as u8 * 8).collect()),
        }
    }

    #[test]
    fn image_formations_need_their_frames_header() {
        let ex = load(IMAGE, &HashMap::new()).unwrap();
        assert_eq!(ex.frames.as_deref(), Some("pic.frames.png"));
        assert!(ex.compiled.uses_frames);
        assert!(ex.sheet.is_none(), "load reads no files");
        let bare = IMAGE.replace("// @frames pic.frames.png\n", "");
        assert!(
            load(&bare, &HashMap::new())
                .unwrap_err()
                .0
                .contains("@frames")
        );
        for bad in [
            "../pic.frames.png",
            "/etc/pic.frames.png",
            "pic.png",
            ".frames.png",
            "a\\b.frames.png",
            ".hidden.frames.png",
        ] {
            let text = IMAGE.replace("pic.frames.png", bad);
            assert!(
                load(&text, &HashMap::new()).is_err(),
                "{} was accepted",
                bad
            );
        }
        // Ordinary formations are untouched.
        let plain = "// @count 4\ntarget.set(i, 0, 0);\n";
        let ex = load(plain, &HashMap::new()).unwrap();
        assert!(ex.frames.is_none() && !ex.compiled.uses_frames);
    }

    #[test]
    fn omasims_formations_keep_the_loop_turns_they_use() {
        for (name, text) in theme_exports() {
            let (_, at) = native_header(&text).unwrap();
            let c = wgsl::work::cost(&crate::js::parse(&text[at..]).unwrap());
            let ex = load(&text, &HashMap::new()).unwrap();
            eprintln!(
                "{}: once {} per iteration {} budget {} room {}",
                name, c.once, c.per_iteration, ex.compiled.loop_budget, ex.at_resolution(200.0)
            );
            // Every particle at density 200, none held back by the frame's work.
            assert_eq!(ex.at_resolution(200.0), (ex.file_count * 4).min(MAX_PARTICLES), "{}", name);
            if name.starts_with("conduits") {
                // Its pictures are the same with 300 turns as with 4096 (40 pipes, its
                // most, over eight rounds), and 200 cut some pipes short: enough to spare.
                assert!(ex.compiled.loop_budget >= 512, "{}: {}", name, ex.compiled.loop_budget);
            } else if name.starts_with("ocean-grid") {
                // Its one loop runs 6 turns (the wave trains).
                assert!(ex.compiled.loop_budget >= 64, "{}: {}", name, ex.compiled.loop_budget);
            } else if name.starts_with("omarchy") {
                // Its loops run 84 turns in all (71 and 13).
                assert!(ex.compiled.loop_budget >= 1024, "{}: {}", name, ex.compiled.loop_budget);
            } else {
                assert_eq!(ex.compiled.loop_budget, wgsl::LOOP_BUDGET, "{}", name);
            }
        }
    }

    #[test]
    fn density_of_undoes_count_for() {
        let ex = load("// @name T\n// @count 200000\ntarget.set(Math.sin(i), i, 0);\n", &HashMap::new()).unwrap();
        for d in [25.0, 100.0, 150.0, 200.0] {
            let n = ex.count_for(d, 0.75);
            assert!((ex.density_of(n, 0.75) - d).abs() < 0.5, "{d}: {}", ex.density_of(n, 0.75));
        }
        // Held to 2 million at 500%: drawn at about 316%.
        let n = ex.count_for(500.0, 1.0);
        assert!((ex.density_of(n, 1.0) - 316.2).abs() < 1.0, "{}", ex.density_of(n, 1.0));
    }

    #[test]
    fn experimental_density_reaches_500_and_uncapped_past_two_million() {
        let mut ex = load("// @name T\n// @count 200000\ntarget.set(Math.sin(i), i, 0);\n", &HashMap::new()).unwrap();
        let at_200 = ex.at_resolution(200.0);
        assert_eq!(at_200, 800_000);
        assert_eq!(ex.at_resolution(500.0), MAX_PARTICLES, "held to 2 million");
        ex.uncapped = true;
        assert_eq!(ex.at_resolution(200.0), at_200, "200% the same either way");
        assert_eq!(ex.at_resolution(500.0), 5_000_000, "uncapped: 25 times the count");
        // A small formation: 25 times its count at 500% either way.
        let small = load("// @name S\n// @count 16000\ntarget.set(Math.sin(i), i, 0);\n", &HashMap::new()).unwrap();
        assert_eq!(small.at_resolution(500.0), 400_000);
    }

    #[test]
    fn a_frames_work_is_bounded_whatever_the_count() {
        // A particle's work at its limit (a 500-line loop body, or 8 million operations
        // of straight code) times a million particles was minutes a frame on lavapipe and
        // seconds on an Iris Xe. Now the loop turns, then the particles, give way.
        let h = |count: u32| format!("// @name T\n// @count {}\n", count);
        let body: String = (0..500).map(|k| format!("  s = s + Math.sin(s * 1.5 + {}) * 0.5;\n", k)).collect();
        let looped = |count| format!("{}let s = 0;\nfor (let k = 0; k < 4096; k++) {{\n{}}}\ntarget.set(s, 0, 0);\n", h(count), body);
        // As much straight code as the size limit lets through (500 lines).
        let lines: String = (0..500).map(|k| format!("s = s * 0.999 + Math.sin(i * {} + {});\n", k % 97, k)).collect();
        let straight = format!("let s = 0;\n{}target.set(s, 0, 0);\n", lines);
        let plain = |count| format!("{}target.set(Math.sin(i), i, 0);\n", h(count));
        for count in [1, 1000, 8000, 100_000, 1_000_000] {
            for (what, text) in [
                ("looped", looped(count)),
                ("straight", format!("{}{}", h(count), straight)),
                ("plain", plain(count)),
            ] {
                let ex = load(&text, &HashMap::new()).unwrap();
                let c = ex.compiled.cost;
                let room = ex.at_resolution(200.0) as u64;
                let frame = room * (c.once + ex.compiled.loop_budget as u64 * c.per_iteration);
                eprintln!(
                    "{} @count {}: room {} (at 100%: {}), budget {}, frame {:.2e}",
                    what, count, room, ex.count, ex.compiled.loop_budget, frame as f64
                );
                assert!(frame <= wgsl::work::MAX_FRAME_WORK, "{} {}: {}", what, count, frame);
                assert!(ex.compiled.loop_budget >= wgsl::work::MIN_BUDGET || c.per_iteration == 0);
                if what == "plain" {
                    // Cheap code keeps every particle it asks for.
                    assert_eq!(ex.count, count, "{}", what);
                }
            }
        }
        // Loops are cut before particles: 8,000 particles keep them all, with fewer turns.
        let ex = load(&looped(8000), &HashMap::new()).unwrap();
        assert!(ex.count == 8000 && ex.compiled.loop_budget < 888, "{}", ex.compiled.loop_budget);
    }

    #[test]
    fn big_code_is_refused_before_the_gpu_compiles_it() {
        // Omasim's own formations are far inside the size limit.
        for (name, text) in theme_exports() {
            let ex = load(&text, &HashMap::new()).unwrap();
            eprintln!("{}: size {}", name, ex.compiled.size);
            assert!(ex.compiled.size * 2 < wgsl::work::MAX_SIZE, "{}: {}", name, ex.compiled.size);
        }
        let h = "// @name T\n// @count 100\n";
        let array = |n: usize| {
            format!("{}const A = [{}];\ntarget.set(A[i], 0, 0);\n", h, (0..n).map(|k| k.to_string()).collect::<Vec<_>>().join(","))
        };
        let lines = |n: usize| {
            let body: String = (0..n).map(|k| format!("s = s * 0.999 + Math.sin(i * {} + {});\n", k % 97, k)).collect();
            format!("{}let s = 0;\n{}target.set(s, 0, 0);\n", h, body)
        };
        // Within the limit: a 1,000-item table, 300 lines of arithmetic.
        assert!(load(&array(1000), &HashMap::new()).is_ok());
        assert!(load(&lines(300), &HashMap::new()).is_ok());
        // Past it, refused at once (each took seconds to tens of seconds in the driver, on
        // the thread that draws the wallpaper): a 20,000-item table (109 KB, over 60 s on
        // lavapipe), 2,000 lines (80 KB, 6.7 s on an Iris Xe), calls nested four deep.
        let mut nested = format!("{}function f0(x) {{ return Math.sin(x * 1.3 + 0.7) * 0.5; }}\n", h);
        for l in 1..=5 {
            let calls: Vec<String> = (0..10).map(|k| format!("f{}(x + {})", l - 1, k)).collect();
            nested += &format!("function f{}(x) {{ return {}; }}\n", l, calls.join(" + "));
        }
        nested += "target.set(f5(i), 0, 0);\n";
        for (what, text) in [("array", array(20_000)), ("lines", lines(2_000)), ("nested", nested)] {
            let t = std::time::Instant::now();
            let e = load(&text, &HashMap::new()).unwrap_err().0;
            assert!(e.contains("too long for the GPU's shader compiler"), "{}: {}", what, e);
            assert!(t.elapsed() < std::time::Duration::from_secs(2), "{}: {:?}", what, t.elapsed());
        }
        // A megabyte of code isn't even parsed.
        let mut big = format!("{}let s = 0;\n", h);
        while big.len() <= MAX_FORMATION_CODE {
            big += "// padding padding padding padding padding padding padding padding\n";
        }
        big += "target.set(i, 0, 0);\n";
        assert!(load(&big, &HashMap::new()).unwrap_err().0.contains("at most 256 KB"));
    }

    #[test]
    fn captured_arrays_and_pages_are_bounded_too() {
        // A function reading a captured array copies it at every (inlined) call: 1,000
        // items read 200 times took 40 s to compile on lavapipe, and passed the size cap.
        let arr = (0..1000).map(|k| (k % 997).to_string()).collect::<Vec<_>>().join(",");
        let sum = (0..200).map(|k| format!("f(i + {})", k)).collect::<Vec<_>>().join(" + ");
        let text = format!("// @name T\n// @count 100\nconst A = [{}];\nfunction f(x) {{ return A[x % 1000]; }}\ntarget.set({}, 0, 0);\n", arr, sum);
        assert!(load(&text, &HashMap::new()).unwrap_err().0.contains("too long for the GPU's shader compiler"));
        // An export page's COUNT is held to its code's work like a formation file's.
        let body: String = (0..500).map(|k| format!("  s = s + Math.sin(s * 1.5 + {}) * 0.5;\n", k)).collect();
        let page = format!(
            "<html><script>\nconst COUNT = 1000000;\n// USER CODE INJECTION START\nlet s = 0;\nfor (let k = 0; k < 4096; k++) {{\n{}}}\ntarget.set(s, 0, 0);\n// USER CODE INJECTION END\n</script></html>",
            body
        );
        let ex = load(&page, &HashMap::new()).unwrap();
        let c = ex.compiled.cost;
        let frame = ex.count as u64 * (c.once + ex.compiled.loop_budget as u64 * c.per_iteration);
        assert!(frame <= wgsl::work::MAX_FRAME_WORK, "{:.2e}", frame as f64);
    }

    #[test]
    fn heavy_loops_get_fewer_turns() {
        // A long loop body gets fewer iterations a particle, so one group of particles
        // can't hold the GPU for seconds (a reset, and a frozen desktop meanwhile).
        let looped = |stmts: usize| {
            let body: String = (0..stmts)
                .map(|k| format!("  s = s + Math.sin(s * 1.5 + {}) * 0.5;\n", k))
                .collect();
            format!(
                "// @count 64\nlet s = 0;\nfor (let k = 0; k < 100000; k++) {{\n{}}}\ntarget.set(s, 0, 0);\n",
                body
            )
        };
        let budget = |stmts| load(&looped(stmts), &HashMap::new()).map(|e| e.compiled.loop_budget);
        assert_eq!(budget(10).unwrap(), wgsl::LOOP_BUDGET);
        let (b160, b480) = (budget(160).unwrap(), budget(480).unwrap());
        assert!(
            b160 < wgsl::LOOP_BUDGET && b480 < b160 / 2,
            "{} {}",
            b160,
            b480
        );
        let cost = |stmts| wgsl::work::cost(&crate::js::parse(&looped(stmts)).unwrap());
        for n in [10, 160, 480] {
            let c = cost(n);
            let b = budget(n).unwrap() as u64;
            assert!(
                c.once + b * c.per_iteration <= wgsl::work::MAX_WORK,
                "{}: {:?} x {}",
                n,
                c,
                b
            );
        }
        // A body too long for even a few turns is refused.
        // (A loop calling functions that call each other twice over, 2^17 calls a turn.)
        let mut heavy = String::from("// @count 64\nfunction f0(x) { return Math.sin(x); }\n");
        for k in 1..=17 {
            heavy += &format!("function f{k}(x) {{ return f{j}(x) + f{j}(x + 1); }}\n", k = k, j = k - 1);
        }
        heavy += "let s = 0;\nfor (let k = 0; k < 100; k++) { s += f17(s); }\ntarget.set(s, 0, 0);\n";
        assert!(load(&heavy, &HashMap::new()).unwrap_err().0.contains("too long"));
        // Functions calling each other twice over: 2^30 calls without a single loop.
        let mut chain = String::from("// @count 64\nfunction f0(x) { return Math.sin(x); }\n");
        for k in 1..=30 {
            chain += &format!(
                "function f{k}(x) {{ return f{j}(x) + f{j}(x + 1); }}\n",
                k = k,
                j = k - 1
            );
        }
        chain += "target.set(f30(i), 0, 0);\n";
        assert!(
            load(&chain, &HashMap::new())
                .unwrap_err()
                .0
                .contains("too much work")
        );
        // Loops inside functions called from loops count too.
        let nested = "// @count 64\nfunction g(x) { let s = 0; for (let k = 0; k < 9; k++) { s += Math.sin(x + k); } return s; }\nlet t = 0;\nfor (let j = 0; j < 9; j++) { t += g(j); }\ntarget.set(t, 0, 0);\n";
        let c = wgsl::work::cost(&crate::js::parse(nested).unwrap());
        assert!(
            c.per_iteration > 0
                && load(nested, &HashMap::new()).unwrap().compiled.loop_budget == wgsl::LOOP_BUDGET
        );
    }

    #[test]
    fn code_that_hides_its_cost_or_grows_when_translated_is_handled() {
        // Calls through aliases (const g = f;) cost what f costs: ten calls a level,
        // twelve levels, refused as the same code without aliases is.
        let mut code = String::from("// @count 4\nconst a0 = x => x * 2 + 1;\n");
        for k in 1..12 {
            let calls = vec![format!("a{}(x)", k - 1); 10].join(" + ");
            code += &format!("const f{k} = x => {calls};\nconst a{k} = f{k};\n");
        }
        code += "target.set(a11(i), 0, 0);\n";
        let err = load(&code, &HashMap::new()).unwrap_err().to_string();
        assert!(err.contains("too much work"), "{err}");
        // A name declared twice counts as the costlier of the two.
        let shadow = format!(
            "// @count 4\nconst g = x => {{ {} return x; }};\nconst f = x => x;\n{{ const f = g; target.set(f(i), 0, 0); }}\n",
            "x = x * 1.0001 + 1.0; ".repeat(9000)
        );
        assert!(load(&shadow, &HashMap::new()).is_err());
        // Chains that once doubled the shader at every level: quick, and small.
        let started = std::time::Instant::now();
        let ands = format!("// @count 4\nconst v = {}i;\ntarget.set(v, 0, 0);\n", "i && ".repeat(40));
        load(&ands, &HashMap::new()).unwrap();
        let pows = format!("// @count 4\nconst v = {}i{};\ntarget.set(v, 0, 0);\n", "Math.pow(".repeat(15), ", 4)".repeat(15));
        load(&pows, &HashMap::new()).unwrap();
        let conds = format!("// @count 4\nconst v = {}1{};\ntarget.set(v, 0, 0);\n", "(i > 1 ? i : ".repeat(28), ")".repeat(28));
        load(&conds, &HashMap::new()).unwrap();
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
        // Parameters by the thousand.
        let params = format!("// @count 4\nconst f = ({}) => 1;\ntarget.set(f(), 0, 0);\n", (0..40).map(|k| format!("p{k}")).collect::<Vec<_>>().join(", "));
        assert!(load(&params, &HashMap::new()).unwrap_err().to_string().contains("32 parameters"));
    }

    #[test]
    fn deeply_nested_code_is_an_error_not_a_crash() {
        // Kilobytes of brackets once overflowed the parser's stack (a crash at every
        // start for a formation in the theme). Within the limit, the parser, translator
        // and naga all cope, on a test thread's small stack.
        let ok_depth = crate::js::MAX_DEPTH / 3 - 10;
        let deep = format!(
            "// @count 4\nconst s = {}i{};\ntarget.set(s, 0, 0);\n",
            "(i + ".repeat(ok_depth),
            ")".repeat(ok_depth)
        );
        load(&deep, &HashMap::new()).unwrap();
        let blocks = format!(
            "// @count 4\n{}target.set(i, 0, 0);{}\n",
            "if (i > 0) { ".repeat(ok_depth / 2),
            " }".repeat(ok_depth / 2)
        );
        load(&blocks, &HashMap::new()).unwrap();
        // A long chain of plain operators within the limit is fine too.
        let chain = format!(
            "// @count 4\nconst s = i{};\ntarget.set(s, 0, 0);\n",
            " + i".repeat(crate::js::MAX_DEPTH - 20)
        );
        load(&chain, &HashMap::new()).unwrap();
        for bad in [
            format!(
                "// @count 4\nconst s = {}1{};\ntarget.set(s, 0, 0);\n",
                "(".repeat(20_000),
                ")".repeat(20_000)
            ),
            format!(
                "// @count 4\nconst s = {}i;\ntarget.set(s, 0, 0);\n",
                "-".repeat(20_000)
            ),
            format!(
                "// @count 4\nconst s = {}i;\ntarget.set(s, 0, 0);\n",
                "!".repeat(20_000)
            ),
            format!(
                "// @count 4\n{}{}\ntarget.set(i, 0, 0);\n",
                "{".repeat(20_000),
                "}".repeat(20_000)
            ),
            format!(
                "// @count 4\nconst s = {}0{};\ntarget.set(s, 0, 0);\n",
                "i ? 1 : ".repeat(20_000),
                ""
            ),
            format!(
                "// @count 4\nconst s = {}1{};\ntarget.set(s, 0, 0);\n",
                "Math.sin(".repeat(20_000),
                ")".repeat(20_000)
            ),
            format!(
                "// @count 4\nconst s = {}1{};\ntarget.set(s, 0, 0);\n",
                "[".repeat(20_000),
                "]".repeat(20_000)
            ),
            // Long chains build trees as deep as they are long.
            format!(
                "// @count 4\nconst s = i{};\ntarget.set(s, 0, 0);\n",
                " + i".repeat(20_000)
            ),
            format!(
                "// @count 4\nconst s = 2{};\ntarget.set(s, 0, 0);\n",
                " ** 1".repeat(20_000)
            ),
            format!(
                "// @count 4\nconst a = [1];\nconst s = a{};\ntarget.set(s, 0, 0);\n",
                "[0]".repeat(20_000)
            ),
            format!(
                "// @count 4\nconst s = Math{};\ntarget.set(0, 0, 0);\n",
                ".x".repeat(20_000)
            ),
            format!(
                "// @count 4\nconst f = () => 1;\nconst s = f{};\ntarget.set(0, 0, 0);\n",
                "()".repeat(20_000)
            ),
        ] {
            assert!(
                load(&bad, &HashMap::new()).unwrap_err().0.contains("deep"),
                "{}",
                &bad[..60]
            );
        }
    }

    #[test]
    fn theme_files_that_arent_files_are_refused() {
        // A theme (a git repository) can carry symlinks: a formation or frames file that
        // is really a pipe or a device must be an error, not a hung or exhausted daemon.
        let dir = TempDir::new("special");
        let f = dir.0.join("7-pic.formation.js");
        std::fs::write(&f, IMAGE).unwrap();
        let fifo = dir.0.join("pic.frames.png");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            check_file(&f, &HashMap::new())
                .unwrap_err()
                .0
                .contains("isn't a file")
        );
        assert!(
            load_file(&f, &HashMap::new())
                .unwrap_err()
                .0
                .contains("isn't a file")
        );
        let dev = dir.0.join("8-zero.formation.js");
        std::os::unix::fs::symlink("/dev/zero", &dev).unwrap();
        assert!(
            check_file(&dev, &HashMap::new())
                .unwrap_err()
                .0
                .contains("is a link")
        );
        // A link to a real file outside the theme is refused too, never read.
        let outside = dir.0.join("outside.txt");
        std::fs::write(&outside, "CANARY").unwrap();
        let link = dir.0.join("9-link.formation.js");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let e = load_file(&link, &HashMap::new()).unwrap_err().0;
        assert!(e.contains("is a link") && !e.contains("CANARY"), "{}", e);
        // So is a file in a live/ folder that is itself a link.
        let real = dir.0.join("elsewhere");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("1-a.formation.js"), "CANARY").unwrap();
        std::os::unix::fs::symlink(&real, dir.0.join("live")).unwrap();
        let e = read_theme_code(&dir.0.join("live/1-a.formation.js")).unwrap_err().to_string();
        assert!(e.contains("is a link"), "{}", e);
        // Too big is refused after reading at most one byte past the limit.
        let big = dir.0.join("big");
        std::fs::write(&big, vec![b'a'; 11]).unwrap();
        assert_eq!(read_capped(&big, 11).unwrap().len(), 11);
        assert!(
            read_capped(&big, 10)
                .unwrap_err()
                .to_string()
                .contains("over")
        );
    }

    #[test]
    fn image_formations_load_their_frames_from_beside_them() {
        let dir = TempDir::new("frames");
        let f = dir.0.join("7-pic.formation.js");
        std::fs::write(&f, IMAGE).unwrap();
        // No frames file yet: it can't be drawn, and says why.
        assert!(
            load_file(&f, &HashMap::new())
                .unwrap_err()
                .0
                .contains("pic.frames.png")
        );
        assert!(check_file(&f, &HashMap::new()).is_err());
        let s = small_sheet();
        std::fs::write(dir.0.join("pic.frames.png"), sheet::write(&s).unwrap()).unwrap();
        let ex = load_file(&f, &HashMap::new()).unwrap();
        assert_eq!(ex.sheet.as_deref(), Some(&s));
        assert!(check_file(&f, &HashMap::new()).is_ok());
        // A damaged frames file is refused by both.
        std::fs::write(dir.0.join("pic.frames.png"), b"\x89PNG\r\n\x1a\nnope").unwrap();
        assert!(load_file(&f, &HashMap::new()).is_err());
        assert!(check_file(&f, &HashMap::new()).is_err());
        // An ordinary formation needs nothing beside it.
        let g = dir.0.join("0-plain.formation.js");
        std::fs::write(&g, "// @count 4\ntarget.set(i, 0, 0);\n").unwrap();
        assert!(load_file(&g, &HashMap::new()).unwrap().sheet.is_none());
    }

    /// An image formation's translated code, with the frames helpers, is valid WGSL (for
    /// machines without a GPU to run the renderer's test).
    #[test]
    fn names_are_cleaned_fitted_and_slugged() {
        assert_eq!(
            clean_name("  Sun\nconst x = 1;\t\u{7}set  "),
            "Sun const x = 1; set"
        );
        assert_eq!(clean_name("\n\r\t"), "");
        assert!(is_formation_file("8-star-tunnel.formation.js") && is_formation_file("My_Thing-2.formation.js"));
        for bad in [".hidden.formation.js", ".formation.js", "8-x]\n[9-star-tunnel]\nenabled = false\n[8-x.formation.js", "a b.formation.js", "a.b.formation.js", "notes.txt"] {
            assert!(!is_formation_file(bad), "{:?}", bad);
        }
        assert_eq!(clean_name("evil\u{202e}gnp.js\u{2066}x"), "evil gnp.js x");
        assert_eq!(
            fit_name("Screenshot 2026 11 30 04 18 56 Firefox"),
            "Screenshot 2026 11"
        );
        assert_eq!(
            fit_name("Abcdefghijklmnopqrstuvwxyz"),
            "Abcdefghijklmnopqrst"
        );
        assert_eq!(fit_name("Breathing Lattice"), "Breathing Lattice");
        assert!(fit_name(&"é".repeat(30)).chars().count() == NAME_MAX);
        assert_eq!(slug("Sunset, 2!"), "sunset-2");
        assert_eq!(slug("../../etc/passwd"), "etc-passwd");
        assert_eq!(slug("a\"b'c`d$(e)"), "a-b-c-d-e");
        assert_eq!(slug(".hidden"), "hidden");
        assert_eq!(slug("日本"), "");
    }

    #[test]
    fn header_numbers_are_finite() {
        let text = "// @name N\n// @distance nan\n// @height inf\n// @vignette -inf 1\n// @bloom NaN 2\n// @count 4\ntarget.set(i, 0, 0);\n";
        let (h, _) = native_header(text).unwrap();
        assert_eq!((h.distance, h.height), (None, None));
        assert!(
            h.vignette
                .is_none_or(|(a, b)| a.is_finite() && b.is_finite()),
            "{:?}",
            h.vignette
        );
        assert!(h.bloom.is_none_or(|b| b.strength.is_finite()
            && b.radius.is_finite()
            && b.threshold.is_finite()));
    }

    #[test]
    fn a_copy_is_named_after_its_original() {
        let free = |_: &str| false;
        assert_eq!(copy_name("Star Tunnel", free), "Star Tunnel_1");
        assert_eq!(
            copy_name("Star Tunnel_1", free),
            "Star Tunnel_2",
            "not Star Tunnel_1_1"
        );
        assert_eq!(copy_name("Star Tunnel_9", free), "Star Tunnel_10");
        // Twenty characters: the first eighteen, then the number.
        let twenty = "Abcdefghijklmnopqrst";
        assert_eq!(copy_name(twenty, free), "Abcdefghijklmnopqr_1");
        // Eighteen and "_1" already: the next number in the same place.
        assert_eq!(
            copy_name("Abcdefghijklmnopqr_1", free),
            "Abcdefghijklmnopqr_2"
        );
        // Nineteen: still cut to fit.
        assert_eq!(
            copy_name("Abcdefghijklmnopqrs", free),
            "Abcdefghijklmnopqr_1"
        );
        // Ten and on take a character more.
        assert_eq!(
            copy_name("Abcdefghijklmnopqr_9", free),
            "Abcdefghijklmnopq_10"
        );
        // No space left dangling before the number.
        assert_eq!(
            copy_name("Abcdefghijklmnopq rst", free),
            "Abcdefghijklmnopq_1"
        );
        // Counts on past names in use.
        let taken = |n: &str| n == "Halo_1" || n == "Halo_2";
        assert_eq!(copy_name("Halo", taken), "Halo_3");
        assert_eq!(copy_name("Halo_1", taken), "Halo_3");
        for n in ["Star Tunnel", twenty, "Abcdefghijklmnopq_99"] {
            assert!(copy_name(n, free).chars().count() <= NAME_MAX, "{n}");
        }
        assert_eq!(name_from_stem("0-ocean-grid"), "Ocean Grid");
        assert_eq!(name_from_stem("star_tunnel"), "Star Tunnel");
    }

    #[test]
    fn small_image_formations_stay_whole() {
        let mut ex = load(IMAGE, &HashMap::new()).unwrap();
        ex.count = 32 * 32;
        assert_eq!(ex.thinned_count(0.25), 1024);
        ex.count = 64 * 64 * 4;
        assert_eq!(
            ex.thinned_count(0.25),
            64 * 64 * 4,
            "a 64 x 64 picture in four layers"
        );
        ex.count = 160 * 90 * 3;
        assert_eq!(ex.thinned_count(0.25), 10800);
        let mut plain = load("// @count 1000\ntarget.set(i, 0, 0);\n", &HashMap::new()).unwrap();
        assert_eq!(plain.thinned_count(0.25), 250);
        plain.count = 1;
        assert_eq!(plain.thinned_count(0.02), 1);
    }

    #[test]
    fn image_formations_compile() {
        let ex = load(IMAGE, &HashMap::new()).unwrap();
        let src = format!(
            "{}\n{}\n{}\n@compute @workgroup_size(64) fn main() {{ formation(); }}",
            wgsl::PRELUDE,
            wgsl::FRAMES,
            ex.compiled.wgsl
        );
        let module = naga::front::wgsl::parse_str(&src)
            .unwrap_or_else(|e| panic!("{}\n{}", e.emit_to_string(&src), ex.compiled.wgsl));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap();
    }

    /// Every one of Omasim's formations translates, and the result is valid WGSL.
    #[test]
    fn theme_formations_compile() {
        let exports = theme_exports();
        for (name, html) in exports {
            let ex = load(&html, &HashMap::new()).unwrap_or_else(|e| panic!("{}: {}", name, e));
            let src = format!(
                "{}\n{}\n@compute @workgroup_size(64) fn main() {{ formation(); }}",
                wgsl::PRELUDE,
                ex.compiled.wgsl
            );
            let module = naga::front::wgsl::parse_str(&src).unwrap_or_else(|e| {
                panic!("{}: {}\n{}", name, e.emit_to_string(&src), ex.compiled.wgsl)
            });
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap_or_else(|e| panic!("{}: {:?}\n{}", name, e, ex.compiled.wgsl));
            eprintln!(
                "{}: ok ({} lines of WGSL, bloom {:?}, trails {:?}, vignette {:?})",
                name,
                ex.compiled.wgsl.lines().count(),
                ex.bloom,
                ex.trails,
                ex.vignette
            );
        }
    }

    #[test]
    fn header_effects_apply() {
        let (_, html) = theme_exports()
            .into_iter()
            .find(|(n, _)| n.starts_with("star-tunnel"))
            .unwrap();
        let ex = load(&html, &HashMap::new()).unwrap();
        assert_eq!(ex.bloom.unwrap().strength, 1.0);
        assert_eq!(ex.bloom.unwrap().threshold, 0.1);
        assert_eq!(ex.trails, Some(0.75));
    }

    #[test]
    fn loops_spend_the_budget() {
        let text = "// @name Runaway\nlet x = 0;\nwhile (true) { x += 1; }\nfor (let k = 0; ; k++) { for (;;) { x += 0.5; } }\ntarget.set(x, 0, 0);\n";
        let ex = load(text, &HashMap::new()).unwrap();
        let w = &ex.compiled.wgsl;
        assert_eq!(
            w.matches("js_budget == 0u").count(),
            3,
            "every loop checks the budget:\n{}",
            w
        );
        assert!(wgsl::PRELUDE.contains("var<private> js_budget"));
    }

    #[test]
    fn native_formation() {
        let text = "// @name Test Ring\n// @count 3000\n// @physics glide\n// @spin 0.5\n// @bloom 1.2 0.3\n// @trails 0.8\n// @background #101020\n// @distance 90\n// @param radius 30\n\nconst r = param(\"radius\", 20);\nconst a = i / count * Math.PI * 2 + time;\ntarget.set(Math.cos(a) * r, 0, Math.sin(a) * r);\ncolor.setHSL(0.6, 0.8, 0.5);\n";
        let (h, _) = native_header(text).unwrap();
        assert_eq!(
            (h.count, h.physics.as_str(), h.distance),
            (3000, "glide", Some(90.0))
        );
        let ex = load(text, &HashMap::new()).unwrap();
        assert_eq!(ex.count, 3000);
        assert_eq!(ex.physics, Physics::Glide);
        assert!(ex.spins);
        assert_eq!(ex.spin_rate, 0.5);
        let b = ex.bloom.unwrap();
        assert_eq!((b.strength, b.radius, b.threshold), (1.2, 0.3, 0.2));
        assert_eq!(ex.trails, Some(0.8));
        assert!(ex.compiled.wgsl.contains("30"), "the radius param is used");
        // Not native: HTML pages, module exports, bare code.
        assert!(native_header("<html>").is_none());
        assert!(native_header("const a = 1;\ntarget.set(a, 0, 0);").is_none());
        // Defaults: spin off, bloom on.
        let ex = load("// @name Bare\ntarget.set(i, 0, 0);\n", &HashMap::new()).unwrap();
        assert!(!ex.spins);
        assert!(ex.bloom.is_some());
    }

    #[test]
    fn casberry_names_need_compat() {
        let none = HashMap::new();
        // Omasim's own: param() and size(); Casberry's names are refused with a pointer.
        let ok = load(
            "// @name A\nconst r = param(\"r\", 5);\nsize(0.5);\ntarget.set(r, 0, 0);\n",
            &none,
        )
        .unwrap();
        assert!(ok.compiled.sets_scale);
        for code in [
            "const r = addControl(\"r\", \"R\", 0, 9, 5);\ntarget.set(r, 0, 0);",
            "scales[i] = 0.5;",
            "if (i === 0) setEffects({ glowIntensity: 1 });",
        ] {
            let Err(Unsupported(e)) = load(&format!("// @name A\n{}\n", code), &none) else {
                panic!("{} loaded", code)
            };
            assert!(
                e.contains("particles.casberry.in's") && e.contains("@compat casberry"),
                "{}",
                e
            );
            assert!(
                load(
                    &format!("// @name A\n// @compat casberry\n{}\n", code),
                    &none
                )
                .is_ok(),
                "{}",
                code
            );
        }
    }

    #[test]
    fn defaults_omasim_or_compat() {
        let none = HashMap::new();
        // Omasim's own defaults, and the site's for an import (wherever @compat sits).
        let own = load("// @name A\n// @spin\ntarget.set(i, 0, 0);\n", &none).unwrap();
        assert_eq!(
            (
                own.count,
                own.physics,
                own.stiffness,
                own.damping,
                own.spin_rate
            ),
            (15000, Physics::Elastic, 3.0, 0.12, 1.0)
        );
        assert_eq!(own.bloom, Some(OMASIM_BLOOM));
        let imp = load(
            "// @name A\n// @spin\n// @bloom 1.2\n// @compat casberry\ntarget.set(i, 0, 0);\n",
            &none,
        )
        .unwrap();
        assert_eq!(
            (imp.count, imp.stiffness, imp.damping, imp.spin_rate),
            (20000, 2.0, 0.08, 2.0)
        );
        assert_eq!(
            imp.bloom.map(|b| (b.strength, b.radius, b.threshold)),
            Some((1.2, 0.4, 0.15))
        );
        assert!(
            load(
                "// @name A\n// @physics flocking\ntarget.set(i, 0, 0);\n",
                &none
            )
            .is_err()
        );
        assert_eq!(
            load(
                "// @name A\n// @compat casberry\n// @physics flocking\ntarget.set(i, 0, 0);\n",
                &none
            )
            .unwrap()
            .physics,
            Physics::Jostle
        );
    }

    #[test]
    fn module_export() {
        // A cut-down "Three.js" module export: the template's constants and passes written
        // with this., the formation code between INJECTED CODE and UPDATE.
        let module = r#"import * as THREE from 'three';
export class ParticlesSwarm {
    constructor(container, count = 5000) {
        this.count = count;
        this.speedMult = 0.5;
        const PHYSICS_MODE = 'spring';
        const STIFFNESS = 3;
        const DAMPING = 0.1;
        const NOISE_STRENGTH = 0;
        this.bloomPass = new UnrealBloomPass(new THREE.Vector2(1, 1), 1.5, 0.4, 0.85);
        this.bloomPass.strength = 0.7; this.bloomPass.radius = 0.2; this.bloomPass.threshold = 0.3;
        this.geometry = new THREE.TetrahedronGeometry(0.25).clone();
    }
    animate() {
        const setInfo = () => {};
        for(let i=0; i<this.count; i++) {
            let target = this.target;
            let color = this.pColor;
            // INJECTED CODE
            const a = i / count * 6.2831853 + time;
            target.set(Math.cos(a) * 40, 0, Math.sin(a) * 40);
            color.setHSL(0.6, 0.8, 0.5);
            if (i === 0) { setInfo("Ring", "x"); }
            // UPDATE
            this.targets[i].copy(this.target);
        }
    }
}
"#;
        let page = from_module(module).expect("recognised as a module export");
        let ex = load(&page, &HashMap::new()).unwrap();
        assert_eq!(ex.count, 5000);
        assert_eq!(ex.speed, 0.5);
        assert_eq!(ex.stiffness, 3.0);
        let b = ex.bloom.expect("bloom");
        assert_eq!((b.strength, b.radius, b.threshold), (0.7, 0.2, 0.3));
        assert!(from_module("<html>// USER CODE INJECTION START</html>").is_none());
    }
}

