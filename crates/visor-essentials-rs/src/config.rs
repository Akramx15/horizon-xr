//! Configuration for `visor-essentials-rs` (schema v2), loaded from
//! `<home>/config/visor_essentials.json`.
//!
//! Defaults use the exact calibrated `VisorEssentials` / Vivecraft-Essentials-Quest
//! wristwatch poses and `VEP_SURFACE_AIM` timings. Legacy v1 configs (which used
//! Vivecraft's thumbstick-face WRIST pose) are automatically backed up once to
//! `visor_essentials.v1.bak.json` and migrated to fresh v2 defaults.

use glam::{Quat, Vec3};
use horizon_hooks::vr::VrQuickAction;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const CONFIG_SCHEMA_VERSION: u32 = 2;

/// Official VEQ `leftPose` offset in left controller aim space (unscaled room metres).
pub const DEFAULT_LEFT_OFFSET: [f32; 3] = [-0.07, -0.081, 0.20];
/// Official VEQ `leftPose` rotation: `Euler ZYX (0, +pi/2, pi)`.
pub const DEFAULT_LEFT_ROT: [f32; 4] = [
    -std::f32::consts::FRAC_1_SQRT_2,
    0.0,
    std::f32::consts::FRAC_1_SQRT_2,
    0.0,
];

/// Official VEQ `rightPose` offset (controller-YZ mirror of `leftPose`).
pub const DEFAULT_RIGHT_OFFSET: [f32; 3] = [0.07, -0.081, 0.20];
/// Official VEQ `rightPose` rotation (mirror of `leftPose`).
pub const DEFAULT_RIGHT_ROT: [f32; 4] = [
    -std::f32::consts::FRAC_1_SQRT_2,
    0.0,
    -std::f32::consts::FRAC_1_SQRT_2,
    0.0,
];

pub const DEFAULT_POSE_SCALE: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WristHand {
    OffHand,
    MainHand,
}

/// Calibrated overlay pose relative to the wrist controller's `aim` pose.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WristPoseProfile {
    /// Offset from aim pose in unscaled room metres.
    pub offset: [f32; 3],
    /// Local quaternion `[x, y, z, w]` rotating panel frame (`+X` right, `+Y` up, `+Z` normal).
    pub rotation: [f32; 4],
    /// Optional 180-degree Y flip of the panel's front face.
    pub front_face_flipped: bool,
    /// VEQ surface scale (`0.5` puts the `258px` panel at `~0.384 m` wide).
    pub scale: f32,
}

impl Default for WristPoseProfile {
    fn default() -> Self {
        Self {
            offset: DEFAULT_LEFT_OFFSET,
            rotation: DEFAULT_LEFT_ROT,
            front_face_flipped: false,
            scale: DEFAULT_POSE_SCALE,
        }
    }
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

    pub fn effective_rot(self) -> Quat {
        let q = self.rot_quat();
        if self.front_face_flipped {
            (q * Quat::from_rotation_y(std::f32::consts::PI)).normalize()
        } else {
            q
        }
    }

    fn sanitized(mut self, fallback_offset: [f32; 3], fallback_rot: [f32; 4]) -> Self {
        if !self.offset.iter().all(|v| v.is_finite()) {
            self.offset = fallback_offset;
        }
        let q = Quat::from_xyzw(
            self.rotation[0],
            self.rotation[1],
            self.rotation[2],
            self.rotation[3],
        );
        let len_sq = q.length_squared();
        if len_sq > 1e-8 && len_sq.is_finite() {
            if (len_sq - 1.0).abs() > 1e-5 {
                self.rotation = q.normalize().to_array();
            }
        } else {
            self.rotation = fallback_rot;
        }
        if !self.scale.is_finite() || self.scale <= 0.05 {
            self.scale = DEFAULT_POSE_SCALE;
        }
        self.scale = self.scale.clamp(0.15, 2.0);
        self
    }
}

