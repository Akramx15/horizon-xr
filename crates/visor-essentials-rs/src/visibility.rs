//! Exact `VEP_SURFACE_AIM` pose composition, one-sided front-face raycasting,
//! HMD gaze gating against expanded content UV bounds, and open/close hysteresis.

use crate::config::WristPoseProfile;
use glam::{Quat, Vec3};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    pub u: f32,
    pub v: f32,
    pub distance: f32,
}

/// Composes the wrist overlay's room-space pose directly from the controller `aim` pose
/// in unscaled room metres (matches `horizon-xr`'s `VrOverlayAttach` formula 1:1).
pub fn compose_wrist_pose(aim_pos: Vec3, aim_rot: Quat, profile: WristPoseProfile) -> (Vec3, Quat) {
    let aim_q = if aim_rot.length_squared() > 1e-8 && aim_rot.is_finite() {
        aim_rot.normalize()
    } else {
        Quat::IDENTITY
    };
    let room_pos = aim_pos + aim_q * profile.offset_vec();
    let room_rot = (aim_q * profile.effective_rot()).normalize();
    (room_pos, room_rot)
}

/// Intersects a ray with the front face (`+Z` normal) of a quad centered at `panel_pos`.
/// Rejects backface hits (`dir · normal >= -1e-4`) and hits behind the ray origin (`t <= 0`).
pub fn ray_plane_uv(
    ray_origin: Vec3,
    ray_dir: Vec3,
    panel_pos: Vec3,
    panel_rot: Quat,
    width: f32,
    height: f32,
) -> Option<RayHit> {
    if !width.is_finite() || !height.is_finite() || width <= 1e-5 || height <= 1e-5 {
        return None;
    }
    let dir = ray_dir.normalize_or_zero();
    let normal = (panel_rot * Vec3::Z).normalize_or_zero();
    if dir == Vec3::ZERO || normal == Vec3::ZERO {
        return None;
    }
    let denom = normal.dot(dir);
    if !denom.is_finite() || denom >= -1e-4 {
        return None;
    }
    let t = (panel_pos - ray_origin).dot(normal) / denom;
    if !t.is_finite() || t <= 0.0 {
        return None;
    }
    let hit = ray_origin + dir * t;
    let local = panel_rot.conjugate() * (hit - panel_pos);
    let u = local.x / width + 0.5;
    let v = 0.5 - local.y / height;
    if !u.is_finite() || !v.is_finite() {
        return None;
    }
    Some(RayHit { u, v, distance: t })
}

/// HMD gaze test against the upright front face of the calibrated panel using expanded
/// **content** UV bounds (never the full `[0, 1]` transparent quad).
pub fn head_gaze_aimed(
    head_pos: Vec3,
    head_rot: Quat,
    panel_pos: Vec3,
    panel_rot: Quat,
    width: f32,
    height: f32,
    content_uv: [f32; 4],
    extra_bounds_x: f32,
    extra_bounds_y: f32,
    min_dot: f32,
) -> bool {
    let surface_up = (panel_rot * Vec3::Y).normalize_or_zero();
    let surface_normal = (panel_rot * Vec3::Z).normalize_or_zero();
    let head_fwd = (head_rot * Vec3::NEG_Z).normalize_or_zero();
    if surface_up == Vec3::ZERO || surface_normal == Vec3::ZERO || head_fwd == Vec3::ZERO {
        return false;
    }
    if surface_up.y <= min_dot || -surface_normal.dot(head_fwd) <= min_dot {
        return false;
    }
    let Some(hit) = ray_plane_uv(head_pos, head_fwd, panel_pos, panel_rot, width, height) else {
        return false;
    };
    let [min_u, min_v, max_u, max_v] = content_uv;
    let span_u = (max_u - min_u).max(0.0);
    let span_v = (max_v - min_v).max(0.0);
    let pad_u = span_u * (extra_bounds_x * 0.5);
    let pad_v = span_v * (extra_bounds_y * 0.5);
    hit.u >= min_u - pad_u
        && hit.u <= max_u + pad_u
        && hit.v >= min_v - pad_v
        && hit.v <= max_v + pad_v
}

/// Opposite-hand controller `-Z` ray test strictly inside content UV bounds.
pub fn pointer_content_hit(
    aim_pos: Vec3,
    aim_rot: Quat,
    panel_pos: Vec3,
    panel_rot: Quat,
    width: f32,
    height: f32,
    content_uv: [f32; 4],
) -> Option<RayHit> {
    let hit = ray_plane_uv(
        aim_pos,
        aim_rot * Vec3::NEG_Z,
        panel_pos,
        panel_rot,
        width,
        height,
    )?;
    let [min_u, min_v, max_u, max_v] = content_uv;
    if hit.u >= min_u && hit.u <= max_u && hit.v >= min_v && hit.v <= max_v {
        Some(hit)
    } else {
        None
    }
}

/// Hysteresis controller (`150 ms` open / `200 ms` close) matching VEQ's `VepSurfaceVisibilityPolicy`.
#[derive(Clone, Debug, Default)]
pub struct SurfaceVisibilityController {
    visible: bool,
    open_candidate_since: Option<u64>,
    close_candidate_since: Option<u64>,
}

impl SurfaceVisibilityController {
    pub fn update(
        &mut self,
        aimed: bool,
        interaction_retained: bool,
        now_ms: u64,
        open_delay_ms: u64,
        close_delay_ms: u64,
    ) -> bool {
        if !self.visible {
            self.close_candidate_since = None;
            if aimed {
                let since = *self.open_candidate_since.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= open_delay_ms {
                    self.visible = true;
                    self.open_candidate_since = None;
                }
            } else {
                self.open_candidate_since = None;
            }
        } else {
            self.open_candidate_since = None;
            if aimed || interaction_retained {
                self.close_candidate_since = None;
            } else {
                let since = *self.close_candidate_since.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= close_delay_ms {
                    self.visible = false;
                    self.close_candidate_since = None;
                }
            }
        }
        self.visible
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn reset(&mut self) {
        self.visible = false;
        self.open_candidate_since = None;
        self.close_candidate_since = None;
    }
}
