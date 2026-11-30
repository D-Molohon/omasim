// Omasim's particle physics, one fixed step per dispatch.
//
// Each particle is a damped spring pulling it to its target. The spring has the same
// stiffness and damping for every particle, so the CPU solves it exactly for one step
// once per frame (`spring_step` in gpu.rs) and hands over the result as a 2x2 matrix:
// offset' = m_ee * offset + m_ev * vel, vel' = m_ve * offset + m_vv * vel. That's stable
// at any stiffness and step length, and costs four multiply-adds here.
//
// Extra forces (turbulence, flocking's separation) act as an impulse before the spring
// step.
@group(0) @binding(0) var<uniform> F: Frame;
@group(0) @binding(1) var<storage, read> targets: array<vec4f>;
@group(0) @binding(2) var<storage, read> pos_in: array<vec4f>;
@group(0) @binding(3) var<storage, read> vel_in: array<vec4f>;
@group(0) @binding(4) var<storage, read_write> pos_out: array<vec4f>;
@group(0) @binding(5) var<storage, read_write> vel_out: array<vec4f>;

const MAX_SPEED: f32 = 700.0;
const SEPARATION_RADIUS: f32 = 3.5;
const SEPARATION_PUSH: f32 = 110.0;

// A swirling, divergence-free flow: the curl of a vector potential made of products of
// sines, worked out by hand, in two octaves (the second turned off the axes so the
// pattern doesn't line up with them). Slowly drifting phases make it evolve.
fn swirl_octave(p: vec3f, t: f32) -> vec3f {
    let a = p.y + t;
    let b = p.z - t * 0.7;
    let c = p.z + t * 1.3;
    let d = p.x + t * 0.4;
    let e = p.x - t * 0.9;
    let g = p.y + t * 0.6;
    // Potential: (sin a cos b, sin c cos d, sin e cos g); these are its partial derivatives.
    let dzy = -sin(e) * sin(g);
    let dyz = cos(c) * cos(d);
    let dxz = -sin(a) * sin(b);
    let dzx = cos(e) * cos(g);
    let dyx = -sin(c) * sin(d);
    let dxy = cos(a) * cos(b);
    return vec3f(dzy - dyz, dxz - dzx, dyx - dxy);
}

fn swirl(p: vec3f, t: f32) -> vec3f {
    let q = vec3f(0.80 * p.x - 0.36 * p.y + 0.48 * p.z, 0.60 * p.x + 0.48 * p.y - 0.64 * p.z, 0.0 * p.x + 0.80 * p.y + 0.60 * p.z);
    return swirl_octave(p * 0.06, t * 0.25) + 0.5 * swirl_octave(q * 0.14 + 3.1, t * 0.4);
}

// A 32-bit integer hash (PCG's output permutation).
fn pcg(n: u32) -> u32 {
    let s = n * 747796405u + 2891336453u;
    let w = ((s >> ((s >> 28u) + 4u)) ^ s) * 277803737u;
    return (w >> 22u) ^ w;
}

// Pushes a particle away from a few others it is too close to: two near it in index order
// (formations usually place neighbouring indices close together) and one anywhere, picked
// afresh every step.
fn separation(idx: u32, pos: vec3f) -> vec3f {
    let frame = u32(F.time * 60.0);
    let r = pcg(idx ^ (F.seed + frame * 2654435761u));
    var picks = array<u32, 3>(
        idx + 1u + (r & 7u),
        idx + F.count - 1u - ((r >> 3u) & 7u),
        pcg(r) ,
    );
    var push = vec3f(0.0);
    for (var k = 0; k < 3; k++) {
        let o = picks[k] % F.count;
        if (o == idx) { continue; }
        let away = pos - pos_in[o].xyz;
        let d = length(away);
        if (d > 1e-3 && d < SEPARATION_RADIUS) {
            let f = 1.0 - d / SEPARATION_RADIUS;
            push += away / d * f * f * SEPARATION_PUSH;
        }
    }
    return push;
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3u) {
    let idx = id.x * F.stride;
    if (idx >= F.count) { return; }
    let tgt = targets[idx].xyz;

    // Particles that haven't been simulated (performance mode's thinning just ended, or
    // the renderer is new after it) are placed straight onto the formation rather than
    // flying back in from where they were left.
    if (F.snap == 1u || (F.snap > 1u && idx % F.snap != 0u)) {
        pos_out[idx] = vec4f(tgt, 1.0);
        vel_out[idx] = vec4f(0.0);
        return;
    }

    let pos = pos_in[idx].xyz;
    var vel = vel_in[idx].xyz;
    var push = vec3f(0.0);
    if (F.swirl > 0.0) {
        push += swirl(pos, F.time) * F.swirl;
    }
    if (F.mode == 2u) {
        push += separation(idx, pos);
    }
    vel += push * F.dt;

    let off = pos - tgt;
    var v = F.m_ve * off + F.m_vv * vel;
    let speed = length(v);
    if (speed > MAX_SPEED) { v *= MAX_SPEED / speed; }
    pos_out[idx] = vec4f(tgt + F.m_ee * off + F.m_ev * vel, 1.0);
    vel_out[idx] = vec4f(v, 0.0);
}
