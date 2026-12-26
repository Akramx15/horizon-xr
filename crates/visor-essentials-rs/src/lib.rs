//! Rust port of VisorEssentials (`visor-essentials-rs`) running on `horizon-hooks::vr` v2.
//!
//! Renders an independent, calibrated wristwatch-attached `258x156` inventory overlay
//! (`VEP_SURFACE_AIM`) without calling `setScreen()`, plus dedicated `questBindTeleport` (`X`).

pub mod config;
pub mod layout;
pub mod visibility;
pub mod wrist_inventory;

use config::VisorEssentialsConfig;
use horizon_hooks::vr::VrSprite;
use std::path::Path;
use wrist_inventory::{TeleportBindHook, WristInventoryHook};

pub const INVENTORY_SPRITE_NAME: &str = "visor_essentials/inventory";
pub const INVENTORY_PNG: &[u8] = include_bytes!("../assets/inventory.png");

/// Registers the embedded `inventory.png` sprite, loads (or migrates v1 -> v2)
/// `<home_dir>/config/visor_essentials.json`, and registers the VisorEssentials VR hooks.
pub fn register(home_dir: &Path) -> Vec<&'static str> {
    horizon_hooks::vr::register_sprite(VrSprite {
        name: INVENTORY_SPRITE_NAME,
        png: INVENTORY_PNG,
    });
    let cfg = VisorEssentialsConfig::load_or_create(home_dir);
    let tp_enabled = cfg.dedicated_teleport_enabled;
    horizon_hooks::vr::register(Box::new(WristInventoryHook::new(cfg)));
    horizon_hooks::vr::register(Box::new(TeleportBindHook::new(tp_enabled)));
    let ids = horizon_hooks::vr::registered_ids();
    log::info!("Horizon VR Hooks: registered {:?}", ids);
    ids
}

#[cfg(test)]
mod tests {
    use super::config::{
        CONFIG_SCHEMA_VERSION, DEFAULT_LEFT_OFFSET, DEFAULT_LEFT_ROT, VisorEssentialsConfig,
        WristHand,
    };
    use super::layout;
    use super::visibility::{SurfaceVisibilityController, compose_wrist_pose};
    use super::wrist_inventory::{TeleportBindHook, WristInventoryHook};
    use super::{INVENTORY_PNG, INVENTORY_SPRITE_NAME};
    use glam::{Quat, Vec3};
    use horizon_hooks::vr::{
        VrAction, VrFrameInput, VrFrameOutput, VrHand, VrHandButtons, VrHook, VrHudStats,
        VrOverlayCanvas, VrPose, VrQuickAction,
    };
    use std::collections::HashSet;

