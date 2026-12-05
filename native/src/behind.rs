//! Each window's border coloured by the wallpaper behind it.
//!
//! Every 50 ms per screen, the wallpaper as it's shown comes here: the final pass drawn
//! again at about 320 pixels wide (so with the brightness setting, dimming with the screen,
//! soft highlights, bloom, trails, the background and the vignette, but not the shading
//! behind windows), riding on a frame so nothing waits for the GPU. With it comes
//! Hyprland's window list (asked again only after a window event, or every half second),
//! on a thread of their own so no frame waits on Hyprland. For every window showing on
//! that screen, 48 points round its frame each take the colour of the pixels right behind
//! them: the hue there, at a brightness following how bright it looks (see `energy_of`),
//! so particles light that part of the border and black behind leaves it just above
//! black. Then the gradient Hyprland can draw that comes closest to all 48 at once, by
//! least squares: its most stops (ten), evenly spaced along one of twelve directions, laid
//! out in the window's own normalised coordinates exactly as Hyprland's border shader lays
//! them (see `fit_window`). The window gets that gradient as its own active border, and a
//! quieter version as its inactive border (Hyprland's per-window `set_prop`), so each part
//! of each window's frame shows what's behind it. Hyprland's own border animation fades
//! each change in.
//!
//! On the lock screen (with `lock_screen`, the wallpaper drawn over the lock), a simpler
//! fit (up to four stops along one of four directions; see `fit_keeping`) runs on the lock
//! screen's password field instead, kept vivid (never darker than
//! the plugin takes) so the field always stands out, and goes straight to the lock screen
//! plugin over the shell's own socket (`lock omasimBorder "#rrggbb ... 90deg"`) when it
//! changes, and at least once a second. No file: nothing on disk for another program to
//! swap or grow under the lock screen. The plugin checks every value, and returns to the
//! theme's border on unlocking or when the calls stop.
//!
//! Hyprland can't clear a per-window colour once set, so turning this off (or a theme
//! switch) gives every window its border colours back by setting them to Hyprland's
//! current global ones.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How quickly a border follows what's behind it: a change is two thirds of the way there
/// after this long, however often the wallpaper is read. OMASIM_EASE overrides it (and
/// OMASIM_GAP, OMASIM_DRIFT the send rules below), for measuring.
fn tau() -> f64 {
    tunable("OMASIM_EASE", 0.05)
}

fn tunable(name: &str, default: f64) -> f64 {
    static CACHE: std::sync::Mutex<Vec<(String, f64)>> = std::sync::Mutex::new(Vec::new());
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, v)) = c.iter().find(|(n, _)| n == name) {
        return *v;
    }
    let v = std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| (0.0..=10.0).contains(v))
        .unwrap_or(default);
    c.push((name.to_string(), v));
    v
}
/// Changes sent to Hyprland, in 8-bit levels of any channel of any stop: one this big
/// at once, a smaller one (particles drifting past) at most every `DRIFT`, and one below
/// `STEP` not at all. Each send has Hyprland run a little Lua and restart its fade, so the
/// borders answer a real change of colour straight away and cost no more than before
/// the rest of the time.
const BIG: i32 = 16;
const STEP: i32 = 4;
fn drift() -> Duration {
    Duration::from_secs_f64(tunable("OMASIM_DRIFT", 0.5))
}
/// Not more often than this, however much changes.
fn ghost_passes() -> usize {
    tunable("OMASIM_GHOST_PASSES", 2.0) as usize
}
fn ghost_weight() -> f64 {
    tunable("OMASIM_GHOST_WEIGHT", 3.0)
}
fn gap() -> Duration {
    Duration::from_secs_f64(tunable("OMASIM_GAP", 0.15))
}
/// The lock screen hears at least this often, changed or not (it falls back to the
/// theme's border after 4 s without a word).
const LOCK_BEAT: Duration = Duration::from_secs(1);
/// Hyprland's monitors and windows, asked again after a window event (see
/// `layout_changed`), or after this long: floating windows move without one.
const LAYOUT_AGE: Duration = Duration::from_millis(500);

/// Hyprland's monitors and windows, shared between the readings that use them.
type Layout = Rc<(Vec<Monitor>, Vec<Client>)>;

static LAYOUT_GEN: AtomicU64 = AtomicU64::new(0);

/// A window opened, closed, moved or changed workspace (from Hyprland's events).
pub fn layout_changed() {
    LAYOUT_GEN.fetch_add(1, Ordering::Relaxed);
}

/// Gradient stops per border (Hyprland takes up to 10).
const STOPS: usize = 4;
/// The directions tried, in degrees: Hyprland's 180° and up are these reversed.
const ANGLES: [u32; 4] = [0, 45, 90, 135];

pub enum Job {
    /// A probe of one screen's wallpaper (RGBA, `w` by `h`) and the screen's name.
    Frame {
        head: String,
        px: Vec<u8>,
        w: u32,
        h: u32,
        /// Locked: colour the lock screen's password field, not the windows.
        locked: bool,
        /// `focus_borders` on: Some, with the accent of what the screen shows (None
        /// inside: not known, so Hyprland's own active colour). Off: None, the borders
        /// as before (unfocused ones only a little quieter).
        focus: Option<Option<[u8; 3]>>,
        /// The share of the live colours' brightness the other windows' borders keep,
        /// with `focus` (see `Config::unfocused_share`).
        unfocused: f64,
    },
    /// Every window's border colours back to Hyprland's global ones.
    Reset,
}

/// The thread that colours borders, fed through `send`.
pub struct Worker {
    tx: mpsc::Sender<Job>,
}

impl Worker {
    pub fn start() -> Worker {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("omasim-borders".into())
            .spawn(move || {
                let mut state = State::default();
                while let Ok(mut job) = rx.recv() {
                    // Only the newest frame of each screen matters.
                    while let Ok(next) = rx.try_recv() {
                        if matches!(next, Job::Reset) || matches!(job, Job::Frame { .. }) {
                            job = next;
                        }
                    }
                    match job {
                        Job::Frame {
                            head,
                            px,
                            w,
                            h,
                            locked: true,
                            ..
                        } => state.lock_field(&head, &px, w, h),
                        Job::Frame {
                            head,
                            px,
                            w,
                            h,
                            focus,
                            unfocused,
                            ..
                        } => {
                            state.unfocused = unfocused.clamp(0.0, 1.0);
                            state.focus = focus.map(|a| {
                                a.or_else(|| {
                                    global("general:col.active_border")
                                        .and_then(|g| first_colour(&g))
                                })
                                .unwrap_or([200, 200, 200])
                                .map(f64::from)
                            });
                            state.frame(&head, &px, w, h)
                        }
                        Job::Reset => state.reset(),
                    }
                }
            })
            .expect("spawning the border thread");
        Worker { tx }
    }

    pub fn send(&self, job: Job) {
        let _ = self.tx.send(job);
    }
}

#[derive(Default)]
struct State {
    /// Per window address: the last fit (for smoothing) and the Lua last sent.
    windows: HashMap<String, WinBorder>,
    /// Per screen: the lock screen field's border, and when the plugin last heard.
    lock: HashMap<String, (Border, Instant)>,
    /// Hyprland's monitors and windows, when they were asked for, at which event count.
    layout: Option<(Instant, u64, Layout)>,
    trace: Option<bool>,
    /// The reading being fitted, summed up (see `Sat`).
    sat: Sat,
    /// `focus_borders`: the accent (0 to 255) the focused border leans on (see `focused`).
    focus: Option<[f64; 3]>,
    /// `unfocused_brightness` as it applies (see `Grad::focus_gradients`).
    unfocused: f64,
}

/// A window's border: Hyprland's most stops, evenly spaced along one of `WANGLES`.
const WSTOPS: usize = 10;
/// Directions tried, 15 degrees apart over half a turn (the other half are the same
/// gradients with the stops reversed).
const WANGLES: [u32; 12] = [0, 15, 30, 45, 60, 75, 90, 105, 120, 135, 150, 165];
/// Points read round a window's frame, per side: about one every 8 pixels of the reading
/// (30 on screen) for a window half the screen wide, so a gap in the particles as narrow
/// as that is seen.
const PER_SIDE: usize = 24;

/// A window's border colours (0 to 255), active and inactive, along one direction.
#[derive(Clone, Copy, Debug)]
struct Grad {
    angle: u32,
    active: [[f64; 3]; WSTOPS],
    inactive: [[f64; 3]; WSTOPS],
}

impl Grad {
    fn stops(&self) -> [[u8; 3]; WSTOPS] {
        self.active
            .map(|c| c.map(|v| v.round().clamp(0.0, 255.0) as u8))
    }

    /// set_prop's form for one of the two (its first word is skipped: see `global`).
    fn gradient(&self, active: bool) -> String {
        let (cols, a) = if active {
            (&self.active, 0xee)
        } else {
            (&self.inactive, 0xbb)
        };
        let stops: Vec<String> = cols
            .iter()
            .map(|c| {
                let c = c.map(|v| v.round().clamp(0.0, 255.0) as u8);
                format!("rgba({:02x}{:02x}{:02x}{:02x})", c[0], c[1], c[2], a)
            })
            .collect();
        format!("x {} {}deg", stops.join(" "), self.angle)
    }

    /// With `focus_borders`: the focused border (from the active stops) never darker than
    /// a border needs to be seen, leaning on `accent` where nothing behind lights it (see
    /// `focused`); every other window's border in the live colours at `share` of their
    /// brightness (`unfocused_brightness`: every channel scaled alike, so hue and
    /// saturation stay, a step behind the focused one where a busy formation lights both).
    fn focus_gradients(&self, accent: [f64; 3], share: f64) -> (String, String) {
        let act: [[f64; 3]; WSTOPS] = self.active.map(|c| focused(c, accent));
        let ina: [[f64; 3]; WSTOPS] = self.active.map(|c| c.map(|v| v * share));
        let form = |cols: &[[f64; 3]; WSTOPS], a: u8| {
            let stops: Vec<String> = cols
                .iter()
                .map(|c| {
                    let c = c.map(|v| v.round().clamp(0.0, 255.0) as u8);
                    format!("rgba({:02x}{:02x}{:02x}{:02x})", c[0], c[1], c[2], a)
                })
                .collect();
            format!("x {} {}deg", stops.join(" "), self.angle)
        };
        (form(&act, 0xee), form(&ina, 0xee))
    }

    /// Eases up towards the new reading by time (see `Fit::ease_from`), but goes down at
    /// once: a border never stays lit after what lit it has gone. A new direction starts
    /// afresh.
    fn ease_from(&mut self, prev: &Grad, dt: f64, tau: f64) {
        if prev.angle != self.angle {
            return;
        }
        let a = 1.0 - (-dt.clamp(0.0, 5.0) / tau).exp();
        let up = |old: f64, new: f64| {
            if new < old {
                new
            } else {
                old * (1.0 - a) + new * a
            }
        };
        for k in 0..WSTOPS {
            for c in 0..3 {
                self.active[k][c] = up(prev.active[k][c], self.active[k][c]);
                self.inactive[k][c] = up(prev.inactive[k][c], self.inactive[k][c]);
            }
        }
    }
}

/// A window's border as last read and sent.
struct WinBorder {
    grad: Grad,
    at: Instant,
    sent: Option<(u32, [[u8; 3]; WSTOPS], Instant)>,
}

impl WinBorder {
    /// The new reading, eased in by how long since the last.
    fn update(prev: Option<&WinBorder>, mut grad: Grad, now: Instant) -> WinBorder {
        if let Some(p) = prev {
            grad.ease_from(&p.grad, now.duration_since(p.at).as_secs_f64(), tau());
        }
        WinBorder {
            grad,
            at: now,
            sent: prev.and_then(|p| p.sent),
        }
    }

    /// Whether to send now (see `BIG`).
    fn changed(&self, now: Instant) -> bool {
        let stops = self.grad.stops();
        match &self.sent {
            Some((a, s, at)) if *a == self.grad.angle => {
                let most = s
                    .iter()
                    .zip(&stops)
                    .flat_map(|(x, y)| (0..3).map(move |c| (x[c] as i32 - y[c] as i32).abs()))
                    .max()
                    .unwrap_or(0);
                // How far any part has gone dark since: that goes out without waiting, so
                // nothing stays lit over what's no longer there.
                let down = s
                    .iter()
                    .zip(&stops)
                    .flat_map(|(x, y)| (0..3).map(move |c| x[c] as i32 - y[c] as i32))
                    .max()
                    .unwrap_or(0);
                let since = now.duration_since(*at);
                down >= BIG || (most >= BIG && since >= gap()) || (most >= STEP && since >= drift())
            }
            _ => true,
        }
    }
}

