//! Configuration for `visor-essentials-rs`, loaded from `<home>/config/visor_essentials.json`.
//!
//! Defaults are derived from the user's live QuestCraft `wrist_ui.json` thresholds/timings and
//! Horizon XR's verified upright wrist-panel orientation (`horizon-vivecraft::gui::place_hud`).

use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WristHand {
    OffHand,
    MainHand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PalmAxis {
    PositiveX,
    NegativeX,
    PositiveY,
    NegativeY,
    PositiveZ,
    NegativeZ,
}

impl PalmAxis {
    pub fn unit_vec(self) -> Vec3 {
        match self {
            Self::PositiveX => Vec3::X,
            Self::NegativeX => Vec3::NEG_X,
            Self::PositiveY => Vec3::Y,
            Self::NegativeY => Vec3::NEG_Y,
            Self::PositiveZ => Vec3::Z,
            Self::NegativeZ => Vec3::NEG_Z,
        }
    }
}

/// Panel placement relative to the tracked controller's `aim` pose.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WristPoseProfile {
    pub offset: [f32; 3],
    /// Local quaternion `[x, y, z, w]` rotating panel frame (`+X` right, `+Y` up, `+Z` normal).
    pub rotation: [f32; 4],
}

impl WristPoseProfile {
    pub fn offset_vec(self) -> Vec3 {
        Vec3::from_array(self.offset)
    }

    pub fn rot_quat(self) -> Quat {
        let q = Quat::from_xyzw(
            self.rotation[0],
            self.rotation[1],
            self.rotation[2],
            self.rotation[3],
        );
        if q.length_squared() > 1e-8 && q.is_finite() {
            q.normalize()
        } else {
            Quat::IDENTITY
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisorEssentialsConfig {
    pub version: u32,
    pub enabled: bool,
    pub hand: WristHand,
    pub palm_axis: PalmAxis,
    pub open_threshold: f32,
    pub close_threshold: f32,
    pub open_delay_ms: u64,
    pub close_delay_ms: u64,
    pub require_head_facing: bool,
    pub head_facing_dot: f32,
    pub head_extra_bounds_x: f32,
    pub head_extra_bounds_y: f32,
    /// Full 16:9 GUI quad width in room metres (scaled by `world_scale`).
    /// At `0.62 m`, the centered vanilla 176x166 inventory frame renders at ~0.25 m wide.
    pub panel_width: f32,
    pub left_pose: WristPoseProfile,
    pub right_pose: WristPoseProfile,
    pub allow_locomotion_while_open: bool,
    pub haptic_on_toggle: bool,
    pub dedicated_teleport_enabled: bool,
}

impl Default for VisorEssentialsConfig {
    fn default() -> Self {
        let left_rot =
            Quat::from_rotation_z(std::f32::consts::FRAC_PI_2)
                * Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let right_rot =
            Quat::from_rotation_z(-std::f32::consts::FRAC_PI_2)
                * Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2);
        Self {
            version: 1,
            enabled: true,
            hand: WristHand::OffHand,
            palm_axis: PalmAxis::PositiveY,
            open_threshold: 0.20,
            close_threshold: 0.10,
            open_delay_ms: 150,
            close_delay_ms: 200,
            require_head_facing: true,
            head_facing_dot: 0.20,
            head_extra_bounds_x: 0.60,
            head_extra_bounds_y: 1.00,
            panel_width: 0.62,
            // Positioned right above the left/right forearm, slightly forward toward the viewer.
            left_pose: WristPoseProfile {
                offset: [-0.04, 0.12, 0.08],
                rotation: left_rot.to_array(),
            },
            right_pose: WristPoseProfile {
                offset: [0.04, 0.12, 0.08],
                rotation: right_rot.to_array(),
            },
            allow_locomotion_while_open: true,
            haptic_on_toggle: true,
            dedicated_teleport_enabled: true,
        }
    }
}

impl VisorEssentialsConfig {
    pub fn config_path(home_dir: &Path) -> std::path::PathBuf {
        home_dir.join("config").join("visor_essentials.json")
    }

    pub fn load_or_create(home_dir: &Path) -> Self {
        let path = Self::config_path(home_dir);
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Self>(&text) {
                Ok(cfg) => {
                    log::info!("VisorEssentials: loaded config from {}", path.display());
                    cfg.sanitized()
                }
                Err(err) => {
                    log::warn!(
                        "VisorEssentials: failed to parse {} ({err}); using defaults",
                        path.display()
                    );
                    Self::default()
                }
            },
            Err(_) => {
                let cfg = Self::default();
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match serde_json::to_string_pretty(&cfg) {
                    Ok(json) => {
                        if let Err(err) = std::fs::write(&path, format!("{json}\n")) {
                            log::warn!(
                                "VisorEssentials: could not write default {}: {err}",
                                path.display()
                            );
                        } else {
                            log::info!(
                                "VisorEssentials: created default config at {}",
                                path.display()
                            );
                        }
                    }
                    Err(err) => {
                        log::warn!("VisorEssentials: could not serialize defaults: {err}");
                    }
                }
                cfg
            }
        }
    }

    pub fn sanitized(mut self) -> Self {
        if !self.open_threshold.is_finite() {
            self.open_threshold = 0.20;
        }
        if !self.close_threshold.is_finite() {
            self.close_threshold = 0.10;
        }
        if self.close_threshold > self.open_threshold {
            self.close_threshold = self.open_threshold;
        }
        if !self.panel_width.is_finite() || self.panel_width <= 0.05 {
            self.panel_width = 0.62;
        }
        self.panel_width = self.panel_width.clamp(0.15, 2.0);
        if !self.head_facing_dot.is_finite() {
            self.head_facing_dot = 0.20;
        }
        self
    }

    pub fn pose_for_physical_left(&self, is_physical_left: bool) -> WristPoseProfile {
        if is_physical_left {
            self.left_pose
        } else {
            self.right_pose
        }
    }
}