    /// Left-wrist upright wristwatch-check pose: forearm across chest (+X), back-of-hand toward HMD (+Z).
    fn wristwatch_aim_rot() -> Quat {
        Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2)
            * Quat::from_rotation_z(std::f32::consts::PI)
    }

    fn aim_at_gui(
        panel_pos: Vec3,
        panel_rot: Quat,
        width: f32,
        height: f32,
        gx: f32,
        gy: f32,
        origin: Vec3,
    ) -> VrPose {
        let local_x = (gx / layout::LOGICAL_W - 0.5) * width;
        let local_y = (0.5 - gy / layout::LOGICAL_H) * height;
        let target = panel_pos + panel_rot * Vec3::new(local_x, local_y, 0.0);
        let dir = (target - origin).normalize();
        VrPose {
            pos: origin.to_array(),
            rot: Quat::from_rotation_arc(Vec3::NEG_Z, dir).to_array(),
        }
    }

    fn base_frame(time_ms: u64, head_rot: Quat, off_pose: VrPose, main_pose: Option<VrPose>) -> VrFrameInput {
        VrFrameInput {
            time_ms,
            world_scale: 1.0,
            left_handed: false,
            head: VrPose {
                pos: [0.0, 1.6, 0.0],
                rot: head_rot.to_array(),
            },
            aim: [main_pose, Some(off_pose)],
            grip: [None, None],
            room_rest: [0.0, 1.6, 0.0],
            buttons: [VrHandButtons::default(); 2],
            playing: true,
            external_screen_open: false,
            is_creative: false,
            spectator: false,
            selected_hotbar: 0,
            carried_present: false,
            craft_grid_non_empty: false,
            teleport_button_held: false,
            hud_stats: VrHudStats::default(),
        }
    }

    fn open_wrist_hook(cfg: VisorEssentialsConfig) -> (WristInventoryHook, Vec3, Quat, f32, f32, VrPose) {
        let hook = WristInventoryHook::new(cfg.clone());
        let off_pos = Vec3::new(-0.15, 1.25, -0.45);
        let off_rot = wristwatch_aim_rot();
        let off_pose = VrPose {
            pos: off_pos.to_array(),
            rot: off_rot.to_array(),
        };
        let (panel_pos, panel_rot) = compose_wrist_pose(off_pos, off_rot, cfg.left_pose);
        let (w, h) = layout::quad_size_room(cfg.left_pose.scale);
        let head_dir = (panel_pos - Vec3::new(0.0, 1.6, 0.0)).normalize();
        let head_rot = Quat::from_rotation_arc(Vec3::NEG_Z, head_dir);

        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_frame(0, head_rot, off_pose, None), &mut out);
        assert!(out.wrist_overlay.is_none());

        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_frame(160, head_rot, off_pose, None), &mut out);
        assert!(out.wrist_overlay.is_some());
        (hook, panel_pos, panel_rot, w, h, off_pose)
    }

    #[derive(Default)]
    struct MockCanvas {
        sprites: Vec<(String, [f32; 4])>,
        slots: Vec<(u16, f32, f32, bool)>,
        fills: Vec<([f32; 4], u32)>,
        carried_calls: usize,
        tooltips: Vec<u16>,
        preview_calls: usize,
        status_calls: Vec<[f32; 4]>,
        potion_calls: Vec<(f32, f32)>,
    }

    impl VrOverlayCanvas for MockCanvas {
        fn size(&self) -> (f32, f32) {
            (layout::LOGICAL_W, layout::LOGICAL_H)
        }
        fn fill(&mut self, rect: [f32; 4], argb: u32) {
            self.fills.push((rect, argb));
        }
        fn outline(&mut self, _rect: [f32; 4], _argb: u32) {}
        fn sprite(
            &mut self,
            name: &str,
            dst: [f32; 4],
            _src: Option<[f32; 4]>,
            _tex_size: Option<[f32; 2]>,
            _tint: u32,
        ) {
            self.sprites.push((name.to_owned(), dst));
        }
        fn text(&mut self, _x: f32, _y: f32, _text: &str, _argb: u32, _shadow: bool) {}
        fn text_width(&self, text: &str) -> f32 {
            text.len() as f32 * 6.0
        }
        fn draw_slot(&mut self, internal_slot: u16, x: f32, y: f32, hovered: bool) {
            self.slots.push((internal_slot, x, y, hovered));
        }
        fn draw_carried(&mut self, _x: f32, _y: f32) {
            self.carried_calls += 1;
        }
        fn draw_slot_tooltip(&mut self, internal_slot: u16, _x: f32, _y: f32) {
            self.tooltips.push(internal_slot);
        }
        fn draw_player_preview(&mut self, _rect: [f32; 4], _scale: f32, _look_at: [f32; 2]) {
            self.preview_calls += 1;
        }
        fn draw_status_hud(&mut self, rect: [f32; 4]) {
            self.status_calls.push(rect);
        }
        fn draw_potion_effects(&mut self, x: f32, y: f32) {
            self.potion_calls.push((x, y));
        }
    }

    #[test]
    fn embedded_inventory_png_matches_verified_size() {
        assert_eq!(INVENTORY_PNG.len(), 3194);
        assert_eq!(INVENTORY_SPRITE_NAME, "visor_essentials/inventory");
    }

    #[test]
    fn all_46_slot_ids_and_positions_match_verified_horizon_layout() {
        assert_eq!(layout::SLOTS.len(), 46);
        let ids: HashSet<u16> = layout::SLOTS.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), 46);

        let find = |id: u16| layout::SLOTS.iter().find(|s| s.id == id).unwrap();
        // Armor top-down
        assert_eq!((find(500).x, find(500).y), (8.0, 8.0));
        assert_eq!((find(501).x, find(501).y), (8.0, 26.0));
        assert_eq!((find(502).x, find(502).y), (8.0, 44.0));
        assert_eq!((find(503).x, find(503).y), (8.0, 62.0));
        // Offhand & Crafting output
        assert_eq!((find(504).x, find(504).y), (76.0, 62.0));
        assert_eq!((find(200).x, find(200).y), (237.0, 36.0));
        // 3x3 Hotbar wheel samples
        assert_eq!((find(0).x, find(0).y), (121.0, 38.0));
        assert_eq!((find(1).x, find(1).y), (121.0, 11.0));
        assert_eq!((find(8).x, find(8).y), (94.0, 11.0));
        // 2x2 Crafting
        assert_eq!((find(100).x, find(100).y), (181.0, 26.0));
        assert_eq!((find(103).x, find(103).y), (199.0, 44.0));
        // Main inventory corners
        assert_eq!((find(9).x, find(9).y), (49.0, 96.0));
        assert_eq!((find(35).x, find(35).y), (193.0, 132.0));

        // Verify room dims at scale 0.5
        let (w, h) = layout::quad_size_room(0.5);
        assert!((w - 0.952_381).abs() < 1e-5);
        assert!((h - 0.535_714).abs() < 1e-5);

        // Hit-test round trip for every slot center
        for slot in layout::SLOTS {
            let hit = layout::slot_at(layout::LEFT_POS + slot.x + 8.0, layout::TOP_POS + slot.y + 8.0);
            assert_eq!(hit, Some(slot.id));
        }
    }

    #[test]
    fn left_pose_opens_after_150ms_and_vivecraft_wrist_hud_face_does_not() {
        let cfg = VisorEssentialsConfig::default();
        let off_pos = Vec3::new(-0.15, 1.25, -0.45);

        // 1. Official VEQ wristwatch pose opens cleanly after 150ms.
        let off_rot = wristwatch_aim_rot();
        let (panel_pos, panel_rot) = compose_wrist_pose(off_pos, off_rot, cfg.left_pose);
        assert!(panel_rot.mul_vec3(Vec3::Z).dot(Vec3::Z) > 0.99);
        assert!(panel_rot.mul_vec3(Vec3::Y).y > 0.99);
        let look_at_panel = Quat::from_rotation_arc(
            Vec3::NEG_Z,
            (panel_pos - Vec3::new(0.0, 1.6, 0.0)).normalize(),
        );
        let off_pose = VrPose {
            pos: off_pos.to_array(),
            rot: off_rot.to_array(),
        };
        let hook = WristInventoryHook::new(cfg.clone());
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_frame(0, look_at_panel, off_pose, None), &mut out);
        assert!(out.wrist_overlay.is_none());
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_frame(149, look_at_panel, off_pose, None), &mut out);
        assert!(out.wrist_overlay.is_none());
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_frame(150, look_at_panel, off_pose, None), &mut out);
        assert!(out.wrist_overlay.is_some());
        assert_eq!(out.hide_shield_hand, Some(VrHand::Off));

        // 2. Looking at Vivecraft's WRIST HUD (+Y thumbstick face) must NOT open wrist inventory.
        // Palm-down neutral hold (identity aim rot): +Y thumbstick points upward toward HMD eyes.
        let look_at_ctrl = Quat::from_rotation_arc(
            Vec3::NEG_Z,
            (off_pos - Vec3::new(0.0, 1.6, 0.0)).normalize(),
        );
        let neutral_pose = VrPose {
            pos: off_pos.to_array(),
            rot: Quat::IDENTITY.to_array(),
        };
        let hook2 = WristInventoryHook::new(cfg.clone());
        let mut out = VrFrameOutput::default();
        hook2.on_vr_frame(&base_frame(0, look_at_ctrl, neutral_pose, None), &mut out);
        let mut out = VrFrameOutput::default();
        hook2.on_vr_frame(&base_frame(400, look_at_ctrl, neutral_pose, None), &mut out);
        assert!(out.wrist_overlay.is_none());

        // Also when holding controller upright so +Y thumbstick faces straight at the HMD.
        let upright_rot = Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
        let upright_pose = VrPose {
            pos: off_pos.to_array(),
            rot: upright_rot.to_array(),
        };
        let hook3 = WristInventoryHook::new(cfg);
        let mut out = VrFrameOutput::default();
        hook3.on_vr_frame(&base_frame(0, look_at_ctrl, upright_pose, None), &mut out);
        let mut out = VrFrameOutput::default();
        hook3.on_vr_frame(&base_frame(500, look_at_ctrl, upright_pose, None), &mut out);
        assert!(out.wrist_overlay.is_none());
    }

    #[test]
    fn backface_ray_never_opens_wrist_inventory() {
        let cfg = VisorEssentialsConfig::default();
        let off_pos = Vec3::new(-0.15, 1.25, -0.45);
        // Flip forearm 180 deg around Y so the quad's +Z normal faces away from the HMD.
        let back_rot = Quat::from_rotation_y(std::f32::consts::PI) * wristwatch_aim_rot();
        let (panel_pos, panel_rot) = compose_wrist_pose(off_pos, back_rot, cfg.left_pose);
        assert!(panel_rot.mul_vec3(Vec3::Z).dot(Vec3::Z) < -0.99);
        let head_rot = Quat::from_rotation_arc(
            Vec3::NEG_Z,
            (panel_pos - Vec3::new(0.0, 1.6, 0.0)).normalize(),
        );
        let off_pose = VrPose {
            pos: off_pos.to_array(),
            rot: back_rot.to_array(),
        };
        let (w, h) = layout::quad_size_room(cfg.left_pose.scale);
        let main_back_aim = aim_at_gui(
            panel_pos,
            panel_rot,
            w,
            h,
            layout::LEFT_POS + 120.0,
            layout::TOP_POS + 80.0,
            Vec3::new(0.25, 1.2, -0.3),
        );

        let hook = WristInventoryHook::new(cfg);
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_frame(0, head_rot, off_pose, Some(main_back_aim)), &mut out);
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&base_frame(500, head_rot, off_pose, Some(main_back_aim)), &mut out);
        assert!(out.wrist_overlay.is_none());
    }

    #[test]
    fn hysteresis_and_interaction_retention_match_veq() {
        let mut ctrl = SurfaceVisibilityController::default();
        assert!(!ctrl.update(true, false, 0, 150, 200));
        assert!(!ctrl.update(true, false, 149, 150, 200));
        assert!(ctrl.update(true, false, 150, 150, 200));
        // Look away while interaction_retained (pointer/press/carried) -> stays open.
        assert!(ctrl.update(false, true, 1000, 150, 200));
        // Release retention -> waits 200ms then closes.
        assert!(ctrl.update(false, false, 1100, 150, 200));
        assert!(ctrl.update(false, false, 1299, 150, 200));
        assert!(!ctrl.update(false, false, 1300, 150, 200));

        // End-to-end carried-item retention on WristInventoryHook.
        let cfg = VisorEssentialsConfig::default();
        let (hook, _pp, _pr, _w, _h, off_pose) = open_wrist_hook(cfg);
        let look_away = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);

        let mut carrying = base_frame(400, look_away, off_pose, None);
        carrying.carried_present = true;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&carrying, &mut out);
        assert!(out.wrist_overlay.is_some());

        let mut released = base_frame(1000, look_away, off_pose, None);
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&released, &mut out);
        assert!(out.wrist_overlay.is_some());
        released.time_ms = 1200;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&released, &mut out);
        assert!(out.wrist_overlay.is_none());
    }

    #[test]
    fn passive_click_outside_drop_and_tracking_loss_cancel_are_safe() {
        let cfg = VisorEssentialsConfig::default();
        let (hook, pp, pr, w, h, off_pose) = open_wrist_hook(cfg.clone());
        let head_rot = Quat::from_rotation_arc(
            Vec3::NEG_Z,
            (pp - Vec3::new(0.0, 1.6, 0.0)).normalize(),
        );
        let ptr_origin = Vec3::new(0.25, 1.30, -0.10);

        // 1. Passive area click (inside player preview) -> NO outside drop.
        let passive_aim = aim_at_gui(
            pp,
            pr,
            w,
            h,
            layout::LEFT_POS + 45.0,
            layout::TOP_POS + 40.0,
            ptr_origin,
        );
        let mut frame = base_frame(200, head_rot, off_pose, Some(passive_aim));
        frame.carried_present = true;
        frame.buttons[0].trigger = 1.0;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&frame, &mut out);
        assert!(!out.actions.iter().any(|a| matches!(
            a,
            VrAction::InventoryPress { outside: true, .. }
        )));
        assert!(out.captured_buttons[0].trigger);
        assert!(!out.captured_buttons[1].trigger);

        // Release passive press.
        frame.time_ms = 250;
        frame.buttons[0].trigger = 0.0;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&frame, &mut out);
        assert!(out.actions.is_empty());

        // 2. Transparent margin click with carried_present: true -> emits outside: true.
        let margin_aim = aim_at_gui(pp, pr, w, h, 40.0, 40.0, ptr_origin);
        let mut frame = base_frame(300, head_rot, off_pose, Some(margin_aim));
        frame.carried_present = true;
        frame.buttons[0].trigger = 1.0;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&frame, &mut out);
        assert!(out.actions.contains(&VrAction::InventoryPress {
            slot: None,
            outside: true,
            right: false,
            shift: false,
        }));

        // 3. Tracking loss while dragging -> emits InventoryCancelDrag, NEVER outside: true.
        frame.time_ms = 350;
        frame.aim[0] = None;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&frame, &mut out);
        assert!(out.actions.contains(&VrAction::InventoryCancelDrag));
        assert!(!out.actions.iter().any(|a| matches!(
            a,
            VrAction::InventoryRelease { outside: true, .. }
                | VrAction::InventoryPress { outside: true, .. }
        )));
        // World swing remains guarded while trigger is still held.
        assert!(out.captured_buttons[0].suppress_swing);
    }

    #[test]
    fn quick_action_click_and_draw_wrist_overlay_work_without_backdrop() {
        let cfg = VisorEssentialsConfig::default();
        let (hook, pp, pr, w, h, off_pose) = open_wrist_hook(cfg.clone());
        let head_rot = Quat::from_rotation_arc(
            Vec3::NEG_Z,
            (pp - Vec3::new(0.0, 1.6, 0.0)).normalize(),
        );
        let ptr_origin = Vec3::new(0.25, 1.30, -0.10);

        // Quick Action 0 ("Inv") center is panel-rel (30, 100).
        let qa0_aim = aim_at_gui(
            pp,
            pr,
            w,
            h,
            layout::LEFT_POS + 30.0,
            layout::TOP_POS + 100.0,
            ptr_origin,
        );
        let mut frame = base_frame(200, head_rot, off_pose, Some(qa0_aim));
        frame.carried_present = true;
        frame.buttons[0].trigger = 1.0;
        let mut out = VrFrameOutput::default();
        hook.on_vr_frame(&frame, &mut out);
        assert_eq!(
            out.actions,
            vec![VrAction::QuickAction(VrQuickAction::OpenVanillaInventory)]
        );

        let mut canvas = MockCanvas::default();
        hook.draw_wrist_overlay(&mut canvas);
        assert_eq!(canvas.sprites.len(), 1);
        assert_eq!(canvas.sprites[0].0, INVENTORY_SPRITE_NAME);
        assert_eq!(
            canvas.sprites[0].1,
            [layout::LEFT_POS, layout::TOP_POS, layout::PANEL_W, layout::PANEL_H]
        );
        assert_eq!(canvas.slots.len(), 46);
        assert_eq!(canvas.preview_calls, 1);
        assert_eq!(canvas.status_calls.len(), 1);
        assert_eq!(canvas.potion_calls.len(), 1);
        assert_eq!(canvas.carried_calls, 1);
        // No fullscreen dark backdrop fill.
        assert!(!canvas.fills.iter().any(|(r, _)| r[2] >= 600.0 && r[3] >= 300.0));
    }

    #[test]
    fn v1_config_auto_migrates_to_v2_with_official_pose() {
        let v1_json = r#"{
            "version": 1,
            "enabled": true,
            "hand": "OFF_HAND",
            "palm_axis": "POSITIVE_Y",
            "panel_width": 0.62,
            "left_pose": { "offset": [-0.04, 0.12, 0.08], "rotation": [0.5, 0.5, 0.5, 0.5] }
        }"#;
        let (cfg, migrated) = VisorEssentialsConfig::parse_or_migrate(v1_json);
        assert!(migrated);
        assert_eq!(cfg.version, CONFIG_SCHEMA_VERSION);
        assert_eq!(cfg.hand, WristHand::OffHand);
        assert_eq!(cfg.left_pose.offset, DEFAULT_LEFT_OFFSET);
        assert_eq!(cfg.left_pose.rotation, DEFAULT_LEFT_ROT);
        assert_eq!(cfg.left_pose.scale, 0.5);
        assert!(!cfg.left_pose.front_face_flipped);

        // v2 JSON round-trips cleanly without triggering migration.
        let v2_json = serde_json::to_string_pretty(&cfg).unwrap();
        let (back, migrated2) = VisorEssentialsConfig::parse_or_migrate(&v2_json);
        assert!(!migrated2);
        assert_eq!(back, cfg);

        // Invalid JSON also migrates to v2 defaults.
        let (fallback, migrated3) = VisorEssentialsConfig::parse_or_migrate("{ broken json");
        assert!(migrated3);
        assert_eq!(fallback, VisorEssentialsConfig::default());
    }

    #[test]
    fn teleport_bind_respects_playing_and_pointer_capture() {
        let tp = TeleportBindHook::new(true);
        let mut frame = base_frame(100, Quat::IDENTITY, VrPose::default(), None);
        frame.teleport_button_held = true;

        let mut out = VrFrameOutput::default();
        tp.on_vr_frame(&frame, &mut out);
        assert!(out.force_teleport_aim);

        // Blocked while pointer is interacting with wrist overlay.
        let mut out2 = VrFrameOutput::default();
        out2.captured_buttons[0].primary = true;
        tp.on_vr_frame(&frame, &mut out2);
        assert!(!out2.force_teleport_aim);

        // Blocked when external screen open.
        frame.external_screen_open = true;
        let mut out3 = VrFrameOutput::default();
        tp.on_vr_frame(&frame, &mut out3);
        assert!(!out3.force_teleport_aim);
    }
}
