use alvr_common::{
    glam::{Mat4, Vec4},
    Fov, Pose,
};

/// OpenXR-style asymmetric projection (angles in radians, left/down negative), GL clip space.
pub fn projection(fov: &Fov, near: f32, far: f32) -> Mat4 {
    let (l, r, u, d) = (fov.left.tan(), fov.right.tan(), fov.up.tan(), fov.down.tan());
    let w = r - l;
    let h = u - d;
    Mat4::from_cols(
        Vec4::new(2.0 / w, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 2.0 / h, 0.0, 0.0),
        Vec4::new((r + l) / w, (u + d) / h, -(far + near) / (far - near), -1.0),
        Vec4::new(0.0, 0.0, -2.0 * far * near / (far - near), 0.0),
    )
}

pub fn pose_matrix(p: &Pose) -> Mat4 {
    Mat4::from_rotation_translation(p.orientation, p.position)
}

/// View matrix for one eye: inverse of head * eye-relative pose.
pub fn eye_view(head: &Pose, eye: &Pose) -> Mat4 {
    (pose_matrix(head) * pose_matrix(eye)).inverse()
}
