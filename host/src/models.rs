//! Procedural meshes: Touch-style controllers, a cursor sphere, and the grid test room.
//! Vertex layout: position (3 floats) + normal (3 floats), triangle list.

use alvr_common::glam::{Mat3, Mat4, Quat, Vec3};
use std::f32::consts::TAU;

#[derive(Default)]
pub struct MeshBuilder {
    pub v: Vec<f32>,
}

impl MeshBuilder {
    fn push(&mut self, m: Mat4, nm: Mat3, p: Vec3, n: Vec3) {
        let p = m.transform_point3(p);
        let n = (nm * n).normalize_or_zero();
        self.v.extend_from_slice(&[p.x, p.y, p.z, n.x, n.y, n.z]);
    }

    /// A grid of (u, v) samples turned into quads by `f(u, v) -> (pos, normal)`.
    fn surface(&mut self, m: Mat4, nu: usize, nv: usize, f: impl Fn(f32, f32) -> (Vec3, Vec3)) {
        let nm = Mat3::from_mat4(m).inverse().transpose();
        for i in 0..nu {
            for j in 0..nv {
                let (u0, u1) = (i as f32 / nu as f32, (i + 1) as f32 / nu as f32);
                let (v0, v1) = (j as f32 / nv as f32, (j + 1) as f32 / nv as f32);
                let a = f(u0, v0);
                let b = f(u1, v0);
                let c = f(u1, v1);
                let d = f(u0, v1);
                for (p, n) in [a, b, c, a, c, d] {
                    self.push(m, nm, p, n);
                }
            }
        }
    }

    /// Unit sphere (radius 1) under `m`.
    pub fn sphere(&mut self, m: Mat4, seg: usize) {
        self.surface(m, seg * 2, seg, |u, v| {
            let (th, ph) = (u * TAU, v * std::f32::consts::PI);
            let n = Vec3::new(ph.sin() * th.cos(), ph.cos(), ph.sin() * th.sin());
            (n, n)
        });
    }

    /// Capped cylinder along +Y from y=0 to y=1, radius r0 at the bottom and r1 at the top.
    pub fn cylinder(&mut self, m: Mat4, r0: f32, r1: f32, seg: usize) {
        self.surface(m, seg, 1, |u, v| {
            let th = -u * TAU;
            let r = r0 + (r1 - r0) * v;
            let dir = Vec3::new(th.cos(), 0.0, th.sin());
            (dir * r + Vec3::Y * v, (dir + Vec3::Y * (r0 - r1)).normalize())
        });
        for (y, r, up) in [(0.0, r0, -1.0f32), (1.0, r1, 1.0)] {
            self.surface(m, seg, 1, |u, v| {
                let th = u * TAU * up;
                (Vec3::new(th.cos() * r * (1.0 - v), y, th.sin() * r * (1.0 - v)), Vec3::Y * up)
            });
        }
    }

    /// Torus in the XZ plane around +Y.
    pub fn torus(&mut self, m: Mat4, major: f32, minor: f32, seg: usize) {
        self.surface(m, seg * 3, seg, |u, v| {
            let (th, ph) = (-u * TAU, v * TAU);
            let ring = Vec3::new(th.cos(), 0.0, th.sin());
            let n = ring * ph.cos() + Vec3::Y * ph.sin();
            (ring * major + n * minor, n)
        });
    }

    pub fn vertex_count(&self) -> i32 {
        (self.v.len() / 6) as i32
    }
}

fn trs(t: Vec3, r: Quat, s: Vec3) -> Mat4 {
    Mat4::from_scale_rotation_translation(s, r, t)
}

/// Where the parts of a controller sit, in its local space (-Z forward, +Y up, meters).
/// `side` is -1 for the left hand, +1 for the right.
pub struct ControllerLayout {
    pub primary: Vec3,   // A / X
    pub secondary: Vec3, // B / Y
    pub stick: Vec3,
    pub trigger: Vec3,
    pub grip: Vec3,
    pub tip: Vec3, // where the laser starts
}

