//! Port of Vivecraft-Essentials-Quest's palm-up hysteresis controller, wrist pose math,
//! and head-facing surface visibility gate.

use crate::config::WristPoseProfile;
use glam::{Quat, Vec3};

/// 16:9 GUI framebuffer aspect used by Horizon XR's menu panel.
pub const PANEL_ASPECT: f32 = 9.0 / 16.0;

/// Hysteresis + open/close debounce controller ported from `PalmUpVisibilityController.java`.
#[derive(Clone, Debug, Default)]
pub struct PalmUpVisibilityController {
    visible: bool,
    open_candidate_since: Option<u64>,
    close_candidate_since: Option<u64>,
}

impl PalmUpVisibilityController {
    pub fn update(
        &mut self,
        palm_up_score: f32,
        now_ms: u64,
        open_threshold: f32,
        close_threshold: f32,
        open_delay_ms: u64,
        close_delay_ms: u64,
    ) -> bool {
        if !palm_up_score.is_finite() {
            self.reset();
            return false;
        }
        if !self.visible {
            self.close_candidate_since = None;
            if palm_up_score >= open_threshold {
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
            if palm_up_score <= close_threshold {
                let since = *self.close_candidate_since.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= close_delay_ms {
                    self.visible = false;
                    self.close_candidate_since = None;
                }
            } else {
                self.close_candidate_since = None;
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

/// Computes `dot(aim_rot * palm_axis, +Y)` in room space.
pub fn palm_up_score(aim_rot: Quat, palm_axis: Vec3) -> f32 {
    let dir = aim_rot * palm_axis;
    let len_sq = dir.length_squared();
    if !len_sq.is_finite() || len_sq < 1e-8 {
        return f32::NAN;
    }
    dir.y / len_sq.sqrt()
}

/// Port of `WristOverlayPoseMath.composeAimPose`, scaled by `world_scale`.
pub fn compose_wrist_pose(
    aim_pos: Vec3,
    aim_rot: Quat,
    profile: WristPoseProfile,
    world_scale: f32,
) -> (Vec3, Quat) {
    let scale = if world_scale.is_finite() && world_scale > 0.0 {
        world_scale
    } else {
        1.0
    };
    let room_pos = aim_pos + aim_rot * (profile.offset_vec() * scale);
    let room_rot = (aim_rot * profile.rot_quat()).normalize();
    (room_pos, room_rot)
}

/// Port of `VepSurfaceVisibilityPolicy`'s HMD-facing check with expanded UV bounds.
#[allow(clippy::too_many_arguments)]
pub fn head_facing_surface(
    head_pos: Vec3,
    head_rot: Quat,
    panel_pos: Vec3,
    panel_rot: Quat,
    panel_width: f32,
    panel_height: f32,
    extra_bounds_x: f32,
    extra_bounds_y: f32,
    min_dot: f32,
) -> bool {
    if panel_width <= 1e-5 || panel_height <= 1e-5 {
        return false;
    }
    let surface_up = panel_rot * Vec3::Y;
    let up_len_sq = surface_up.length_squared();
    if !up_len_sq.is_finite() || up_len_sq < 1e-8 {
        return false;
    }
    if surface_up.y / up_len_sq.sqrt() <= min_dot {
        return false;
    }

    let head_fwd = (head_rot * Vec3::NEG_Z).normalize_or_zero();
    let normal = (panel_rot * Vec3::Z).normalize_or_zero();
    if head_fwd == Vec3::ZERO || normal == Vec3::ZERO {
        return false;
    }
    let facing = -normal.dot(head_fwd);
    if facing <= min_dot {
        return false;
    }

    let t = (panel_pos - head_pos).dot(normal) / normal.dot(head_fwd);
    if !t.is_finite() || t <= 0.0 {
        return false;
    }
    let hit = head_pos + head_fwd * t;
    let local = panel_rot.conjugate() * (hit - panel_pos);
    let u = local.x / panel_width + 0.5;
    let v = 0.5 - local.y / panel_height;
    let half_x = extra_bounds_x * 0.5;
    let half_y = extra_bounds_y * 0.5;
    u >= -half_x && u <= 1.0 + half_x && v >= -half_y && v <= 1.0 + half_y
}
