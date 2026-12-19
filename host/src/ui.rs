//! Controller input and the placement of the floating launcher panel in the world.

use alvr_common::{
    glam::{Mat4, Quat, Vec2, Vec3},
    Pose,
};
use std::collections::HashMap;

/// How far lasers tilt down from the controller's pose (radians, about 34°): the headset
/// reports a grip-like pose, pointing along the handle like a sword; pointing feels right
/// out of the controller's face instead, which also keeps nearby panels in reach.
pub const LASER_PITCH: f32 = 0.6;

/// The pose lasers point along, for a controller pose.
pub fn aim(p: Pose) -> Pose {
    Pose { orientation: p.orientation * Quat::from_rotation_x(-LASER_PITCH), position: p.position }
}

// ---------------------------------------------------------------- input

/// Edge-detected Touch controller state, built from ALVR's button map.
#[derive(Default, Clone, Copy)]
pub struct HandInput {
    pub trigger: f32,
    pub trigger_pressed: bool,   // went down this frame
    pub primary_pressed: bool,   // A / X
    pub secondary_pressed: bool, // B / Y
    pub menu_pressed: bool,      // left menu button
    pub stick_y: f32,
    pub stick_x: f32,
}

#[derive(Default)]
pub struct InputTracker {
    prev: HashMap<u64, f32>,
}

impl InputTracker {
    pub fn update(&mut self, buttons: &HashMap<u64, f32>) -> [HandInput; 2] {
        use alvr_common::*;
        let get = |id: u64| buttons.get(&id).copied().unwrap_or(0.0);
        let prev = |id: u64| self.prev.get(&id).copied().unwrap_or(0.0);
        let rose = |id: u64, th: f32| get(id) > th && prev(id) <= th;
        let hands = [
            HandInput {
                trigger: get(*LEFT_TRIGGER_VALUE_ID),
                trigger_pressed: rose(*LEFT_TRIGGER_VALUE_ID, 0.6),
                primary_pressed: rose(*LEFT_X_CLICK_ID, 0.5),
                secondary_pressed: rose(*LEFT_Y_CLICK_ID, 0.5),
                menu_pressed: rose(*LEFT_MENU_CLICK_ID, 0.5),
                stick_y: get(*LEFT_THUMBSTICK_Y_ID),
                stick_x: get(*LEFT_THUMBSTICK_X_ID),
            },
            HandInput {
                trigger: get(*RIGHT_TRIGGER_VALUE_ID),
                trigger_pressed: rose(*RIGHT_TRIGGER_VALUE_ID, 0.6),
                primary_pressed: rose(*RIGHT_A_CLICK_ID, 0.5),
                secondary_pressed: rose(*RIGHT_B_CLICK_ID, 0.5),
                menu_pressed: rose(*RIGHT_SYSTEM_CLICK_ID, 0.5),
                stick_y: get(*RIGHT_THUMBSTICK_Y_ID),
                stick_x: get(*RIGHT_THUMBSTICK_X_ID),
            },
        ];
        self.prev = buttons.clone();
        hands
    }
}

// ---------------------------------------------------------------- scene + panel

