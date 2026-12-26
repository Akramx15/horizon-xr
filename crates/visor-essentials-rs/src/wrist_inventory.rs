//! `VrHook` implementations for the independent v2 wrist inventory overlay
//! (`VEP_SURFACE_AIM`) and dedicated teleport binding (`questBindTeleport`).

use crate::INVENTORY_SPRITE_NAME;
use crate::config::{VisorEssentialsConfig, WristHand};
use crate::layout;
use crate::visibility::{
    SurfaceVisibilityController, compose_wrist_pose, head_gaze_aimed, pointer_content_hit,
    ray_plane_uv,
};
use glam::{Quat, Vec3};
use horizon_hooks::vr::{
    VrAction, VrCapturedButtons, VrFrameInput, VrFrameOutput, VrHand, VrHook, VrOverlayAttach,
    VrOverlayCanvas, VrOverlaySpec, VrPose,
};
use std::sync::Mutex;

const TRIGGER_PRESS_THRESHOLD: f32 = 0.5;
const TRIGGER_RELEASE_THRESHOLD: f32 = 0.35;
const GRIP_SHIFT_THRESHOLD: f32 = 0.5;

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

#[derive(Clone, Debug)]
struct PressOwner {
    hand_idx: usize,
    right: bool,
    shift: bool,
    /// True when the press was consumed by a quick action or passive area (no container release).
    consumed: bool,
    last_slot: Option<u16>,
}

#[derive(Default)]
struct WristState {
    visible: bool,
    visibility: SurfaceVisibilityController,
    pointer_gui: Option<[f32; 2]>,
    pointer_in_content: bool,
    pointer_in_canvas: bool,
    pointer_ray_len: Option<f32>,
    hovered_slot: Option<u16>,
    hovered_qa: Option<usize>,
    press_owner: Option<PressOwner>,
    /// Holds capture after a press ends via ray-exit/tracking-loss until trigger/primary released.
    release_neutral_guard: bool,
    release_guard_hand: Option<usize>,
    carried_owner: Option<usize>,
    carried_present: bool,
    prev_trigger_down: [bool; 2],
    prev_primary_down: [bool; 2],
}

impl WristState {
    fn clear_surface(&mut self) {
        self.visible = false;
        self.visibility.reset();
        self.clear_pointer();
        self.press_owner = None;
        self.carried_owner = None;
        self.carried_present = false;
    }

    fn clear_pointer(&mut self) {
        self.pointer_gui = None;
        self.pointer_in_content = false;
        self.pointer_in_canvas = false;
        self.pointer_ray_len = None;
        self.hovered_slot = None;
        self.hovered_qa = None;
    }

    fn update_prev_buttons(&mut self, input: &VrFrameInput) {
        for idx in 0..2 {
            self.prev_trigger_down[idx] = input.buttons[idx].trigger > TRIGGER_PRESS_THRESHOLD;
            self.prev_primary_down[idx] = input.buttons[idx].primary;
        }
    }
}

fn pointer_capture() -> VrCapturedButtons {
    VrCapturedButtons {
        trigger: true,
        grip: true,
        primary: true,
        secondary: false,
        stick_click: false,
        suppress_swing: true,
        suppress_touch: true,
        suppress_hotbar_wheel: true,
    }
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

    fn hand_pair(&self) -> (VrHand, usize, VrHand, usize) {
        match self.cfg.hand {
            WristHand::OffHand => (
                VrHand::Off,
                VrHand::Off as usize,
                VrHand::Main,
                VrHand::Main as usize,
            ),
            WristHand::MainHand => (
                VrHand::Main,
                VrHand::Main as usize,
                VrHand::Off,
                VrHand::Off as usize,
            ),
        }
    }

    fn is_physical_left(left_handed: bool, hand_idx: usize) -> bool {
        // Logical Main=0 is physical right unless `left_handed` is true.
        if left_handed {
            hand_idx == 0
        } else {
            hand_idx == 1
        }
    }

    fn apply_release_guard(
        st: &mut WristState,
        input: &VrFrameInput,
        out: &mut VrFrameOutput,
        fallback_hand: usize,
    ) {
        if !st.release_neutral_guard {
            return;
        }
        let guard_idx = st.release_guard_hand.unwrap_or(fallback_hand).min(1);
        let btn = input.buttons[guard_idx];
        if btn.trigger <= TRIGGER_RELEASE_THRESHOLD && !btn.primary {
            st.release_neutral_guard = false;
            st.release_guard_hand = None;
        } else {
            out.captured_buttons[guard_idx] = VrCapturedButtons {
                trigger: true,
                grip: false,
                primary: true,
                secondary: false,
                stick_click: false,
                suppress_swing: true,
                suppress_touch: true,
                suppress_hotbar_wheel: true,
            };
        }
    }
}

