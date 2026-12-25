//! Rust port of VisorEssentials (`visor-essentials-rs`) running on `horizon-hooks::vr`.
//!
//! MVP focuses on Akram's core workflow:
//! 1. Wrist-flip Inventory (anchors native `Screen::Inventory` cleanly onto the off-hand
//!    forearm so server sync, crafting, drag-split, and armor stay 100% vanilla-safe with
//!    zero item dupe/loss risk while walking remains unlocked).
//! 2. Dedicated `questBindTeleport` (`X` button) alongside Left-Stick free movement.

pub mod config;
pub mod palm_up;
pub mod wrist_inventory;

use config::VisorEssentialsConfig;
use std::path::Path;
use wrist_inventory::{TeleportBindHook, WristInventoryHook};

/// Loads `<home_dir>/config/visor_essentials.json` (creating defaults if absent) and registers
/// the VisorEssentials VR hooks into `horizon_hooks::vr`.
pub fn register(home_dir: &Path) {
    let cfg = VisorEssentialsConfig::load_or_create(home_dir);
    let tp_enabled = cfg.dedicated_teleport_enabled;
    horizon_hooks::vr::register(Box::new(WristInventoryHook::new(cfg)));
    horizon_hooks::vr::register(Box::new(TeleportBindHook::new(tp_enabled)));
    log::info!(
        "Horizon VR Hooks: registered {:?}",
        horizon_hooks::vr::registered_ids()
    );
}

#[cfg(test)]
mod tests {
    use super::config::{VisorEssentialsConfig, WristHand};
    use super::palm_up::{
        PANEL_ASPECT, PalmUpVisibilityController, compose_wrist_pose, palm_up_score,
    };
    use super::wrist_inventory::{TeleportBindHook, WristInventoryHook};
    use glam::{Quat, Vec3};
    use horizon_hooks::vr::{
        VrFrameInput, VrFrameOutput, VrHand, VrHandButtons, VrHook, VrPose, VrScreenRequest,
        VrScreenState,
    };

    fn base_input(time_ms: u64, off_rot: Quat) -> VrFrameInput {
        let head_rot = Quat::from_rotation_x(-0.6); // looking down toward left wrist
        VrFrameInput {
            time_ms,
            world_scale: 1.0,
            left_handed: false,
            head: VrPose {
                pos: [0.0, 1.6, 0.0],
                rot: head_rot.to_array(),
            },
            aim: [
                Some(VrPose {
                    pos: [0.25, 1.15, -0.35],
                    rot: Quat::IDENTITY.to_array(),
                }),
                Some(VrPose {
                    pos: [-0.15, 1.15, -0.38],
                    rot: off_rot.to_array(),
                }),
            ],
            grip: [None, None],
            buttons: [VrHandButtons::default(); 2],
            screen: VrScreenState::Playing,
            title_or_paused: false,
            pointer_hitting_panel: false,
            pointer_trigger_held: false,
            cursor_holding_item: false,
            teleport_button_held: false,
        }
    }

    fn palm_up_cfg() -> VisorEssentialsConfig {
        VisorEssentialsConfig {
            require_head_facing: false, // unit tests isolate hysteresis & ownership cleanly
            ..VisorEssentialsConfig::default()
        }
    }

    #[test]
    fn palm_up_hysteresis_and_debounce_behave_like_veq() {
        let mut ctrl = PalmUpVisibilityController::default();
        assert!(!ctrl.update(0.25, 100, 0.20, 0.10, 150, 200));
        assert!(!ctrl.update(0.25, 249, 0.20, 0.10, 150, 200));
        assert!(ctrl.update(0.25, 250, 0.20, 0.10, 150, 200));
        // Inside hysteresis band (0.10..0.20): stays open indefinitely.
        assert!(ctrl.update(0.15, 1000, 0.20, 0.10, 150, 200));
        // Drop to close threshold: waits 200ms.
        assert!(ctrl.update(0.05, 1100, 0.20, 0.10, 150, 200));
        assert!(ctrl.update(0.05, 1299, 0.20, 0.10, 150, 200));
        assert!(!ctrl.update(0.05, 1300, 0.20, 0.10, 150, 200));
    }

