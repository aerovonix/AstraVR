//! Rigid transforms on OpenXR poses (unit quaternion + translation).

use openxr_sys as xr;

pub type Quat = [f32; 4]; // x, y, z, w
pub type Vec3 = [f32; 3];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub q: Quat,
    pub p: Vec3,
}

impl Pose {
    pub const IDENTITY: Self = Self { q: [0.0, 0.0, 0.0, 1.0], p: [0.0; 3] };

    pub fn from_xr(p: &xr::Posef) -> Self {
        Self {
            q: normalize([p.orientation.x, p.orientation.y, p.orientation.z, p.orientation.w]),
            p: [p.position.x, p.position.y, p.position.z],
        }
    }

    pub fn to_xr(self) -> xr::Posef {
        xr::Posef {
            orientation: xr::Quaternionf { x: self.q[0], y: self.q[1], z: self.q[2], w: self.q[3] },
            position: xr::Vector3f { x: self.p[0], y: self.p[1], z: self.p[2] },
        }
    }

    pub fn from_wire(p: &astravr_xrproto::Pose) -> Self {
        Self { q: normalize(p.orientation), p: p.position }
    }

    pub fn to_wire(self) -> astravr_xrproto::Pose {
        astravr_xrproto::Pose { orientation: self.q, position: self.p }
    }

    /// `self` then `inner`: a pose given in `self`'s frame, expressed in the parent frame.
    pub fn compose(&self, inner: &Pose) -> Pose {
        let r = rotate(self.q, inner.p);
        Pose { q: normalize(mul(self.q, inner.q)), p: [self.p[0] + r[0], self.p[1] + r[1], self.p[2] + r[2]] }
    }

    pub fn inverse(&self) -> Pose {
        let qi = conj(self.q);
        let p = rotate(qi, self.p);
        Pose { q: qi, p: [-p[0], -p[1], -p[2]] }
    }

    /// Only the turn about the vertical axis, at the same place.
    pub fn yaw_only(&self) -> Pose {
        // Forward (-Z) projected onto the floor gives the heading.
        let f = rotate(self.q, [0.0, 0.0, -1.0]);
        let yaw = f32::atan2(-f[0], -f[2]);
        let (s, c) = (yaw * 0.5).sin_cos();
        Pose { q: [0.0, s, 0.0, c], p: self.p }
    }
}

pub fn mul(a: Quat, b: Quat) -> Quat {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

pub fn conj(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

pub fn normalize(q: Quat) -> Quat {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n < 1e-6 || !n.is_finite() {
        return [0.0, 0.0, 0.0, 1.0];
    }
    [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
}

pub fn rotate(q: Quat, v: Vec3) -> Vec3 {
    // v + 2 * cross(q.xyz, cross(q.xyz, v) + w * v)
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let c1 = [y * v[2] - z * v[1] + w * v[0], z * v[0] - x * v[2] + w * v[1], x * v[1] - y * v[0] + w * v[2]];
    [
        v[0] + 2.0 * (y * c1[2] - z * c1[1]),
        v[1] + 2.0 * (z * c1[0] - x * c1[2]),
        v[2] + 2.0 * (x * c1[1] - y * c1[0]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_round_trip() {
        let (s, c) = (0.4f32).sin_cos();
        let a = Pose { q: normalize([s * 0.3, s * 0.9, s * 0.1, c]), p: [1.0, 2.0, -3.0] };
        let id = a.compose(&a.inverse());
        assert!(id.p.iter().all(|v| v.abs() < 1e-5));
        assert!((id.q[3].abs() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn rotate_quarter_turn() {
        let (s, c) = (std::f32::consts::FRAC_PI_4).sin_cos(); // 90 degrees about Y
        let v = rotate([0.0, s, 0.0, c], [1.0, 0.0, 0.0]);
        assert!((v[0]).abs() < 1e-5 && (v[2] + 1.0).abs() < 1e-5);
    }
}