impl VrHook for WristInventoryHook {
    fn id(&self) -> &'static str {
        "visor_essentials.wrist_inventory"
    }

    fn on_vr_frame(&self, input: &VrFrameInput, out: &mut VrFrameOutput) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (wrist_hand, wrist_idx, _pointer_hand, pointer_idx) = self.hand_pair();

        // Preemption: disabled, pause/death/title, spectator, or external container/screen open.
        // Never emit InventoryCloseReturn when `external_screen_open` is true so server-pushed
        // containers stay open cleanly.
        if !self.cfg.enabled || !input.playing || input.external_screen_open || input.spectator {
            let had_active = st.visible
                || st.press_owner.is_some()
                || (st.carried_owner.is_some() && input.carried_present);
            if had_active {
                out.actions.push(VrAction::InventoryCancelDrag);
                if !input.external_screen_open
                    && (st.visible || st.carried_owner.is_some() || input.craft_grid_non_empty)
                {
                    out.actions.push(VrAction::InventoryCloseReturn);
                }
            }
            st.clear_surface();
            st.release_neutral_guard = false;
            st.release_guard_hand = None;
            st.update_prev_buttons(input);
            return;
        }

        if !input.carried_present {
            st.carried_owner = None;
        }

        Self::apply_release_guard(&mut st, input, out, pointer_idx);

        // Wrist anchor hand lost tracking -> cancel any active drag safely (never outside drop).
        let Some(wrist_pose) = input.aim[wrist_idx] else {
            if let Some(press) = st.press_owner.take() {
                out.actions.push(VrAction::InventoryCancelDrag);
                let btn = input.buttons[press.hand_idx.min(1)];
                if btn.trigger > TRIGGER_RELEASE_THRESHOLD || btn.primary {
                    st.release_neutral_guard = true;
                    st.release_guard_hand = Some(press.hand_idx);
                    Self::apply_release_guard(&mut st, input, out, pointer_idx);
                }
            }
            st.clear_surface();
            st.update_prev_buttons(input);
            return;
        };

        let (aim_pos, aim_rot) = pose_parts(wrist_pose);
        let (head_pos, head_rot) = pose_parts(input.head);
        let is_left = Self::is_physical_left(input.left_handed, wrist_idx);
        let profile = self.cfg.pose_for_physical_left(is_left);
        let (width, height) = layout::quad_size_room(profile.scale);
        let (room_pos, room_rot) = compose_wrist_pose(aim_pos, aim_rot, profile);
        let content_uv = layout::content_uv_bounds(&self.cfg);

        // Always evaluate gaze & opposite-hand ray in unscaled room space even while hidden.
        let head_aimed = head_gaze_aimed(
            head_pos,
            head_rot,
            room_pos,
            room_rot,
            width,
            height,
            content_uv,
            self.cfg.hmd_extra_bounds_x,
            self.cfg.hmd_extra_bounds_y,
            self.cfg.hmd_facing_dot,
        );

        let pointer_pose = input.aim[pointer_idx];
        let (pointer_content, pointer_canvas) = if let Some(pose) = pointer_pose {
            let (p_pos, p_rot) = pose_parts(pose);
            let content_hit = pointer_content_hit(
                p_pos, p_rot, room_pos, room_rot, width, height, content_uv,
            );
            let canvas_hit =
                ray_plane_uv(p_pos, p_rot * Vec3::NEG_Z, room_pos, room_rot, width, height)
                    .filter(|h| (0.0..=1.0).contains(&h.u) && (0.0..=1.0).contains(&h.v));
            (content_hit, canvas_hit)
        } else {
            (None, None)
        };

        let aimed = head_aimed || pointer_content.is_some();
        let interaction_retained = st.visible
            && (pointer_content.is_some() || st.press_owner.is_some() || input.carried_present);

        let was_visible = st.visible;
        let now_visible = st.visibility.update(
            aimed,
            interaction_retained,
            input.time_ms,
            self.cfg.open_delay_ms,
            self.cfg.close_delay_ms,
        );
        st.visible = now_visible;

        if self.cfg.haptic_on_toggle {
            if !was_visible && now_visible {
                out.haptic_pulse[wrist_idx] = Some((0.25, 0.03));
            } else if was_visible && !now_visible {
                out.haptic_pulse[wrist_idx] = Some((0.18, 0.025));
            }
        }

        if !now_visible {
            if st.press_owner.take().is_some() {
                out.actions.push(VrAction::InventoryCancelDrag);
            }
            st.clear_pointer();
            st.carried_present = false;
            st.update_prev_buttons(input);
            return;
        }

        let attach = VrOverlayAttach {
            hand: wrist_hand,
            offset: profile.offset,
            rot: profile.effective_rot().to_array(),
        };
        st.carried_present = input.carried_present;

        out.wrist_overlay = Some(VrOverlaySpec {
            room_pos: room_pos.to_array(),
            rot: room_rot.to_array(),
            width,
            height,
            gui_scale: layout::GUI_SCALE,
            opacity: 1.0,
            attach: Some(attach),
        });
        if self.cfg.hide_shield_on_wrist_hand {
            out.hide_shield_hand = Some(wrist_hand);
        }

        // Update pointer cursor and hover state strictly from the opposite hand's front-face hit.
        let active_qa_count = self.cfg.active_quick_action_count();
        if let Some(hit) = pointer_canvas {
            let gui = layout::uv_to_gui(hit.u, hit.v);
            let in_canvas = layout::is_inside_canvas(gui[0], gui[1]);
            let in_content = layout::is_inside_content(gui[0], gui[1], &self.cfg);
            let hovered_qa = if in_content {
                layout::quick_action_at(gui[0], gui[1], active_qa_count)
            } else {
                None
            };
            let hovered_slot = if in_content && hovered_qa.is_none() {
                layout::slot_at(gui[0], gui[1])
            } else {
                None
            };
            st.pointer_gui = Some(gui);
            st.pointer_in_canvas = in_canvas;
            st.pointer_in_content = in_content;
            st.pointer_ray_len = Some(hit.distance);
            st.hovered_qa = hovered_qa;
            st.hovered_slot = hovered_slot;
        } else {
            st.clear_pointer();
        }

        // Pointer tracking lost mid-press -> cancel safely without synthesizing outside drop.
        if pointer_pose.is_none()
            && let Some(press) = st.press_owner.take()
        {
            out.actions.push(VrAction::InventoryCancelDrag);
            let btn = input.buttons[press.hand_idx.min(1)];
            if btn.trigger > TRIGGER_RELEASE_THRESHOLD || btn.primary {
                st.release_neutral_guard = true;
                st.release_guard_hand = Some(press.hand_idx);
                Self::apply_release_guard(&mut st, input, out, pointer_idx);
            }
        }

        let in_canvas = st.pointer_in_canvas;
        let in_content = st.pointer_in_content;
        let hovered_slot = st.hovered_slot;
        let hovered_qa = st.hovered_qa;

        // Per-hand capture: never capture wrist anchor hand buttons except grip when used as shift.
        let pointer_active =
            in_content || st.press_owner.is_some() || (input.carried_present && in_canvas);
        if in_canvas && (pointer_active || input.carried_present) {
            out.overlay_ray_lengths[pointer_idx] = st.pointer_ray_len;
        }
        if pointer_active {
            out.captured_buttons[pointer_idx] = pointer_capture();
            if input.buttons[wrist_idx].grip > GRIP_SHIFT_THRESHOLD {
                out.captured_buttons[wrist_idx].grip = true;
            }
        }

        let pointer_btn = input.buttons[pointer_idx];
        let trigger_down = pointer_btn.trigger > TRIGGER_PRESS_THRESHOLD;
        let trigger_still_held = pointer_btn.trigger > TRIGGER_RELEASE_THRESHOLD;
        let primary_down = pointer_btn.primary;
        let trigger_pressed = trigger_down && !st.prev_trigger_down[pointer_idx];
        let primary_pressed = primary_down && !st.prev_primary_down[pointer_idx];
        let shift = input.buttons[VrHand::Main as usize].grip > GRIP_SHIFT_THRESHOLD
            || input.buttons[VrHand::Off as usize].grip > GRIP_SHIFT_THRESHOLD;

        if st.press_owner.is_some() {
            let held = {
                let p = st.press_owner.as_ref().expect("checked is_some");
                if p.right {
                    primary_down
                } else {
                    trigger_still_held
                }
            };
            if held {
                let p = st.press_owner.as_mut().expect("checked is_some");
                if !p.consumed
                    && let Some(slot) = hovered_slot
                    && p.last_slot != Some(slot)
                {
                    p.last_slot = Some(slot);
                    out.actions.push(VrAction::InventoryDrag { slot });
                }
            } else {
                let p = st.press_owner.take().expect("checked is_some");
                if !p.consumed {
                    if !in_canvas {
                        out.actions.push(VrAction::InventoryCancelDrag);
                    } else if let Some(slot) = hovered_slot {
                        out.actions.push(VrAction::InventoryRelease {
                            slot: Some(slot),
                            outside: false,
                            right: p.right,
                            shift: p.shift,
                        });
                    } else if in_content {
                        out.actions.push(VrAction::InventoryRelease {
                            slot: None,
                            outside: false,
                            right: p.right,
                            shift: p.shift,
                        });
                    } else {
                        out.actions.push(VrAction::InventoryRelease {
                            slot: None,
                            outside: input.carried_present,
                            right: p.right,
                            shift: p.shift,
                        });
                    }
                }
            }
        } else if pointer_active && in_canvas && (trigger_pressed || primary_pressed) {
            let right = primary_pressed && !trigger_pressed;
            if let Some(qa_idx) = hovered_qa {
                if !right && let Some(entry) = self.cfg.quick_actions.get(qa_idx) {
                    out.actions
                        .push(VrAction::QuickAction(entry.action.to_vr_action()));
                }
                st.press_owner = Some(PressOwner {
                    hand_idx: pointer_idx,
                    right,
                    shift,
                    consumed: true,
                    last_slot: None,
                });
            } else if let Some(slot) = hovered_slot {
                out.actions.push(VrAction::InventoryPress {
                    slot: Some(slot),
                    outside: false,
                    right,
                    shift,
                });
                st.carried_owner = Some(pointer_idx);
                st.press_owner = Some(PressOwner {
                    hand_idx: pointer_idx,
                    right,
                    shift,
                    consumed: false,
                    last_slot: Some(slot),
                });
            } else if in_content {
                // Passive region (borders, player preview, status HUD, potion effects): consume.
                st.press_owner = Some(PressOwner {
                    hand_idx: pointer_idx,
                    right,
                    shift,
                    consumed: true,
                    last_slot: None,
                });
            } else if input.carried_present {
                // Transparent canvas margin outside content bounds while carrying -> drop item.
                out.actions.push(VrAction::InventoryPress {
                    slot: None,
                    outside: true,
                    right,
                    shift,
                });
                st.press_owner = Some(PressOwner {
                    hand_idx: pointer_idx,
                    right,
                    shift,
                    consumed: false,
                    last_slot: None,
                });
            }
        }

        st.update_prev_buttons(input);
    }

    fn draw_wrist_overlay(&self, canvas: &mut dyn VrOverlayCanvas) {
        let (cursor_gui, hovered_slot, hovered_qa, carried_present) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.visible {
                return;
            }
            (
                st.pointer_gui,
                st.hovered_slot,
                st.hovered_qa,
                st.carried_present,
            )
        };

        let left = layout::LEFT_POS;
        let top = layout::TOP_POS;

        // 1. Official 258x156 panel texture (no dark fullscreen backdrop).
        canvas.sprite(
            INVENTORY_SPRITE_NAME,
            [left, top, layout::PANEL_W, layout::PANEL_H],
            Some([0.0, 0.0, layout::PANEL_W, layout::PANEL_H]),
            Some([layout::PANEL_W, layout::PANEL_H]),
            0xFFFF_FFFF,
        );

        // 2. Offhand slot frame.
        let [fx, fy, fw, fh] = layout::OFFHAND_FRAME_REL;
        canvas.fill([left + fx, top + fy, fw, fh], layout::OFFHAND_FILL_ARGB);
        canvas.outline([left + fx, top + fy, fw, fh], layout::OFFHAND_OUTLINE_ARGB);

        // 3. Player preview.
        if self.cfg.show_player_preview {
            let [px, py, pw, ph] = layout::PLAYER_PREVIEW_REL;
            let look_at = cursor_gui.unwrap_or([left + px + pw * 0.5, top + py + ph * 0.3]);
            canvas.draw_player_preview([left + px, top + py, pw, ph], 30.0, look_at);
        }

        // 4. All 46 inventory slots.
        for slot in layout::SLOTS {
            canvas.draw_slot(
                slot.id,
                left + slot.x,
                top + slot.y,
                hovered_slot == Some(slot.id),
            );
        }

        // 5. Configurable Quick Actions (6 or 12).
        let active_qa_count = self.cfg.active_quick_action_count();
        for (idx, entry) in self
            .cfg
            .quick_actions
            .iter()
            .take(active_qa_count)
            .enumerate()
        {
            if let Some([qx, qy, qw, qh]) = layout::quick_action_rect_rel(idx) {
                let rect = [left + qx, top + qy, qw, qh];
                let hovered = hovered_qa == Some(idx);
                let fill = if hovered { 0xE04B_4B4B } else { 0xE02B_2B2B };
                let outline = if hovered { 0xFFFF_FFFF } else { 0xFF9A_9A9A };
                canvas.fill(rect, fill);
                canvas.outline(rect, outline);
                let tw = canvas.text_width(&entry.label);
                let tx = (rect[0] + (qw - tw) * 0.5).round();
                let ty = (rect[1] + (qh - 8.0) * 0.5).round();
                canvas.text(tx, ty, &entry.label, 0xFFFF_FFFF, true);
            }
        }

        // 6. Status HUD strip.
        if self.cfg.show_status_hud {
            let [sx, sy, sw, sh] = layout::STATUS_BOTTOM_REL;
            canvas.draw_status_hud([left + sx, top + sy, sw, sh]);
        }

        // 7. Potion effects.
        if self.cfg.show_potion_effects {
            canvas.draw_potion_effects(left + layout::POTION_OFFSET_X, top);
        }

        // 8. Tooltip (hidden while carrying an item).
        if !carried_present
            && let Some(slot) = hovered_slot
            && let Some([cx, cy]) = cursor_gui
        {
            canvas.draw_slot_tooltip(slot, cx, cy);
        }

        // 9. Single crisp 9px `+` cursor reticle with 1px dark outline, then carried stack on top.
        if let Some([cx, cy]) = cursor_gui {
            let cx = cx.round();
            let cy = cy.round();
            canvas.fill([cx - 5.0, cy - 1.0, 11.0, 3.0], 0xCC00_0000);
            canvas.fill([cx - 1.0, cy - 5.0, 3.0, 11.0], 0xCC00_0000);
            canvas.fill([cx - 4.0, cy, 9.0, 1.0], 0xFFFF_FFFF);
            canvas.fill([cx, cy - 4.0, 1.0, 9.0], 0xFFFF_FFFF);
            if carried_present {
                canvas.draw_carried(cx, cy);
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
        let pointer_interacting = out.captured_buttons[VrHand::Main as usize].primary
            || out.captured_buttons[VrHand::Off as usize].primary;
        if self.enabled
            && input.playing
            && !input.external_screen_open
            && !input.spectator
            && input.teleport_button_held
            && !pointer_interacting
        {
            out.force_teleport_aim = true;
        }
    }
}