/// A reading as `behind_point` takes it: its size and pixels (RGBA), the buffer kept from
/// one reading to the next.
#[derive(Default)]
struct Sat {
    w: usize,
    h: usize,
    px: Vec<u8>,
    /// The reading in cells of CELL x CELL pixels, for `zone`.
    cells: Vec<Cell>,
    cw: usize,
}

/// Cells of the reading `zone` counts in, CELL pixels each way.
const CELL: usize = 4;
/// A pixel this bright (brightest channel, of 255) is a particle, not haze.
const DOT: u8 = 64;
/// How far round a point `zone` looks, in bands (a band is `behind_point`'s reach).
const ZONE_REACH: f64 = 2.5;
/// The most a field of dots lights a border, against particles right behind it, and the
/// share of cells with a particle in that lights it that much.
const ZONE_LIGHT: f64 = 0.6;
const ZONE_FULL: f64 = 0.25;

/// One cell of a reading: its brightest pixel, and its colour weighted by brightness.
#[derive(Clone, Copy, Default)]
struct Cell {
    peak: u8,
    col: [u32; 3],
    weight: u32,
}

impl Sat {
    #[cfg(test)]
    fn new(px: &[u8], w: u32, h: u32) -> Sat {
        let mut s = Sat::default();
        s.fill(px, w, h);
        s
    }

    fn fill(&mut self, px: &[u8], w: u32, h: u32) {
        (self.w, self.h) = (w as usize, h as usize);
        self.px.clear();
        self.px
            .extend_from_slice(&px[..px.len().min(self.w * self.h * 4)]);
        self.px.resize(self.w * self.h * 4, 0);
        // The cells, for `zone`.
        self.cw = self.w.div_ceil(CELL);
        let ch = self.h.div_ceil(CELL);
        self.cells.clear();
        self.cells.resize(self.cw * ch, Cell::default());
        // An empty reading (nothing to chunk; no cells either).
        if self.w == 0 {
            return;
        }
        for (y, line) in self.px.chunks_exact(self.w * 4).enumerate() {
            let row = &mut self.cells[(y / CELL) * self.cw..][..self.cw];
            for (c, run) in row.iter_mut().zip(line.chunks(CELL * 4)) {
                // Summed here, then added to the cell once per run.
                let (mut peak, mut r, mut g, mut b, mut wsum) = (c.peak, 0u32, 0u32, 0u32, 0u32);
                for p in run.as_chunks::<4>().0 {
                    let m = p[0].max(p[1]).max(p[2]);
                    peak = peak.max(m);
                    let mm = m as u32;
                    r += mm * p[0] as u32;
                    g += mm * p[1] as u32;
                    b += mm * p[2] as u32;
                    wsum += mm;
                }
                c.peak = peak;
                c.col[0] += r;
                c.col[1] += g;
                c.col[2] += b;
                c.weight += wsum;
            }
        }
    }
}

/// The field of particles round the point (u, v) of a window's frame, further out than
/// `behind_point` looks (ZONE_REACH bands each way, inside `clip`): the share of its
/// cells with a particle in (not haze), how bright those particles are on average (0 to
/// 1), and their colour. A border in a field of scattered dots glows with it all along,
/// where `behind_point` alone sees each gap between dots as black. None when there's no
/// particle there at all.
fn zone(sat: &Sat, rect: [f64; 4], clip: [f64; 4], u: f64, v: f64) -> Option<([f64; 3], f64, f64)> {
    let reach = (sat.w as f64 * 0.02).max(3.0) * ZONE_REACH;
    let (cx, cy) = (
        rect[0] + u * (rect[2] - rect[0]),
        rect[1] + v * (rect[3] - rect[1]),
    );
    let ch = sat.cells.len() / sat.cw.max(1);
    // Cells whose centres are inside both the square round the point and the clip.
    let half = CELL as f64 / 2.0;
    let first = |lo: f64| ((lo - half) / CELL as f64).ceil().max(0.0) as usize;
    let end = |hi: f64, n: usize| {
        (((hi - half) / CELL as f64).floor() + 1.0).clamp(0.0, n as f64) as usize
    };
    let (i0, i1) = (
        first((cx - reach).max(clip[0])),
        end((cx + reach).min(clip[2]), sat.cw),
    );
    let (j0, j1) = (
        first((cy - reach).max(clip[1])),
        end((cy + reach).min(clip[3]), ch),
    );
    let (mut n, mut lit, mut peak, mut col, mut weight) = (0u32, 0u32, 0u32, [0u64; 3], 0u64);
    for j in j0..j1 {
        for i in i0..i1.max(i0) {
            let c = sat.cells[j * sat.cw + i];
            n += 1;
            if c.peak >= DOT {
                lit += 1;
                peak += c.peak as u32;
                for (sum, &v) in col.iter_mut().zip(&c.col) {
                    *sum += v as u64;
                }
                weight += c.weight as u64;
            }
        }
    }
    if lit == 0 || weight == 0 {
        return None;
    }
    let colour = col.map(|c| c as f64 / 255.0 / weight as f64);
    Some((
        colour,
        lit as f64 / n as f64,
        peak as f64 / 255.0 / lit as f64,
    ))
}

/// A border colour for a field of dots (see `zone`): lit by how much of the field has
/// particles and how bright they are, softer than particles right behind the point.
fn paint_zone(colour: [f64; 3], share: f64, peak: f64, active: bool) -> [f64; 3] {
    paint_light(
        colour,
        (share / ZONE_FULL).min(1.0).sqrt() * (peak / 0.5).min(1.0) * ZONE_LIGHT,
        peak,
        active,
    )
}

/// The brighter of two border colours (by their brightest channel).
fn brighter(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    if b[0].max(b[1]).max(b[2]) > a[0].max(a[1]).max(a[2]) {
        b
    } else {
        a
    }
}

/// What is right behind the point (u, v) of a window's frame: the pixels within a band's
/// width of it each way, inside `clip` (the part of the screen not under the bar: x0, y0,
/// x1, y1). Their colour (brightness-weighted, or plain where next to nothing is drawn),
/// how bright they look (see `energy_of`), and the brightest of them (0 to 1). None when
/// none of it is seen.
fn behind_point(
    sat: &Sat,
    rect: [f64; 4],
    clip: [f64; 4],
    u: f64,
    v: f64,
) -> Option<([f64; 3], f64, f64)> {
    let band = (sat.w as f64 * 0.02).max(3.0);
    let (cx, cy) = (
        rect[0] + u * (rect[2] - rect[0]),
        rect[1] + v * (rect[3] - rect[1]),
    );
    // Pixels whose centres are inside both the square round the point and the clip.
    let lo = |a: f64, c: f64| (a.max(0.0) as usize).max((c - 0.5).max(0.0).ceil() as usize);
    let hi = |a: f64, c: f64, n: usize| {
        ((a.max(0.0) as usize).min(n)).min(((c - 0.5).floor() + 1.0).max(0.0) as usize)
    };
    let (x0, x1) = (lo(cx - band, clip[0]), hi(cx + band, clip[2], sat.w));
    let (y0, y1) = (lo(cy - band, clip[1]), hi(cy + band, clip[3], sat.h));
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    // Whole numbers while adding up: the pixels are bytes.
    let (mut col, mut plain, mut wsum, mut sq, mut peak) = ([0u64; 3], [0u64; 3], 0u64, 0u64, 0u8);
    for y in y0..y1 {
        let line = &sat.px[(y * sat.w + x0) * 4..(y * sat.w + x1) * 4];
        for p in line.as_chunks::<4>().0 {
            let m = p[0].max(p[1]).max(p[2]);
            let mm = m as u64;
            for c in 0..3 {
                col[c] += mm * p[c] as u64;
                plain[c] += p[c] as u64;
            }
            wsum += mm;
            sq += mm * mm;
            peak = peak.max(m);
        }
    }
    let n = ((x1 - x0) * (y1 - y0)) as f64;
    let wsum_f = wsum as f64 / 255.0;
    let colour = if wsum_f > 0.02 {
        col.map(|c| c as f64 / 255.0 / wsum as f64)
    } else {
        plain.map(|c| c as f64 / 255.0 / n)
    };
    Some((
        colour,
        (sq as f64 / (255.0 * 255.0) / n).sqrt(),
        peak as f64 / 255.0,
    ))
}

/// A border colour (0 to 255) for a colour behind it and how bright that looks: the hue
/// kept, made vivid enough to read as a border, at a lightness following the brightness
/// (black behind gives a border as near black; see `light_of`). Inactive is quieter.
///
/// `peak` (the brightest pixel behind, 0 to 1) caps it: never much brighter than anything
/// there, so a plain dark background or a dim patch of glow gives a border about as dark
/// as it looks, while a few bright dots on black still light it.
fn paint(colour: [f64; 3], energy: f64, peak: f64, active: bool) -> [f64; 3] {
    // Haze with no particle in it (the last of a trail, the edge of the bloom: nothing
    // brighter than 0.08) is nothing; a particle at 0.16 or more counts in full.
    let haze = ((peak - 0.08) / 0.08).clamp(0.0, 1.0);
    paint_light(
        colour,
        light_of(energy) * haze * haze * (3.0 - 2.0 * haze),
        peak,
        active,
    )
}

/// A border colour for a colour behind it at a light of `e` (0 to 1), capped by `peak`
/// as `paint` says.
fn paint_light(colour: [f64; 3], e: f64, peak: f64, active: bool) -> [f64; 3] {
    let (h, s, _) = to_hsl(colour);
    let (s, l) = if active {
        ((s * 1.2).min(0.95), 0.65 * e)
    } else {
        ((s * 0.8).min(0.7), 0.40 * e)
    };
    // At full saturation the brightest channel is about twice the lightness.
    let l = l.min(peak * 0.6);
    crate::colors::hsl(h, s, l).map(|v| v as f64)
}

