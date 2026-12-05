//! Translates parsed formation code into a WGSL function, `formation()`, that computes one
//! particle. Run as a shader, the GPU computes every particle at once and the CPU does
//! nothing.
//!
//! JavaScript numbers become f32. Integer-only operations (`| 0`, `>>> 0` and the other
//! bitwise operators) use u32 arithmetic, which wraps the same way JavaScript's ToUint32
//! does, so integer hashes like `(i * 2654435761) >>> 0` come out exactly as in JavaScript.
//! Hashes built from `sin` of huge arguments don't: f32 can't hold those arguments exactly,
//! so individual particles land elsewhere, though the distribution looks the same.

use crate::js::{Error, Expr, Result, Stmt};
use std::collections::HashMap;
use std::fmt::Write;

#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    Num,
    Bool,
    Arr(usize),
    Fn(usize),
}

/// A constant `setEffects({...})` or `setPhysics({...})` field. Formations call these once
/// (usually under `if (i === 0)`), so they're applied once at load instead of per particle.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Num(f64),
    Str(String),
}

#[derive(Debug, Default, Clone)]
pub struct Compiled {
    /// `formation()` and any helper functions it uses. Expects the prelude from `PRELUDE`.
    pub wgsl: String,
    pub effects: Vec<(String, Value)>,
    pub physics: Vec<(String, Value)>,
    pub sets_scale: bool,
    /// Calls frame() or pixel(), so it needs an image formation's frames.
    pub uses_frames: bool,
    /// Loop iterations each particle may run a frame: LOOP_BUDGET, or fewer for loops
    /// with long bodies (see `work`).
    pub loop_budget: u32,
    /// The code's size for the shader compiler (see `work::size`).
    pub size: u64,
    /// What one particle's code costs (see `work::cost`), and the most particles it
    /// may run with, so a frame's work stays within `work::MAX_FRAME_WORK`.
    pub cost: work::Cost,
    pub max_particles: u32,
}

/// An image formation's frames (`// @frames`), read by `frame()` and `pixel()`. The
/// renderer binds the sheet (see `sheet::gpu_words` for its layout) at binding 3, or a
/// placeholder with no frames, in which case every pixel is clear.
pub const FRAMES: &str = r#"
@group(0) @binding(3) var<storage, read> sheet: array<u32>;

// The frame showing at t seconds, going round the frames' delays.
fn js_frame_at(t: f32) -> f32 {
    let n = sheet[2];
    let total = sheet[4];
    if (n <= 1u || total == 0u) { return 0.0; }
    let ms = u32(max(t, 0.0) * 1000.0) % total;
    let ends = sheet[5];
    var lo = 0u;
    var hi = n - 1u;
    while (lo < hi) {
        let mid = (lo + hi) / 2u;
        if (ms < sheet[ends + mid]) { hi = mid; } else { lo = mid + 1u; }
    }
    return f32(lo);
}

// A dot's colour, as the picture has it (0 to 1, not made linear), and alpha. Omasim
// writes colours to the screen as they are, so these show the picture's own colours;
// made linear, as three.js's setRGB would want, dark tones came out near black. (x, y)
// counts from the top left; outside the picture, or with no frames, it's clear.
fn js_pixel(x: f32, y: f32, f: f32) -> array<f32, 4> {
    let w = sheet[0];
    let h = sheet[1];
    let n = sheet[2];
    if (n == 0u || !(x >= 0.0) || !(y >= 0.0) || x >= f32(w) || y >= f32(h)) {
        return array<f32, 4>(0.0, 0.0, 0.0, 0.0);
    }
    let fi = min(u32(max(f, 0.0)), n - 1u);
    let dot = fi * w * h + u32(y) * w + u32(x);
    var c: u32;
    if (sheet[3] == 1u) {
        let word = sheet[sheet[8] + dot / 4u];
        let idx = (word >> ((dot % 4u) * 8u)) & 255u;
        c = sheet[sheet[7] + sheet[sheet[6] + fi] * 256u + idx];
    } else {
        c = sheet[sheet[8] + dot];
    }
    let p = unpack4x8unorm(c);
    return array<f32, 4>(p.r, p.g, p.b, p.a);
}
"#;

/// Helpers the generated code calls, and the per-particle inputs and outputs. The host
/// shader sets the inputs, calls `formation()`, and reads the outputs.
pub const PRELUDE: &str = r#"
var<private> js_i: f32;
var<private> js_iu: u32;
var<private> js_count: f32;
var<private> js_countu: u32;
var<private> js_time: f32;
var<private> js_seed: f32;
var<private> js_rand: u32;
// Loop iterations this particle may still run this frame (see LOOP_BUDGET).
var<private> js_budget: u32;
var<private> o_target: vec3f;
var<private> o_color: vec3f;
var<private> o_scale: f32;
var<private> o_opacity: f32;

const JS_TAU: f32 = 6.283185307179586;

// sin and cos on the reduced angle: GPUs lose all accuracy on huge arguments otherwise,
// and formation hashes call sin(i * 127.1 + ...) with arguments in the millions.
fn js_sin(x: f32) -> f32 { return sin(x - JS_TAU * floor(x / JS_TAU)); }
fn js_cos(x: f32) -> f32 { return cos(x - JS_TAU * floor(x / JS_TAU)); }
fn js_tan(x: f32) -> f32 { return tan(x - JS_TAU * floor(x / JS_TAU)); }

// Math.pow: WGSL's pow is undefined for negative bases; JavaScript's isn't for integer
// exponents.
fn js_pow(b: f32, e: f32) -> f32 {
    if (e == 0.0) { return 1.0; }
    if (b > 0.0) { return pow(b, e); }
    if (b == 0.0) { return select(0.0, bitcast<f32>(0x7f800000u), e < 0.0); }
    if (fract(e) != 0.0) { return bitcast<f32>(0x7fc00000u); }
    let r = pow(-b, e);
    return select(r, -r, abs(e) % 2.0 == 1.0);
}

// Each operand once (a formation's && chains, x ** 4 and hypot would otherwise repeat
// their operands' text, doubling the shader at every level of nesting).
fn js_and(a: f32, b: f32) -> f32 { return select(a, b, a != 0.0); }
fn js_or(a: f32, b: f32) -> f32 { return select(b, a, a != 0.0); }
fn js_pow2(x: f32) -> f32 { return x * x; }
fn js_pow3(x: f32) -> f32 { return x * x * x; }
fn js_pow4(x: f32) -> f32 { let y = x * x; return y * y; }

fn js_cbrt(x: f32) -> f32 { return sign(x) * pow(abs(x), 1.0 / 3.0); }
fn js_round(x: f32) -> f32 { return floor(x + 0.5); }

// ToInt32 / ToUint32 for values that aren't already exact integers.
fn js_u32(x: f32) -> u32 {
    let t = trunc(x);
    let m = t - 4294967296.0 * floor(t / 4294967296.0);
    return u32(m);
}

// Math.random(): a fresh value per particle, call and frame.
fn js_random() -> f32 {
    js_rand = js_rand * 747796405u + 2891336453u;
    var w = ((js_rand >> ((js_rand >> 28u) + 4u)) ^ js_rand) * 277803737u;
    w = (w >> 22u) ^ w;
    return f32(w) / 4294967296.0;
}

// THREE.Color.setHSL, which works in the linear working space with no conversion.
fn js_hue2rgb(p: f32, q: f32, t0: f32) -> f32 {
    var t = t0;
    if (t < 0.0) { t += 1.0; }
    if (t > 1.0) { t -= 1.0; }
    if (t < 1.0 / 6.0) { return p + (q - p) * 6.0 * t; }
    if (t < 0.5) { return q; }
    if (t < 2.0 / 3.0) { return p + (q - p) * 6.0 * (2.0 / 3.0 - t); }
    return p;
}
fn js_hsl(h0: f32, s0: f32, l0: f32) -> vec3f {
    let h = h0 - floor(h0);
    let s = clamp(s0, 0.0, 1.0);
    let l = clamp(l0, 0.0, 1.0);
    if (s == 0.0) { return vec3f(l); }
    let p = select(l + s - l * s, l * (1.0 + s), l <= 0.5);
    let q = 2.0 * l - p;
    return vec3f(js_hue2rgb(q, p, h + 1.0 / 3.0), js_hue2rgb(q, p, h), js_hue2rgb(q, p, h - 1.0 / 3.0));
}

// THREE.Color.setHex: an sRGB value, converted to the linear working space.
fn js_srgb(c: f32) -> f32 { return select(pow(c * 0.9478672986 + 0.0521327014, 2.4), c * 0.0773993808, c < 0.04045); }
fn js_hex(x: f32) -> vec3f {
    let v = js_u32(x);
    return vec3f(js_srgb(f32((v >> 16u) & 255u) / 255.0), js_srgb(f32((v >> 8u) & 255u) / 255.0), js_srgb(f32(v & 255u) / 255.0));
}
"#;

