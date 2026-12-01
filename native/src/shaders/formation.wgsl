// Host for the translated formation code: one invocation per particle. Writes where the
// particle should be (target.xyz, scale in w) and its colour (rgb, opacity in a).
@group(0) @binding(0) var<uniform> F: Frame;
@group(0) @binding(1) var<storage, read_write> targets: array<vec4f>;
@group(0) @binding(2) var<storage, read_write> colors: array<vec4f>;
// Both ping-pong position buffers, for F.shift.
@group(0) @binding(4) var<storage, read_write> pos0: array<vec4f>;
@group(0) @binding(5) var<storage, read_write> pos1: array<vec4f>;

// A random number from 0 to 1 for each u32 (PCG's output step).
fn jitter_hash(x: u32) -> f32 {
    var v = x * 747796405u + 2891336453u;
    v = ((v >> ((v >> 28u) + 4u)) ^ v) * 277803737u;
    v = (v >> 22u) ^ v;
    return f32(v) / 4294967295.0;
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3u) {
    let idx = id.x * F.stride;
    if (idx >= F.count) { return; }
    js_i = f32(idx);
    js_iu = idx;
    js_count = f32(F.count);
    js_countu = F.count;
    js_time = F.time;
    js_seed = F.formation_seed;
    js_rand = idx * 1664525u + F.seed;
    js_budget = LOOP_BUDGET;
    // target and color start from the particle's own values from the last frame, so code
    // that only changes one of them keeps the other.
    let prev_t = targets[idx];
    let prev_c = colors[idx];
    o_target = prev_t.xyz;
    o_color = prev_c.rgb;
    o_scale = 1.0;
    o_opacity = 1.0;
    formation();
    // Jitter (experimental): the target jumps to a random spot near where the formation
    // put it, jitter_rate times a second, each particle at its own moments, and the
    // physics springs the particle after it, so it shakes rather than blinks.
    if (F.jitter_reach > 0.0) {
        let tick = u32(floor(F.time * F.jitter_rate + jitter_hash(idx * 4u))) % 997u;
        let k = idx * 4u + tick * 0x9e3779b9u;
        let r = vec3f(jitter_hash(k + 1u), jitter_hash(k + 2u), jitter_hash(k + 3u)) * 2.0 - 1.0;
        o_target += r * F.jitter_reach;
    }
    // The particle count just changed (resolution): many formations lay their particles
    // out by the count, so every target may have moved. Each particle moves with its own
    // target, keeping its speed and how far it trailed it, so the formation re-forms at
    // once and carries on as it was, rather than flying over (bunching up and
    // scattering) or stopping dead. Particles joining keep where they were relative to
    // their old targets, so they land in place too.
    if (F.shift != 0u) {
        let d = o_target - prev_t.xyz;
        if (F.shift == 1u) { pos0[idx] = vec4f(pos0[idx].xyz + d, 1.0); }
        else { pos1[idx] = vec4f(pos1[idx].xyz + d, 1.0); }
    }
    targets[idx] = vec4f(o_target, o_scale);
    colors[idx] = vec4f(o_color, o_opacity);
}
