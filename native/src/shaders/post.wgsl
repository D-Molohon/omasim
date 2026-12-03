// Post-processing: bloom and trails after three.js's UnrealBloomPass and AfterimagePass
// (MIT, see THIRD-PARTY.md), then Omasim's background, vignette and tone curve. The last four share one full-screen pass to save bandwidth.
@group(0) @binding(0) var<uniform> F: Frame;

// ---- Full-screen passes.

struct Quad {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vs_quad(@builtin(vertex_index) vi: u32) -> Quad {
    let p = vec2f(f32((vi << 1u) & 2u), f32(vi & 2u));
    var out: Quad;
    out.pos = vec4f(p * 2.0 - 1.0, 0.0, 1.0);
    out.uv = vec2f(p.x, 1.0 - p.y);
    return out;
}

@group(1) @binding(0) var src: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

// LuminosityHighPassShader: keep pixels brighter than the threshold. Bloom starts at a
// quarter of the scene's resolution, so each pixel here stands for a 4x4 block of the
// scene: four filtered fetches, each averaging a 2x2 corner of it, cover the whole block,
// so a particle a pixel across never slips between samples and twinkles in the glow.
fn bright_part(uv: vec2f) -> vec3f {
    let t = textureSampleLevel(src, samp, uv, 0.0).rgb;
    let v = dot(t, vec3f(0.299, 0.587, 0.114));
    return t * smoothstep(F.threshold, F.threshold + 0.01, v);
}

@fragment
fn fs_highpass(in: Quad) -> @location(0) vec4f {
    let px = 1.0 / vec2f(textureDimensions(src));
    let c = bright_part(in.uv + vec2f(-px.x, -px.y)) + bright_part(in.uv + vec2f(px.x, -px.y))
          + bright_part(in.uv + vec2f(-px.x, px.y)) + bright_part(in.uv + vec2f(px.x, px.y));
    return vec4f(c * 0.25, 1.0);
}

struct Blur {
    dir_inv: vec4f,   // xy: direction * (1 / target size)
    radius: u32,
    p0: u32, p1: u32, p2: u32,
}
@group(2) @binding(0) var<uniform> B: Blur;

// UnrealBloomPass's separable Gaussian, kernel radius 2, 3, 4, 5 or 6 by level (half its
// 3 to 11, since levels here have half the texels).
// Neighbouring taps are read in pairs: one filtered fetch between texels k and k+1, placed
// by their weights, returns their weighted sum, so each side takes half the fetches.
fn gauss(x: f32, r: f32) -> f32 { return exp(-0.5 * x * x / (r * r)); }

@fragment
fn fs_blur(in: Quad) -> @location(0) vec4f {
    let r = f32(B.radius);
    var wsum = 1.0;
    var sum = textureSampleLevel(src, samp, in.uv, 0.0).rgb;
    for (var i = 1u; i < B.radius; i += 2u) {
        let x = f32(i);
        let w0 = gauss(x, r);
        let w1 = select(0.0, gauss(x + 1.0, r), i + 1u < B.radius);
        let w = w0 + w1;
        let off = B.dir_inv.xy * (x + w1 / w);
        sum += (textureSampleLevel(src, samp, in.uv + off, 0.0).rgb + textureSampleLevel(src, samp, in.uv - off, 0.0).rgb) * w;
        wsum += 2.0 * w;
    }
    return vec4f(sum / wsum, 1.0);
}

@group(1) @binding(2) var mip1: texture_2d<f32>;
@group(1) @binding(3) var mip2: texture_2d<f32>;
@group(1) @binding(4) var mip3: texture_2d<f32>;
@group(1) @binding(5) var mip4: texture_2d<f32>;

fn bloom_factor(f: f32) -> f32 { return mix(f, 1.2 - f, F.bloom_radius); }

// ---- Final: scene + bloom, then trails, background, vignette and tone in one pass.

@group(1) @binding(6) var bloom_tex: texture_2d<f32>;
@group(1) @binding(7) var history: texture_2d<f32>;

fn finish(c0: vec3f, uv: vec2f, px: vec2f) -> vec4f {
    // Colour: the simulation's saturation, around each pixel's luminance, then its red,
    // green and blue; before the background, which keeps the theme's colour.
    let lum = dot(c0, vec3f(0.2126, 0.7152, 0.0722));
    var c = max(mix(vec3f(lum), c0, F.tint.x), vec3f(0.0)) * F.tint.yzw;
    // The background shows through where the scene is dark: how much of it a pixel hides
    // rises smoothly with the pixel's brightness.
    let cover = 1.0 - exp(-4.0 * dot(c, vec3f(0.2126, 0.7152, 0.0722)));
    c = c + F.bg.rgb * (1.0 - cover);
    // Vignette: darkening that starts some way out from the centre and deepens toward the
    // corners. A larger offset pulls the start inward; darkness sets how deep it goes.
    if ((F.flags & 2u) != 0u) {
        let r = length((uv - 0.5) * 2.0) * F.vig_offset;
        c = c * (1.0 - clamp(F.vig_dark * 0.55 * smoothstep(0.25, 1.35, r), 0.0, 1.0));
    }
    // Omasim's tone pass: out = gain * x / (1 + k * x) on the brightest channel.
    let x = max(max(c.r, c.g), max(c.b, 1e-5));
    c = c * ((F.gain * x / (1.0 + F.k * x)) / x);
    c = c * (1.0 - F.shade * behind_windows(px));
    // Premultiplied, for the screensaver's fade over the desktop.
    return vec4f(c * F.opacity, F.opacity);
}

// 1 under a window on this output (rounded like Hyprland's corners, with a pixel of
// antialiasing), 0 elsewhere: see-through windows read better with less wallpaper behind.
fn behind_windows(p: vec2f) -> f32 {
    if (F.shade_count == 0u) { return 0.0; }
    var inside = 0.0;
    for (var k = 0u; k < F.shade_count; k++) {
        let r = F.rects[k];
        let half = (r.zw - r.xy) * 0.5;
        let rad = min(F.shade_radius, min(half.x, half.y));
        let q = abs(p - (r.xy + half)) - half + rad;
        let d = length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - rad;
        inside = max(inside, clamp(0.5 - d, 0.0, 1.0));
    }
    return inside;
}

fn scene_plus_bloom(uv: vec2f) -> vec3f {
    var c = textureSampleLevel(src, samp, uv, 0.0).rgb;
    // UnrealBloomPass's composite of the five blurred levels, done here rather than in a
    // pass of its own.
    if ((F.flags & 4u) != 0u) {
        c += F.bloom_strength * (bloom_factor(1.0) * textureSampleLevel(bloom_tex, samp, uv, 0.0).rgb
          + bloom_factor(0.8) * textureSampleLevel(mip1, samp, uv, 0.0).rgb
          + bloom_factor(0.6) * textureSampleLevel(mip2, samp, uv, 0.0).rgb
          + bloom_factor(0.4) * textureSampleLevel(mip3, samp, uv, 0.0).rgb
          + bloom_factor(0.2) * textureSampleLevel(mip4, samp, uv, 0.0).rgb);
    }
    return c;
}

// Where an output's pixel falls in the scene (a mirrored screen of another shape shows
// its middle). The vignette keeps to the output's own frame.
fn cropped(uv: vec2f) -> vec2f {
    return 0.5 + (uv - 0.5) * vec2f(F.crop_x, F.crop_y);
}

@fragment
fn fs_final(in: Quad) -> @location(0) vec4f {
    return finish(scene_plus_bloom(cropped(in.uv)), in.uv, in.pos.xy);
}

struct TrailsOut {
    @location(0) color: vec4f,
    @location(1) history: vec4f,
}

// AfterimagePass: max(new, old * damp), dropping old channels at or below 0.1.
@fragment
fn fs_final_trails(in: Quad) -> TrailsOut {
    let n = scene_plus_bloom(in.uv);
    let o = textureSampleLevel(history, samp, in.uv, 0.0).rgb;
    let kept = select(vec3f(0.0), o * F.trails, o > vec3f(0.1));
    let c = max(n, kept);
    var out: TrailsOut;
    out.color = finish(c, in.uv, in.pos.xy);
    out.history = vec4f(c, 1.0);
    return out;
}

// A second output while trails are on: finish from the trails frame the first output's
// pass just wrote.
@fragment
fn fs_finish_history(in: Quad) -> @location(0) vec4f {
    return finish(textureSampleLevel(history, samp, cropped(in.uv), 0.0).rgb, in.uv, in.pos.xy);
}
