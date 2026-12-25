//! `VrHook` implementations for wrist-flip inventory and dedicated teleport.

use crate::config::{VisorEssentialsConfig, WristHand};
use crate::palm_up::{
    PANEL_ASPECT, PalmUpVisibilityController, compose_wrist_pose, head_facing_surface,
    palm_up_score,
};
use glam::{Quat, Vec3};
use horizon_hooks::vr::{
    VrFrameInput, VrFrameOutput, VrHand, VrHook, VrPanelOverride, VrPose, VrScreenPolicy,
    VrScreenRequest, VrScreenState,
};
use std::sync::Mutex;

fn to_vec3(v: [f32; 3]) -> Vec3 {
    Vec3::from_array(v)
}

fn to_quat(q: [f32; 4]) -> Quat {
    let quat = Quat::from_xyzw(q[0], q[1], q[2], q[3]);
    if quat.length_squared() > 1e-8 && quat.is_finite() {
        quat.normalize()
    } else {
        Quat::IDENTITY
    }
}

fn pose_parts(pose: VrPose) -> (Vec3, Quat) {
    (to_vec3(pose.pos), to_quat(pose.rot))
}

#[derive(Default)]
struct WristState {
    visibility: PalmUpVisibilityController,
    /// True only when this hook opened the currently shown `Screen::Inventory`.
    owned_open: bool,
    /// Prevents instant reopen after the player manually closes wrist inventory while still palm-up.
    await_lower: bool,
}

pub struct WristInventoryHook {
    cfg: VisorEssentialsConfig,
    state: Mutex<WristState>,
}

impl WristInventoryHook {
    pub fn new(cfg: VisorEssentialsConfig) -> Self {
        Self {
            cfg,
            state: Mutex::new(WristState::default()),
        }
    }

    fn target_hand(&self) -> (usize, VrHand) {
        match self.cfg.hand {
            WristHand::OffHand => (VrHand::Off as usize, VrHand::Main),
            WristHand::MainHand => (VrHand::Main as usize, VrHand::Off),
        }
    }

    fn is_physical_left(&self, left_handed: bool, hand_idx: usize) -> bool {
        // Logical main=0 is physical right unless `left_handed` is true.
        if left_handed {
            hand_idx == 0
        } else {
            hand_idx == 1
        }
    }
}

impl VrHook for WristInventoryHook {
    fn id(&self) -> &'static str {
        "visor_essentials.wrist_inventory"
    }

    fn on_vr_frame(&self, input: &VrFrameInput, out: &mut VrFrameOutput) {
        if !self.cfg.enabled {
            return;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (hand_idx, pointer_hand) = self.target_hand();

        // Stay completely passive on title, pause, chests, stations, creative, chat, or manual inventory.
        if input.title_or_paused
            || matches!(input.screen, VrScreenState::Other)
            || (!st.owned_open && input.screen == VrScreenState::Inventory)
        {
            st.owned_open = false;
            st.await_lower = false;
            st.visibility.reset();
            return;
        }

        // Player manually closed the wrist inventory while the wrist was still raised.
        if st.owned_open && input.screen == VrScreenState::Playing {
            st.owned_open = false;
            st.await_lower = true;
            st.visibility.reset();
        }

        let Some(hand_pose) = input.aim[hand_idx] else {
            if st.owned_open {
                st.owned_open = false;
                st.visibility.reset();
                out.screen_request = Some(VrScreenRequest::CloseInventory);
            } else {
                st.visibility.reset();
            }
            return;
        };

        let (aim_pos, aim_rot) = pose_parts(hand_pose);
        let (head_pos, head_rot) = pose_parts(input.head);
        let is_left = self.is_physical_left(input.left_handed, hand_idx);
        let profile = self.cfg.pose_for_physical_left(is_left);
        let scale = if input.world_scale.is_finite() && input.world_scale > 0.0 {
            input.world_scale
        } else {
            1.0
        };
        let width = self.cfg.panel_width * scale;
        let height = width * PANEL_ASPECT;
        let (panel_pos, panel_rot) = compose_wrist_pose(aim_pos, aim_rot, profile, scale);

        let raw_score = palm_up_score(aim_rot, self.cfg.palm_axis.unit_vec());
        let head_ok = !self.cfg.require_head_facing
            || head_facing_surface(
                head_pos,
                head_rot,
                panel_pos,
                panel_rot,
                width,
                height,
                self.cfg.head_extra_bounds_x,
                self.cfg.head_extra_bounds_y,
                self.cfg.head_facing_dot,
            );

        let interaction_retained = st.owned_open
            && (input.pointer_hitting_panel
                || input.pointer_trigger_held
                || input.cursor_holding_item);

        // If user closed manually, require wrist to drop below close threshold before re-arming.
        if st.await_lower {
            if !raw_score.is_finite() || raw_score <= self.cfg.close_threshold {
                st.await_lower = false;
            }
            return;
        }

        // Gate opening on both palm-up AND head-facing; once open, retain on active interaction.
        let effective_score = if interaction_retained {
            self.cfg.open_threshold + 1.0
        } else if !st.owned_open && !head_ok {
            self.cfg.close_threshold - 1.0
        } else {
            raw_score
        };

        let should_be_visible = st.visibility.update(
            effective_score,
            input.time_ms,
            self.cfg.open_threshold,
            self.cfg.close_threshold,
            self.cfg.open_delay_ms,
            self.cfg.close_delay_ms,
        );

        let policy = VrScreenPolicy {
            wrist_attached: true,
            allow_locomotion: self.cfg.allow_locomotion_while_open,
            suppress_handles: true,
            suppress_backdrop: true,
            suppress_off_panel_close: true,
            force_pointer_hand: Some(pointer_hand),
        };
        let panel_override = VrPanelOverride {
            centre: panel_pos.to_array(),
            rot: panel_rot.to_array(),
            width,
        };

        if !st.owned_open && should_be_visible && input.screen == VrScreenState::Playing {
            st.owned_open = true;
            out.screen_request = Some(VrScreenRequest::OpenInventory);
            out.panel_override = Some(panel_override);
            out.screen_policy = policy;
            if self.cfg.haptic_on_toggle {
                out.haptic_pulse[hand_idx] = Some((0.25, 0.03));
            }
        } else if st.owned_open && should_be_visible {
            out.panel_override = Some(panel_override);
            out.screen_policy = policy;
        } else if st.owned_open && !should_be_visible {
            st.owned_open = false;
            out.screen_request = Some(VrScreenRequest::CloseInventory);
            if self.cfg.haptic_on_toggle {
                out.haptic_pulse[hand_idx] = Some((0.18, 0.025));
            }
        }
    }
}

/// Dedicated button teleport trigger (`questBindTeleport`, default `X`) active alongside walking.
pub struct TeleportBindHook {
    enabled: bool,
}

impl TeleportBindHook {
    pub fn new(enabled: bool) -> Self {
        Self { enabled }
    }
}

impl VrHook for TeleportBindHook {
    fn id(&self) -> &'static str {
        "visor_essentials.teleport_bind"
    }

    fn on_vr_frame(&self, input: &VrFrameInput, out: &mut VrFrameOutput) {
        if self.enabled
            && !input.title_or_paused
            && input.screen == VrScreenState::Playing
            && input.teleport_button_held
            && !out.screen_policy.wrist_attached
        {
            out.force_teleport_aim = true;
        }
    }
}