pub fn controller_layout(side: f32) -> ControllerLayout {
    ControllerLayout {
        primary: Vec3::new(-0.009 * side, 0.024, -0.028),
        secondary: Vec3::new(-0.005 * side, 0.024, -0.042),
        stick: Vec3::new(0.010 * side, 0.026, -0.038),
        trigger: Vec3::new(0.0, -0.016, -0.050),
        grip: Vec3::new(0.017 * side, -0.012, 0.004),
        tip: Vec3::new(0.0, 0.0, 0.0),
    }
}

/// The controller body (handle, thumb face, tracking ring), without its buttons.
pub fn controller_body(side: f32) -> MeshBuilder {
    let mut b = MeshBuilder::default();
    // Handle: runs from behind/below the palm up to the thumb face, tilted forward.
    let handle_rot = Quat::from_rotation_x(-1.15);
    b.cylinder(trs(Vec3::new(0.0, -0.035, 0.045), handle_rot, Vec3::new(1.0, 0.105, 1.0)), 0.017, 0.021, 20);
    // Thumb face: a flattened disc on top.
    b.cylinder(
        trs(Vec3::new(0.0, 0.012, -0.035), Quat::from_rotation_x(-0.25), Vec3::new(1.0, 0.012, 1.25)),
        0.026, 0.026, 28,
    );
    // Tracking ring: arches over the hand and toward the outside, like the original Touch.
    b.torus(
        trs(
            Vec3::new(0.012 * side, 0.035, -0.010),
            Quat::from_rotation_z(-0.55 * side) * Quat::from_rotation_x(0.95),
            Vec3::ONE,
        ),
        0.050, 0.0065, 16,
    );
    b
}

pub fn unit_sphere() -> MeshBuilder {
    let mut b = MeshBuilder::default();
    b.sphere(Mat4::IDENTITY, 10);
    b
}

/// The clarity-test room as line segments: (minor lines, major lines), xyz pairs.
pub fn grid_room() -> (Vec<f32>, Vec<f32>) {
    let (mut minor, mut major) = (Vec::new(), Vec::new());
    let line = |dst: &mut Vec<f32>, a: Vec3, b: Vec3| dst.extend_from_slice(&[a.x, a.y, a.z, b.x, b.y, b.z]);
    // Floor: 20 m square, 0.25 m minor / 1 m major.
    let half = 10.0;
    for i in 0..=80 {
        let x = -half + i as f32 * 0.25;
        let dst = if i % 4 == 0 { &mut major } else { &mut minor };
        line(dst, Vec3::new(x, 0.0, -half), Vec3::new(x, 0.0, half));
        line(dst, Vec3::new(-half, 0.0, x), Vec3::new(half, 0.0, x));
    }
    // A 4 x 3 x 4 m box around the play area with 0.5 m wall grids: good for judging
    // sharpness at a known distance and whether lines stay put during fast head turns.
    let (w, h) = (2.0f32, 3.0f32);
    for i in 0..=8 {
        let t = -w + i as f32 * 0.5;
        for (a, b) in [
            (Vec3::new(t, 0.0, -w), Vec3::new(t, h, -w)),
            (Vec3::new(t, 0.0, w), Vec3::new(t, h, w)),
            (Vec3::new(-w, 0.0, t), Vec3::new(-w, h, t)),
            (Vec3::new(w, 0.0, t), Vec3::new(w, h, t)),
        ] {
            line(&mut major, a, b);
        }
    }
    for j in 0..=6 {
        let y = j as f32 * 0.5;
        for (a, b) in [
            (Vec3::new(-w, y, -w), Vec3::new(w, y, -w)),
            (Vec3::new(-w, y, w), Vec3::new(w, y, w)),
            (Vec3::new(-w, y, -w), Vec3::new(-w, y, w)),
            (Vec3::new(w, y, -w), Vec3::new(w, y, w)),
        ] {
            line(&mut major, a, b);
        }
    }
    (minor, major)
}
