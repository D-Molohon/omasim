//! `omasim image`: a picture or GIF made into a formation. The picture is shrunk to a
//! grid of dots (`sheet::build`), and a formation is written that lays the dots out as
//! the picture and turns it slowly, like the Omarchy formation, with each dot coloured by
//! its pixel in the frame showing. The picture is a few layers deep (copies one behind
//! another, the back ones a little darker), so it has thickness as it turns.

use crate::{picture, sheet};

/// What `omasim image` hands the daemon: a formation and its frames file.
pub struct Prepared {
    pub formation: String,
    pub frames: Vec<u8>,
    /// Said to the user: the GIF was long enough that it needed fewer dots.
    pub note: Option<String>,
}

/// The name the frames file has beside the formation the daemon is given (it renames it
/// after the formation when it adds it to the theme).
pub const FRAMES_FILE: &str = "image.frames.png";

/// Layers deep, unless asked otherwise, and the most.
pub const DEFAULT_LAYERS: u32 = 4;
pub const MAX_LAYERS: u32 = 4;
/// Live: the resolution drawn, as a percentage of the usual dots' width
/// and height (25% is a sixteenth of the dots, chunky; 200% four times as many, sharp but
/// heavier). The frames hold up to 200%, so it can change while the picture shows.
pub const MIN_RESOLUTION: u32 = 25;
pub const MAX_RESOLUTION: u32 = 200;
/// Live: how much the dots shake, 0 (still) to 10.
pub const MAX_JITTER: f64 = 10.0;

/// How a picture becomes a formation.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Dots in the picture at 100% resolution.
    pub dots: u32,
    pub layers: u32,
    /// Percent, MIN_RESOLUTION to MAX_RESOLUTION: the resolution it starts at (the frames
    /// hold up to MAX_RESOLUTION either way).
    pub density: u32,
    pub jitter: f64,
    /// Past the usual length for an animation (`--force`).
    pub force: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { dots: sheet::DEFAULT_DOTS, layers: DEFAULT_LAYERS, density: 100, jitter: 0.0, force: false }
    }
}

impl Options {
    /// The dots asked for: `dots` scaled by the resolution each way.
    pub fn total_dots(&self) -> u32 {
        let r = self.density.clamp(MIN_RESOLUTION, MAX_RESOLUTION) as f64 / 100.0;
        ((self.dots as f64 * r * r).round() as u32).clamp(1, sheet::MAX_DOTS)
    }

    /// The dots the frames hold: enough for the most resolution.
    pub fn stored_dots(&self) -> u32 {
        Options { density: MAX_RESOLUTION, ..*self }.total_dots()
    }

    /// The resolution a `w` x `h` grid of frames holds, in percent of `dots` (less for a
    /// picture smaller than that, or an animation cut down to fit the GPU's memory).
    pub fn full_resolution(&self, w: u32, h: u32) -> f64 {
        let r = 100.0 * (w as f64 * h as f64 / self.dots.max(1) as f64).sqrt();
        // A grid of whole dots comes out a little under what was asked (199.8%).
        let most = MAX_RESOLUTION as f64;
        if r >= most * 0.99 { most } else { (r * 10.0).round() / 10.0 }
    }
}

pub fn prepare(bytes: &[u8], name: &str, opts: &Options) -> Result<Prepared, String> {
    let limits = if opts.force { &picture::FORCED } else { &picture::LIMITS };
    let b = sheet::build(bytes, opts.stored_dots(), sheet::BUDGET, limits).map_err(|e| {
        if !opts.force && (e.contains("more than") || e.contains("too long")) {
            format!("{} (--force goes past the limit, at your own peril)", e)
        } else {
            e
        }
    })?;
    let mut notes = vec![];
    let n = b.sheet.frames();
    let usual = &picture::LIMITS;
    if n > usual.max_frames || n as u64 * b.source.width as u64 * b.source.height as u64 > usual.max_work {
        notes.push(format!(
            "forced past the usual limit ({} frames): the formation is bloated, slow to load and may be unstable, at your own peril",
            usual.max_frames
        ));
    }
    let full = opts.full_resolution(b.sheet.w, b.sheet.h);
    let start = opts.density.clamp(MIN_RESOLUTION, MAX_RESOLUTION) as f64;
    if b.reduced_from.is_some() && full < start {
        notes.push(format!(
            "{} frames is a long animation, so it's drawn at {:.0}% resolution rather than {:.0}% (to fit in GPU memory)",
            n, full, start
        ));
    }
    let note = (!notes.is_empty()).then(|| notes.join("; "));
    Ok(Prepared {
        formation: template(name, FRAMES_FILE, b.sheet.w, b.sheet.h, b.source.kind, b.sheet.frames(), opts),
        frames: sheet::write(&b.sheet)?,
        note,
    })
}