/// The least relative luminance a focused border has: about a mid grey, so it reads on a
/// dark wallpaper whatever its hue (a dark blue at the same lightness as a yellow looks
/// far darker, so lightness alone isn't enough).
const FOCUS_LUMINANCE: f64 = 0.16;
/// Relative luminance (WCAG) of a colour in 0 to 255.
fn luminance(c: [f64; 3]) -> f64 {
    let lin = |v: f64| {
        let v = (v / 255.0).clamp(0.0, 1.0);
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
}

/// The focused border's colour for a live one: as it is when it's bright enough to see;
/// darker than that, mixed towards `accent` (black behind gives the accent itself), then
/// lifted in lightness, keeping its hue, until it reaches `FOCUS_LUMINANCE`.
fn focused(live: [f64; 3], accent: [f64; 3]) -> [f64; 3] {
    let y = luminance(live);
    if y >= FOCUS_LUMINANCE {
        return live;
    }
    let t = 1.0 - y / FOCUS_LUMINANCE;
    let mixed: [f64; 3] = std::array::from_fn(|c| live[c] * (1.0 - t) + accent[c] * t);
    let (h, s, mut l) = to_hsl(mixed.map(|v| v / 255.0));
    let mut out = mixed;
    while luminance(out) < FOCUS_LUMINANCE && l < 0.95 {
        l = (l + 0.02).min(0.95);
        out = crate::colors::hsl(h, s, l).map(f64::from);
    }
    out
}

/// The first colour of a gradient in set_prop's form, as `global` gives it ("x
/// rgba(rrggbbaa) … 45deg").
fn first_colour(g: &str) -> Option<[u8; 3]> {
    let word = g.split_whitespace().find(|w| w.starts_with("rgba("))?;
    let hex = word.trim_start_matches("rgba(").trim_end_matches(')');
    crate::colors::parse_hex(hex.get(..6)?)
}

/// How bright the picture is behind a border (see `energy_of`), 0 to 1. Empty space
/// (under 0.015: the background, at most a trace of bloom) gives 0, so the border goes
/// fully black; any particles at all lift it at once, so a dim patch
/// of glow or a few dark dots read as dark colour rather than black; busy patches and up
/// give the brightest border.
fn light_of(energy: f64) -> f64 {
    ((energy - 0.015) / 0.485).clamp(0.0, 1.0).powf(0.6)
}

/// The colours along `angle` that come closest to `targets` (points round the frame and
/// the colour each should show), by least squares, with a light pull between neighbouring
/// stops so one with no point near it follows the others. The colours and what's left of
/// the squared error.
fn solve(targets: &[((f64, f64), [f64; 3])], angle: u32) -> ([[f64; 3]; WSTOPS], f64) {
    solve_weighted(targets, &vec![1.0; targets.len()], angle)
}

/// As `solve`, each target counting as much as its weight.
fn solve_weighted(
    targets: &[((f64, f64), [f64; 3])],
    weights: &[f64],
    angle: u32,
) -> ([[f64; 3]; WSTOPS], f64) {
    let dir = Dir::new(angle);
    let k = WSTOPS;
    let basis = |u: f64, v: f64| {
        let t = dir.progress(u, v) * (k - 1) as f64;
        let i = (t as usize).min(k - 2);
        let f = t - i as f64;
        (i, 1.0 - f, f)
    };
    let mut m = [[0.0f64; WSTOPS]; WSTOPS];
    let mut x = [[0.0f64; 3]; WSTOPS];
    for (&((u, v), c), &wt) in targets.iter().zip(weights) {
        let (i, w0, w1) = basis(u, v);
        for (p, wp) in [(i, w0), (i + 1, w1)] {
            for (q, wq) in [(i, w0), (i + 1, w1)] {
                m[p][q] += wt * wp * wq;
            }
            for ch in 0..3 {
                x[p][ch] += wt * wp * c[ch];
            }
        }
    }
    for i in 0..k {
        let row = &mut m[i];
        for j in [i.wrapping_sub(1), i + 1] {
            if j < k {
                row[i] += 0.05;
                row[j] -= 0.05;
            }
        }
        row[i] += 1e-6;
    }
    // Gauss-Jordan, pivoting on the largest.
    for c in 0..k {
        let piv = (c..k)
            .max_by(|&i, &j| m[i][c].abs().total_cmp(&m[j][c].abs()))
            .unwrap_or(c);
        m.swap(c, piv);
        x.swap(c, piv);
        let d = m[c][c];
        if d.abs() < 1e-12 {
            continue;
        }
        for r in 0..k {
            if r != c {
                let f = m[r][c] / d;
                if f != 0.0 {
                    let row = m[c];
                    for (cc, v) in m[r].iter_mut().enumerate() {
                        *v -= f * row[cc];
                    }
                    let xr = x[c];
                    for ch in 0..3 {
                        x[r][ch] -= f * xr[ch];
                    }
                }
            }
        }
    }
    let stops: [[f64; 3]; WSTOPS] = std::array::from_fn(|i| {
        let d = if m[i][i].abs() < 1e-12 { 1.0 } else { m[i][i] };
        x[i].map(|v| (v / d).clamp(0.0, 255.0))
    });
    let mut left = 0.0;
    for (&((u, v), c), &wt) in targets.iter().zip(weights) {
        let (i, w0, w1) = basis(u, v);
        for ch in 0..3 {
            left += wt * (stops[i][ch] * w0 + stops[i + 1][ch] * w1 - c[ch]).powi(2);
        }
    }
    (stops, left)
}

/// The squared distance of `stops` from `targets`.
fn misfit(stops: &[[f64; 3]; WSTOPS], targets: &[((f64, f64), [f64; 3])], angle: u32) -> f64 {
    let dir = Dir::new(angle);
    targets
        .iter()
        .map(|&((u, v), c)| {
            let t = dir.progress(u, v) * (WSTOPS - 1) as f64;
            let i = (t as usize).min(WSTOPS - 2);
            let f = t - i as f64;
            (0..3)
                .map(|ch| (stops[i][ch] * (1.0 - f) + stops[i + 1][ch] * f - c[ch]).powi(2))
                .sum::<f64>()
        })
        .sum()
}

/// How far past what's behind it a border may show at any point read (0 to 255, each
/// channel): rounding, no more.
const OVER: f64 = 2.0;

/// Lowers `stops` until no point of `targets` shows more than `OVER` past its colour, in
/// any channel. A point's colour is a blend of two neighbouring stops; the excess comes
/// off them in proportion to how much each makes of it (the smallest change that takes
/// it off the point exactly), so the rest of the border keeps as much light as it can.
/// Lowering only ever lowers other points, so it settles in a few passes.
fn hold_down(stops: &mut [[f64; 3]; WSTOPS], targets: &[((f64, f64), [f64; 3])], angle: u32) {
    let dir = Dir::new(angle);
    for _ in 0..4 {
        let mut any = false;
        for &((u, v), c) in targets {
            let t = dir.progress(u, v) * (WSTOPS - 1) as f64;
            let i = (t as usize).min(WSTOPS - 2);
            let f = t - i as f64;
            let (w0, w1) = (1.0 - f, f);
            let norm = w0 * w0 + w1 * w1;
            for ch in 0..3 {
                let shown = stops[i][ch] * w0 + stops[i + 1][ch] * w1;
                let over = shown - (c[ch] + OVER);
                if over > 1e-6 {
                    any = true;
                    stops[i][ch] = (stops[i][ch] - over * w0 / norm).max(0.0);
                    stops[i + 1][ch] = (stops[i + 1][ch] - over * w1 / norm).max(0.0);
                }
            }
        }
        if !any {
            break;
        }
    }
}

/// A window's border fitted to what is behind its frame: the colour behind each of
/// `PER_SIDE` points a side, and the gradient (direction and `WSTOPS` colours) that comes
/// closest to them all (parts of the frame with nothing seen behind them, such as under
/// the bar, follow their neighbours). The direction `keep` (the border's last) stays
/// unless another fits clearly better, so the border doesn't swing between two. None
/// when nothing round the frame is seen.
#[cfg(test)]
fn fit_window(
    px: &[u8],
    w: u32,
    h: u32,
    rect: [f64; 4],
    clip: [f64; 4],
    keep: Option<u32>,
) -> Option<Grad> {
    fit_window_on(&Sat::new(px, w, h), rect, clip, keep)
}

/// As `fit_window`, on a reading already summed up.
fn fit_window_on(sat: &Sat, rect: [f64; 4], clip: [f64; 4], keep: Option<u32>) -> Option<Grad> {
    let w = sat.w;
    // The dot-field glow (OMASIM_ZONE=0 leaves it out, for comparing).
    let zones = tunable("OMASIM_ZONE", 1.0) > 0.0;
    if rect[2] - rect[0] < 1.0 || rect[3] - rect[1] < 1.0 {
        return None;
    }
    let mut active = vec![];
    let mut inactive = vec![];
    let mut at = vec![];
    for i in 0..PER_SIDE {
        let t = (i as f64 + 0.5) / PER_SIDE as f64;
        for (u, v) in [(t, 0.0), (t, 1.0), (0.0, t), (1.0, t)] {
            if let Some((c, e, p)) = behind_point(sat, rect, clip, u, v) {
                let (mut a, mut b) = (paint(c, e, p, true), paint(c, e, p, false));
                // In a field of dots, it glows with the field, gaps and all.
                if let Some((zc, share, zp)) = zone(sat, rect, clip, u, v).filter(|_| zones) {
                    a = brighter(a, paint_zone(zc, share, zp, true));
                    b = brighter(b, paint_zone(zc, share, zp, false));
                }
                active.push(((u, v), a));
                inactive.push(((u, v), b));
                at.push((
                    rect[0] + u * (rect[2] - rect[0]),
                    rect[1] + v * (rect[3] - rect[1]),
                ));
            }
        }
    }
    if active.is_empty() {
        return None;
    }
    // The most each point may show: what's behind it, or round a corner, what's behind
    // the points just past the corner (within two bands), since a gradient lighting one
    // side up to a corner carries a little light round it. Along a side, nothing but
    // what's behind the point itself: no light spills into a gap in the particles.
    let near = 2.0 * (w as f64 * 0.02).max(3.0);
    let side = |(u, v): (f64, f64)| {
        if v == 0.0 {
            0
        } else if v == 1.0 {
            1
        } else if u == 0.0 {
            2
        } else {
            3
        }
    };
    let caps = |targets: &[((f64, f64), [f64; 3])]| -> Vec<((f64, f64), [f64; 3])> {
        let corners = [
            (rect[0], rect[1]),
            (rect[2], rect[1]),
            (rect[0], rect[3]),
            (rect[2], rect[3]),
        ];
        let by_corner = |x: f64, y: f64| {
            corners
                .iter()
                .any(|&(cx, cy)| (x - cx).hypot(y - cy) <= near)
        };
        targets
            .iter()
            .zip(&at)
            .map(|(&(uv, c0), &(x, y))| {
                let mut most = c0;
                if !by_corner(x, y) {
                    return (uv, most);
                }
                for (&(uv2, c), &(x2, y2)) in targets.iter().zip(&at) {
                    if side(uv2) != side(uv) && (x - x2).hypot(y - y2) <= near {
                        for ch in 0..3 {
                            most[ch] = most[ch].max(c[ch]);
                        }
                    }
                }
                (uv, most)
            })
            .collect()
    };
    let (cap_active, cap_inactive) = (caps(&active), caps(&inactive));
    // The direction that keeps closest to what's behind once held within those caps,
    // from the three that fit best before it (and the border's last).
    let mut tried: Vec<(f64, u32, [[f64; 3]; WSTOPS])> = WANGLES
        .iter()
        .map(|&angle| {
            let (stops, left) = solve(&active, angle);
            (left, angle, stops)
        })
        .collect();
    tried.sort_by(|a, b| a.0.total_cmp(&b.0));
    let kept = tried
        .iter()
        .position(|t| Some(t.1) == keep)
        .filter(|&i| i >= 3);
    if let Some(i) = kept {
        tried.swap(3, i);
    }
    tried.truncate(if kept.is_some() { 4 } else { 3 });
    let mut best: Option<(f64, u32, [[f64; 3]; WSTOPS])> = None;
    for (_, angle, mut stops) in tried {
        if tunable("OMASIM_HOLD", 1.0) > 0.0 {
            hold_down(&mut stops, &cap_active, angle);
        }
        let left = misfit(&stops, &active, angle);
        let score = if keep == Some(angle) {
            left * 0.85
        } else {
            left
        };
        if best.as_ref().is_none_or(|(b, _, _)| score < *b) {
            best = Some((score, angle, stops));
        }
    }
    let (_, angle, mut act) = best?;
    // Light where it's dark behind stands out far more than a little less light where
    // particles are, so parts of the frame the fit lights well past what's behind them
    // count for more, and it's fitted again (twice). "Well past": a dim patch isn't held
    // to black for being a little over.
    let mut weights = vec![1.0; active.len()];
    for _ in 0..ghost_passes() {
        let dir = Dir::new(angle);
        for (wt, &((u, v), c)) in weights.iter_mut().zip(&active) {
            let t = dir.progress(u, v) * (WSTOPS - 1) as f64;
            let i = (t as usize).min(WSTOPS - 2);
            let f = t - i as f64;
            let shown = (0..3)
                .map(|ch| act[i][ch] * (1.0 - f) + act[i + 1][ch] * f)
                .fold(0.0, f64::max);
            let behind = c[0].max(c[1]).max(c[2]);
            if shown > behind * 1.25 + 20.0 {
                *wt *= ghost_weight();
            }
        }
        act = solve_weighted(&active, &weights, angle).0;
    }
    let (mut ina, _) = solve_weighted(&inactive, &weights, angle);
    // Then a hard rule: nowhere it's read is the border lit past what's behind it (or
    // right next to it).
    if tunable("OMASIM_HOLD", 1.0) > 0.0 {
        hold_down(&mut act, &cap_active, angle);
        hold_down(&mut ina, &cap_inactive, angle);
    }
    Some(Grad {
        angle,
        active: act,
        inactive: ina,
    })
}

/// One border: its eased fit, when it was read, and the colours last sent and when.
struct Border {
    fit: Fit,
    at: Instant,
    sent: Option<(u32, [[u8; 3]; STOPS], Instant)>,
}

impl Border {
    /// Eases the new reading in, by how long since the last.
    fn update(prev: Option<&Border>, mut fit: Fit, now: Instant) -> Border {
        let sent = prev.and_then(|p| p.sent);
        if let Some(p) = prev {
            fit.ease_from(&p.fit, now.duration_since(p.at).as_secs_f64());
        }
        Border { fit, at: now, sent }
    }

    /// Whether `stops` (at `angle`) differ enough from what was last sent to send now.
    fn changed(&self, angle: u32, stops: &[[u8; 3]; STOPS], now: Instant) -> bool {
        match &self.sent {
            Some((a, s, at)) if *a == angle => {
                let most = s
                    .iter()
                    .zip(stops)
                    .flat_map(|(x, y)| (0..3).map(move |c| (x[c] as i32 - y[c] as i32).abs()))
                    .max()
                    .unwrap_or(0);
                let since = now.duration_since(*at);
                (most >= BIG && since >= gap()) || (most >= STEP && since >= drift())
            }
            _ => true,
        }
    }
}

impl State {
    /// Hyprland's monitors and windows, asked again only after a window event or once
    /// they're `LAYOUT_AGE` old.
    fn layout(&mut self) -> Option<Layout> {
        let count = LAYOUT_GEN.load(Ordering::Relaxed);
        if let Some((at, g, l)) = &self.layout
            && *g == count
            && at.elapsed() < LAYOUT_AGE
        {
            return Some(l.clone());
        }
        let l = Rc::new(layout()?);
        self.layout = Some((Instant::now(), count, l.clone()));
        Some(l)
    }

    fn frame(&mut self, head: &str, px: &[u8], w: u32, h: u32) {
        let trace = *self
            .trace
            .get_or_insert_with(|| std::env::var_os("OMASIM_TRACE_COLORS").is_some());
        let now = Instant::now();
        let Some(l) = self.layout() else {
            if trace {
                eprintln!("omasim: borders: Hyprland's window list isn't available");
            }
            return;
        };
        let (monitors, clients) = (&l.0, &l.1);
        let Some(mon) = monitors.iter().find(|m| m.name == head) else {
            if trace {
                eprintln!("omasim: borders: no monitor called {head}");
            }
            return;
        };
        // Windows that closed since: forget them.
        self.windows
            .retain(|a, _| clients.iter().any(|c| &c.address == a));
        let mut lua = vec![];
        if clients.iter().any(|c| c.on(mon)) {
            self.sat.fill(px, w, h);
        }
        for c in clients.iter().filter(|c| c.on(mon)) {
            let sx = w as f64 / mon.w;
            let sy = h as f64 / mon.h;
            let rect = [
                (c.x - mon.x) * sx,
                (c.y - mon.y) * sy,
                (c.x - mon.x + c.w) * sx,
                (c.y - mon.y + c.h) * sy,
            ];
            // What the bar covers isn't seen, whatever the wallpaper draws there.
            let r = mon.reserved;
            let clip = [
                r[0] * sx,
                r[1] * sy,
                w as f64 - r[2] * sx,
                h as f64 - r[3] * sy,
            ];
            let prev = self.windows.get(&c.address);
            let Some(grad) = fit_window_on(&self.sat, rect, clip, prev.map(|b| b.grad.angle))
            else {
                if trace {
                    eprintln!("omasim: border {}: off the screen", c.address);
                }
                continue;
            };
            let mut b = WinBorder::update(prev, grad, now);
            if b.changed(now) {
                let (active, inactive) = match self.focus {
                    Some(accent) => b.grad.focus_gradients(accent, self.unfocused),
                    None => (b.grad.gradient(true), b.grad.gradient(false)),
                };
                if trace {
                    eprintln!("omasim: border {} {}x{}: {}", c.address, c.w, c.h, active);
                }
                lua.push(set_props(&c.address, &active, &inactive));
                b.sent = Some((b.grad.angle, b.grad.stops(), now));
            }
            self.windows.insert(c.address.clone(), b);
        }
        send(&lua);
    }

    /// The lock screen's password field: centred on the screen, 381 by 67 logical pixels
    /// (the Omarchy lock's own size).
    fn lock_field(&mut self, head: &str, px: &[u8], w: u32, h: u32) {
        let now = Instant::now();
        let Some(l) = self.layout() else {
            return;
        };
        let Some(mon) = l.0.iter().find(|m| m.name == head) else {
            return;
        };
        let (fw, fh) = (381.0, 67.0);
        let (sx, sy) = (w as f64 / mon.w, h as f64 / mon.h);
        let (x0, y0) = ((mon.w - fw) / 2.0, (mon.h - fh) / 2.0);
        let rect = [x0 * sx, y0 * sy, (x0 + fw) * sx, (y0 + fh) * sy];
        let prev = self.lock.get(head);
        let line = match fit_keeping(px, w, h, rect, prev.map(|(b, _)| b.fit.angle)) {
            Some(f) => {
                let mut b = Border::update(prev.map(|(b, _)| b), f, now);
                let stops = b.fit.vivid_stops();
                let heard = prev.map(|(_, t)| *t);
                let beat = heard.is_none_or(|t| now.duration_since(t) >= LOCK_BEAT);
                if !b.changed(b.fit.angle, &stops, now) && !beat {
                    self.lock.insert(head.to_string(), (b, heard.unwrap_or(now)));
                    return;
                }
                let line = b.fit.vivid();
                b.sent = Some((b.fit.angle, stops, now));
                self.lock.insert(head.to_string(), (b, now));
                line
            }
            // Nothing drawn behind the field (the dark heart of a tunnel): the
            // formation's own colours.
            None => match crate::colors::from_pixels(px) {
                Some(p) => {
                    // As bright as the fitted colours: the lock screen takes no darker.
                    let stops: Vec<String> = p
                        .border
                        .iter()
                        .take(STOPS)
                        .map(|&c| {
                            let f = c.map(|v| v as f64 / 255.0);
                            let (h, s, _) = to_hsl(f);
                            let c = crate::colors::hsl(h, s.min(0.95), 0.62);
                            format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
                        })
                        .collect();
                    format!("{} 45deg", stops.join(" "))
                }
                None => return,
            },
        };
        send_lock_border(head, &line);
    }

    fn reset(&mut self) {
        self.windows.clear();
        restore_all();
    }
}

/// Gives every window Hyprland's global border colours back (for `omasim restore-colors`,
/// turning live colours off, and theme switches).
pub fn restore_all() {
    paint_windows(&[]);
}

/// Every window's own border colours: on a monitor listed in `own` (monitor name, its
/// formation's palette), that palette as the active border; everywhere else Hyprland's
/// global colours. Inactive borders always take the global one. Windows on a monitor's
/// other workspaces count as on it, so they're right when that workspace comes up.
pub fn paint_windows(own: &[(String, crate::colors::Palette)]) {
    let Some((monitors, clients)) = layout() else {
        return;
    };
    let (Some(active), Some(inactive)) = (
        global("general:col.active_border"),
        global("general:col.inactive_border"),
    ) else {
        return;
    };
    let lua: Vec<String> = clients
        .iter()
        .map(|c| {
            let mine = monitors
                .iter()
                .find(|m| m.id == c.monitor)
                .and_then(|m| own.iter().find(|(name, _)| *name == m.name))
                .and_then(|(_, p)| palette_prop(p));
            set_props(&c.address, mine.as_deref().unwrap_or(&active), &inactive)
        })
        .collect();
    send(&lua);
}

/// A palette's border gradient in set_prop's form (see `from_hyprland_gradient`).
fn palette_prop(p: &crate::colors::Palette) -> Option<String> {
    let words: Vec<String> = p
        .border
        .iter()
        .map(|c| format!("ee{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
        .collect();
    from_hyprland_gradient(&format!("{} 45deg", words.join(" ")))
}

/// One call per reading, changed or not: the plugin goes back to the theme's border
/// when they stop. Runs on the border thread; the socket call gives up after 2 s.
/// Each screen's field takes its own screen's colours: with one border for every
/// screen, the fields took each screen's in turn. A lock patched before that takes one.
fn send_lock_border(screen: &str, line: &str) {
    if !crate::colors::shell_call(&["lock", "omasimBorderOn", screen, line]) {
        crate::colors::shell_call(&["lock", "omasimBorder", line]);
    }
}

/// The lock screen's field back to the theme's border (Omasim stopping).
pub fn clear_lock_border() {
    crate::colors::shell_call(&["lock", "omasimBorder", ""]);
    // Omasim no longer draws: the lock shows its picture, the desktop its background.
    crate::colors::shell_call(&["lock", "omasimDrawing", "0"]);
}

/// Hyprland's global gradient for a colour option, as `set_prop` takes it.
fn global(option: &str) -> Option<String> {
    let path = crate::colors::hyprland_socket(".socket.sock")?;
    let reply = crate::colors::request(&path, format!("j/getoption {}", option).as_bytes())?;
    let v: serde_json::Value = serde_json::from_slice(&reply).ok()?;
    from_hyprland_gradient(v.get("gradient")?.as_str()?)
}

/// "ee39efe7 ee138dec 45deg" (Hyprland's getoption, AARRGGBB) to "x rgba(39efe7ee)
/// rgba(138decee) 45deg" (set_prop's form, which skips its first word when there are
/// several). Only hex digits and the angle's digits pass through.
fn from_hyprland_gradient(g: &str) -> Option<String> {
    let mut out = vec!["x".to_string()];
    let mut angle = 0u32;
    for word in g.split_whitespace() {
        if let Some(d) = word.strip_suffix("deg") {
            angle = d.parse().ok()?;
        } else {
            let hex = word.trim_start_matches("0x");
            if hex.len() != 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            out.push(format!("rgba({}{})", &hex[2..], &hex[..2]));
        }
    }
    if out.len() == 2 {
        // One colour: set_prop takes it alone, without the leading word.
        return Some(out.pop().unwrap());
    }
    (out.len() > 2).then(|| format!("{} {}deg", out.join(" "), angle.min(359)))
}

/// One window's two `set_prop` dispatches. The address is checked to be Hyprland's hex
/// form and the values are built from numbers, so nothing else reaches the Lua.
fn set_props(address: &str, active: &str, inactive: &str) -> String {
    format!(
        "hl.dispatch(hl.dsp.window.set_prop({{ prop = 'active_border_color', value = '{active}', window = 'address:{address}' }})) \
         hl.dispatch(hl.dsp.window.set_prop({{ prop = 'inactive_border_color', value = '{inactive}', window = 'address:{address}' }}))"
    )
}

/// All the dispatches in one request. `eval` puts `return` before its code, so several
/// statements go inside a function called on the spot.
fn send(lua: &[String]) {
    if lua.is_empty() {
        return;
    }
    let code = format!("(function() {} end)()", lua.join(" "));
    crate::colors::hyprland_eval(&code);
}

struct Monitor {
    id: i64,
    name: String,
    /// Logical position and size, as window positions are given.
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    workspace: i64,
    special: i64,
    /// Space the bar (and any other panel) keeps for itself: left, top, right, bottom.
    reserved: [f64; 4],
}

struct Client {
    address: String,
    monitor: i64,
    workspace: i64,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    shown: bool,
}

impl Client {
    fn on(&self, m: &Monitor) -> bool {
        self.shown
            && self.monitor == m.id
            && (self.workspace == m.workspace || (m.special != 0 && self.workspace == m.special))
            && self.w >= 1.0
            && self.h >= 1.0
    }
}

fn hypr_json(what: &str) -> Option<serde_json::Value> {
    let path = crate::colors::hyprland_socket(".socket.sock")?;
    let reply = crate::colors::request(&path, format!("j/{}", what).as_bytes())?;
    serde_json::from_slice(&reply).ok()
}

fn layout() -> Option<(Vec<Monitor>, Vec<Client>)> {
    let f = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_f64());
    let monitors: Vec<Monitor> = hypr_json("monitors")?
        .as_array()?
        .iter()
        .filter_map(|m| {
            let scale = f(m, "scale").filter(|s| *s > 0.0)?;
            let (mut w, mut h) = (f(m, "width")? / scale, f(m, "height")? / scale);
            if f(m, "transform").unwrap_or(0.0) as i64 % 2 == 1 {
                std::mem::swap(&mut w, &mut h);
            }
            Some(Monitor {
                id: m.get("id")?.as_i64()?,
                name: m.get("name")?.as_str()?.to_string(),
                x: f(m, "x")?,
                y: f(m, "y")?,
                w,
                h,
                workspace: m.get("activeWorkspace")?.get("id")?.as_i64()?,
                special: m
                    .get("specialWorkspace")
                    .and_then(|s| s.get("id"))
                    .and_then(|i| i.as_i64())
                    .unwrap_or(0),
                reserved: m
                    .get("reserved")
                    .and_then(|r| r.as_array())
                    .filter(|r| r.len() == 4)
                    .map(|r| std::array::from_fn(|i| r[i].as_f64().unwrap_or(0.0).clamp(0.0, 1e5)))
                    .unwrap_or([0.0; 4]),
            })
        })
        .collect();
    let clients: Vec<Client> = hypr_json("clients")?
        .as_array()?
        .iter()
        .filter_map(|c| {
            let address = c.get("address")?.as_str()?;
            let hex = address.strip_prefix("0x")?;
            if hex.is_empty() || hex.len() > 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let at = c.get("at")?.as_array()?;
            let size = c.get("size")?.as_array()?;
            Some(Client {
                address: address.to_string(),
                monitor: c.get("monitor")?.as_i64()?,
                workspace: c.get("workspace")?.get("id")?.as_i64()?,
                x: at.first()?.as_f64()?,
                y: at.get(1)?.as_f64()?,
                w: size.first()?.as_f64()?,
                h: size.get(1)?.as_f64()?,
                shown: c.get("mapped").and_then(|v| v.as_bool()).unwrap_or(false)
                    && !c.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false),
            })
        })
        .collect();
    Some((monitors, clients))
}

/// A border's gradient worked out from what's behind it.
#[derive(Clone, Debug, PartialEq)]
struct Fit {
    angle: u32,
    /// Each stop's colour (sRGB, 0 to 1) and how bright the formation is behind it.
    colour: [[f64; 3]; STOPS],
    energy: [f64; STOPS],
}

/// Where Hyprland's border shader puts a point of the window (u, v from 0 to 1, v down)
/// along a gradient at `angle` degrees: 0 at the first stop, 1 at the last. The constants
/// are the shader's own (6.28, 3.14, ...), so the fit lands where Hyprland draws.
/// How bright a stop's part of the band looks: its root-mean-square brightness, as the
/// screen shows it (the mean brightness times how bright what's lit there is, square
/// rooted). A dim background everywhere reads dim, bright dots read brighter the denser
/// they are, black reads black, and the brightness setting and dimming scale it straight,
/// since the probe carries them. Measured on the stock formations: about 0.03 to 0.2 over
/// sparse dots, 0.35 to 0.45 over busy patches, 0.75 over the densest.
fn energy_of(a: &([f64; 3], f64, f64, f64)) -> f64 {
    if a.3 <= 0.0 {
        return 0.0;
    }
    (a.2 / a.3).max(0.0).sqrt()
}

#[cfg(test)]
fn progress(u: f64, v: f64, angle: u32) -> f64 {
    Dir::new(angle).progress(u, v)
}

/// A gradient direction, worked out once per fit rather than for every pixel.
#[derive(Clone, Copy)]
struct Dir {
    flip_u: bool,
    flip_v: bool,
    s: f64,
}

impl Dir {
    #[allow(clippy::approx_constant)]
    fn new(angle: u32) -> Dir {
        let a = (angle % 360) as f64 * std::f64::consts::PI / 180.0;
        let (flip_u, flip_v, fin) = if a > 4.71 {
            (false, true, 6.28 - a)
        } else if a > 3.14 {
            (true, true, a - 3.14)
        } else if a > 1.57 {
            (true, false, 3.14 - a)
        } else {
            (false, false, a)
        };
        Dir {
            flip_u,
            flip_v,
            s: fin.sin(),
        }
    }

    fn progress(&self, u: f64, v: f64) -> f64 {
        let u = if self.flip_u { 1.0 - u } else { u };
        let v = if self.flip_v { 1.0 - v } else { v };
        (v * self.s + u * (1.0 - self.s)).clamp(0.0, 1.0)
    }
}

/// Fits a border gradient to the probe pixels around `rect` (x0, y0, x1, y1 in probe
/// pixels). None when nothing is drawn around the window.
#[cfg(test)]
fn fit(px: &[u8], w: u32, h: u32, rect: [f64; 4]) -> Option<Fit> {
    fit_keeping(px, w, h, rect, None)
}

/// As `fit`, holding on to the angle `keep` (the border's last) unless another fits
/// clearly better, so a border read many times a second doesn't swing between two.
fn fit_keeping(px: &[u8], w: u32, h: u32, rect: [f64; 4], keep: Option<u32>) -> Option<Fit> {
    let [x0, y0, x1, y1] = rect;
    if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
        return None;
    }
    // A band either side of the frame, wide enough to catch a few particles: about 25
    // logical pixels on a 1280-wide screen.
    let band = (w as f64 * 0.02).max(3.0);
    let (bx0, by0) = ((x0 - band).max(0.0) as u32, (y0 - band).max(0.0) as u32);
    let (bx1, by1) = (
        ((x1 + band).min(w as f64)).max(0.0) as u32,
        ((y1 + band).min(h as f64)).max(0.0) as u32,
    );
    // Per angle and stop: brightness-weighted colour, weight (brightness), brightness
    // squared, pixel count.
    let mut acc = [[([0.0f64; 3], 0.0f64, 0.0f64, 0.0f64); STOPS]; ANGLES.len()];
    // Every pixel alike: the background's colour, where almost nothing is drawn.
    let (mut plain, mut seen) = ([0.0f64; 3], 0.0f64);
    let dirs = ANGLES.map(Dir::new);
    // Rows through the window's middle visit only the columns of the band either side.
    let edge_x: Vec<u32> = (bx0..bx1)
        .filter(|&x| {
            let fx = x as f64 + 0.5;
            !(fx > x0 + band && fx < x1 - band)
        })
        .collect();
    let all_x: Vec<u32> = (bx0..bx1).collect();
    for y in by0..by1 {
        let fy = y as f64 + 0.5;
        let middle = fy > y0 + band && fy < y1 - band;
        for &x in if middle { &edge_x } else { &all_x } {
            let fx = x as f64 + 0.5;
            let i = ((y * w + x) * 4) as usize;
            let Some(p) = px.get(i..i + 3) else { continue };
            let rgb = [
                p[0] as f64 / 255.0,
                p[1] as f64 / 255.0,
                p[2] as f64 / 255.0,
            ];
            let bright = rgb[0].max(rgb[1]).max(rgb[2]);
            for c in 0..3 {
                plain[c] += rgb[c];
            }
            seen += 1.0;
            let u = ((fx - x0) / (x1 - x0)).clamp(0.0, 1.0);
            let v = ((fy - y0) / (y1 - y0)).clamp(0.0, 1.0);
            for (ai, dir) in dirs.iter().enumerate() {
                let t = dir.progress(u, v) * (STOPS - 1) as f64;
                // t is never negative: truncating is flooring.
                let k = (t as usize).min(STOPS - 2);
                let f = t - k as f64;
                for (stop, hat) in [(k, 1.0 - f), (k + 1, f)] {
                    let a = &mut acc[ai][stop];
                    let wgt = hat * bright;
                    for (sum, &v) in a.0.iter_mut().zip(&rgb) {
                        *sum += wgt * v;
                    }
                    a.1 += wgt;
                    a.2 += wgt * bright;
                    a.3 += hat;
                }
            }
        }
    }
    if seen == 0.0 {
        return None;
    }
    // Next to nothing drawn (a black background, the dark heart of a tunnel): the border
    // takes what is there, dark, rather than keeping colours from before.
    if acc[0].iter().map(|a| a.1).sum::<f64>() < 0.5 {
        let colour = plain.map(|c| c / seen);
        let energy: [f64; STOPS] = std::array::from_fn(|k| {
            let a = &acc[0][k];
            energy_of(a)
        });
        return Some(Fit {
            angle: keep.unwrap_or(0),
            colour: [colour; STOPS],
            energy,
        });
    }
    let mut best: Option<(f64, Fit)> = None;
    for (ai, &angle) in ANGLES.iter().enumerate() {
        let total: f64 = acc[ai].iter().map(|a| a.1).sum();
        let mut colour = [[0.0; 3]; STOPS];
        let mut energy = [0.0; STOPS];
        let mut have = [false; STOPS];
        for (k, a) in acc[ai].iter().enumerate() {
            if a.1 > 0.05 {
                colour[k] = a.0.map(|c| c / a.1);
                have[k] = true;
            }
            energy[k] = energy_of(a);
        }
        // A stop with nothing behind it borrows its nearest neighbour's colour (it stays
        // dim, since its energy is low).
        for k in 0..STOPS {
            if !have[k] {
                let near = (1..STOPS).find_map(|d| {
                    [k.checked_sub(d), Some(k + d)]
                        .into_iter()
                        .flatten()
                        .find(|&j| j < STOPS && have[j])
                });
                colour[k] = colour[near?];
            }
        }
        // How much the colours change along this direction, weighted by how much is
        // drawn at each stop.
        let mean: [f64; 3] =
            std::array::from_fn(|c| acc[ai].iter().map(|a| a.0[c]).sum::<f64>() / total);
        let spread: f64 = (0..STOPS)
            .map(|k| {
                let d: f64 = (0..3).map(|c| (colour[k][c] - mean[c]).powi(2)).sum();
                d * acc[ai][k].1
            })
            .sum();
        let spread = if keep == Some(angle) {
            spread * 1.25
        } else {
            spread
        };
        if best.as_ref().is_none_or(|(s, _)| spread > *s * 1.05) {
            best = Some((
                spread,
                Fit {
                    angle,
                    colour,
                    energy,
                },
            ));
        }
    }
    best.map(|(_, f)| f)
}