pub fn srgb_to_linear(c: f64) -> f64 {
    if c < 0.04045 {
        c * 0.0773993808
    } else {
        (c * 0.9478672986 + 0.0521327014).powf(2.4)
    }
}

pub fn hex_to_linear(v: u32) -> [f64; 3] {
    [
        srgb_to_linear(((v >> 16) & 255) as f64 / 255.0),
        srgb_to_linear(((v >> 8) & 255) as f64 / 255.0),
        srgb_to_linear((v & 255) as f64 / 255.0),
    ]
}

#[derive(Clone)]
struct Var {
    name: String, // WGSL name
    ty: Ty,
    mutable: bool,
    func: usize, // index of the function body it was declared in (0 = formation)
}

struct Func {
    name: String,
    params: Vec<String>,
    captures: Vec<(String, Ty)>, // WGSL names of outer variables, passed as extra arguments
    ret: Option<Ty>,
}

struct FnCtx {
    id: usize,
    captures: Vec<(String, Ty)>,
    ret: Option<Ty>,
}

pub struct Gen<'a> {
    /// The file opted into the Casberry names (`// @compat casberry`, or an export page).
    compat: bool,
    params: &'a HashMap<String, f64>,
    consts: &'a HashMap<String, f64>,
    scopes: Vec<HashMap<String, Var>>,
    funcs: Vec<Func>,
    fn_src: Vec<String>,
    stack: Vec<FnCtx>,
    counter: usize,
    out: Compiled,
}

/// Every loop iteration spends one of the particle's LOOP_BUDGET iterations for the frame,
/// shared by all its loops (nested ones included), and a loop stops when they're gone. So a
/// formation's work per frame is bounded whatever its loops say: a loop that never ends,
/// in a formation someone shared, can't hang the GPU.
pub const LOOP_BUDGET: u32 = 4096;
const SPEND: &str = "if (js_budget == 0u) { break; } js_budget = js_budget - 1u;";

/// For an Omasim formation using Casberry's names without opting in.
const COMPAT_HINT: &str = "NAME is particles.casberry.in's; Omasim formations use OURS (or add `// @compat casberry` to the header of an imported formation)";

fn e<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error(msg.into()))
}

pub fn lit(v: f64) -> String {
    if v.is_nan() {
        return "bitcast<f32>(0x7fc00000u)".into();
    }
    if v.is_infinite() {
        return if v > 0.0 {
            "bitcast<f32>(0x7f800000u)".into()
        } else {
            "bitcast<f32>(0xff800000u)".into()
        };
    }
    let s = format!("{:?}", v.abs());
    let s = if s.contains('.') || s.contains('e') {
        s
    } else {
        format!("{}.0", s)
    };
    if v < 0.0 || (v == 0.0 && v.is_sign_negative()) {
        format!("(-{})", s)
    } else {
        s
    }
}

/// Folds an expression made only of number literals.
pub fn const_eval(x: &Expr) -> Option<f64> {
    Some(match x {
        Expr::Num(v) => *v,
        Expr::Unary("-", a) => -const_eval(a)?,
        Expr::Unary("+", a) => const_eval(a)?,
        Expr::Binary(op, a, b) => {
            let (a, b) = (const_eval(a)?, const_eval(b)?);
            match *op {
                "+" => a + b,
                "-" => a - b,
                "*" => a * b,
                "/" => a / b,
                "%" => a % b,
                "**" => a.powf(b),
                _ => return None,
            }
        }
        Expr::Member(o, m) if matches!(&**o, Expr::Ident(n) if n == "Math") => math_const(m)?,
        _ => return None,
    })
}

fn math_const(m: &str) -> Option<f64> {
    use std::f64::consts::*;
    Some(match m {
        "PI" => PI,
        "E" => E,
        "LN2" => LN_2,
        "LN10" => LN_10,
        "LOG2E" => LOG2_E,
        "LOG10E" => LOG10_E,
        "SQRT2" => SQRT_2,
        "SQRT1_2" => FRAC_1_SQRT_2,
        _ => return None,
    })
}

fn parse_css_color(s: &str) -> Option<u32> {
    let h = s.strip_prefix('#')?;
    match h.len() {
        6 => u32::from_str_radix(h, 16).ok(),
        3 => {
            let v = u32::from_str_radix(h, 16).ok()?;
            let (r, g, b) = ((v >> 8) & 15, (v >> 4) & 15, v & 15);
            Some((r * 17) << 16 | (g * 17) << 8 | (b * 17))
        }
        _ => None,
    }
}

/// Compiles a formation's code. `params` are its parameters' values (header `@param`s or
/// an export's sliders), and `consts` the constants formation code may read (`COUNT` and
/// the like). `compat` accepts particles.casberry.in's names (addControl, setEffects,
/// setPhysics, scales[i]) for imported formations; Omasim's own use param() and size().
pub fn compile(
    code: &[Stmt],
    params: &HashMap<String, f64>,
    consts: &HashMap<String, f64>,
    compat: bool,
) -> Result<Compiled> {
    let mut g = Gen {
        compat,
        params,
        consts,
        scopes: vec![HashMap::new()],
        funcs: Vec::new(),
        fn_src: Vec::new(),
        stack: vec![FnCtx {
            id: 0,
            captures: vec![],
            ret: None,
        }],
        counter: 0,
        out: Compiled::default(),
    };
    // Both limits before any WGSL is written: code past them is refused at once.
    let cost = work::cost(code);
    let loop_budget = work::budget_for(cost)?;
    let size = work::size(code);
    if size > work::MAX_SIZE {
        return e(format!(
            "this formation's code is too long for the GPU's shader compiler ({} thousand operations, at most {})",
            size / 1000,
            work::MAX_SIZE / 1000
        ));
    }
    let mut body = String::new();
    for s in code {
        g.stmt(s, &mut body, 1)?;
    }
    let mut wgsl = String::new();
    for f in &g.fn_src {
        wgsl.push_str(f);
        wgsl.push('\n');
    }
    let _ = write!(wgsl, "fn formation() {{\n{}}}\n", body);
    g.out.wgsl = wgsl;
    g.out.loop_budget = loop_budget;
    g.out.size = size;
    g.out.cost = cost;
    g.out.max_particles = work::max_particles(cost);
    Ok(g.out)
}

/// How much one particle's code can cost the GPU a frame, so a formation can't hold it
/// for seconds. The GPU can only switch to other work (the desktop) between groups of 64
/// particles, so it's the time one particle takes that matters: past the kernel's
/// timeout the GPU is reset, and well before that the desktop freezes.
///
/// The cost is counted in operations: each node of the code, with a call to one of the
/// formation's own functions costing that function's body. Code outside loops runs once;
/// inside a loop, once per iteration, and all of a particle's loops share its budget of
/// iterations. So a particle's work is at most its straight code plus the budget times
/// its costliest loop body, and a long body gets fewer iterations rather than hanging the
/// GPU. Omasim's own formations stay far inside the limits.
pub mod work {
    use super::{LOOP_BUDGET, Result, e};
    use crate::js::{Expr, Stmt};
    use std::collections::HashMap;

    /// Operations one particle may run a frame. An Iris Xe runs a group of 64 particles
    /// at about 5 ns an operation, so this is some 40 ms for the slowest group: a heavy
    /// frame, but nowhere near a hang.
    pub const MAX_WORK: u64 = 8_000_000;
    /// The fewest iterations a particle gets, however long its loop body: code that needs
    /// a loop at all needs a few turns of it.
    pub const MIN_BUDGET: u32 = 16;
    /// Operations all of a formation's particles may run a frame. `MAX_WORK` bounds one
    /// particle, but `@count` goes to a million (two at density 200): at the particle
    /// limit that was a thousand times this. Measured on an Iris Xe (2026-12): 8,000
    /// particles at `MAX_WORK` each (this much) took 31 ms a frame, 16,000 took 86 ms;
    /// past that it grows in step with the particles. Omasim's own formations stay
    /// within it at density 200, Conduits with 553 loop turns of the 4096 (its pictures
    /// are the same down to 300).
    pub const MAX_FRAME_WORK: u64 = 64_000_000_000;

    /// The most particles code costing `c` may run with: enough that each still gets
    /// `MIN_BUDGET` loop turns within `MAX_FRAME_WORK`.
    pub fn max_particles(c: Cost) -> u32 {
        let least = c.once.saturating_add(c.per_iteration.saturating_mul(MIN_BUDGET as u64)).max(1);
        (MAX_FRAME_WORK / least).clamp(1, u32::MAX as u64) as u32
    }