    #[test]
    fn wrist_inventory_opens_retains_on_interaction_and_closes_cleanly() {
        let hook = WristInventoryHook::new(palm_up_cfg());
        let up = Quat::IDENTITY; // +Y points straight up -> score 1.0
        let down = Quat::from_rotation_x(std::f32::consts::FRAC_PI_2); // +Y forward -> score ~0.0

        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_input(0, up), &mut out);
        assert_eq!(out.screen_request, None);

        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_input(160, up), &mut out);
        assert_eq!(out.screen_request, Some(VrScreenRequest::OpenInventory));
        assert!(out.screen_policy.wrist_attached);
        assert!(out.screen_policy.allow_locomotion);
        assert_eq!(out.screen_policy.force_pointer_hand, Some(VrHand::Main));
        assert!(out.panel_override.is_some());

        // Now inventory is open; wrist turns away while holding an item -> must stay open.
        let mut holding = base_input(500, down);
        holding.screen = VrScreenState::Inventory;
        holding.cursor_holding_item = true;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&holding, &mut out);
        assert_eq!(out.screen_request, None);
        assert!(out.panel_override.is_some());

        // Drop item with wrist still lowered -> starts 200ms close timer, then closes.
        let mut lowered = base_input(900, down);
        lowered.screen = VrScreenState::Inventory;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&lowered, &mut out);
        assert_eq!(out.screen_request, None);

        lowered.time_ms = 1150;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&lowered, &mut out);
        assert_eq!(out.screen_request, Some(VrScreenRequest::CloseInventory));
    }

    #[test]
    fn manual_inventory_and_other_screens_stay_passive() {
        let hook = WristInventoryHook::new(palm_up_cfg());
        let up = Quat::IDENTITY;
        let mut manual = base_input(0, up);
        manual.screen = VrScreenState::Inventory;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&manual, &mut out);
        assert_eq!(out, VrFrameOutput::default());

        manual.time_ms = 500;
        manual.screen = VrScreenState::Other;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&manual, &mut out);
        assert_eq!(out, VrFrameOutput::default());
    }

    #[test]
    fn manual_close_waits_for_wrist_lower_before_reopening() {
        let hook = WristInventoryHook::new(palm_up_cfg());
        let up = Quat::IDENTITY;
        let down = Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);

        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_input(0, up), &mut out);
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_input(200, up), &mut out);
        assert_eq!(out.screen_request, Some(VrScreenRequest::OpenInventory));

        // Player closed manually -> still Playing while palm is up -> must not reopen immediately.
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_input(500, up), &mut out);
        assert_eq!(out.screen_request, None);

        // Lower wrist -> re-arms.
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_input(600, down), &mut out);
        assert_eq!(out.screen_request, None);

        // Raise wrist again -> reopens cleanly.
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_input(700, up), &mut out);
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_input(900, up), &mut out);
        assert_eq!(out.screen_request, Some(VrScreenRequest::OpenInventory));
    }

    #[test]
    fn compose_wrist_pose_scales_offset_with_world_scale() {
        let cfg = VisorEssentialsConfig::default();
        let (p1, r1) = compose_wrist_pose(Vec3::ZERO, Quat::IDENTITY, cfg.left_pose, 1.0);
        let (p2, r2) = compose_wrist_pose(Vec3::ZERO, Quat::IDENTITY, cfg.left_pose, 2.0);
        assert!((p2 - p1 * 2.0).length() < 1e-5);
        assert!(r1.angle_between(r2) < 1e-5);
        assert!((palm_up_score(Quat::IDENTITY, Vec3::Y) - 1.0).abs() < 1e-5);
        assert!(PANEL_ASPECT > 0.5 && PANEL_ASPECT < 0.6);
    }

    #[test]
    fn config_round_trips_and_teleport_hook_respects_playing_state() {
        let cfg = VisorEssentialsConfig::default();
        assert_eq!(cfg.hand, WristHand::OffHand);
        let json = serde_json::to_string_pretty(&cfg).unwrap();
        let back: VisorEssentialsConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(cfg, back);

        let tp = TeleportBindHook::new(true);
        let mut inp = base_input(100, Quat::IDENTITY);
        inp.teleport_button_held = true;
        let mut out = VrFrameOutput::default();
        tp.on_vr_frame(&inp, &mut out);
        assert!(out.force_teleport_aim);

        inp.screen = VrScreenState::Inventory;
        let mut out = VrFrameOutput::default();
        tp.on_vr_frame(&inp, &mut out);
        assert!(!out.force_teleport_aim);
    }

    #[test]
    fn head_facing_allows_both_flat_palm_up_and_angled_wrist_and_rejects_looking_away() {
        let make_frame = |time_ms: u64, head_rot: Quat, off_pos: Vec3, off_rot: Quat| VrFrameInput {
            time_ms,
            world_scale: 1.0,
            left_handed: false,
            head: VrPose {
                pos: [0.0, 1.60, 0.0],
                rot: head_rot.to_array(),
            },
            aim: [
                Some(VrPose {
                    pos: [0.25, 1.20, -0.35],
                    rot: Quat::IDENTITY.to_array(),
                }),
                Some(VrPose {
                    pos: off_pos.to_array(),
                    rot: off_rot.to_array(),
                }),
            ],
            grip: [None, None],
            buttons: [VrHandButtons::default(); 2],
            screen: VrScreenState::Playing,
            title_or_paused: false,
            pointer_hitting_panel: false,
            pointer_trigger_held: false,
            cursor_holding_item: false,
            teleport_button_held: false,
        };

        let cfg = VisorEssentialsConfig::default();
        assert!(cfg.require_head_facing);

        // 1. Flat palm-up left controller, HMD looking down at panel -> opens after 150ms.
        let off_pos = Vec3::new(-0.12, 1.25, -0.35);
        let (panel_pos, _) = compose_wrist_pose(off_pos, Quat::IDENTITY, cfg.left_pose, 1.0);
        let look_at = (panel_pos - Vec3::new(0.0, 1.60, 0.0)).normalize();
        let look_rot = Quat::from_rotation_arc(Vec3::NEG_Z, look_at);
        let hook = WristInventoryHook::new(cfg.clone());
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&make_frame(0, look_rot, off_pos, Quat::IDENTITY), &mut out);
        assert_eq!(out.screen_request, None);
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&make_frame(160, look_rot, off_pos, Quat::IDENTITY), &mut out);
        assert_eq!(out.screen_request, Some(VrScreenRequest::OpenInventory));

        // 2. Angled ~45 deg wristwatch pose (pointing right + rolled toward eyes) -> opens after 150ms.
        let angled_rot = Quat::from_rotation_y(-0.8) * Quat::from_rotation_z(-0.5);
        let (angled_panel, _) = compose_wrist_pose(off_pos, angled_rot, cfg.left_pose, 1.0);
        let angled_look = Quat::from_rotation_arc(
            Vec3::NEG_Z,
            (angled_panel - Vec3::new(0.0, 1.60, 0.0)).normalize(),
        );
        let hook2 = WristInventoryHook::new(cfg.clone());
        let mut out = VrFrameOutput::default();
        hook2.on_vr_frame(&make_frame(0, angled_look, off_pos, angled_rot), &mut out);
        let mut out = VrFrameOutput::default();
        hook2.on_vr_frame(&make_frame(160, angled_look, off_pos, angled_rot), &mut out);
        assert_eq!(out.screen_request, Some(VrScreenRequest::OpenInventory));

        // 3. HMD looking straight ahead (away from wrist) -> does NOT open.
        let hook3 = WristInventoryHook::new(cfg);
        let mut out = VrFrameOutput::default();
        hook3.on_vr_frame(&make_frame(0, Quat::IDENTITY, off_pos, Quat::IDENTITY), &mut out);
        let mut out = VrFrameOutput::default();
        hook3.on_vr_frame(&make_frame(300, Quat::IDENTITY, off_pos, Quat::IDENTITY), &mut out);
        assert_eq!(out.screen_request, None);
    }
}