/// Configurable action type executed by a wrist quick-action button.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum QuickActionKind {
    OpenVanillaInventory,
    SwapOffhand,
    DropHeld(bool),
    ToggleRadial,
    ToggleKeyboard,
    OpenGameMenu,
    SelectHotbar(u8),
    RunCommand(String),
}

impl QuickActionKind {
    pub fn to_vr_action(&self) -> VrQuickAction {
        match self {
            Self::OpenVanillaInventory => VrQuickAction::OpenVanillaInventory,
            Self::SwapOffhand => VrQuickAction::SwapOffhand,
            Self::DropHeld(all) => VrQuickAction::DropHeld(*all),
            Self::ToggleRadial => VrQuickAction::ToggleRadial,
            Self::ToggleKeyboard => VrQuickAction::ToggleKeyboard,
            Self::OpenGameMenu => VrQuickAction::OpenGameMenu,
            Self::SelectHotbar(slot) => VrQuickAction::SelectHotbar((*slot).min(8)),
            Self::RunCommand(cmd) => VrQuickAction::RunCommand(cmd.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickActionEntry {
    pub label: String,
    pub action: QuickActionKind,
}

pub fn default_quick_actions() -> Vec<QuickActionEntry> {
    vec![
        QuickActionEntry {
            label: "Inv".to_owned(),
            action: QuickActionKind::OpenVanillaInventory,
        },
        QuickActionEntry {
            label: "Swap".to_owned(),
            action: QuickActionKind::SwapOffhand,
        },
        QuickActionEntry {
            label: "Drop".to_owned(),
            action: QuickActionKind::DropHeld(false),
        },
        QuickActionEntry {
            label: "Rad".to_owned(),
            action: QuickActionKind::ToggleRadial,
        },
        QuickActionEntry {
            label: "Key".to_owned(),
            action: QuickActionKind::ToggleKeyboard,
        },
        QuickActionEntry {
            label: "Menu".to_owned(),
            action: QuickActionKind::OpenGameMenu,
        },
    ]
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisorEssentialsConfig {
    pub version: u32,
    pub enabled: bool,
    pub hand: WristHand,
    pub open_delay_ms: u64,
    pub close_delay_ms: u64,
    pub hmd_facing_dot: f32,
    pub hmd_extra_bounds_x: f32,
    pub hmd_extra_bounds_y: f32,
    pub left_pose: WristPoseProfile,
    pub right_pose: WristPoseProfile,
    pub show_player_preview: bool,
    pub show_status_hud: bool,
    pub show_potion_effects: bool,
    pub hide_shield_on_wrist_hand: bool,
    /// Clamped to `6` or `12`.
    pub quick_action_count: u8,
    pub dedicated_teleport_enabled: bool,
    pub haptic_on_toggle: bool,
    pub quick_actions: Vec<QuickActionEntry>,
}

impl Default for VisorEssentialsConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_SCHEMA_VERSION,
            enabled: true,
            hand: WristHand::OffHand,
            open_delay_ms: 150,
            close_delay_ms: 200,
            hmd_facing_dot: 0.20,
            hmd_extra_bounds_x: 0.60,
            hmd_extra_bounds_y: 1.00,
            left_pose: WristPoseProfile {
                offset: DEFAULT_LEFT_OFFSET,
                rotation: DEFAULT_LEFT_ROT,
                front_face_flipped: false,
                scale: DEFAULT_POSE_SCALE,
            },
            right_pose: WristPoseProfile {
                offset: DEFAULT_RIGHT_OFFSET,
                rotation: DEFAULT_RIGHT_ROT,
                front_face_flipped: false,
                scale: DEFAULT_POSE_SCALE,
            },
            show_player_preview: true,
            show_status_hud: true,
            show_potion_effects: true,
            hide_shield_on_wrist_hand: true,
            quick_action_count: 6,
            dedicated_teleport_enabled: true,
            haptic_on_toggle: true,
            quick_actions: default_quick_actions(),
        }
    }
}

impl VisorEssentialsConfig {
    pub fn config_path(home_dir: &Path) -> PathBuf {
        home_dir.join("config").join("visor_essentials.json")
    }

    pub fn v1_backup_path(home_dir: &Path) -> PathBuf {
        home_dir.join("config").join("visor_essentials.v1.bak.json")
    }

    /// Parses raw JSON text. Returns `(config, migrated_from_legacy_or_invalid)`.
    pub fn parse_or_migrate(text: &str) -> (Self, bool) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return (Self::default(), true);
        };
        let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
        if version < u64::from(CONFIG_SCHEMA_VERSION) {
            return (Self::default(), true);
        }
        match serde_json::from_value::<Self>(value) {
            Ok(cfg) => (cfg.sanitized(), false),
            Err(_) => (Self::default(), true),
        }
    }