    /// The loop budget for code costing `c` (whose particle budget is `budget`) when as
    /// many as `room` particles may run: fewer turns for each when there are many, so the
    /// frame stays within `MAX_FRAME_WORK` (`room` is at most `max_particles`).
    pub fn frame_budget(c: Cost, budget: u32, room: u32) -> u32 {
        if c.per_iteration == 0 {
            return budget;
        }
        let each = (MAX_FRAME_WORK / room.max(1) as u64).saturating_sub(c.once);
        (each / c.per_iteration).clamp(MIN_BUDGET as u64, budget.max(MIN_BUDGET) as u64) as u32
    }

    /// What code costs: operations run once, and the costliest single iteration of any
    /// loop it contains (a loop's iterations are paid for from the shared budget).
    #[derive(Clone, Copy, Default, Debug, PartialEq)]
    pub struct Cost {
        pub once: u64,
        pub per_iteration: u64,
    }

    impl Cost {
        fn add(&mut self, c: Cost) {
            self.once = self.once.saturating_add(c.once);
            self.per_iteration = self.per_iteration.max(c.per_iteration);
        }
    }

    /// Every function a name may stand for: each declared under it (a name declared in
    /// two scopes counts as the costlier), and each name aliased to it (`const g = f;`),
    /// so neither shadowing nor an alias makes a call look cheaper than it is.
    type Funcs<'a> = HashMap<&'a str, Vec<Callee<'a>>>;
    #[derive(Clone, Copy)]
    enum Callee<'a> {
        Body(&'a Stmt),
        Alias(&'a str),
    }
    /// Calls nested deeper than this (a long chain of functions each calling the next)
    /// count as too much, rather than walk on and run out of stack.
    const MAX_CALL_DEPTH: usize = 64;

    struct Walk<'a> {
        funcs: Funcs<'a>,
        done: HashMap<&'a str, Cost>,
        busy: Vec<&'a str>,
    }

    /// The code's cost.
    pub fn cost(code: &[Stmt]) -> Cost {
        let mut w = Walk { funcs: HashMap::new(), done: HashMap::new(), busy: vec![] };
        for s in code {
            w.find_funcs(s);
        }
        let mut c = Cost::default();
        for s in code {
            c.add(w.stmt(s));
        }
        c
    }

    /// The loop budget for code costing `c`, or an error if even its straight code is too
    /// much.
    pub fn budget_for(c: Cost) -> Result<u32> {
        if c.once >= u64::MAX / 8 {
            return e(format!("this formation's functions call each other more than {} deep", MAX_CALL_DEPTH));
        }
        if c.once > MAX_WORK {
            return e(format!(
                "this formation's code is too much work for the GPU ({} million operations a particle, at most {})",
                c.once / 1_000_000,
                MAX_WORK / 1_000_000
            ));
        }
        let left = MAX_WORK - c.once;
        if c.per_iteration.saturating_mul(MIN_BUDGET as u64) > left {
            return e(format!(
                "a loop in this formation is too long for the GPU ({} thousand operations a turn, at most {})",
                c.per_iteration / 1000,
                left / MIN_BUDGET as u64 / 1000
            ));
        }
        Ok((left / c.per_iteration.max(1)).clamp(MIN_BUDGET as u64, LOOP_BUDGET as u64) as u32)
    }

    /// The most `size` formation code may have. The shader is compiled (naga, then the
    /// driver) on the thread that draws the wallpaper, whenever the formation is shown,
    /// and compile time grows faster than the code: on an Iris Xe (anv, 2026-12) a
    /// size of 7,500 compiled in 0.3 s, 15,000 in 1.4 s, 30,000 in 6.7 s and 60,000 in
    /// 20 s, the wallpaper frozen meanwhile. Omasim's own formations are under 2,800.
    pub const MAX_SIZE: u64 = 8_000;
    /// What one item of an array literal weighs in `size`: a big private array indexed
    /// at run time costs the compiler about four times an ordinary operation (an
    /// 8,000-item array took 9.4 s on the Iris Xe, as long as 32,000 operations).
    pub const ARRAY_WEIGHT: u64 = 4;

    /// The code's size as the shader compiler sees it: every node once (a loop's body
    /// once, both branches of an `if`), each call to one of the formation's own functions
    /// costing that function's size (drivers inline every call), and array items
    /// `ARRAY_WEIGHT` each.
    pub fn size(code: &[Stmt]) -> u64 {
        let mut w = Walk { funcs: HashMap::new(), done: HashMap::new(), busy: vec![] };
        for s in code {
            w.find_funcs(s);
        }
        let mut z = Sizer { funcs: &w.funcs, done: HashMap::new(), busy: vec![], arrays: HashMap::new(), frames: vec![] };
        let names: Vec<&str> = w.funcs.keys().copied().collect();
        // Arrays a function captures are passed to it by value: every inlined call copies them.
        for s in code {
            if let Stmt::Decl(_, decls) = s {
                for (name, init) in decls {
                    if let Some(Expr::Array(xs)) = init {
                        z.arrays.insert(name.as_str(), (xs.len() as u64).saturating_mul(ARRAY_WEIGHT));
                    }
                }
            }
        }
        let n = code.iter().fold(0, |n: u64, s| n.saturating_add(z.stmt(s)));
        // Functions never called are still translated and compiled: their size counts once.
        let uncalled: Vec<&str> = names.into_iter().filter(|f| !z.done.contains_key(f)).collect();
        uncalled.into_iter().fold(n, |n, f| n.saturating_add(z.func(f)))
    }

    struct Sizer<'a, 'b> {
        funcs: &'b Funcs<'a>,
        done: HashMap<&'a str, u64>,
        busy: Vec<&'a str>,
        arrays: HashMap<&'a str, u64>,
        frames: Vec<std::collections::HashSet<&'a str>>,
    }

    impl<'a> Sizer<'a, '_> {
        /// A user function's size, worked out once (recursion adds nothing).
        fn func(&mut self, name: &'a str) -> u64 {
            if let Some(n) = self.done.get(name) {
                return *n;
            }
            let Some(callees) = self.funcs.get(name).cloned() else { return 0 };
            if self.busy.contains(&name) {
                return 0;
            }
            if self.busy.len() >= MAX_CALL_DEPTH {
                return u64::MAX / 4;
            }
            self.busy.push(name);
            let mut n = 0;
            for c in callees {
                n = n.max(match c {
                    Callee::Body(body) => {
                        self.frames.push(Default::default());
                        let n = self.stmt(body);
                        self.frames.pop();
                        n
                    }
                    Callee::Alias(to) => self.func(to),
                });
            }
            self.busy.pop();
            self.done.insert(name, n);
            n
        }

        fn stmts(&mut self, ss: impl IntoIterator<Item = &'a Stmt>) -> u64 {
            ss.into_iter().fold(0, |n: u64, s| n.saturating_add(self.stmt(s)))
        }

        fn exprs(&mut self, xs: impl IntoIterator<Item = &'a Expr>) -> u64 {
            xs.into_iter().fold(0, |n: u64, x| n.saturating_add(self.expr(x)))
        }

        fn items(&mut self, xs: &'a [Expr]) -> u64 {
            self.exprs(xs).saturating_mul(ARRAY_WEIGHT)
        }

        fn stmt(&mut self, s: &'a Stmt) -> u64 {
            1u64.saturating_add(match s {
                Stmt::Decl(_, decls) => decls.iter().fold(0, |n: u64, (name, init)| {
                    if let Some(Expr::Array(xs)) = init {
                        self.arrays.insert(name.as_str(), (xs.len() as u64).saturating_mul(ARRAY_WEIGHT));
                    }
                    if let Some(f) = self.frames.last_mut() {
                        f.insert(name.as_str());
                    }
                    n.saturating_add(match init {
                        // A function's body is counted where it's called.
                        None | Some(Expr::Arrow(..)) => 1,
                        Some(x) => self.expr(x),
                    })
                }),
                Stmt::Expr(x) | Stmt::Return(Some(x)) => self.expr(x),
                Stmt::If(c, t, f) => {
                    let n = self.expr(c).saturating_add(self.stmt(t));
                    n.saturating_add(f.as_deref().map_or(0, |f| self.stmt(f)))
                }
                Stmt::For(init, c, step, body) => {
                    let n = init.as_deref().map_or(0, |i| self.stmt(i));
                    let n = n.saturating_add(self.exprs([c, step].into_iter().flatten()));
                    n.saturating_add(self.stmt(body))
                }
                Stmt::While(c, body) => self.expr(c).saturating_add(self.stmt(body)),
                Stmt::Block(b) => self.stmts(b),
                Stmt::Return(None) | Stmt::Break | Stmt::Continue | Stmt::Empty => 0,
            })
        }

