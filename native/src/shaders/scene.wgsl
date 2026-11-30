@group(0) @binding(0) var<uniform> F: Frame;

// ---- Scene: one flat, camera-facing particle per instance, a disc or a square.

@group(1) @binding(0) var<storage, read> positions: array<vec4f>;
@group(1) @binding(1) var<storage, read> targets_s: array<vec4f>;
@group(1) @binding(2) var<storage, read> colors_s: array<vec4f>;

struct SceneOut {
    @builtin(position) pos: vec4f,
    @location(0) color: vec3f,
    @location(1) corner: vec2f,
}

// Two triangles covering the square from (-1, -1) to (1, 1).
const QUAD = array<vec2f, 6>(vec2f(-1.0, -1.0), vec2f(1.0, -1.0), vec2f(1.0, 1.0), vec2f(-1.0, -1.0), vec2f(1.0, 1.0), vec2f(-1.0, 1.0));
// Half-widths in scene units, giving a disc and a square about the same area.
const DISC_R: f32 = 0.15;
const SQUARE_R: f32 = 0.133;

@vertex
fn vs_scene(@builtin(vertex_index) vi: u32, @builtin(instance_index) inst: u32) -> SceneOut {
    // Thinned out and at a lower resolution (performance mode), the remaining particles
    // grow so the formation still reads as a whole (see gpu::particle_grow).
    let ii = inst * F.stride;
    let c = QUAD[vi];
    let square = (F.flags & 8u) != 0u;
    let r = select(DISC_R, SQUARE_R, square) * targets_s[ii].w * F.grow;
    // The camera's right and up directions, from the first two rows of view_proj (each is
    // the view's row scaled by the projection), so the particle faces the camera.
    let m = F.view_proj;
    let right = normalize(vec3f(m[0][0], m[1][0], m[2][0]));
    let up = normalize(vec3f(m[0][1], m[1][1], m[2][1]));
    var out: SceneOut;
    out.pos = m * vec4f(positions[ii].xyz + (right * c.x + up * c.y) * r, 1.0);
    out.color = colors_s[ii].rgb;
    out.corner = c;
    return out;
}

@fragment
fn fs_scene(in: SceneOut) -> @location(0) vec4f {
    if ((F.flags & 8u) == 0u && dot(in.corner, in.corner) > 1.0) {
        discard;
    }
    return vec4f(in.color, 1.0);
}
