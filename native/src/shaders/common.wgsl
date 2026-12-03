// Shared by every pass. One uniform block per frame keeps the CPU side to a single small
// buffer write.
struct Frame {
    view_proj: mat4x4f,
    bg: vec4f,            // rgb: background (linear)
    tint: vec4f,          // colour: x saturation, yzw red, green, blue (1: as drawn)
    time: f32,
    dt: f32,              // physics substep, seconds
    count: u32,
    seed: u32,
    m_ee: f32,            // the spring step (see physics.wgsl): offset from offset,
    m_ev: f32,            // offset from velocity,
    swirl: f32,           // turbulence strength
    mode: u32,            // 0 lerp, 1 spring, 2 flocking, 3 fluid
    gain: f32,            // tone: brightness x backlight
    k: f32,               // tone: highlight compression
    trails: f32,          // afterimage damp
    opacity: f32,         // whole-frame alpha (the screensaver's fade)
    vig_offset: f32,
    vig_dark: f32,
    bloom_strength: f32,
    bloom_radius: f32,
    threshold: f32,
    m_ve: f32,            // velocity from offset,
    flags: u32,           // 1 trails, 2 vignette, 4 bloom, 8 square particles
    stride: u32,          // only every stride-th particle is simulated and drawn (gaming)
    grow: f32,            // particle size multiplier making up for thinning and low resolution
    snap: u32,            // 1: every particle jumps onto its target; k > 1: those off the stride-k grid
    crop_x: f32,          // this output shows the middle crop_x × crop_y of the scene, so a
    crop_y: f32,          // mirrored screen of another shape fills without stretching
    m_vv: f32,            // and velocity from velocity
    jitter_reach: f32,    // how far each particle's target jumps, in world units (0: none)
    jitter_rate: f32,     // and how many times a second
    shift: u32,           // 1, 2: move the particles with their targets (see formation.wgsl)
    shade: f32,           // how much of the wallpaper is hidden behind windows
    shade_radius: f32,    // their corner rounding, in output pixels
    shade_count: u32,
    formation_seed: f32,  // the formation's `seed` (see wgsl.rs)
    rects: array<vec4f, 16>, // windows on this output, in its pixels: x0, y0, x1, y1
}