        fn expr(&mut self, x: &'a Expr) -> u64 {
            1u64.saturating_add(match x {
                Expr::Ident(name) => match (self.frames.last_mut(), self.arrays.get(name.as_str()).copied()) {
                    (Some(f), Some(w)) => if f.insert(name.as_str()) { w } else { 0 },
                    _ => 0,
                },
                Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Arrow(..) => 0,
                Expr::Array(xs) => self.items(xs),
                Expr::Object(fs) => self.exprs(fs.iter().map(|(_, x)| x)),
                Expr::Unary(_, a) | Expr::Update(_, _, a) | Expr::Member(a, _) => self.expr(a),
                Expr::Binary(_, a, b) | Expr::Logical(_, a, b) | Expr::Assign(_, a, b) | Expr::Index(a, b) => {
                    self.expr(a).saturating_add(self.expr(b))
                }
                Expr::Cond(a, b, c) => self.exprs([&**a, &**b, &**c]),
                Expr::Call(f, args) | Expr::New(f, args) => {
                    let n = self.exprs(args);
                    n.saturating_add(match &**f {
                        Expr::Ident(name) => self.func(name),
                        other => self.expr(other),
                    })
                }
            })
        }
    }

    impl<'a> Walk<'a> {
        /// Every function declared anywhere (`function f` and `const f = () =>`), by
        /// name. Shadowed names keep the costliest.
        fn find_funcs(&mut self, s: &'a Stmt) {
            match s {
                Stmt::Decl(_, decls) => {
                    for (name, init) in decls {
                        if let Some(x) = init {
                            match x {
                                Expr::Arrow(_, body) => {
                                    self.funcs.entry(name.as_str()).or_default().push(Callee::Body(body))
                                }
                                Expr::Ident(to) => {
                                    self.funcs.entry(name.as_str()).or_default().push(Callee::Alias(to.as_str()))
                                }
                                _ => {}
                            }
                            self.find_funcs_expr(x);
                        }
                    }
                }
                Stmt::Expr(x) | Stmt::Return(Some(x)) => self.find_funcs_expr(x),
                Stmt::If(_, t, f) => {
                    self.find_funcs(t);
                    if let Some(f) = f {
                        self.find_funcs(f);
                    }
                }
                Stmt::For(init, _, _, body) => {
                    if let Some(i) = init {
                        self.find_funcs(i);
                    }
                    self.find_funcs(body);
                }
                Stmt::While(_, body) => self.find_funcs(body),
                Stmt::Block(b) => b.iter().for_each(|s| self.find_funcs(s)),
                _ => {}
            }
        }

        fn find_funcs_expr(&mut self, x: &'a Expr) {
            if let Expr::Arrow(_, body) = x {
                self.find_funcs(body);
            }
        }

        /// A user function's cost, worked out once. Recursion (which WGSL refuses
        /// anyway) costs nothing more.
        fn func(&mut self, name: &'a str) -> Cost {
            if let Some(c) = self.done.get(name) {
                return *c;
            }
            let Some(callees) = self.funcs.get(name).cloned() else { return Cost::default() };
            if self.busy.contains(&name) {
                return Cost::default();
            }
            if self.busy.len() >= MAX_CALL_DEPTH {
                return Cost { once: u64::MAX / 4, per_iteration: 0 };
            }
            self.busy.push(name);
            let mut c = Cost::default();
            for callee in callees {
                let k = match callee {
                    Callee::Body(body) => self.stmt(body),
                    Callee::Alias(to) => self.func(to),
                };
                c.once = c.once.max(k.once);
                c.per_iteration = c.per_iteration.max(k.per_iteration);
            }
            self.busy.pop();
            self.done.insert(name, c);
            c
        }

        fn stmt(&mut self, s: &'a Stmt) -> Cost {
            let mut c = Cost::default();
            match s {
                Stmt::Decl(_, decls) => {
                    for (_, init) in decls {
                        c.once += 1;
                        if let Some(x) = init {
                            // A function's body is paid for where it's called.
                            if !matches!(x, Expr::Arrow(..)) {
                                c.add(self.expr(x));
                            }
                        }
                    }
                }
                Stmt::Expr(x) | Stmt::Return(Some(x)) => c.add(self.expr(x)),
                Stmt::If(cond, t, f) => {
                    c.add(self.expr(cond));
                    // Either branch may run: the costlier counts.
                    let t = self.stmt(t);
                    let f = f.as_ref().map(|f| self.stmt(f)).unwrap_or_default();
                    c.add(Cost { once: t.once.max(f.once), per_iteration: t.per_iteration.max(f.per_iteration) });
                }
                Stmt::For(init, cond, step, body) => {
                    if let Some(i) = init {
                        c.add(self.stmt(i));
                    }
                    let mut it = self.stmt(body);
                    for x in [cond, step].into_iter().flatten() {
                        it.add(self.expr(x));
                    }
                    c.add(Self::looped(it));
                }
                Stmt::While(cond, body) => {
                    let mut it = self.stmt(body);
                    it.add(self.expr(cond));
                    c.add(Self::looped(it));
                }
                Stmt::Block(b) => b.iter().for_each(|s| c.add(self.stmt(s))),
                Stmt::Return(None) | Stmt::Break | Stmt::Continue | Stmt::Empty => c.once += 1,
            }
            c
        }

        /// A loop, from the cost of one iteration: it runs nothing once, and each of its
        /// iterations costs that (plus the budget check).
        fn looped(it: Cost) -> Cost {
            Cost { once: 0, per_iteration: it.per_iteration.max(it.once.saturating_add(2)) }
        }

        fn expr(&mut self, x: &'a Expr) -> Cost {
            let mut c = Cost { once: 1, per_iteration: 0 };
            match x {
                Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Ident(_) => {}
                Expr::Array(xs) => xs.iter().for_each(|x| c.add(self.expr(x))),
                Expr::Object(fs) => fs.iter().for_each(|(_, x)| c.add(self.expr(x))),
                Expr::Unary(_, a) | Expr::Update(_, _, a) | Expr::Member(a, _) => c.add(self.expr(a)),
                Expr::Binary(_, a, b) | Expr::Logical(_, a, b) | Expr::Assign(_, a, b) | Expr::Index(a, b) => {
                    c.add(self.expr(a));
                    c.add(self.expr(b));
                }
                Expr::Cond(a, b, d) => {
                    c.add(self.expr(a));
                    let (b, d) = (self.expr(b), self.expr(d));
                    c.add(Cost { once: b.once.max(d.once), per_iteration: b.per_iteration.max(d.per_iteration) });
                }
                Expr::Call(f, args) | Expr::New(f, args) => {
                    args.iter().for_each(|x| c.add(self.expr(x)));
                    match &**f {
                        Expr::Ident(name) => c.add(self.func(name)),
                        // Math.sin and the like: a few operations each.
                        other => {
                            c.add(self.expr(other));
                            c.once += 4;
                        }
                    }
                }
                // Paid for where it's called.
                Expr::Arrow(..) => {}
            }
            c
        }
    }
}

fn ind(n: usize) -> String {
    "    ".repeat(n)
}

impl<'a> Gen<'a> {
    fn fresh(&mut self, base: &str) -> String {
        self.counter += 1;
        let clean: String = base
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        format!("v_{}_{}", clean, self.counter)
    }

    fn cur_fn(&self) -> usize {
        self.stack.last().unwrap().id
    }

    fn declare(&mut self, js: &str, ty: Ty, mutable: bool) -> String {
        let name = self.fresh(js);
        let func = self.cur_fn();
        self.scopes.last_mut().unwrap().insert(
            js.to_string(),
            Var {
                name: name.clone(),
                ty,
                mutable,
                func,
            },
        );
        name
    }

    fn lookup(&self, js: &str) -> Option<Var> {
        self.scopes.iter().rev().find_map(|s| s.get(js).cloned())
    }

    /// The WGSL expression for a variable, capturing it as an extra function argument when
    /// it belongs to an enclosing function.
    fn var_ref(&mut self, v: &Var) -> String {
        if v.func == self.cur_fn() || matches!(v.ty, Ty::Fn(_)) {
            return v.name.clone();
        }
        let ctx = self.stack.last_mut().unwrap();
        if !ctx.captures.iter().any(|(n, _)| *n == v.name) {
            ctx.captures.push((v.name.clone(), v.ty.clone()));
        }
        format!("c_{}", v.name)
    }

    fn num(&mut self, x: &Expr) -> Result<String> {
        let r = self.expr(x)?;
        Self::num_of(r)
    }

    /// A translated expression as a number, without translating it again (each operand
    /// translated once: twice at every level would take exponential time).
    fn num_of((s, t): (String, Ty)) -> Result<String> {
        Ok(match t {
            Ty::Num => s,
            Ty::Bool => format!("select(0.0, 1.0, {})", s),
            _ => return e("expected a number"),
        })
    }

