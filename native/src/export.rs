//! Reads formations: Omasim's own `.formation.js` files (a `// @key` header, then the
//! code), and, for the user's own use, particles.casberry.in exports (the Three.js HTML
//! page or module), whose formation code and settings Omasim maps onto its own renderer.

use crate::js;
use crate::wgsl::{self, Compiled, Value};
use std::collections::HashMap;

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
    pub count: u32,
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
            v.parse::<f64>().ok()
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
    /// param() values, by id.
    pub params: Vec<(String, f64)>,
    /// `@compat casberry`: the code uses particles.casberry.in's names (an import).
    pub compat: bool,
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
            params: vec![],
            compat: false,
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
        let (key, value) = kv
            .split_once(char::is_whitespace)
            .map(|(k, v)| (k, v.trim()))
            .unwrap_or((kv, ""));
        let nums: Vec<f64> = value
            .split_whitespace()
            .filter_map(|n| n.parse().ok())
            .collect();
        let off = value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("none");
        seen = true;
        match key.to_ascii_lowercase().as_str() {
            "name" => h.name = Some(value.to_string()),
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
            "distance" => h.distance = nums.first().copied(),
            "height" => h.height = nums.first().copied(),
            "compat" => h.compat = value.eq_ignore_ascii_case("casberry"),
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
pub fn is_formation_file(name: &str) -> bool {
    !name.starts_with('.') && (name.ends_with(NATIVE_EXT) || name.ends_with(".html"))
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
    let stmts = js::parse(&with_consts(code, consts))
        .map_err(|e| Unsupported(format!("formation code: {}", e)))?;
    let params: HashMap<String, f64> = h.params.iter().cloned().collect();
    let names = HashMap::from([("COUNT".to_string(), h.count as f64)]);
    let compiled = wgsl::compile(&stmts, &params, &names, h.compat)
        .map_err(|e| Unsupported(format!("formation code: {}", e)))?;
    with_overrides(Export {
        count: h.count,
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
    })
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
    let stmts = js::parse(&with_consts(code, consts))
        .map_err(|e| Unsupported(format!("formation code: {}", e)))?;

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
    if let Some(at) = setup.find("\"bgColor\": { value: new THREE.Color('") {
        let rest = &setup[at + 38..];
        if let Some(c) = rest.find('\'').and_then(|e| hex_color(&rest[..e])) {
            bg = c;
        }
    }

    let stiffness = const_num(html, "STIFFNESS").unwrap_or(2.0);
    let damping = const_num(html, "DAMPING").unwrap_or(0.08);
    let noise = const_num(html, "NOISE_STRENGTH").unwrap_or(0.0);
    with_overrides(Export {
        count,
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
    })
}

#[cfg(test)]
mod tests {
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