impl Fit {
    /// Eases towards the new reading, `dt` seconds after the last, so a passing particle
    /// doesn't flicker the border: the same response in time whatever the read rate.
    fn ease_from(&mut self, prev: &Fit, dt: f64) {
        self.ease_with(prev, dt, tau());
    }

    fn ease_with(&mut self, prev: &Fit, dt: f64, tau: f64) {
        if prev.angle != self.angle {
            return;
        }
        let a = 1.0 - (-dt.clamp(0.0, 5.0) / tau).exp();
        for k in 0..STOPS {
            for c in 0..3 {
                self.colour[k][c] = prev.colour[k][c] * (1.0 - a) + self.colour[k][c] * a;
            }
            self.energy[k] = prev.energy[k] * (1.0 - a) + self.energy[k] * a;
        }
    }

    /// The gradient in set_prop's form (the four-stop fit, kept for tests).
    #[cfg(test)]
    fn gradient(&self, active: bool) -> String {
        let a = if active { 0xee } else { 0xbb };
        let stops: Vec<String> = self
            .stops(active)
            .iter()
            .map(|c| format!("rgba({:02x}{:02x}{:02x}{:02x})", c[0], c[1], c[2], a))
            .collect();
        format!("x {} {}deg", stops.join(" "), self.angle)
    }