/// A formation's name from an image file's: "cat_dance-2.gif" → "Cat Dance 2".
pub fn name_from_file(path: &str) -> String {
    let stem = std::path::Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let words: Vec<String> = stem
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        })
        .collect();
    if words.is_empty() { "Image".into() } else { words.join(" ") }
}

/// The formation for a `w` x `h` grid of dots. Readable and editable like any other.
pub fn template(
    name: &str,
    frames: &str,
    w: u32,
    h: u32,
    kind: picture::Kind,
    n: usize,
    opts: &Options,
) -> String {
    // One line (so it can't add code to the file), short enough for the bar widget.
    let name = crate::export::fit_name(name);
    let layers = opts.layers.clamp(1, MAX_LAYERS);
    let jitter = if opts.jitter.is_finite() { opts.jitter.clamp(0.0, MAX_JITTER) } else { 0.0 };
    let deep = if layers > 1 { format!(", {} layers deep", layers) } else { String::new() };
    let what = match kind {
        picture::Kind::Gif if n > 1 => format!("A {}-frame GIF", n),
        picture::Kind::Gif => "A GIF".to_string(),
        picture::Kind::Jpeg => "A JPEG photo".to_string(),
        picture::Kind::Webp if n > 1 => format!("A {}-frame WebP", n),
        picture::Kind::Webp => "A WebP picture".to_string(),
        picture::Kind::Svg => "An SVG drawing".to_string(),
        picture::Kind::Png if n > 1 => format!("A {}-frame animated PNG", n),
        picture::Kind::Png => "A PNG picture".to_string(),
        picture::Kind::Video => format!("A {}-frame video", n),
        k => format!("{} {} picture", if k.name().starts_with(['A', 'E', 'I', 'O', 'U']) { "An" } else { "A" }, k.name()),
    };
    // The frames hold up to 200% (four times the usual dots); `resolution` picks how
    // many are drawn, live. The description gives the usual size.
    let full = opts.full_resolution(w, h);
    // Settings to start at, when asked for: the import puts them in the theme's settings,
    // where the sliders change them.
    let mut start = String::new();
    let res = opts.density.clamp(MIN_RESOLUTION, MAX_RESOLUTION);
    if res != 100 {
        start.push_str(&format!("\n// @start-density {}", res));
    }
    if jitter > 0.0 {
        start.push_str(&format!("\n// @jitter {}", jitter));
    }
    let usual = (100.0 / full).min(1.0);
    let (uw, uh) = (((w as f64 * usual).round() as u32).max(1), ((h as f64 * usual).round() as u32).max(1));
    // About 64 units across, or 36 high for a tall picture: at the camera's distance of 50
    // that's 60% of the screen's width, and its near edge stays in view as it turns.
    let spacing = (64.0 / w as f64).min(36.0 / h as f64);
    format!(
        r#"// @name {name}
// @description {what} in {uw} x {uh} dots{deep}, turning slowly.
// @count {count}
// @resolution {full}
// @physics glide
// @spin off
// @bloom 0.5 0.6 0.1
// @distance 50
// @height 0
// @frames {frames}{start}

// Made by `omasim image`. Every pixel of a {w} x {h} copy of the picture is a dot, coloured
// by pixel() from the frames file named above (an animation's frames play in turn, at
// its own timing, through frame()). That's {full}% resolution: at a lower resolution (a
// formation setting) Omasim gives it that share of its dots each way.

function hash(n) {{
  const s = Math.sin(n * 12.9898 + 78.233) * 43758.5453;
  return s - Math.floor(s);
}}
function ease(t) {{
  const c = Math.min(Math.max(t, 0), 1);
  return c * c * (3 - 2 * c);
}}

const W = {w};             // the dots across the frames hold
const H = {h};             // and down
const spacing = {spacing:.4};  // world units between neighbouring dots, with all of them
const hold = 24;          // seconds for each turn
const turning = 1;        // 1 turns the picture; 0 holds it where it is (the panel's Turn)
const turn_clock = 0;     // the turn's own clock: turning, the time it counts from; held, where it holds (Turn sets it)
const rest = 0.4;         // the share of each turn it rests face-on, first
const layers = {layers};        // copies of the picture, one behind another: its thickness
const gap = 3;            // between layers, in dots
// The layers behind the front one have dots gap times as wide, so seen side-on they
// touch: a solid edge, as thick as the layers reach, for no more dots.
const shade = 0.35;       // how much darker the back layer is than the front

// Each layer has a share of the dots. At a lower resolution, or with fewer particles (the
// particles setting, performance mode), the whole picture still shows in every layer:
// it's sampled more coarsely, a w x h grid of bigger dots. Any dots left over aren't
// drawn.
const per = Math.floor(count / layers);
const k = Math.min(Math.sqrt(per / (W * H)), 1);
const w = Math.max(1, Math.min(W, Math.floor(W * k)));
const h = Math.max(1, Math.min(H, Math.floor(per / w)));
const sx = spacing * W / w;
const sy = spacing * H / h;
// The layer, then the row and column in it. (Each with half a dot to spare: the GPU's
// division isn't exact, and 7 / 7 can come out just under 1.)
const layer = Math.floor((i + 0.5) / per);
const j = i - layer * per;
const y = Math.floor((j + 0.5) / w);
const x = j - y * w;
// Each dot's colour is the average of four pixels across its patch of the frames, so a
// photo drawn coarsely stays smooth rather than speckled. (At full resolution all four
// are the same pixel.)
const f = frame();
const ax = Math.floor((x + 0.25) * W / w);
const bx = Math.floor((x + 0.75) * W / w);
const ay = Math.floor((y + 0.25) * H / h);
const by = Math.floor((y + 0.75) * H / h);
const c1 = pixel(ax, ay, f);
const c2 = pixel(bx, ay, f);
const c3 = pixel(ax, by, f);
const c4 = pixel(bx, by, f);
const ca = (c1[3] + c2[3] + c3[3] + c4[3]) / 4;
// Colours weighed by how opaque they are, so a cut-out's edge doesn't darken.
const cw = Math.max(c1[3] + c2[3] + c3[3] + c4[3], 0.0001);
const cr = (c1[0] * c1[3] + c2[0] * c2[3] + c3[0] * c3[3] + c4[0] * c4[3]) / cw;
const cg = (c1[1] * c1[3] + c2[1] * c2[3] + c3[1] * c3[3] + c4[1] * c4[3]) / cw;
const cb = (c1[2] * c1[3] + c2[2] * c2[3] + c3[2] * c3[3] + c4[2] * c4[3]) / cw;
const shown = j < w * h && layer < layers ? 1 : 0;

// The picture, centred, its layers spread front (layer 0) to back.
const px = (x - (w - 1) / 2) * sx * shown;
const py = ((h - 1) / 2 - y) * sy * shown;
const pz = ((layers - 1) / 2 - layer) * gap * Math.max(sx, sy) * shown;
const dim = layers > 1 ? 1 - shade * layer / (layers - 1) : 1;

// Face-on for a while (from the moment it's shown), then one slow turn, easing in and
// out, every hold seconds. (`omasim still` takes an image formation at hold seconds,
// face-on after one turn.) The turn keeps its own time: held (Turn off), it stops where
// it is while the picture's frames play on, and carries on from there when it turns again.
const turned = turning * (time - turn_clock) + (1 - turning) * turn_clock;
const phase = (((turned % hold) + hold) % hold) / hold;
const turn = ease((phase - rest) / (1 - rest)) * Math.PI * 2;
target.set(px * Math.cos(turn) + pz * Math.sin(turn), py, pz * Math.cos(turn) - px * Math.sin(turn));

// Each dot is its pixels: the colour, and clear where the picture is (a cut-out GIF keeps
// its shape). A dot is 0.3 x size across, so neighbours just touch. (Omasim doesn't
// enlarge an image formation's dots itself when there are fewer: this does.)
color.setRGB(cr * dim, cg * dim, cb * dim);
size(ca * shown * Math.max(sx, sy) / 0.3 * (layer > 0 ? gap : 1));
"#,
        count = w * h * layers,
    )
}