/// The rotation of a panel at `pos` whose front (+Z) faces `eye`, with its top edge kept
/// level: a yaw towards the eye, then a pitch towards it.
pub fn facing(pos: Vec3, eye: Vec3) -> Quat {
    let d = eye - pos;
    let yaw = f32::atan2(d.x, d.z);
    let level = (d.x * d.x + d.z * d.z).sqrt().max(1e-4);
    // Positive when the eye is above: the panel leans back to look up at it.
    let pitch = f32::atan2(d.y, level).clamp(-1.4, 1.4);
    Quat::from_rotation_y(yaw) * Quat::from_rotation_x(-pitch)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scene {
    Harbor,
    Grid,
}

/// Result of pointing a controller at the panel.
pub struct Hit {
    pub point: Vec3,
    /// 0..1, origin at the panel's top-left.
    pub uv: Vec2,
}

/// A flat panel in the world, facing +Z.
pub struct Panel {
    pub pose: Mat4,
    /// Width along the surface (arc length when curved), in meters.
    pub width: f32,
    pub height: f32,
    /// Radius of the vertical cylinder the panel is bent around, its axis in front of the
    /// panel (towards the viewer); 0 = flat.
    pub radius: f32,
}

impl Panel {
    pub fn new(width: f32, aspect: f32) -> Self {
        Self { pose: Mat4::from_translation(Vec3::new(0.0, 1.4, -1.7)), width, height: width / aspect, radius: 0.0 }
    }

    /// Angle the panel spans around its cylinder (0 when flat).
    pub fn arc(&self) -> f32 {
        if self.radius > 0.0 { self.width / self.radius } else { 0.0 }
    }

    /// Point on the surface at angle `theta` (curved) or x offset (flat), height `y`,
    /// in panel space.
    pub fn surface_point(&self, s: f32, y: f32) -> Vec3 {
        if self.radius > 0.0 {
            let r = self.radius;
            Vec3::new(r * s.sin(), y, r * (1.0 - s.cos()))
        } else {
            Vec3::new(s, y, 0.0)
        }
    }

    /// The surface frame at the right edge, `y` up from the center: position plus rotation
    /// so its +z faces the viewer side.
    pub fn edge_frame(&self, y: f32) -> Mat4 {
        let s = if self.radius > 0.0 { self.arc() / 2.0 } else { self.width / 2.0 };
        let p = self.surface_point(s, y);
        let rot = if self.radius > 0.0 { Quat::from_rotation_y(-s) } else { Quat::IDENTITY };
        self.pose * Mat4::from_rotation_translation(rot, p)
    }

    /// Ray against the (unbounded) surface in panel space: the front-side hit, as
    /// (angle or x, y, point).
    pub fn surface_hit_local(&self, o: Vec3, d: Vec3) -> Option<(f32, f32, Vec3)> {
        if self.radius <= 0.0 {
            if d.z.abs() < 1e-5 {
                return None;
            }
            let t = -o.z / d.z;
            if t <= 0.0 {
                return None;
            }
            let p = o + d * t;
            return Some((p.x, p.y, p));
        }
        let r = self.radius;
        // Cylinder axis: vertical through (0, *, r).
        let (ox, oz) = (o.x, o.z - r);
        let a = d.x * d.x + d.z * d.z;
        if a < 1e-8 {
            return None;
        }
        let b = 2.0 * (ox * d.x + oz * d.z);
        let c = ox * ox + oz * oz - r * r;
        let disc = b * b - 4.0 * a * c;
        if disc < 0.0 {
            return None;
        }
        let sq = disc.sqrt();
        let mut best: Option<(f32, f32, Vec3)> = None;
        for t in [(-b - sq) / (2.0 * a), (-b + sq) / (2.0 * a)] {
            if t <= 0.0 {
                continue;
            }
            let p = o + d * t;
            // The panel side of the cylinder only (not the half behind the viewer).
            if p.z >= r {
                continue;
            }
            let theta = p.x.atan2(r - p.z);
            if best.is_none() {
                best = Some((theta, p.y, p));
            }
        }
        best
    }

    /// Places the panel `distance` m in front of the head, slightly low, facing it.
    pub fn recenter(&mut self, head: &Pose, distance: f32) {
        let fwd = head.orientation * Vec3::NEG_Z;
        let yaw = f32::atan2(-fwd.x, -fwd.z);
        let pos = head.position + Quat::from_rotation_y(yaw) * Vec3::new(0.0, -0.12 * distance, -distance);
        self.pose = Mat4::from_rotation_translation(facing(pos, head.position), pos);
    }

    /// Puts the panel so that `local` (a point in panel space) lands on `target`, facing
    /// `eye`: turned towards it, and tipped up or down as the panel goes below or above it,
    /// so it never turns edge-on however high or low it is placed.
    pub fn place_grabbed(&mut self, target: Vec3, local: Vec3, eye: Vec3) {
        // Two passes: the facing depends on where the panel's center ends up.
        let mut rot = facing(target, eye);
        for _ in 0..2 {
            let center = target - rot * local;
            rot = facing(center, eye);
        }
        let pos = target - rot * local;
        self.pose = Mat4::from_rotation_translation(rot, pos);
    }

    pub fn model_matrix(&self) -> Mat4 {
        self.pose * Mat4::from_scale(Vec3::new(self.width, self.height, 1.0))
    }

    /// Ray (origin, direction) against the panel (flat quad or cylinder section).
    pub fn hit(&self, origin: Vec3, dir: Vec3) -> Option<Hit> {
        let inv = self.pose.inverse();
        let o = inv.transform_point3(origin);
        let d = inv.transform_vector3(dir);
        let (s, y, p) = self.surface_hit_local(o, d)?;
        let u = if self.radius > 0.0 { s / self.arc() + 0.5 } else { s / self.width + 0.5 };
        let v = 0.5 - y / self.height;
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return None;
        }
        Some(Hit { point: self.pose.transform_point3(p), uv: Vec2::new(u, v) })
    }
}