    /// The gradient's colours.
    #[cfg(test)]
    fn stops(&self, active: bool) -> [[u8; 3]; STOPS] {
        std::array::from_fn(|k| paint(self.colour[k], self.energy[k], 1.0, active).map(|v| v as u8))
    }
}

impl Fit {
    /// The lock screen field's border: the hues behind it at full strength, whatever
    /// the brightness, as "#rrggbb ... 90deg" for the shell.
    fn vivid(&self) -> String {
        let stops: Vec<String> = self
            .vivid_stops()
            .iter()
            .map(|c| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
            .collect();
        format!("{} {}deg", stops.join(" "), self.angle)
    }

    /// Brightness follows the formation's, dimming with it, but never below what the
    /// lock screen takes (a lightness of 0.4): the field has to stay findable.
    fn vivid_stops(&self) -> [[u8; 3]; STOPS] {
        std::array::from_fn(|k| {
            let (h, s, _) = to_hsl(self.colour[k]);
            crate::colors::hsl(h, (s * 1.2).min(0.95), 0.46 + 0.22 * self.light(k))
        })
    }

    fn light(&self, k: usize) -> f64 {
        light_of(self.energy[k])
    }
}

/// Hue (0 to 1), saturation and lightness.
fn to_hsl([r, g, b]: [f64; 3]) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d < 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-6);
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } / 6.0;
    (h, s.min(1.0), l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_focused_border_stands_out_even_on_black() {
        // Live colours from nothing behind (black), a dim dark blue, a dim red, and a
        // bright one; accents from a grey (Omarchy-like) to a dark blue and black.
        for live in [[0.0, 0.0, 0.0], [10.0, 20.0, 90.0], [70.0, 10.0, 10.0], [60.0, 230.0, 240.0]] {
            for accent in [[200.0, 200.0, 200.0], [76.0, 234.0, 240.0], [20.0, 40.0, 160.0], [0.0, 0.0, 0.0]] {
                let f = focused(live, accent);
                assert!(luminance(f) >= FOCUS_LUMINANCE - 1e-3, "{live:?} {accent:?}: focused {f:?}");
            }
        }
        // The other windows keep the live colours' hue, at three quarters of their
        // brightness; black behind stays black there while the focused one shows.
        let g = Grad { angle: 45, active: [[200.0, 100.0, 40.0]; WSTOPS], inactive: [[0.0; 3]; WSTOPS] };
        let (f, u) = g.focus_gradients([76.0, 234.0, 240.0], 0.75);
        assert!(f.contains("rgba(c86428ee)") && u.contains("rgba(964b1eee)"), "{f} / {u}");
        let g = Grad { angle: 45, active: [[0.0; 3]; WSTOPS], inactive: [[0.0; 3]; WSTOPS] };
        let (f, u) = g.focus_gradients([76.0, 234.0, 240.0], 0.75);
        assert!(u.contains("rgba(000000ee)") && !f.contains("rgba(000000"), "{f} / {u}");
        // Bright enough already: kept as it is.
        assert_eq!(focused([60.0, 230.0, 240.0], [0.0; 3]), [60.0, 230.0, 240.0]);
        // Black behind takes the accent's hue.
        let f = focused([0.0; 3], [76.0, 234.0, 240.0]);
        assert!(f[2] > f[0] && f[1] > f[0], "{f:?}");
        assert_eq!(first_colour("x rgba(39efe7ee) rgba(138decee) 45deg"), Some([0x39, 0xef, 0xe7]));
        assert_eq!(first_colour("45deg"), None);
    }

    const FULL: [f64; 4] = [0.0, 0.0, 1e9, 1e9];

    /// A black frame with particles: every 3rd pixel lit with the colour `at(x, y)` gives.
    fn frame(w: u32, h: u32, at: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut px = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                if (x + y) % 3 == 0 {
                    let i = ((y * w + x) * 4) as usize;
                    px[i..i + 3].copy_from_slice(&at(x, y));
                    px[i + 3] = 255;
                }
            }
        }
        px
    }

    fn hue_of(c: [f64; 3]) -> f64 {
        to_hsl(c).0 * 360.0
    }

    #[test]
    fn red_to_blue_across_runs_left_to_right() {
        let px = frame(
            320,
            200,
            |x, _| if x < 160 { [255, 0, 0] } else { [0, 0, 255] },
        );
        let f = fit(&px, 320, 200, [60.0, 40.0, 260.0, 160.0]).unwrap();
        assert_eq!(f.angle, 0);
        assert!(hue_of(f.colour[0]) < 10.0, "{:?}", f.colour);
        assert!(
            (hue_of(f.colour[STOPS - 1]) - 240.0).abs() < 10.0,
            "{:?}",
            f.colour
        );
    }

    #[test]
    fn green_above_blue_runs_top_to_bottom() {
        let px = frame(
            320,
            200,
            |_, y| if y < 100 { [0, 255, 0] } else { [0, 80, 255] },
        );
        let f = fit(&px, 320, 200, [100.0, 20.0, 220.0, 180.0]).unwrap();
        assert_eq!(f.angle, 90);
        assert!((hue_of(f.colour[0]) - 120.0).abs() < 10.0, "{:?}", f.colour);
        assert!(hue_of(f.colour[STOPS - 1]) > 200.0, "{:?}", f.colour);
    }

    #[test]
    fn windows_side_by_side_take_what_is_behind_each() {
        let px = frame(320, 200, |x, _| {
            if x < 160 {
                [255, 40, 200]
            } else {
                [40, 255, 120]
            }
        });
        let left = fit(&px, 320, 200, [10.0, 20.0, 140.0, 180.0]).unwrap();
        let right = fit(&px, 320, 200, [180.0, 20.0, 310.0, 180.0]).unwrap();
        assert!(
            (hue_of(left.colour[1]) - 314.0).abs() < 15.0,
            "{:?}",
            left.colour
        );
        assert!(
            (hue_of(right.colour[1]) - 140.0).abs() < 15.0,
            "{:?}",
            right.colour
        );
    }

    #[test]
    fn brighter_behind_means_a_brighter_border() {
        let dense = vec![200u8; 320 * 200 * 4];
        let sparse = frame(320, 200, |_, _| [60, 60, 200]);
        let r = [60.0, 40.0, 260.0, 160.0];
        let (d, s) = (
            fit(&dense, 320, 200, r).unwrap(),
            fit(&sparse, 320, 200, r).unwrap(),
        );
        // A third of the pixels lit: the root of a third as bright.
        assert!(
            (d.energy[0] / s.energy[0] - 3f64.sqrt()).abs() < 0.2,
            "{} {}",
            d.energy[0],
            s.energy[0]
        );
        let l = |f: &Fit| {
            let g = f.gradient(true);
            let hex = &g[7..13];
            let v = u32::from_str_radix(hex, 16).unwrap();
            ((v >> 16) & 255) + ((v >> 8) & 255) + (v & 255)
        };
        assert!(l(&d) > l(&s));
    }

    #[test]
    fn black_behind_gives_a_dark_border() {
        let px = vec![0u8; 320 * 200 * 4];
        let f = fit(&px, 320, 200, [60.0, 40.0, 260.0, 160.0]).unwrap();
        for c in f.stops(true) {
            assert!(c.iter().all(|&v| v < 40), "{c:?}");
        }
        // A dark blue background reads as dark blue, about as dark as it is.
        let navy: Vec<u8> = (0..320 * 200).flat_map(|_| [10, 14, 40, 255]).collect();
        let g = fit_window(&navy, 320, 200, [60.0, 40.0, 260.0, 160.0], FULL, None).unwrap();
        let c = g.active[0];
        assert!(
            c[2] > c[0] && c[2] > c[1] && c[2] > 40.0 && c[2] < 70.0,
            "{c:?}"
        );
        // Dim green glow reads as dark green, not black; a few bright dots on black light it.
        let glow = frame(320, 200, |_, _| [8, 50, 10]);
        let g = fit_window(&glow, 320, 200, [60.0, 40.0, 260.0, 160.0], FULL, None).unwrap();
        let c = g.active[0];
        assert!(c[1] > 30.0 && c[1] > 2.0 * c[0].max(c[2]), "{c:?}");
        let dots = frame(320, 200, |x, y| {
            if x % 9 == 0 && y % 9 == 0 {
                [40, 230, 60]
            } else {
                [0, 0, 0]
            }
        });
        let g = fit_window(&dots, 320, 200, [60.0, 40.0, 260.0, 160.0], FULL, None).unwrap();
        assert!(g.active[0][1] > 80.0, "{:?}", g.active[0]);
        // Off the screen entirely: nothing to read.
        assert!(fit(&px, 320, 200, [400.0, 300.0, 500.0, 400.0]).is_none());
    }

    #[test]
    fn a_field_of_dots_lights_its_stretch_of_border_gaps_and_all() {
        // Single dots, far enough apart that most points' own patch has none, over the
        // left half of the screen; nothing on the right.
        let mut px = vec![0u8; 320 * 200 * 4];
        for y in (3..200).step_by(19) {
            for x in (5..150).step_by(17) {
                let i = (y * 320 + x) * 4;
                px[i..i + 4].copy_from_slice(&[60, 220, 90, 255]);
            }
        }
        let sat = Sat::new(&px, 320, 200);
        let rect = [40.0, 40.0, 280.0, 160.0];
        let gaps = (0..PER_SIDE)
            .map(|i| (i as f64 + 0.5) / PER_SIDE as f64)
            .filter(|&t| {
                t < 0.4 && behind_point(&sat, rect, FULL, t, 0.0).is_some_and(|(_, _, p)| p < 0.05)
            })
            .count();
        assert!(
            gaps >= 3,
            "the dots leave gaps in what's right behind the top edge: {gaps}"
        );
        let g = fit_window(&px, 320, 200, rect, FULL, None).unwrap();
        let most = |c: [f64; 3]| c.into_iter().fold(0.0, f64::max);
        for t in [0.1, 0.2, 0.3] {
            let c = shade(g.angle, &g.active, t, 0.0);
            assert!(
                most(c) > 40.0 && c[1] > c[0] && c[1] > c[2],
                "lit, and green, in the field at {t}: {c:?}"
            );
        }
        for t in [0.85, 0.95] {
            let c = shade(g.angle, &g.active, t, 0.0);
            assert!(most(c) < 12.0, "dark with nothing near at {t}: {c:?}");
        }
        assert!(
            most(shade(g.angle, &g.active, 1.0, 0.5)) < 12.0,
            "the far side too"
        );
    }

    #[test]
    fn odd_readings_and_rectangles_never_panic() {
        let rects = [
            [0.0, 0.0, 10.0, 10.0],
            [-50.0, -50.0, 5000.0, 5000.0],
            [f64::NAN, 0.0, 10.0, 10.0],
            [0.0, 0.0, f64::INFINITY, 3.0],
            [
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
                f64::INFINITY,
            ],
            [7.5, 2.25, 8.75, 3.5],
        ];
        for (w, h) in [(0, 0), (0, 5), (5, 0), (1, 1), (3, 5), (7, 2), (321, 199)] {
            // Short, exact and long buffers.
            for len in [0, (w * h * 4) as usize, (w * h * 4) as usize + 9] {
                let px: Vec<u8> = (0..len).map(|i| (i * 37 % 256) as u8).collect();
                for r in rects {
                    for clip in [FULL, r, [0.0, 0.0, 1.0, 1.0]] {
                        let _ = fit_window(&px, w, h, r, clip, None);
                        let _ = fit_window(&px, w, h, r, clip, Some(4));
                    }
                }
            }
        }
    }

    #[test]
    fn progress_matches_hyprlands_shader() {
        assert_eq!(progress(0.0, 0.5, 0), 0.0);
        assert_eq!(progress(1.0, 0.5, 0), 1.0);
        assert!((progress(0.5, 0.0, 90)).abs() < 1e-3);
        assert!((progress(0.5, 1.0, 90) - 1.0).abs() < 1e-3);
        // 135°: from the top right towards the bottom left.
        assert!(progress(1.0, 0.0, 135) < 0.05);
        assert!(progress(0.0, 1.0, 135) > 0.95);
    }

    #[test]
    fn gradients_carry_only_numbers_into_lua() {
        assert_eq!(
            from_hyprland_gradient("ee39efe7 ee138dec 45deg").as_deref(),
            Some("x rgba(39efe7ee) rgba(138decee) 45deg")
        );
        assert_eq!(
            from_hyprland_gradient("aa595959 0deg").as_deref(),
            Some("rgba(595959aa)")
        );
        assert_eq!(from_hyprland_gradient("ee39efe7 ') os.exit() --"), None);
        let f = Fit {
            angle: 90,
            colour: [[1.0, 0.0, 0.0]; STOPS],
            energy: [0.1; STOPS],
        };
        let g = f.gradient(true);
        assert!(g.starts_with("x rgba(") && g.ends_with(" 90deg"), "{g}");
        assert!(
            g.chars()
                .all(|c| c.is_ascii_alphanumeric() || " ()".contains(c)),
            "{g}"
        );
        let v = f.vivid();
        assert!(
            v.starts_with('#') && v.ends_with(" 90deg") && v.split(' ').count() == STOPS + 1,
            "{v}"
        );
    }

    /// The ease depends on time, not on how many readings: ten readings 0.1 s apart end
    /// where one reading 1 s later does.
    #[test]
    fn ease_follows_time_not_rate() {
        let at = |c: f64| Fit {
            angle: 0,
            colour: [[c; 3]; STOPS],
            energy: [c; STOPS],
        };
        let mut fast = at(0.0);
        for _ in 0..10 {
            let mut f = at(1.0);
            f.ease_from(&fast, 0.1);
            fast = f;
        }
        let mut slow = at(1.0);
        slow.ease_from(&at(0.0), 1.0);
        assert!((fast.colour[0][0] - slow.colour[0][0]).abs() < 1e-9);
        // Two thirds of the way after TAU.
        let mut t = at(1.0);
        t.ease_from(&at(0.0), tau());
        assert!((t.colour[0][0] - (1.0 - (-1.0f64).exp())).abs() < 1e-9);
    }

    /// Changes too small to see aren't sent, drift waits its turn, a real change of
    /// colour or a new angle goes at once.
    #[test]
    fn small_changes_wait_big_ones_go() {
        let t0 = Instant::now();
        let b = Border {
            fit: Fit {
                angle: 45,
                colour: [[0.5; 3]; STOPS],
                energy: [0.1; STOPS],
            },
            at: t0,
            sent: Some((45, [[100, 100, 100]; STOPS], t0)),
        };
        let soon = t0 + gap();
        let later = t0 + drift();
        assert!(!b.changed(45, &[[103, 97, 101]; STOPS], later));
        let mut drift = [[100, 100, 100]; STOPS];
        drift[2][1] = 106;
        assert!(!b.changed(45, &drift, soon));
        assert!(b.changed(45, &drift, later));
        let mut big = [[100, 100, 100]; STOPS];
        big[0][0] = 120;
        assert!(b.changed(45, &big, soon));
        assert!(
            !b.changed(45, &big, t0 + gap() / 2),
            "not sooner than the gap"
        );
        assert!(b.changed(90, &[[100, 100, 100]; STOPS], soon));
    }
    #[test]
    fn each_part_of_the_frame_takes_what_is_behind_it() {
        // Particles only behind the window's top-left corner, on black.
        let px = frame(320, 200, |x, y| {
            if x < 110 && y < 80 {
                [40, 220, 60]
            } else {
                [0, 0, 0]
            }
        });
        let rect = [60.0, 40.0, 260.0, 160.0];
        let g = fit_window(&px, 320, 200, rect, FULL, None).unwrap();
        let at = |u: f64, v: f64| {
            let t = Dir::new(g.angle).progress(u, v) * (WSTOPS - 1) as f64;
            let i = (t as usize).min(WSTOPS - 2);
            let f = t - i as f64;
            let c: [f64; 3] =
                std::array::from_fn(|c| g.active[i][c] * (1.0 - f) + g.active[i + 1][c] * f);
            c
        };
        let corner = at(0.0, 0.0);
        let far = at(1.0, 1.0);
        assert!(
            corner[1] > 60.0 && corner[1] > corner[0] && corner[1] > corner[2],
            "{corner:?}"
        );
        assert!(far.iter().all(|&v| v < 30.0), "{far:?}");
        // All set_prop gets is numbers.
        let s = g.gradient(true);
        assert!(s.starts_with("x rgba(") && s.ends_with("deg"), "{s}");
        assert_eq!(s.matches("rgba(").count(), WSTOPS);
        assert!(
            s.chars()
                .all(|c| c.is_ascii_alphanumeric() || " ()".contains(c)),
            "{s}"
        );
        // Off the screen: nothing.
        assert!(fit_window(&px, 320, 200, [400.0, 300.0, 500.0, 400.0], FULL, None).is_none());
    }

    #[test]
    fn what_the_bar_covers_does_not_count() {
        // Particles only in the top 20 rows, which the bar covers; the window just below.
        let px = frame(
            320,
            200,
            |_, y| if y < 20 { [40, 220, 60] } else { [0, 0, 0] },
        );
        let rect = [60.0, 24.0, 260.0, 160.0];
        let lit = fit_window(&px, 320, 200, rect, FULL, None).unwrap();
        let under_bar = fit_window(&px, 320, 200, rect, [0.0, 20.0, 320.0, 200.0], None).unwrap();
        let most = |g: &Grad| g.active.iter().flatten().fold(0.0f64, |a, &b| a.max(b));
        assert!(most(&lit) > 60.0, "{:?}", lit.active);
        assert!(most(&under_bar) < 30.0, "{:?}", under_bar.active);
    }

    /// The colour Hyprland draws at (u, v) for stops spaced evenly along `angle`.
    fn shade(angle: u32, stops: &[[f64; 3]], u: f64, v: f64) -> [f64; 3] {
        let k = stops.len();
        let t = Dir::new(angle).progress(u, v) * (k - 1) as f64;
        let i = (t as usize).min(k - 2);
        let f = t - i as f64;
        std::array::from_fn(|c| stops[i][c] * (1.0 - f) + stops[i + 1][c] * f)
    }

    /// The four-stop fit as ten stops: its stops fall on 0, 3, 6 and 9 of ten, so the
    /// same gradient exactly.
    fn as_ten(f: &Fit) -> Grad {
        let (a, i) = (f.stops(true), f.stops(false));
        let spread = |s: [[u8; 3]; STOPS]| -> [[f64; 3]; WSTOPS] {
            std::array::from_fn(|k| {
                let t = k as f64 * (STOPS - 1) as f64 / (WSTOPS - 1) as f64;
                let j = (t as usize).min(STOPS - 2);
                let fr = t - j as f64;
                std::array::from_fn(|c| s[j][c] as f64 * (1.0 - fr) + s[j + 1][c] as f64 * fr)
            })
        };
        Grad {
            angle: f.angle,
            active: spread(a),
            inactive: spread(i),
        }
    }

    /// Accuracy on screen, measured (opt in: OMASIM_REPLAY=formation.js [OMASIM_ORBIT=10]
    /// cargo test --release replay -- --ignored --nocapture). Renders the formation with
    /// the camera orbiting, reads it 20 times a second, and simulates two side-by-side
    /// windows' borders: the readings, the ease, the send rules, and Hyprland's fade
    /// (restarting from the last colour sent). Scores, at 40 points round each frame
    /// (others than those fitted), how far the colour shown is from the border colour for
    /// what is right behind that point at that moment; with flicker and sends a second.
    #[test]
    #[ignore]
    fn replay() {
        let Some(file) = std::env::var_os("OMASIM_REPLAY") else {
            return;
        };
        let orbit: f64 = std::env::var("OMASIM_ORBIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(10.0);
        let gpu = crate::vk::Gpu::new(None).unwrap();
        let ex =
            crate::export::load_file(std::path::Path::new(&file), &Default::default()).unwrap();
        let (w, h) = (1920u32, 1200u32);
        let mut cam = crate::camera::Camera::new(45.0, 6.0, w as f64 / h as f64);
        // A saved look: OMASIM_VIEW = "distance,height,tilt,roll,zoom", OMASIM_GAIN
        // (brightness times the backlight's dimming), OMASIM_SPEED, OMASIM_DENSITY.
        let env = |k: &str, d: f64| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(d)
        };
        if let Ok(v) = std::env::var("OMASIM_VIEW") {
            let n: Vec<f64> = v.split(',').map(|x| x.trim().parse().unwrap()).collect();
            let f = crate::config::zoom_factor(n[4]);
            cam.set_view(n[0] * f, n[1] * f, Some(n[2]));
            cam.roll = n[3].to_radians();
        }
        let (gain, speed) = (
            env("OMASIM_GAIN", 1.0) as f32,
            env("OMASIM_SPEED", 1.0) as f32,
        );
        let density = env("OMASIM_DENSITY", 100.0);
        let mut r = crate::gpu::Renderer::new(gpu, ex, w, h).unwrap();
        let n = r.export.count_for(density, 0.75);
        r.set_active(n);
        let target = r.offscreen(w, h).unwrap();
        let dt = 1.0 / 60.0;
        let tick = 0.05;
        let mut shots = vec![];
        for f in 0..60 * 24 {
            cam.rotate(crate::camera::Camera::orbit_rate(orbit) * dt as f64);
            let p = crate::gpu::FrameParams {
                time: f as f32 * dt * speed,
                dt: dt * speed,
                step_hz: 60.0,
                view_proj: cam.view_proj(),
                gain,
                k: 0.0,
            };
            r.frame_offscreen(&target, &p).unwrap();
            if f >= 240 && f % 3 == 0 {
                shots.push(r.probe().unwrap().0);
            }
        }
        let (pw, ph) = (320u32, 200u32);
        let s = pw as f64 / 1280.0;
        let rects = [
            [12.0 * s, 38.0 * s, 633.0 * s, 788.0 * s],
            [647.0 * s, 38.0 * s, 1268.0 * s, 788.0 * s],
        ];
        let points: Vec<(f64, f64)> = (0..10)
            .flat_map(|i| {
                let t = (i as f64 + 0.37) / 10.0;
                [(t, 0.0), (t, 1.0), (0.0, t), (1.0, t)]
            })
            .collect();
        let truth: Vec<Vec<Vec<[f64; 3]>>> = rects
            .iter()
            .map(|&rect| {
                shots
                    .iter()
                    .map(|px| {
                        let sat = Sat::new(px, pw, ph);
                        points
                            .iter()
                            .map(|&(u, v)| {
                                behind_point(&sat, rect, FULL, u, v)
                                    .map(|(c, e, p)| paint(c, e, p, true))
                                    .unwrap_or([0.0; 3])
                            })
                            .collect()
                    })
                    .collect()
            })
            .collect();
        // OMASIM_SHOW=dir: a few readings, 4x, with each window's border as fitted drawn
        // 3 pixels wide just outside it (and, inside it, what's behind each point).
        if let Some(dir) = std::env::var_os("OMASIM_SHOW") {
            let z = 4usize;
            for &i in &[40usize, 120, 200, 280] {
                let Some(px) = shots.get(i) else { continue };
                let (sw, sh) = (pw as usize * z, ph as usize * z);
                let mut img = vec![0u8; sw * sh * 3];
                for y in 0..sh {
                    for x in 0..sw {
                        let j = ((y / z) * pw as usize + x / z) * 4;
                        img[(y * sw + x) * 3..][..3].copy_from_slice(&px[j..j + 3]);
                    }
                }
                for &rect in &rects {
                    let g = fit_window(px, pw, ph, rect, FULL, None).unwrap();
                    let [x0, y0, x1, y1] = rect.map(|v| v * z as f64);
                    for y in 0..sh {
                        for x in 0..sw {
                            let (fx, fy) = (x as f64, y as f64);
                            let outside = fx < x0 || fx > x1 || fy < y0 || fy > y1;
                            let near =
                                fx > x0 - 4.0 && fx < x1 + 4.0 && fy > y0 - 4.0 && fy < y1 + 4.0;
                            if outside && near {
                                let (u, v) = (
                                    ((fx - x0) / (x1 - x0)).clamp(0.0, 1.0),
                                    ((fy - y0) / (y1 - y0)).clamp(0.0, 1.0),
                                );
                                let c = shade(g.angle, &g.active, u, v);
                                for k in 0..3 {
                                    img[(y * sw + x) * 3 + k] =
                                        c[k].round().clamp(0.0, 255.0) as u8;
                                }
                            }
                        }
                    }
                }
                let mut out = format!("P6\n{sw} {sh}\n255\n").into_bytes();
                out.extend_from_slice(&img);
                std::fs::write(std::path::Path::new(&dir).join(format!("show{i}.ppm")), out)
                    .unwrap();
            }
        }
        // Points with no particle anywhere near (nothing for `zone` either).
        let empty: Vec<Vec<Vec<bool>>> = rects
            .iter()
            .map(|&rect| {
                shots
                    .iter()
                    .map(|px| {
                        let sat = Sat::new(px, pw, ph);
                        points
                            .iter()
                            .map(|&(u, v)| zone(&sat, rect, FULL, u, v).is_none())
                            .collect()
                    })
                    .collect()
            })
            .collect();
        // For scale: a fresh fit every reading, shown at once; and how much what's behind
        // itself changes from one reading to the next.
        let (mut lim, mut tf, mut n) = (0.0, 0.0, 0.0);
        for (wi, &rect) in rects.iter().enumerate() {
            for i in 21..shots.len() {
                let g = fit_window(&shots[i], pw, ph, rect, FULL, None).unwrap();
                for (pi, &(u, v)) in points.iter().enumerate() {
                    let (p, q, o) = (
                        shade(g.angle, &g.active, u, v),
                        truth[wi][i][pi],
                        truth[wi][i - 1][pi],
                    );
                    lim += (0..3).map(|c| (p[c] - q[c]).abs()).sum::<f64>() / 3.0;
                    tf += (0..3).map(|c| (q[c] - o[c]).abs()).sum::<f64>() / 3.0;
                    n += 1.0;
                }
            }
        }
        eprintln!(
            "REPLAY orbit {orbit}: off by {:5.1} levels for an instant fit; what's behind changes {:.2} a reading",
            lim / n,
            tf / n
        );
        let quint = |x: f64| 1.0 - (1.0 - x.clamp(0.0, 1.0)).powi(5);
        // The last field: Hyprland's border animation (seconds; Omarchy's is 0.539).
        let configs: [(&str, bool, usize, f64, f64, f64, f64); 6] = [
            (
                "1.1 (4 stops, read 150 ms, ease .15, gap .3/1)",
                false,
                3,
                0.15,
                0.3,
                1.0,
                0.539,
            ),
            (
                "10 stops, read 50 ms, ease .05, gap .15/.5 (new)",
                true,
                1,
                0.05,
                0.15,
                0.5,
                0.539,
            ),
            (
                "10 stops, read 50 ms, ease .05, no gap",
                true,
                1,
                0.05,
                0.0,
                0.0,
                0.539,
            ),
            (
                "new, Hyprland border animation 0.2 s",
                true,
                1,
                0.05,
                0.15,
                0.5,
                0.2,
            ),
            (
                "new, no Hyprland border animation",
                true,
                1,
                0.05,
                0.15,
                0.5,
                0.0,
            ),
            (
                "no gap, no Hyprland border animation",
                true,
                1,
                0.05,
                0.0,
                0.0,
                0.0,
            ),
        ];
        for (name, ten, every, tau, gap, drift, fade) in configs {
            let (mut err, mut flick, mut n, mut sends, mut lit, mut dark) =
                (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            let mut ghost = 0.0;
            for (wi, &rect) in rects.iter().enumerate() {
                type Sent = Option<(u32, [[u8; 3]; WSTOPS], f64)>;
                let mut prev: Option<(Grad, Sent)> = None;
                let mut from: Option<Grad> = None;
                let mut to: Option<Grad> = None;
                let mut began = 0.0;
                let mut pending: Option<Grad> = None;
                let mut last_shown: Option<Vec<[f64; 3]>> = None;
                for (i, px) in shots.iter().enumerate() {
                    let t = i as f64 * tick;
                    if let Some(g) = pending.take() {
                        from = to.or(Some(g));
                        to = Some(g);
                        began = t;
                    }
                    if i % every == 0 {
                        let keep = prev.as_ref().map(|p| p.0.angle);
                        let mut g = if ten {
                            fit_window(px, pw, ph, rect, FULL, keep).unwrap()
                        } else {
                            as_ten(&fit_keeping(px, pw, ph, rect, keep).unwrap())
                        };
                        let mut sent = None;
                        if let Some((p, ps)) = &prev {
                            g.ease_from(p, tick * every as f64, tau);
                            sent = *ps;
                        }
                        let stops = g.stops();
                        let go = match sent {
                            Some((a, st, at)) if a == g.angle => {
                                let most = st
                                    .iter()
                                    .zip(&stops)
                                    .flat_map(|(x, y)| {
                                        (0..3).map(move |c| (x[c] as i32 - y[c] as i32).abs())
                                    })
                                    .max()
                                    .unwrap_or(0);
                                (most >= BIG && t - at >= gap - 1e-9)
                                    || (most >= STEP && t - at >= drift - 1e-9)
                            }
                            _ => true,
                        };
                        if go {
                            pending = Some(g);
                            sent = Some((g.angle, stops, t));
                            sends += 1.0;
                        }
                        prev = Some((g, sent));
                    }
                    let (Some(f0), Some(f1)) = (from, to) else {
                        continue;
                    };
                    let k = if fade > 0.0 {
                        quint((t - began) / fade)
                    } else {
                        1.0
                    };
                    let shown: Vec<[f64; 3]> = points
                        .iter()
                        .map(|&(u, v)| {
                            let (a, b) = (
                                shade(f0.angle, &f0.active, u, v),
                                shade(f1.angle, &f1.active, u, v),
                            );
                            std::array::from_fn(|c| a[c] * (1.0 - k) + b[c] * k)
                        })
                        .collect();
                    if i > 20 {
                        for (pi, (p, q)) in shown.iter().zip(&truth[wi][i]).enumerate() {
                            err += (0..3).map(|c| (p[c] - q[c]).abs()).sum::<f64>() / 3.0;
                            n += 1.0;
                            // Brighter than anything behind it or the points either side.
                            let near = |c: usize| {
                                let k = points.len();
                                [
                                    truth[wi][i][pi][c],
                                    truth[wi][i][(pi + 4) % k][c],
                                    truth[wi][i][(pi + k - 4) % k][c],
                                ]
                                .into_iter()
                                .fold(0.0, f64::max)
                            };
                            if (0..3).any(|c| p[c] > near(c) + 30.0) {
                                lit += 1.0;
                            }
                            if (0..3).any(|c| q[c] > p[c] + 30.0) {
                                dark += 1.0;
                            }
                            if empty[wi][i][pi] && p.iter().any(|&c| c > 30.0) {
                                ghost += 1.0;
                            }
                        }
                        if let Some(l) = &last_shown {
                            flick += shown
                                .iter()
                                .zip(l)
                                .map(|(p, q)| {
                                    (0..3).map(|c| (p[c] - q[c]).abs()).sum::<f64>() / 3.0
                                })
                                .sum::<f64>();
                        }
                    }
                    last_shown = Some(shown);
                }
            }
            let secs = shots.len() as f64 * tick * rects.len() as f64;
            eprintln!(
                "REPLAY orbit {orbit}: off by {:5.1} levels, lit with nothing there {:4.1}% (nothing anywhere near {:4.1}%), missed {:4.1}%, flicker {:.2}, sends/s/window {:4.1}  {name}",
                err / n,
                100.0 * lit / n,
                100.0 * ghost / n,
                100.0 * dark / n,
                flick / n,
                sends / secs
            );
        }
        // Timing: one window's fit.
        let sats: Vec<Sat> = shots
            .iter()
            .take(100)
            .map(|px| Sat::new(px, pw, ph))
            .collect();
        let t0 = Instant::now();
        for _ in 0..3 {
            for sat in &sats {
                std::hint::black_box(fit_window_on(sat, rects[0], FULL, Some(45)));
            }
        }
        let fit_us = t0.elapsed().as_secs_f64() * 1e6 / (3 * sats.len()) as f64;
        let t0 = Instant::now();
        for sat in &sats {
            for i in 0..PER_SIDE {
                let t = (i as f64 + 0.5) / PER_SIDE as f64;
                for (u, v) in [(t, 0.0), (t, 1.0), (0.0, t), (1.0, t)] {
                    std::hint::black_box(behind_point(sat, rects[0], FULL, u, v));
                }
            }
        }
        eprintln!(
            "REPLAY reading 96 points: {:.0} us",
            t0.elapsed().as_secs_f64() * 1e6 / sats.len() as f64
        );
        let tg: Vec<((f64, f64), [f64; 3])> = (0..96)
            .map(|i| {
                (
                    ((i % 24) as f64 / 24.0, (i / 24 % 2) as f64),
                    [100.0, 50.0, 20.0],
                )
            })
            .collect();
        let t0 = Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(solve(&tg, 45));
        }
        let solve_us = t0.elapsed().as_secs_f64() * 1e3;
        let t0 = Instant::now();
        for _ in 0..1000 {
            let mut st = [[200.0; 3]; WSTOPS];
            hold_down(&mut st, &tg, 45);
            std::hint::black_box(st);
        }
        eprintln!(
            "REPLAY one solve: {solve_us:.1} us; one hold_down: {:.1} us",
            t0.elapsed().as_secs_f64() * 1e3
        );
        let t0 = Instant::now();
        for px in shots.iter().take(100) {
            std::hint::black_box(Sat::new(px, pw, ph));
        }
        eprintln!(
            "REPLAY copying a reading: {:.0} us; fitting a window on it: {fit_us:.0} us",
            t0.elapsed().as_secs_f64() * 1e6 / 100.0
        );
        let t0 = Instant::now();
        for px in &shots {
            std::hint::black_box(fit_window(px, pw, ph, rects[0], FULL, Some(45)));
        }
        eprintln!(
            "REPLAY fit_window: {:.0} us each",
            t0.elapsed().as_secs_f64() * 1e6 / shots.len() as f64
        );
    }

    /// Scores the fit on saved readings (opt in: OMASIM_EXPLAIN=dir of .bin readings,
    /// each width, height as u32 LE then RGBA; cargo test --release explain -- --ignored
    /// --nocapture). Two windows side by side under a 26 px bar, on a 1280x800 screen.
    #[test]
    #[ignore]
    fn explain() {
        let Some(dir) = std::env::var_os("OMASIM_EXPLAIN") else {
            return;
        };
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        files.sort();
        let wins = [[12.0, 38.0, 633.0, 788.0], [647.0, 38.0, 1268.0, 788.0]];
        let pts: Vec<(f64, f64)> = (0..10)
            .flat_map(|i| {
                let t = (i as f64 + 0.37) / 10.0;
                [(t, 0.0), (t, 1.0), (0.0, t), (1.0, t)]
            })
            .collect();
        let lum = |c: [f64; 3]| c[0].max(c[1]).max(c[2]);
        let (mut tot, mut ghosts, mut misses, mut n) = (0.0, 0, 0, 0);
        let mut worst: (f64, String) = (0.0, String::new());
        for f in &files {
            let d = std::fs::read(f).unwrap();
            let (w, h) = (
                u32::from_le_bytes(d[0..4].try_into().unwrap()),
                u32::from_le_bytes(d[4..8].try_into().unwrap()),
            );
            let px = &d[8..];
            let s = w as f64 / 1280.0;
            let clip = [0.0, 26.0 * s, w as f64, h as f64];
            for (wi, r) in wins.iter().enumerate() {
                let rect = r.map(|v| v * s);
                let sat = Sat::new(px, w, h);
                let g = fit_window_on(&sat, rect, clip, None).unwrap();
                let mut e = 0.0;
                let mut lines = vec![];
                for &(u, v) in &pts {
                    let t = behind_point(&sat, rect, clip, u, v)
                        .map(|(c, en, p)| paint(c, en, p, true))
                        .unwrap_or([0.0; 3]);
                    let p = shade(g.angle, &g.active, u, v);
                    let err = (0..3).map(|c| (p[c] - t[c]).abs()).sum::<f64>() / 3.0;
                    e += err;
                    n += 1;
                    if (0..3).any(|c| p[c] > t[c] + 20.0) {
                        ghosts += 1;
                    }
                    if (0..3).any(|c| t[c] > p[c] + 20.0) {
                        misses += 1;
                    }
                    let side = if v == 0.0 {
                        "top"
                    } else if v == 1.0 {
                        "bottom"
                    } else if u == 0.0 {
                        "left"
                    } else {
                        "right"
                    };
                    lines.push(format!(
                        "{side:>6} {:.2}: behind {:3.0} shown {:3.0}",
                        if v == 0.0 || v == 1.0 { u } else { v },
                        lum(t),
                        lum(p)
                    ));
                }
                tot += e;
                let e = e / pts.len() as f64;
                if e > worst.0 {
                    lines.sort();
                    worst = (
                        e,
                        format!(
                            "{} window {wi} angle {}: {e:.1}\n{}",
                            f.display(),
                            g.angle,
                            lines.join("\n")
                        ),
                    );
                }
            }
        }
        eprintln!(
            "EXPLAIN {} readings: off by {:.1}; brighter than behind (by 20+) at {ghosts}, darker at {misses} of {n} points",
            files.len(),
            tot / n as f64
        );
        eprintln!("EXPLAIN worst: {}", worst.1);
    }
}
