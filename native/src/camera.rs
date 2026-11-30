//! The camera: a 60° perspective camera auto-rotating around the origin, framed the way
//! formations expect (the same field of view and start as three.js exports, so imports
//! look as their authors framed them).

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub pos: [f64; 3],
    pub aspect: f64,
}

impl Camera {
    /// The default start position (0, 0, 100), or Omasim's distance/height override.
    pub fn new(distance: f64, height: f64, aspect: f64) -> Self {
        Camera {
            pos: [0.0, height, if distance > 0.0 { distance } else { 100.0 }],
            aspect,
        }
    }

    /// A three.js OrbitControls orbit speed (`autoRotateSpeed`, which turns a fixed angle per
    /// browser frame, so in a browser it speeds up with the frame rate). Omasim turns
    /// it into a fixed rate in radians per second, as the browser would turn at
    /// ORBIT_REFERENCE_FPS, so the frame rate only changes smoothness: autoRotateSpeed 2
    /// (the exports' default) is one revolution every two minutes at any fps.
    pub fn orbit_rate(spin_rate: f64) -> f64 {
        const ORBIT_REFERENCE_FPS: f64 = 15.0;
        std::f64::consts::TAU / 3600.0 * spin_rate * ORBIT_REFERENCE_FPS
    }

    /// Rotates around the vertical axis. OrbitControls' rotateLeft decreases theta.
    pub fn rotate(&mut self, angle: f64) {
        let [x, y, z] = self.pos;
        let (s, c) = (-angle).sin_cos();
        // theta = atan2(x, z); rotating theta by -angle.
        self.pos = [x * c + z * s, y, -x * s + z * c];
    }

    /// Keeps the orbit angle; sets radius (in the horizontal plane, as Omasim's prelude does)
    /// and height.
    pub fn set_distance(&mut self, distance: f64, height: f64) {
        let az = self.pos[0].atan2(self.pos[2]);
        let r = if distance > 0.0 { distance } else { 100.0 };
        self.pos = [r * az.sin(), height, r * az.cos()];
    }

    pub fn view_proj(&self) -> [[f32; 4]; 4] {
        let proj = perspective(60f64.to_radians(), self.aspect, 0.1, 2000.0);
        let view = look_at(self.pos, [0.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let m = mul(&proj, &view);
        let mut out = [[0f32; 4]; 4];
        for c in 0..4 {
            for r in 0..4 {
                out[c][r] = m[c][r] as f32;
            }
        }
        out
    }
}

type M = [[f64; 4]; 4]; // column-major: m[column][row]

fn perspective(fovy: f64, aspect: f64, near: f64, far: f64) -> M {
    // Depth 0..1 (wgpu), not GL's -1..1.
    let f = 1.0 / (fovy / 2.0).tan();
    let mut m = [[0.0; 4]; 4];
    m[0][0] = f / aspect;
    m[1][1] = f;
    m[2][2] = far / (near - far);
    m[2][3] = -1.0;
    m[3][2] = near * far / (near - far);
    m
}

fn look_at(eye: [f64; 3], target: [f64; 3], up: [f64; 3]) -> M {
    let sub = |a: [f64; 3], b: [f64; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let cross = |a: [f64; 3], b: [f64; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let norm = |a: [f64; 3]| {
        let l = dot(a, a).sqrt();
        [a[0] / l, a[1] / l, a[2] / l]
    };
    let f = norm(sub(target, eye));
    let s = norm(cross(f, up));
    let u = cross(s, f);
    let mut m = [[0.0; 4]; 4];
    for i in 0..3 {
        m[i][0] = s[i];
        m[i][1] = u[i];
        m[i][2] = -f[i];
    }
    m[3][0] = -dot(s, eye);
    m[3][1] = -dot(u, eye);
    m[3][2] = dot(f, eye);
    m[3][3] = 1.0;
    m
}

fn mul(a: &M, b: &M) -> M {
    let mut m = [[0.0; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            m[c][r] = (0..4).map(|k| a[k][r] * b[c][k]).sum();
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_projects_to_centre() {
        let cam = Camera::new(100.0, 0.0, 1.6);
        let m = cam.view_proj();
        // Clip coordinates of (0,0,0): column 3.
        let (x, y, w) = (m[3][0], m[3][1], m[3][3]);
        assert!((x / w).abs() < 1e-6 && (y / w).abs() < 1e-6);
    }

    #[test]
    fn rotate_keeps_radius_and_height() {
        let mut cam = Camera::new(150.0, 30.0, 1.0);
        cam.rotate(1.0);
        let r = (cam.pos[0].powi(2) + cam.pos[2].powi(2)).sqrt();
        assert!((r - 150.0).abs() < 1e-9 && cam.pos[1] == 30.0);
    }
}