    fn boolean(&mut self, x: &Expr) -> Result<String> {
        let (s, t) = self.expr(x)?;
        Ok(match t {
            Ty::Bool => s,
            Ty::Num => format!("({} != 0.0)", s),
            _ => return e("expected a condition"),
        })
    }

    /// Is this an exact integer computation that u32 arithmetic reproduces bit for bit?
    fn is_int(&self, x: &Expr) -> bool {
        match x {
            Expr::Num(v) => v.fract() == 0.0 && v.abs() < 9.0e15,
            Expr::Ident(n) => n == "i" || n == "count" || n == "COUNT",
            Expr::Binary(op, a, b) => match *op {
                "+" | "-" | "*" => self.is_int(a) && self.is_int(b),
                "|" | "&" | "^" | "<<" | ">>" | ">>>" => true,
                _ => false,
            },
            Expr::Unary("~", _) => true,
            _ => false,
        }
    }

    /// A u32 expression equal to ToUint32(x).
    fn uint(&mut self, x: &Expr) -> Result<String> {
        if self.is_int(x) {
            return Ok(match x {
                Expr::Num(v) => {
                    let m = v.rem_euclid(4294967296.0) as u64;
                    format!("{}u", m)
                }
                Expr::Ident(n) if n == "i" => "js_iu".into(),
                Expr::Ident(_) => "js_countu".into(),
                Expr::Binary(op, a, b) if matches!(*op, "+" | "-" | "*") => {
                    format!("({} {} {})", self.uint(a)?, op, self.uint(b)?)
                }
                Expr::Binary(op, a, b) => {
                    let (a, b) = (self.uint(a)?, self.uint(b)?);
                    match *op {
                        "<<" => format!("({} << ({} & 31u))", a, b),
                        ">>" => format!("bitcast<u32>(bitcast<i32>({}) >> ({} & 31u))", a, b),
                        ">>>" => format!("({} >> ({} & 31u))", a, b),
                        _ => format!("({} {} {})", a, op, b),
                    }
                }
                Expr::Unary(_, a) => format!("(~{})", self.uint(a)?),
                _ => unreachable!(),
            });
        }
        Ok(format!("js_u32({})", self.num(x)?))
    }

    /// The most text one expression may become: far past any real formation, and a
    /// backstop against code that grows as it's translated.
    const MAX_EXPR: usize = 256 * 1024;

    fn expr(&mut self, x: &Expr) -> Result<(String, Ty)> {
        let r = self.expr_inner(x)?;
        if r.0.len() > Self::MAX_EXPR {
            return e("this code grows too large when translated for the GPU");
        }
        Ok(r)
    }

    fn expr_inner(&mut self, x: &Expr) -> Result<(String, Ty)> {
        if let Some(v) = const_eval(x) {
            return Ok((lit(v), Ty::Num));
        }
        Ok(match x {
            Expr::Num(v) => (lit(*v), Ty::Num),
            Expr::Bool(b) => (b.to_string(), Ty::Bool),
            Expr::Str(_) => {
                return e("strings are only supported as arguments to setInfo and friends");
            }
            Expr::Ident(n) => self.ident(n)?,
            Expr::Unary(op, a) => match *op {
                "-" => (format!("(-{})", self.num(a)?), Ty::Num),
                "+" => (self.num(a)?, Ty::Num),
                "!" => (format!("(!{})", self.boolean(a)?), Ty::Bool),
                "~" => (format!("f32(bitcast<i32>(~{}))", self.uint(a)?), Ty::Num),
                _ => return e(format!("unary {}", op)),
            },
            Expr::Binary(op, a, b) => self.binary(op, a, b)?,
            Expr::Logical(op, a, b) => {
                let (sa, ta) = self.expr(a)?;
                let (sb, tb) = self.expr(b)?;
                match (*op, &ta, &tb) {
                    ("??", _, _) => (sa, ta),
                    (_, Ty::Bool, Ty::Bool) => (format!("({} {} {})", sa, op, sb), Ty::Bool),
                    ("&&", _, _) => {
                        let (na, nb) = (Self::num_of((sa, ta))?, Self::num_of((sb, tb))?);
                        (format!("js_and({}, {})", na, nb), Ty::Num)
                    }
                    _ => {
                        let (na, nb) = (Self::num_of((sa, ta))?, Self::num_of((sb, tb))?);
                        (format!("js_or({}, {})", na, nb), Ty::Num)
                    }
                }
            }
            Expr::Cond(c, a, b) => {
                let c = self.boolean(c)?;
                let (sa, ta) = self.expr(a)?;
                let (sb, tb) = self.expr(b)?;
                if ta == Ty::Bool && tb == Ty::Bool {
                    (format!("select({}, {}, {})", sb, sa, c), Ty::Bool)
                } else {
                    let (na, nb) = (Self::num_of((sa, ta))?, Self::num_of((sb, tb))?);
                    (format!("select({}, {}, {})", nb, na, c), Ty::Num)
                }
            }
            Expr::Call(f, args) => match self.call(f, args)? {
                Some(r) => r,
                None => return e("this call has no value"),
            },
            Expr::Member(o, m) => self.member(o, m)?,
            Expr::Index(a, i) => {
                let (sa, ta) = self.expr(a)?;
                let Ty::Arr(_) = ta else {
                    return e("only arrays can be indexed");
                };
                (format!("{}[u32({})]", sa, self.num(i)?), Ty::Num)
            }
            Expr::Assign(..) | Expr::Update(..) => {
                return e("assignments are only supported as statements");
            }
            Expr::Array(_) => return e("arrays are only supported as const initialisers"),
            Expr::Object(_) => return e("objects are only supported in setEffects/setPhysics"),
            Expr::Arrow(..) => return e("functions are only supported as declarations"),
            Expr::New(..) => return e("'new' isn't supported"),
        })
    }

    fn ident(&mut self, n: &str) -> Result<(String, Ty)> {
        if let Some(v) = self.lookup(n) {
            let r = self.var_ref(&v);
            return Ok((r, v.ty));
        }
        Ok(match n {
            "i" => ("js_i".into(), Ty::Num),
            "count" | "COUNT" => ("js_count".into(), Ty::Num),
            "time" => ("js_time".into(), Ty::Num),
            // 0 to 1, picked from the date and time the formation began showing (the same
            // through its settings changing), so a formation can differ each time it's seen.
            "seed" => ("js_seed".into(), Ty::Num),
            "Infinity" => (lit(f64::INFINITY), Ty::Num),
            "NaN" => (lit(f64::NAN), Ty::Num),
            _ => match self.consts.get(n) {
                Some(v) => (lit(*v), Ty::Num),
                None => return e(format!("unknown name '{}'", n)),
            },
        })
    }