    pub fn load_or_create(home_dir: &Path) -> Self {
        let path = Self::config_path(home_dir);
        let backup_path = Self::v1_backup_path(home_dir);
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let (cfg, migrated) = Self::parse_or_migrate(&text);
                if migrated {
                    if !backup_path.exists() {
                        if let Err(err) = std::fs::write(&backup_path, &text) {
                            log::warn!(
                                "VisorEssentials: could not write backup {}: {err}",
                                backup_path.display()
                            );
                        } else {
                            log::info!(
                                "VisorEssentials: backed up legacy config to {}",
                                backup_path.display()
                            );
                        }
                    }
                    Self::write_file(&path, &cfg, "migrated v2 config");
                } else {
                    log::info!("VisorEssentials: loaded v2 config from {}", path.display());
                }
                cfg
            }
            Err(_) => {
                let cfg = Self::default();
                Self::write_file(&path, &cfg, "default v2 config");
                cfg
            }
        }
    }

    fn write_file(path: &Path, cfg: &Self, label: &str) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match serde_json::to_string_pretty(cfg) {
            Ok(json) => {
                if let Err(err) = std::fs::write(path, format!("{json}\n")) {
                    log::warn!(
                        "VisorEssentials: could not write {label} {}: {err}",
                        path.display()
                    );
                } else {
                    log::info!("VisorEssentials: wrote {label} to {}", path.display());
                }
            }
            Err(err) => {
                log::warn!("VisorEssentials: could not serialize {label}: {err}");
            }
        }
    }

    pub fn sanitized(mut self) -> Self {
        self.version = CONFIG_SCHEMA_VERSION;
        if !self.hmd_facing_dot.is_finite() {
            self.hmd_facing_dot = 0.20;
        }
        self.hmd_facing_dot = self.hmd_facing_dot.clamp(-0.5, 0.95);
        if !self.hmd_extra_bounds_x.is_finite() || self.hmd_extra_bounds_x < 0.0 {
            self.hmd_extra_bounds_x = 0.60;
        }
        self.hmd_extra_bounds_x = self.hmd_extra_bounds_x.clamp(0.0, 3.0);
        if !self.hmd_extra_bounds_y.is_finite() || self.hmd_extra_bounds_y < 0.0 {
            self.hmd_extra_bounds_y = 1.00;
        }
        self.hmd_extra_bounds_y = self.hmd_extra_bounds_y.clamp(0.0, 3.0);
        self.left_pose = self
            .left_pose
            .sanitized(DEFAULT_LEFT_OFFSET, DEFAULT_LEFT_ROT);
        self.right_pose = self
            .right_pose
            .sanitized(DEFAULT_RIGHT_OFFSET, DEFAULT_RIGHT_ROT);
        self.quick_action_count = if self.quick_action_count > 6 { 12 } else { 6 };
        if self.quick_actions.is_empty() {
            self.quick_actions = default_quick_actions();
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

    pub fn active_quick_action_count(&self) -> usize {
        let cap: usize = if self.quick_action_count > 6 { 12 } else { 6 };
        self.quick_actions.len().min(cap)
    }
}
