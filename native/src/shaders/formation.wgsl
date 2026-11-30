// Host for the translated formation code: one invocation per particle. Writes where the
// particle should be (target.xyz, scale in w) and its colour (rgb, opacity in a).
@group(0) @binding(0) var<uniform> F: Frame;
@group(0) @binding(1) var<storage, read_write> targets: array<vec4f>;
@group(0) @binding(2) var<storage, read_write> colors: array<vec4f>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3u) {
    let idx = id.x * F.stride;
    if (idx >= F.count) { return; }
    js_i = f32(idx);
    js_iu = idx;
    js_count = f32(F.count);
    js_countu = F.count;
    js_time = F.time;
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
    targets[idx] = vec4f(o_target, o_scale);
    colors[idx] = vec4f(o_color, o_opacity);
}