    fn binary(&mut self, op: &str, a: &Expr, b: &Expr) -> Result<(String, Ty)> {
        // Comparisons between constant strings fold to a constant.
        if let (Expr::Str(x), Expr::Str(y)) = (a, b) {
            let eq = x == y;
            return Ok(match op {
                "===" | "==" => (eq.to_string(), Ty::Bool),
                "!==" | "!=" => ((!eq).to_string(), Ty::Bool),
                _ => return e("string arithmetic isn't supported"),
            });
        }
        Ok(match op {
            "+" | "-" | "*" | "/" | "%" => (
                format!("({} {} {})", self.num(a)?, op, self.num(b)?),
                Ty::Num,
            ),
            "**" => (
                format!("js_pow({}, {})", self.num(a)?, self.num(b)?),
                Ty::Num,
            ),
            "<" | ">" | "<=" | ">=" => (
                format!("({} {} {})", self.num(a)?, op, self.num(b)?),
                Ty::Bool,
            ),
            "===" | "==" | "!==" | "!=" => {
                let wop = if op.starts_with('!') { "!=" } else { "==" };
                let (sa, ta) = self.expr(a)?;
                let (sb, tb) = self.expr(b)?;
                if ta == Ty::Bool && tb == Ty::Bool {
                    (format!("({} {} {})", sa, wop, sb), Ty::Bool)
                } else {
                    (
                        format!("({} {} {})", Self::num_of((sa, ta))?, wop, Self::num_of((sb, tb))?),
                        Ty::Bool,
                    )
                }
            }
            ">>>" => (
                format!(
                    "f32({})",
                    self.uint(&Expr::Binary(
                        ">>>",
                        Box::new(a.clone()),
                        Box::new(b.clone())
                    ))?
                ),
                Ty::Num,
            ),
            "|" | "&" | "^" | "<<" | ">>" => {
                let op: &'static str = match op {
                    "|" => "|",
                    "&" => "&",
                    "^" => "^",
                    "<<" => "<<",
                    _ => ">>",
                };
                let u = self.uint(&Expr::Binary(op, Box::new(a.clone()), Box::new(b.clone())))?;
                (format!("f32(bitcast<i32>({}))", u), Ty::Num)
            }
            _ => return e(format!("operator {} isn't supported", op)),
        })
    }

    fn member(&mut self, o: &Expr, m: &str) -> Result<(String, Ty)> {
        if let Expr::Ident(n) = o {
            match (n.as_str(), m) {
                ("Math", _) => {
                    return math_const(m)
                        .map(|v| (lit(v), Ty::Num))
                        .ok_or_else(|| Error(format!("Math.{}", m)));
                }
                ("target", "x" | "y" | "z") => return Ok((format!("o_target.{}", m), Ty::Num)),
                ("color", "r" | "g" | "b") => {
                    let c = match m {
                        "r" => "x",
                        "g" => "y",
                        _ => "z",
                    };
                    return Ok((format!("o_color.{}", c), Ty::Num));
                }
                _ => {}
            }
            if let Some(v) = self.lookup(n)
                && let (Ty::Arr(len), "length") = (&v.ty, m)
            {
                return Ok((lit(*len as f64), Ty::Num));
            }
        }
        e(format!("property '.{}' isn't supported", m))
    }

    fn math(&mut self, f: &str, args: &[Expr]) -> Result<(String, Ty)> {
        let mut a = Vec::new();
        for x in args {
            a.push(self.num(x)?);
        }
        let one = |name: &str, a: &[String]| -> Result<String> {
            match a.first() {
                Some(x) => Ok(format!("{}({})", name, x)),
                None => e(format!("Math.{} needs an argument", name)),
            }
        };
        let s = match f {
            "sin" => one("js_sin", &a)?,
            "cos" => one("js_cos", &a)?,
            "tan" => one("js_tan", &a)?,
            "asin" | "acos" | "atan" | "sqrt" | "exp" | "log" | "abs" | "floor" | "ceil"
            | "sign" | "trunc" | "log2" | "sinh" | "cosh" | "tanh" | "asinh" | "acosh"
            | "atanh" => one(f, &a)?,
            "log10" => format!(
                "(log({}) * 0.4342944819032518)",
                a.first().ok_or_else(|| Error("Math.log10".into()))?
            ),
            "log1p" => format!(
                "log(1.0 + {})",
                a.first().ok_or_else(|| Error("Math.log1p".into()))?
            ),
            "expm1" => format!(
                "(exp({}) - 1.0)",
                a.first().ok_or_else(|| Error("Math.expm1".into()))?
            ),
            "cbrt" => one("js_cbrt", &a)?,
            "round" => one("js_round", &a)?,
            "fround" => a
                .first()
                .cloned()
                .ok_or_else(|| Error("Math.fround".into()))?,
            "atan2" | "pow" if a.len() == 2 => {
                if f == "pow" {
                    // Small whole exponents as multiplications: exact, and fine for negative bases.
                    if let Some(k) =
                        const_eval(&args[1]).filter(|k| k.fract() == 0.0 && (1.0..=4.0).contains(k))
                    {
                        let b = &a[0];
                        return Ok((
                            if k == 1.0 { format!("({})", b) } else { format!("js_pow{}({})", k as u32, b) },
                            Ty::Num,
                        ));
                    }
                    format!("js_pow({}, {})", a[0], a[1])
                } else {
                    format!("atan2({}, {})", a[0], a[1])
                }
            }
            "min" | "max" if !a.is_empty() => {
                let mut s = a[0].clone();
                for x in &a[1..] {
                    s = format!("{}({}, {})", f, s, x);
                }
                s
            }
            "hypot" if !a.is_empty() => format!(
                "sqrt({})",
                a.iter()
                    .map(|x| format!("js_pow2({})", x))
                    .collect::<Vec<_>>()
                    .join(" + ")
            ),
            "random" => "js_random()".into(),
            _ => {
                return e(format!(
                    "Math.{} with {} arguments isn't supported",
                    f,
                    a.len()
                ));
            }
        };
        Ok((s, Ty::Num))
    }

    fn object_fields(&mut self, args: &[Expr]) -> Result<Vec<(String, Value)>> {
        let Some(Expr::Object(fields)) = args.first() else {
            return Ok(vec![]);
        };
        let mut out = Vec::new();
        for (k, v) in fields {
            match v {
                Expr::Str(s) => out.push((k.clone(), Value::Str(s.clone()))),
                _ => match const_eval(v) {
                    Some(n) => out.push((k.clone(), Value::Num(n))),
                    None => return e(format!("{} must be a constant", k)),
                },
            }
        }
        Ok(out)
    }

    /// Returns None for calls with no value (statements like target.set).
    fn call(&mut self, f: &Expr, args: &[Expr]) -> Result<Option<(String, Ty)>> {
        match f {
            Expr::Member(o, m) => {
                let Expr::Ident(obj) = &**o else {
                    return e("unsupported call");
                };
                match (obj.as_str(), m.as_str()) {
                    ("Math", _) => return self.math(m, args).map(Some),
                    ("console", _) => return Ok(None),
                    _ => {}
                }
                e(format!("{}.{}() can only be used as a statement", obj, m))
            }
            Expr::Ident(n) => {
                if let Some(v) = self.lookup(n) {
                    let Ty::Fn(id) = v.ty else {
                        return e(format!("{} isn't a function", n));
                    };
                    return self.user_call(id, args);
                }
                match n.as_str() {
                    "param" => {
                        // param(id, value): the header's `@param id` value, or this default.
                        let id = match args.first() {
                            Some(Expr::Str(s)) => s.clone(),
                            _ => return e("param needs a string id: param(\"name\", 1)"),
                        };
                        let v = match self.params.get(&id) {
                            Some(v) => *v,
                            None => args.get(1).and_then(const_eval).ok_or_else(|| {
                                Error(format!("param {} has no constant default", id))
                            })?,
                        };
                        Ok(Some((lit(v), Ty::Num)))
                    }
                    "addControl" if !self.compat => e(COMPAT_HINT
                        .replace("NAME", "addControl")
                        .replace("OURS", "param(id, value)")),
                    "addControl" => {
                        // addControl(id, label, min, max, value): the slider's saved value.
                        let id = match args.first() {
                            Some(Expr::Str(s)) => s.clone(),
                            _ => return e("addControl needs a string id"),
                        };
                        let v = match self.params.get(&id) {
                            Some(v) => *v,
                            None => args.get(4).and_then(const_eval).ok_or_else(|| {
                                Error(format!("addControl {} has no constant value", id))
                            })?,
                        };
                        Ok(Some((lit(v), Ty::Num)))
                    }
                    "frame" => {
                        // frame(): the image formation's frame now; frame(t): at t seconds.
                        self.out.uses_frames = true;
                        let t = match args.first() {
                            Some(a) => self.num(a)?,
                            None => "js_time".to_string(),
                        };
                        Ok(Some((format!("js_frame_at({})", t), Ty::Num)))
                    }
                    "pixel" => {
                        // pixel(x, y, frame): [r, g, b, a], the picture's own values, for color.setRGB.
                        if args.len() != 3 {
                            return e("pixel needs x, y and a frame: pixel(x, y, frame())");
                        }
                        self.out.uses_frames = true;
                        let (x, y, f) = (self.num(&args[0])?, self.num(&args[1])?, self.num(&args[2])?);
                        Ok(Some((format!("js_pixel({}, {}, {})", x, y, f), Ty::Arr(4))))
                    }
                    "parseFloat" | "Number" => Ok(Some((
                        self.num(args.first().ok_or_else(|| Error(n.clone()))?)?,
                        Ty::Num,
                    ))),
                    _ => e(format!("unknown function '{}'", n)),
                }
            }
            _ => e("unsupported call"),
        }
    }

    fn user_call(&mut self, id: usize, args: &[Expr]) -> Result<Option<(String, Ty)>> {
        let (name, nparams, captures, ret) = {
            let f = &self.funcs[id];
            (
                f.name.clone(),
                f.params.len(),
                f.captures.clone(),
                f.ret.clone(),
            )
        };
        let mut a = Vec::new();
        for k in 0..nparams {
            a.push(match args.get(k) {
                Some(x) => self.num(x)?,
                None => lit(f64::NAN),
            });
        }
        for (cap, ty) in &captures {
            // The callee's captures are variables in scope here, or captures of ours.
            let v = self
                .scopes
                .iter()
                .rev()
                .flat_map(|s| s.values())
                .find(|v| v.name == *cap)
                .cloned();
            let v = v.unwrap_or(Var {
                name: cap.clone(),
                ty: ty.clone(),
                mutable: false,
                func: usize::MAX,
            });
            a.push(self.var_ref(&v));
        }
        let call = format!("{}({})", name, a.join(", "));
        // None for a function with no return value: only usable as a statement.
        Ok(ret.map(|t| (call, t)))
    }

    fn function(&mut self, js: &str, params: &[String], body: &Stmt) -> Result<()> {
        let id = self.funcs.len();
        let name = self.fresh(&format!("fn_{}", js));
        self.funcs.push(Func {
            name: name.clone(),
            params: params.to_vec(),
            captures: vec![],
            ret: None,
        });
        // Declared before the body so it can recurse... which WGSL forbids, so recursion
        // fails at shader compilation instead.
        let func = self.cur_fn();
        self.scopes.last_mut().unwrap().insert(
            js.to_string(),
            Var {
                name: name.clone(),
                ty: Ty::Fn(id),
                mutable: false,
                func,
            },
        );

        self.stack.push(FnCtx {
            id: id + 1,
            captures: vec![],
            ret: None,
        });
        self.scopes.push(HashMap::new());
        let mut pnames = Vec::new();
        for p in params {
            pnames.push(self.declare(p, Ty::Num, false));
        }
        let mut src = String::new();
        // Parameters are immutable in WGSL; copy them so the body can assign to them.
        for p in &pnames {
            let _ = writeln!(src, "    var {0}_m = {0};", p);
        }
        let mut b = String::new();
        match body {
            Stmt::Block(stmts) => {
                for s in stmts {
                    self.stmt(s, &mut b, 1)?;
                }
            }
            other => self.stmt(other, &mut b, 1)?,
        }
        self.scopes.pop();
        let ctx = self.stack.pop().unwrap();
        // Rename parameter uses to their mutable copies.
        for p in &pnames {
            b = replace_word(&b, p, &format!("{}_m", p));
        }
        src.push_str(&b);
        let mut sig: Vec<String> = pnames.iter().map(|p| format!("{}: f32", p)).collect();
        let mut prologue = String::new();
        for (cap, ty) in &ctx.captures {
            match ty {
                Ty::Num => sig.push(format!("c_{}: f32", cap)),
                Ty::Bool => sig.push(format!("c_{}: bool", cap)),
                Ty::Arr(n) => {
                    // Copied to a local: dynamic indexing needs an addressable array.
                    sig.push(format!("c_{}_v: array<f32, {}>", cap, n));
                    let _ = writeln!(prologue, "    var c_{0} = c_{0}_v;", cap);
                }
                Ty::Fn(_) => {}
            }
        }
        let ret = match &ctx.ret {
            Some(Ty::Bool) => " -> bool",
            Some(_) => " -> f32",
            None => "",
        };
        let tail = if ctx.ret.is_some() {
            "    return bitcast<f32>(0x7fc00000u);\n"
        } else {
            ""
        };
        let tail = if ctx.ret == Some(Ty::Bool) {
            "    return false;\n"
        } else {
            tail
        };
        self.fn_src.push(format!(
            "fn {}({}){} {{\n{}{}{}}}\n",
            name,
            sig.join(", "),
            ret,
            prologue,
            src,
            tail
        ));
        self.funcs[id].captures = ctx.captures;
        self.funcs[id].ret = ctx.ret;
        Ok(())
    }

    fn assign_target(&mut self, t: &Expr) -> Result<String> {
        match t {
            Expr::Ident(n) => {
                let Some(v) = self.lookup(n) else {
                    return e(format!("assignment to unknown '{}'", n));
                };
                if !v.mutable {
                    return e(format!("assignment to const '{}'", n));
                }
                if v.func != self.cur_fn() {
                    return e(format!("functions can't assign to outer variable '{}'", n));
                }
                if v.ty != Ty::Num && v.ty != Ty::Bool {
                    return e(format!("can't assign to '{}'", n));
                }
                Ok(v.name)
            }
            Expr::Index(a, i) => {
                if let Expr::Ident(n) = &**a {
                    let is_i = matches!(&**i, Expr::Ident(k) if k == "i");
                    match n.as_str() {
                        "scales" if is_i && !self.compat => {
                            return e(COMPAT_HINT
                                .replace("NAME", "scales[i]")
                                .replace("OURS", "size(s)"));
                        }
                        "scales" if is_i => {
                            self.out.sets_scale = true;
                            return Ok("o_scale".into());
                        }
                        "opacities" if is_i => return Ok("o_opacity".into()),
                        _ => {}
                    }
                    if let Some(v) = self.lookup(n)
                        && let Ty::Arr(_) = v.ty
                    {
                        if v.func != self.cur_fn() {
                            return e("functions can't assign to outer arrays");
                        }
                        let idx = self.num(i)?;
                        return Ok(format!("{}[u32({})]", v.name, idx));
                    }
                }
                e("unsupported indexed assignment")
            }
            Expr::Member(..) => {
                let (s, _) = self.expr(t)?;
                if s.starts_with("o_") {
                    Ok(s)
                } else {
                    e("unsupported property assignment")
                }
            }
            _ => e("invalid assignment target"),
        }
    }

    fn assign_stmt(&mut self, op: &str, t: &Expr, v: &Expr) -> Result<String> {
        let target = self.assign_target(t)?;
        if op == "=" {
            let is_bool = matches!(t, Expr::Ident(n) if self.lookup(n).map(|v| v.ty == Ty::Bool).unwrap_or(false));
            let rhs = if is_bool {
                self.boolean(v)?
            } else {
                self.num(v)?
            };
            return Ok(format!("{} = {}", target, rhs));
        }
        let bin = op.trim_end_matches('=');
        let bin: &'static str = match bin {
            "+" => "+",
            "-" => "-",
            "*" => "*",
            "/" => "/",
            "%" => "%",
            "**" => "**",
            "|" => "|",
            "&" => "&",
            "^" => "^",
            "<<" => "<<",
            ">>" => ">>",
            ">>>" => ">>>",
            _ => return e(format!("operator {}", op)),
        };
        let (rhs, _) = self.binary(bin, t, v)?;
        Ok(format!("{} = {}", target, rhs))
    }

    /// A statement-position expression, as a WGSL statement without the trailing ';'.
    fn expr_stmt(&mut self, x: &Expr) -> Result<Option<String>> {
        Ok(Some(match x {
            Expr::Assign(op, t, v) => self.assign_stmt(op, t, v)?,
            Expr::Update(op, _, t) => {
                let target = self.assign_target(t)?;
                format!(
                    "{} = {} {} 1.0",
                    target,
                    target,
                    if *op == "++" { "+" } else { "-" }
                )
            }
            Expr::Call(f, args) => {
                if let Expr::Member(o, m) = &**f
                    && let Expr::Ident(obj) = &**o
                {
                    match (obj.as_str(), m.as_str()) {
                        ("target", "set") => {
                            let (x, y, z) =
                                (self.arg(args, 0)?, self.arg(args, 1)?, self.arg(args, 2)?);
                            return Ok(Some(format!("o_target = vec3f({}, {}, {})", x, y, z)));
                        }
                        ("target", "setScalar") => {
                            return Ok(Some(format!("o_target = vec3f({})", self.arg(args, 0)?)));
                        }
                        ("color", "setHSL") => {
                            let (h, s, l) =
                                (self.arg(args, 0)?, self.arg(args, 1)?, self.arg(args, 2)?);
                            return Ok(Some(format!("o_color = js_hsl({}, {}, {})", h, s, l)));
                        }
                        ("color", "setRGB") => {
                            let (r, g, b) =
                                (self.arg(args, 0)?, self.arg(args, 1)?, self.arg(args, 2)?);
                            return Ok(Some(format!("o_color = vec3f({}, {}, {})", r, g, b)));
                        }
                        ("color", "setScalar") => {
                            return Ok(Some(format!("o_color = vec3f({})", self.arg(args, 0)?)));
                        }
                        ("color", "setHex") | ("color", "set") => {
                            let a = args
                                .first()
                                .ok_or_else(|| Error("color.setHex needs a value".into()))?;
                            if let Expr::Str(s) = a {
                                let v = parse_css_color(s).ok_or_else(|| {
                                    Error(format!("color '{}' isn't supported", s))
                                })?;
                                let c = hex_to_linear(v);
                                return Ok(Some(format!(
                                    "o_color = vec3f({}, {}, {})",
                                    lit(c[0]),
                                    lit(c[1]),
                                    lit(c[2])
                                )));
                            }
                            if let Some(v) = const_eval(a) {
                                let c = hex_to_linear(v as u32);
                                return Ok(Some(format!(
                                    "o_color = vec3f({}, {}, {})",
                                    lit(c[0]),
                                    lit(c[1]),
                                    lit(c[2])
                                )));
                            }
                            return Ok(Some(format!("o_color = js_hex({})", self.num(a)?)));
                        }
                        ("console", _) => return Ok(None),
                        _ => {}
                    }
                }
                if let Expr::Ident(n) = &**f {
                    if self.lookup(n).is_none() {
                        match n.as_str() {
                            "size" if args.len() == 1 => {
                                // size(s): this particle's size (1 is the default).
                                let v = self.num(&args[0])?;
                                self.out.sets_scale = true;
                                return Ok(Some(format!("o_scale = {}", v)));
                            }
                            "setInfo" | "annotate" | "setEffects" | "setPhysics"
                                if !self.compat =>
                            {
                                return e(COMPAT_HINT.replace("NAME", n).replace(
                                    "OURS",
                                    "the header's @bloom, @trails, @stiffness and so on",
                                ));
                            }
                            "setInfo" | "annotate" => return Ok(None),
                            "setEffects" => {
                                let f = self.object_fields(args)?;
                                self.out.effects.extend(f);
                                return Ok(None);
                            }
                            "setPhysics" => {
                                let f = self.object_fields(args)?;
                                self.out.physics.extend(f);
                                return Ok(None);
                            }
                            _ => {}
                        }
                    }
                    if let Some(Var { ty: Ty::Fn(id), .. }) = self.lookup(n)
                        && self.funcs[id].ret.is_none()
                    {
                        let f = &self.funcs[id];
                        let (name, nparams, captures) =
                            (f.name.clone(), f.params.len(), f.captures.clone());
                        let mut a = Vec::new();
                        for k in 0..nparams {
                            a.push(match args.get(k) {
                                Some(x) => self.num(x)?,
                                None => lit(f64::NAN),
                            });
                        }
                        for (cap, ty) in &captures {
                            let v = self
                                .scopes
                                .iter()
                                .rev()
                                .flat_map(|s| s.values())
                                .find(|v| v.name == *cap)
                                .cloned();
                            let v = v.unwrap_or(Var {
                                name: cap.clone(),
                                ty: ty.clone(),
                                mutable: false,
                                func: usize::MAX,
                            });
                            a.push(self.var_ref(&v));
                        }
                        return Ok(Some(format!("{}({})", name, a.join(", "))));
                    }
                }
                let (s, _) = self.expr(x)?;
                format!("_ = {}", s)
            }
            _ => {
                // A bare expression with no effect.
                return Ok(None);
            }
        }))
    }

    fn arg(&mut self, args: &[Expr], k: usize) -> Result<String> {
        match args.get(k) {
            Some(x) => self.num(x),
            None => Ok(lit(f64::NAN)),
        }
    }

    fn block(&mut self, s: &Stmt, out: &mut String, depth: usize) -> Result<()> {
        self.scopes.push(HashMap::new());
        let r = match s {
            Stmt::Block(stmts) => stmts.iter().try_for_each(|s| self.stmt(s, out, depth)),
            other => self.stmt(other, out, depth),
        };
        self.scopes.pop();
        r
    }

    fn stmt(&mut self, s: &Stmt, out: &mut String, depth: usize) -> Result<()> {
        let pad = ind(depth);
        match s {
            Stmt::Empty => {}
            Stmt::Break => {
                let _ = writeln!(out, "{}break;", pad);
            }
            Stmt::Continue => {
                let _ = writeln!(out, "{}continue;", pad);
            }
            Stmt::Decl(is_const, decls) => {
                for (js, init) in decls {
                    match init {
                        Some(Expr::Arrow(params, body)) => self.function(js, params, body)?,
                        Some(Expr::Array(items)) => {
                            let mut vals = Vec::new();
                            for it in items {
                                vals.push(self.num(it)?);
                            }
                            let name = self.declare(js, Ty::Arr(items.len()), !is_const);
                            let _ = writeln!(
                                out,
                                "{}var {} = array<f32, {}>({});",
                                pad,
                                name,
                                items.len(),
                                vals.join(", ")
                            );
                        }
                        Some(x) => {
                            let (val, ty) = self.expr(x)?;
                            let (val, ty) = match ty {
                                Ty::Bool => (val, Ty::Bool),
                                Ty::Num => (val, Ty::Num),
                                Ty::Arr(n) => {
                                    // const b = a; copies the array.
                                    let name = self.declare(js, Ty::Arr(n), !is_const);
                                    let _ = writeln!(out, "{}var {} = {};", pad, name, val);
                                    continue;
                                }
                                Ty::Fn(id) => {
                                    // const f = g; aliases a function.
                                    let func = self.cur_fn();
                                    let name = self.funcs[id].name.clone();
                                    self.scopes.last_mut().unwrap().insert(
                                        js.clone(),
                                        Var {
                                            name,
                                            ty: Ty::Fn(id),
                                            mutable: false,
                                            func,
                                        },
                                    );
                                    continue;
                                }
                            };
                            let wty = if ty == Ty::Bool { "bool" } else { "f32" };
                            let name = self.declare(js, ty, !is_const);
                            let kw = if *is_const { "let" } else { "var" };
                            let _ = writeln!(out, "{}{} {}: {} = {};", pad, kw, name, wty, val);
                        }
                        None => {
                            let name = self.declare(js, Ty::Num, true);
                            let _ = writeln!(out, "{}var {}: f32 = 0.0;", pad, name);
                        }
                    }
                }
            }
            Stmt::Expr(x) => {
                if let Some(s) = self.expr_stmt(x)? {
                    let _ = writeln!(out, "{}{};", pad, s);
                }
            }
            Stmt::If(c, t, f) => {
                let c = self.boolean(c)?;
                let _ = writeln!(out, "{}if ({}) {{", pad, c);
                self.block(t, out, depth + 1)?;
                match f {
                    Some(f) => {
                        let _ = writeln!(out, "{}}} else {{", pad);
                        self.block(f, out, depth + 1)?;
                        let _ = writeln!(out, "{}}}", pad);
                    }
                    None => {
                        let _ = writeln!(out, "{}}}", pad);
                    }
                }
            }
            Stmt::For(init, cond, step, body) => {
                let _ = writeln!(out, "{}{{", pad);
                self.scopes.push(HashMap::new());
                if let Some(init) = init {
                    self.stmt(init, out, depth + 1)?;
                }
                let c = match cond {
                    Some(c) => self.boolean(c)?,
                    None => "true".into(),
                };
                let st = match step {
                    Some(x) => self.expr_stmt(x)?.unwrap_or_default(),
                    None => String::new(),
                };
                let _ = writeln!(out, "{}for (; {}; {}) {{", ind(depth + 1), c, st);
                let _ = writeln!(out, "{}{}", ind(depth + 2), SPEND);
                self.block(body, out, depth + 2)?;
                let _ = writeln!(out, "{}}}", ind(depth + 1));
                self.scopes.pop();
                let _ = writeln!(out, "{}}}", pad);
            }
            Stmt::While(c, body) => {
                let c = self.boolean(c)?;
                let _ = writeln!(out, "{}while ({}) {{", pad, c);
                let _ = writeln!(out, "{}{}", ind(depth + 1), SPEND);
                self.block(body, out, depth + 1)?;
                let _ = writeln!(out, "{}}}", pad);
            }
            Stmt::Block(_) => {
                let _ = writeln!(out, "{}{{", pad);
                self.block(s, out, depth + 1)?;
                let _ = writeln!(out, "{}}}", pad);
            }
            Stmt::Return(v) => {
                if self.stack.len() == 1 {
                    return e("'return' in formation code isn't supported");
                }
                match v {
                    Some(x) => {
                        let (val, ty) = self.expr(x)?;
                        let ctx = self.stack.last_mut().unwrap();
                        let ty = match (&ctx.ret, ty) {
                            (None, t) => t,
                            (Some(Ty::Bool), Ty::Bool) => Ty::Bool,
                            _ => Ty::Num,
                        };
                        if ty == Ty::Num && ctx.ret == Some(Ty::Bool) {
                            return e("a function returns both conditions and numbers");
                        }
                        ctx.ret = Some(ty.clone());
                        let val = if ty == Ty::Num { self.num(x)? } else { val };
                        let _ = writeln!(out, "{}return {};", pad, val);
                    }
                    None => {
                        let _ = writeln!(out, "{}return;", pad);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Replaces whole-word occurrences of `word`.
fn replace_word(s: &str, word: &str, with: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let w = word.as_bytes();
    let mut i = 0;
    let is_id = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    while i < b.len() {
        if b[i..].starts_with(w)
            && (i == 0 || !is_id(b[i - 1]))
            && (i + w.len() >= b.len() || !is_id(b[i + w.len()]))
        {
            out.push_str(with);
            i += w.len();
        } else {
            out.push(b[i] as char);
            i += 1;
        }
    }
    out
}
