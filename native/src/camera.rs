//! The camera: a 60° perspective camera auto-rotating around the origin, framed the way
//! formations expect (the same field of view and start as three.js exports, so imports
//! look as their authors framed them).

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    /// How far round the orbit (radians, as three.js's theta: atan2(x, z)).
    pub az: f64,
    /// Tilt (radians): 0 looks at the formation level, a quarter turn from straight
    /// above; it goes on over the top, so half a turn looks from the far side with the
    /// picture upside down.
    pub tilt: f64,
    /// Distance from the formation.
    pub radius: f64,
    /// On the far side (a distance below 0): half a turn round, still upright.
    pub behind: bool,
    /// Roll (radians): the picture turned about the line of sight.
    pub roll: f64,
    pub aspect: f64,
    /// The formation slid across the screen: right, up (see `ExportOptions`).
    pub shift: [f64; 2],
    /// The camera moved from its orbit: right and up still aimed at the formation; back
    /// and forward (below 0) along the line of sight, the aim going with it, so it flies
    /// on through the formation rather than turning round as it passes the middle.
    pub eye: [f64; 3],
}

impl Camera {
    /// The default start position (0, 0, 100), or Omasim's distance/height override:
    /// `distance` out along the ground, `height` up.
    pub fn new(distance: f64, height: f64, aspect: f64) -> Self {
        let mut c = Camera {
            az: 0.0,
            tilt: 0.0,
            radius: 100.0,
            behind: false,
            roll: 0.0,
            aspect,
            shift: [0.0; 2],
            eye: [0.0; 3],
        };
        c.set_view(distance, height, None);
        c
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
        self.az -= angle;
    }

    /// Keeps the orbit angle; sets the distance (`distance` along the ground and `height`
    /// up, as Omasim's prelude does) and the tilt: `tilt` degrees if given, or else the
    /// tilt that distance and height make. A distance below 0 is as far on the other side
    /// of the formation, looking back at it; at 0 the camera sits just off its middle.
    pub fn set_view(&mut self, distance: f64, height: f64, tilt: Option<f64>) {
        let r = distance.abs();
        self.behind = distance < 0.0;
        self.radius = r.hypot(height).max(0.5);
        self.tilt = tilt.map(f64::to_radians).unwrap_or(height.atan2(r));
    }

    /// The tilt in degrees that a distance and height make (see `set_view`).
    pub fn tilt_of(distance: f64, height: f64) -> f64 {
        height.atan2(distance.abs()).to_degrees()
    }

    /// How far round the orbit, with the far side's half turn.
    fn turned(&self) -> f64 {
        if self.behind {
            self.az + std::f64::consts::PI
        } else {
            self.az
        }
    }

    /// Where the camera orbits, before `eye` and `shift`.
    pub fn pos(&self) -> [f64; 3] {
        let (st, ct) = self.tilt.sin_cos();
        let (sa, ca) = self.turned().sin_cos();
        [
            self.radius * ct * sa,
            self.radius * st,
            self.radius * ct * ca,
        ]
    }

    pub fn view_proj(&self) -> [[f32; 4]; 4] {
        let proj = perspective(60f64.to_radians(), self.aspect, 0.1, 2000.0);
        let (eye, target, up) = self.eye_and_target();
        let view = look_at(eye, target, up);
        let m = mul(&proj, &view);
        let mut out = [[0f32; 4]; 4];
        for c in 0..4 {
            for r in 0..4 {
                out[c][r] = m[c][r] as f32;
            }
        }
        out
    }