/// The lines that turn a picture, in each form a picture has been made with: the first
/// (always turning), then with `turning` (Turn), and now with its own clock as well.
const PHASE: &str = "const phase = (time % hold) / hold;\n";
const TURN_FIRST: &str = "const turn = ease((phase - rest) / (1 - rest)) * Math.PI * 2;";
const TURN_SWITCH: &str = "const turn = turning * ease((phase - rest) / (1 - rest)) * Math.PI * 2;";
const TURN_CLOCK: &str = "const turned = turning * (time - turn_clock) + (1 - turning) * turn_clock;\nconst phase = (((turned % hold) + hold) % hold) / hold;\nconst turn = ease((phase - rest) / (1 - rest)) * Math.PI * 2;";

/// A picture formation made in an earlier form, given today's turn: `turning` (the panel's
/// Turn, 0 holds it) and `turn_clock`, its own clock, so a held picture stops where it is
/// and turns on from there. Only the code read is changed; the file stays as it was.
/// Anything else comes back as is.
pub fn upgrade(code: &str) -> std::borrow::Cow<'_, str> {
    if !code.contains("Made by `omasim image`") || code.contains("const turn_clock = ") {
        return code.into();
    }
    let (old, decl) = if code.contains("const turning = ") {
        (format!("{}{}", PHASE, TURN_SWITCH), "const turn_clock = 0;\n")
    } else {
        (format!("{}{}", PHASE, TURN_FIRST), "const turning = 1;\nconst turn_clock = 0;\n")
    };
    if code.matches(old.as_str()).count() != 1 {
        return code.into();
    }
    code.replacen(&old, &format!("{}{}", decl, TURN_CLOCK), 1).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_can_stop_turning_old_or_new() {
        let new = template("t", FRAMES_FILE, 100, 50, picture::Kind::Png, 1, &Options::default());
        assert!(new.contains("const turning = 1;"));
        assert_eq!(upgrade(&new), new.as_str(), "new pictures need nothing");
        // Ones made in the earlier forms get today's turn when they load, and only once.
        let switch = new
            .replace("const turn_clock = 0;     // the turn's own clock: turning, the time it counts from; held, where it holds (Turn sets it)\n", "")
            .replace(TURN_CLOCK, &format!("{}{}", PHASE, TURN_SWITCH));
        assert!(!switch.contains("turn_clock") && switch.contains(TURN_SWITCH));
        let old = switch.replace("const turning = 1;        // 1 turns the picture; 0 holds it where it is (the panel's Turn)\n", "")
            .replace(TURN_SWITCH, TURN_FIRST);
        assert!(!old.contains("const turning") && !old.contains("turning * "));
        // Held at a moment of its turn, a picture is the same whenever it's drawn.
        let at = |code: &str, consts: &[(&str, f64)]| {
            let consts = consts.iter().map(|(k, v)| (k.to_string(), *v)).collect();
            crate::export::load(code, &consts).map(|e| e.compiled.wgsl).ok()
        };
        for code in [&new, &switch, &old] {
            let up = upgrade(code);
            assert!(up.contains(TURN_CLOCK), "today's turn");
            assert_eq!(upgrade(&up), up);
            assert_ne!(at(code, &[("turning", 0.0), ("turn_clock", 5.0)]), at(code, &[("turning", 0.0), ("turn_clock", 15.0)]), "held where the clock says");
        }
        // Through the loader, as the daemon reads a picture: the switch reaches the shader.
        let shader = |code: &str, turning: f64| {
            let consts = [("turning".to_string(), turning)].into_iter().collect();
            crate::export::load(code, &consts).map(|e| e.compiled.wgsl).ok()
        };
        for code in [&new, &old] {
            let (on, off) = (shader(code, 1.0), shader(code, 0.0));
            assert!(on.is_some() && on != off, "Turn changes the picture's shader");
        }

        // Both load, and const.turning = 0 reaches either.
        let off = std::collections::HashMap::from([("turning".to_string(), 0.0)]);
        for code in [new.as_str(), old.as_str()] {
            assert!(crate::export::load(code, &off).is_ok());
        }
        assert_eq!(upgrade(TURN_FIRST), TURN_FIRST, "not a picture: untouched");
    }

    #[test]
    fn resolution_scales_the_dots_each_way() {
        let at = |r| Options { density: r, ..Default::default() }.total_dots();
        assert_eq!(at(100), sheet::DEFAULT_DOTS);
        assert_eq!(at(25), sheet::DEFAULT_DOTS / 16);
        assert_eq!(at(200), sheet::DEFAULT_DOTS * 4);
        assert_eq!(at(10), at(25), "clamped");
        assert_eq!(Options { dots: sheet::MAX_DOTS, density: 200, ..Default::default() }.total_dots(), sheet::MAX_DOTS);
    }

    #[test]
    fn resolution_is_live() {
        // A 400 x 300 picture holds 200% (80,000 dots a layer); it loads at 100%, and the
        // resolution setting (what the slider sets) changes the dots drawn.
        let mut png = vec![];
        {
            let mut e = png::Encoder::new(&mut png, 400, 300);
            e.set_color(png::ColorType::Rgba);
            e.write_header().unwrap().write_image_data(&vec![200u8; 400 * 300 * 4]).unwrap();
        }
        let p = prepare(&png, "x", &Options::default()).unwrap();
        assert!(p.formation.contains("\n// @resolution 200\n"), "{}", &p.formation[..400]);
        assert!(!p.formation.contains("@start-density") && !p.formation.contains("@jitter"));
        assert!(p.formation.contains("in 163 x 123 dots,"), "the usual size is described");
        let ex = crate::export::load(&p.formation, &Default::default()).unwrap();
        let stored = ex.file_count;
        let near = |a: u32, b: u32| a.abs_diff(b) <= 1;
        assert!(near(ex.count, stored / 4), "loads at 100%");
        assert!(near(ex.at_resolution(50.0), stored / 16));
        assert_eq!(ex.at_resolution(200.0), stored);
        assert_eq!(ex.at_resolution(10.0), ex.at_resolution(25.0), "clamped to 25%");
        assert_eq!(ex.full, Some(200.0));
        // Starting settings go in the header, for the import to put in the theme.
        let q = prepare(&png, "x", &Options { density: 150, jitter: 4.5, ..Default::default() }).unwrap();
        assert!(q.formation.contains("\n// @start-density 150\n// @jitter 4.5\n"), "{}", &q.formation[..500]);
        // A small picture holds less than 200%: all of it shows from there up.
        let tiny = template("t", FRAMES_FILE, 100, 50, picture::Kind::Png, 1, &Options::default());
        assert!(tiny.contains("\n// @resolution 50\n"));
        let ex = crate::export::load(&tiny, &Default::default()).unwrap();
        assert_eq!(ex.count, 100 * 50 * 4);
        // Any other formation: its own count is 100%, up to four times as many at 200%.
        let base = crate::export::load("// @name B\n// @count 1000\ntarget.set(i, 0, 0);\n", &Default::default()).unwrap();
        assert_eq!((base.count, base.at_resolution(200.0), base.at_resolution(50.0), base.full), (1000, 4000, 250, None));
    }

    #[test]
    fn force_goes_past_the_frame_limit_with_a_warning() {
        // A 1x1 GIF one frame past the usual limit: refused, with the way past it named;
        // forced, made, with the warning.
        let n = picture::LIMITS.max_frames + 1;
        let mut out = vec![];
        {
            let pal = [255, 0, 0, 0, 0, 255];
            let mut enc = gif::Encoder::new(&mut out, 1, 1, &pal).unwrap();
            for i in 0..n {
                let mut f = gif::Frame::from_palette_pixels(1, 1, vec![(i % 2) as u8], pal, None);
                f.delay = 2;
                enc.write_frame(&f).unwrap();
            }
        }
        let e = prepare(&out, "x", &Options::default()).err().unwrap();
        assert!(e.contains("more than 7200 frames") && e.contains("--force"), "{}", e);
        let p = prepare(&out, "x", &Options { force: true, ..Default::default() }).unwrap();
        let note = p.note.unwrap();
        assert!(note.contains("forced past the usual limit") && note.contains("peril"), "{}", note);
        const { assert!(picture::FORCED.max_frames > picture::LIMITS.max_frames) };
    }

    #[test]
    fn names_come_from_file_names() {
        assert_eq!(name_from_file("/a/b/cat_dance-2.gif"), "Cat Dance 2");
        assert_eq!(name_from_file("IMG0001.JPG"), "IMG0001");
        assert_eq!(name_from_file("---.png"), "Image");
    }

    #[test]
    fn the_template_is_a_formation() {
        let o = Options { layers: 3, jitter: 4.5, ..Default::default() };
        let t = template("Test\nimage", FRAMES_FILE, 160, 90, picture::Kind::Gif, 3, &o);
        assert!(t.contains("\n// @jitter 4.5\n"));
        assert!(t.contains("\nconst hold = 24;"));
        assert!(t.starts_with("// @name Test image\n"), "a new line can't start a line of code");
        assert!(t.contains("in 160 x 90 dots, 3 layers deep,"));
        let ex = crate::export::load(&t, &Default::default()).unwrap();
        assert_eq!(ex.count, 160 * 90 * 3);
        assert_eq!(ex.frames.as_deref(), Some(FRAMES_FILE));
        assert!(ex.compiled.uses_frames);
        assert!(!ex.spins);
        let one = Options { layers: 1, jitter: f64::NAN, ..Default::default() };
        let long = template("Screenshot 2026 11 30 04 18 56 Firefox", FRAMES_FILE, 2, 2, picture::Kind::Png, 1, &one);
        assert!(!long.contains("@jitter"), "not a number is no jitter");
        assert!(long.starts_with("// @name Screenshot 2026 11\n"));
        assert!(!long.contains("layers deep"));
        assert!(long.contains("// @count 4\n"));
    }
}