    /// Where the camera is, what it looks at, and which way is up on screen: the
    /// orbit's own right, up and back (up following the tilt over the top), turned by the
    /// roll, with `shift` and `eye` applied along them, so they mean the same on screen
    /// however far round the orbit it is.
    pub fn eye_and_target(&self) -> ([f64; 3], [f64; 3], [f64; 3]) {
        let pos = self.pos();
        let (st, ct) = self.tilt.sin_cos();
        let (sa, ca) = self.turned().sin_cos();
        let back = [ct * sa, st, ct * ca];
        let up0 = [-st * sa, ct, -st * ca];
        // Right = up x back.
        let right0 = [
            up0[1] * back[2] - up0[2] * back[1],
            up0[2] * back[0] - up0[0] * back[2],
            up0[0] * back[1] - up0[1] * back[0],
        ];
        let (sr, cr) = self.roll.sin_cos();
        let right: [f64; 3] = std::array::from_fn(|i| right0[i] * cr + up0[i] * sr);
        let up: [f64; 3] = std::array::from_fn(|i| up0[i] * cr - right0[i] * sr);
        if self.shift == [0.0; 2] && self.eye == [0.0; 3] {
            return (pos, [0.0; 3], up);
        }
        let along = |v: [f64; 3]| -> [f64; 3] {
            std::array::from_fn(|i| right[i] * v[0] + up[i] * v[1] + back[i] * v[2])
        };
        // Moving the formation one way is moving the camera and its aim the other.
        let (s, e) = (along([self.shift[0], self.shift[1], 0.0]), along(self.eye));
        // Forward, the aim goes ahead with the camera: always the orbit's distance ahead,
        // so the camera never reaches it and never turns round.
        let ahead = self.eye[2].min(0.0);
        let target: [f64; 3] = std::array::from_fn(|i| back[i] * ahead - s[i]);
        let eye: [f64; 3] = std::array::from_fn(|i| pos[i] + e[i] - s[i]);
        (eye, target, up)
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
    // Looking straight up or down, "up" can't be the world's.
    let up = if dot(cross(f, up), cross(f, up)) < 1e-12 {
        [0.0, 0.0, -1.0]
    } else {
        up
    };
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

    /// Where (0, 0, 0) lands on screen, -1 to 1 each way.
    fn origin_on_screen(cam: &Camera) -> (f32, f32) {
        let m = cam.view_proj();
        (m[3][0] / m[3][3], m[3][1] / m[3][3])
    }

    #[test]
    fn moving_the_formation_moves_it_on_screen_wherever_the_orbit_is() {
        for turn in [0.0, 1.0, 2.5, 4.0] {
            let mut cam = Camera::new(45.0, -5.0, 1.6);
            cam.rotate(turn);
            let (x0, y0) = origin_on_screen(&cam);
            cam.shift = [10.0, 0.0];
            let (x, y) = origin_on_screen(&cam);
            assert!(
                x > x0 + 0.1 && (y - y0).abs() < 0.05,
                "right: {turn} {x0},{y0} -> {x},{y}"
            );
            cam.shift = [0.0, 10.0];
            let (x, y) = origin_on_screen(&cam);
            assert!(
                y > y0 + 0.1 && (x - x0).abs() < 0.05,
                "up: {turn} {x0},{y0} -> {x},{y}"
            );
        }
    }

    #[test]
    fn moving_the_camera_keeps_the_formation_centred() {
        let mut cam = Camera::new(45.0, 0.0, 1.6);
        cam.rotate(0.7);
        for eye in [
            [255.0, 0.0, 0.0],
            [0.0, -255.0, 0.0],
            [0.0, 0.0, 255.0],
            [0.0, 0.0, -30.0],
            [-90.0, 0.0, 0.0],
        ] {
            cam.eye = eye;
            let (x, y) = origin_on_screen(&cam);
            assert!(x.abs() < 1e-3 && y.abs() < 1e-3, "{eye:?}: {x},{y}");
            assert!(
                cam.view_proj().iter().flatten().all(|v| v.is_finite()),
                "{eye:?}"
            );
        }
        // Higher means looking down on it.
        cam.eye = [0.0, 100.0, 0.0];
        assert!(cam.eye_and_target().0[1] > 90.0);
    }

    #[test]
    fn rotate_keeps_radius_and_height() {
        let mut cam = Camera::new(150.0, 30.0, 1.0);
        cam.rotate(1.0);
        let p = cam.pos();
        let r = (p[0].powi(2) + p[2].powi(2)).sqrt();
        assert!((r - 150.0).abs() < 1e-9 && (p[1] - 30.0).abs() < 1e-9);
    }

    /// Where a point lands on screen, -1 to 1 each way.
    fn on_screen(cam: &Camera, p: [f64; 3]) -> (f64, f64) {
        let m = cam.view_proj();
        let c: [f64; 4] = std::array::from_fn(|r| {
            (0..3).map(|k| m[k][r] as f64 * p[k]).sum::<f64>() + m[3][r] as f64
        });
        (c[0] / c[3], c[1] / c[3])
    }

    #[test]
    fn tilt_goes_over_the_top_and_round() {
        let mut cam = Camera::new(45.0, 0.0, 1.6);
        let up = [0.0, 10.0, 0.0];
        // Level: the formation's up is up on screen.
        assert!(on_screen(&cam, up).1 > 0.1);
        // A quarter turn: from straight above, at the same distance.
        cam.set_view(45.0, 0.0, Some(90.0));
        let p = cam.pos();
        assert!((p[1] - 45.0).abs() < 1e-9 && p[0].abs() < 1e-9 && p[2].abs() < 1e-9);
        assert!(cam.view_proj().iter().flatten().all(|v| v.is_finite()));
        // Half a turn either way: from the far side, upside down.
        for t in [180.0, -180.0] {
            cam.set_view(45.0, 0.0, Some(t));
            assert!(cam.pos()[2] < -44.0, "{t}: {:?}", cam.pos());
            assert!(on_screen(&cam, up).1 < -0.1, "{t}");
        }
        // Without a tilt given, height makes it, as before.
        cam.set_view(45.0, 45.0, None);
        assert!((cam.tilt.to_degrees() - 45.0).abs() < 1e-9);
        assert!((Camera::tilt_of(45.0, 45.0) - 45.0).abs() < 1e-9);
    }

    #[test]
    fn a_distance_below_zero_is_the_far_side_upright() {
        let mut cam = Camera::new(45.0, 0.0, 1.6);
        let (right, up) = ([10.0, 0.0, 0.0], [0.0, 10.0, 0.0]);
        assert!(on_screen(&cam, right).0 > 0.1);
        cam.set_view(-45.0, 0.0, None);
        assert!((cam.pos()[2] + 45.0).abs() < 1e-9, "{:?}", cam.pos());
        assert!(on_screen(&cam, right).0 < -0.1, "seen from behind");
        assert!(on_screen(&cam, up).1 > 0.1, "still upright");
        // 0: just off the middle, nothing undefined.
        cam.set_view(0.0, 0.0, None);
        assert!(cam.radius > 0.0 && cam.view_proj().iter().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn forward_flies_through_without_turning_round() {
        let mut cam = Camera::new(30.0, 0.0, 1.6);
        cam.rotate(0.4);
        let look = |cam: &Camera| {
            let (e, t, _) = cam.eye_and_target();
            let d: [f64; 3] = std::array::from_fn(|i| t[i] - e[i]);
            let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            (e, d.map(|v| v / n))
        };
        let (start, dir) = look(&cam);
        let mut last = start;
        for z in (0..=255).map(|k| -(k as f64)) {
            cam.eye = [0.0, 0.0, z];
            let (e, d) = look(&cam);
            assert!(
                (0..3).all(|i| (d[i] - dir[i]).abs() < 1e-9),
                "{z}: turned to {d:?}"
            );
            let step =
                ((e[0] - last[0]).powi(2) + (e[1] - last[1]).powi(2) + (e[2] - last[2]).powi(2))
                    .sqrt();
            assert!(step < 1.0 + 1e-9, "{z}: jumped {step}");
            last = e;
            assert!(
                cam.view_proj().iter().flatten().all(|v| v.is_finite()),
                "{z}"
            );
        }
        // Past the middle: the formation is behind it.
        cam.eye = [0.0, 0.0, -60.0];
        let m = cam.view_proj();
        let w: f64 = (0..3).map(|k| m[k][3] as f64 * 0.0).sum::<f64>() + m[3][3] as f64;
        assert!(w < 0.0, "behind the camera");
    }

    #[test]
    fn roll_turns_the_picture() {
        let mut cam = Camera::new(45.0, 0.0, 1.0);
        let right = [10.0, 0.0, 0.0];
        let (x, y) = on_screen(&cam, right);
        assert!(x > 0.1 && y.abs() < 1e-6);
        cam.roll = 90f64.to_radians();
        let (x, y) = on_screen(&cam, right);
        assert!(x.abs() < 1e-6 && y.abs() > 0.1, "{x},{y}");
        cam.roll = 180f64.to_radians();
        assert!(on_screen(&cam, right).0 < -0.1);
        // The formation stays in the middle.
        let (x, y) = on_screen(&cam, [0.0; 3]);
        assert!(x.abs() < 1e-6 && y.abs() < 1e-6);
    }
}
