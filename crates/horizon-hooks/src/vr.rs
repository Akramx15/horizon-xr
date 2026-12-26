//! VR/XR extension hooks for code above the engine (such as `visor-essentials-rs`).
//!
//! Plain arrays/primitives are used here so lower layers (`horizon-client-input`,
//! `horizon-xr`, `horizon-client-render`, `horizon-client`) share a single vocabulary
//! without pulling heavy math crates into `horizon-hooks`. With no VR hooks registered
//! (e.g. flat desktop runs), [`dispatch_frame`] and [`dispatch_draw_wrist_overlay`] take
//! one relaxed atomic load and return immediately.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// A tracked pose in room space (metres, +Y up, -Z forward; quaternion `[x, y, z, w]`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VrPose {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
}

impl Default for VrPose {
    fn default() -> Self {
        Self {
            pos: [0.0; 3],
            rot: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

/// Logical hand index (follows `reverseHands`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VrHand {
    Main = 0,
    Off = 1,
}

/// Embedded PNG sprite registered by a VR hook for inclusion in the HUD atlas.
#[derive(Clone, Copy, Debug)]
pub struct VrSprite {
    pub name: &'static str,
    pub png: &'static [u8],
}

/// Logical buttons for one controller (`0.0..=1.0` analog axes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VrHandButtons {
    pub trigger: f32,
    pub grip: f32,
    pub primary: bool,
    pub secondary: bool,
    pub stick_click: bool,
}

/// Per-hand input suppression flags requested by a VR hook for the current frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VrCapturedButtons {
    pub trigger: bool,
    pub grip: bool,
    pub primary: bool,
    pub secondary: bool,
    pub stick_click: bool,
    pub suppress_swing: bool,
    pub suppress_touch: bool,
    pub suppress_hotbar_wheel: bool,
}

/// Hand-local attachment resolved directly in room space by the XR layer (0-frame lag).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VrOverlayAttach {
    pub hand: VrHand,
    /// Offset from the hand's aim pose in unscaled room metres.
    pub offset: [f32; 3],
    /// Local rotation `[x, y, z, w]` relative to the hand's aim orientation.
    pub rot: [f32; 4],
}

/// Placement and presentation settings for an independent VR overlay quad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VrOverlaySpec {
    pub room_pos: [f32; 3],
    pub rot: [f32; 4],
    pub width: f32,
    pub height: f32,
    pub gui_scale: u32,
    pub opacity: f32,
    pub attach: Option<VrOverlayAttach>,
}

/// Player status values exposed to VR hooks for overlay layout and rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VrHudStats {
    pub health: f32,
    pub max_health: f32,
    pub absorption: f32,
    pub armor: i32,
    pub food: i32,
    pub saturation: f32,
    pub xp_level: i32,
    pub xp_progress: f32,
}

/// Per-frame snapshot passed to registered [`VrHook`]s.
#[derive(Clone, Copy, Debug)]
pub struct VrFrameInput {
    pub time_ms: u64,
    pub world_scale: f32,
    pub left_handed: bool,
    pub head: VrPose,
    /// Aim poses indexed `[Main, Off]`.
    pub aim: [Option<VrPose>; 2],
    /// Grip poses indexed `[Main, Off]`.
    pub grip: [Option<VrPose>; 2],
    pub room_rest: [f32; 3],
    /// Raw controller buttons indexed `[Main, Off]`.
    pub buttons: [VrHandButtons; 2],
    pub playing: bool,
    pub external_screen_open: bool,
    pub is_creative: bool,
    pub spectator: bool,
    pub selected_hotbar: u8,
    pub carried_present: bool,
    pub craft_grid_non_empty: bool,
    pub teleport_button_held: bool,
    pub hud_stats: VrHudStats,
}

/// Inventory slot hotkey action emitted by a VR hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VrSlotHotkey {
    DropOne,
    DropAll,
    SwapHotbar(u8),
    SwapOffhand,
}

/// Quick-action command emitted by a VR hook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VrQuickAction {
    OpenVanillaInventory,
    SwapOffhand,
    DropHeld(bool),
    OpenGameMenu,
    ToggleKeyboard,
    ToggleRadial,
    SelectHotbar(u8),
    RunCommand(String),
    PressKeyMapping(&'static str),
}

/// Gameplay or inventory action emitted by a VR hook for execution on the game thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VrAction {
    InventoryPress {
        slot: Option<u16>,
        outside: bool,
        right: bool,
        shift: bool,
    },
    InventoryDrag {
        slot: u16,
    },
    InventoryRelease {
        slot: Option<u16>,
        outside: bool,
        right: bool,
        shift: bool,
    },
    InventoryCancelDrag,
    InventoryPick {
        slot: u16,
        press: bool,
    },
    InventoryHotkey {
        slot: u16,
        kind: VrSlotHotkey,
    },
    InventoryCloseReturn,
    QuickAction(VrQuickAction),
}

/// Combined output collected from all registered [`VrHook`]s for the current frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VrFrameOutput {
    pub wrist_overlay: Option<VrOverlaySpec>,
    pub hide_shield_hand: Option<VrHand>,
    /// Pointer ray lengths to an active overlay quad, indexed `[Main, Off]`.
    pub overlay_ray_lengths: [Option<f32>; 2],
    /// Input capture flags indexed `[Main, Off]`.
    pub captured_buttons: [VrCapturedButtons; 2],
    pub actions: Vec<VrAction>,
    pub force_teleport_aim: bool,
    /// Optional haptic pulses `(strength 0..1, duration seconds)` indexed `[Main, Off]`.
    pub haptic_pulse: [Option<(f32, f32)>; 2],
}

/// Immediate-mode canvas implemented by the engine for drawing a VR hook's wrist overlay.
pub trait VrOverlayCanvas {
    fn size(&self) -> (f32, f32);
    fn fill(&mut self, rect: [f32; 4], argb: u32);
    fn outline(&mut self, rect: [f32; 4], argb: u32);
    fn sprite(
        &mut self,
        name: &str,
        dst: [f32; 4],
        src: Option<[f32; 4]>,
        tex_size: Option<[f32; 2]>,
        tint: u32,
    );
    fn text(&mut self, x: f32, y: f32, text: &str, argb: u32, shadow: bool);
    fn text_width(&self, text: &str) -> f32;
    fn draw_slot(&mut self, internal_slot: u16, x: f32, y: f32, hovered: bool);
    fn draw_carried(&mut self, x: f32, y: f32);
    fn draw_slot_tooltip(&mut self, internal_slot: u16, x: f32, y: f32);
    fn draw_player_preview(&mut self, rect: [f32; 4], scale: f32, look_at: [f32; 2]);
    fn draw_status_hud(&mut self, rect: [f32; 4]);
    fn draw_potion_effects(&mut self, x: f32, y: f32);
}

/// Extension trait implemented by VR gameplay/UI modules (e.g. `visor-essentials-rs`).
///
/// Hooks may keep mutable state behind an internal `Mutex`; they run on the game thread
/// once per VR frame and must return quickly without panicking.
pub trait VrHook: Send + Sync {
    fn id(&self) -> &'static str;
    fn on_vr_frame(&self, input: &VrFrameInput, out: &mut VrFrameOutput);
    fn draw_wrist_overlay(&self, _canvas: &mut dyn VrOverlayCanvas) {}
}

static HAS_HOOKS: AtomicBool = AtomicBool::new(false);
static VR_HOOKS: OnceLock<Mutex<Vec<Box<dyn VrHook>>>> = OnceLock::new();
static HAS_SPRITES: AtomicBool = AtomicBool::new(false);
static VR_SPRITES: OnceLock<Mutex<Vec<VrSprite>>> = OnceLock::new();

fn hooks_lock() -> &'static Mutex<Vec<Box<dyn VrHook>>> {
    VR_HOOKS.get_or_init(|| Mutex::new(Vec::new()))
}

fn sprites_lock() -> &'static Mutex<Vec<VrSprite>> {
    VR_SPRITES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Registers an embedded PNG sprite for the HUD atlas. Duplicate `name`s are skipped idempotently.
pub fn register_sprite(sprite: VrSprite) {
    let mut guard = sprites_lock().lock().unwrap_or_else(|e| e.into_inner());
    if guard.iter().any(|existing| existing.name == sprite.name) {
        return;
    }
    guard.push(sprite);
    HAS_SPRITES.store(true, Ordering::Release);
}

/// Returns all registered VR sprites in registration order.
pub fn registered_sprites() -> Vec<VrSprite> {
    if !HAS_SPRITES.load(Ordering::Acquire) {
        return Vec::new();
    }
    let guard = sprites_lock().lock().unwrap_or_else(|e| e.into_inner());
    guard.clone()
}

/// Registers a VR hook before (or at) startup. Duplicate `id`s are skipped idempotently.
pub fn register(hook: Box<dyn VrHook>) {
    let mut guard = hooks_lock().lock().unwrap_or_else(|e| e.into_inner());
    let id = hook.id();
    if guard.iter().any(|existing| existing.id() == id) {
        return;
    }
    guard.push(hook);
    HAS_HOOKS.store(true, Ordering::Release);
}

/// Returns the IDs of all registered VR hooks in dispatch order.
pub fn registered_ids() -> Vec<&'static str> {
    if !HAS_HOOKS.load(Ordering::Acquire) {
        return Vec::new();
    }
    let guard = hooks_lock().lock().unwrap_or_else(|e| e.into_inner());
    guard.iter().map(|h| h.id()).collect()
}

/// Runs all registered VR hooks in registration order and returns the merged output.
pub fn dispatch_frame(input: &VrFrameInput) -> VrFrameOutput {
    if !HAS_HOOKS.load(Ordering::Acquire) {
        return VrFrameOutput::default();
    }
    let guard = hooks_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut out = VrFrameOutput::default();
    for hook in guard.iter() {
        hook.on_vr_frame(input, &mut out);
    }
    out
}

/// Draws active wrist overlays from all registered VR hooks in registration order.
pub fn dispatch_draw_wrist_overlay(canvas: &mut dyn VrOverlayCanvas) {
    if !HAS_HOOKS.load(Ordering::Acquire) {
        return;
    }
    let guard = hooks_lock().lock().unwrap_or_else(|e| e.into_inner());
    for hook in guard.iter() {
        hook.draw_wrist_overlay(canvas);
    }
}

/// Dispatch helper against an explicit list (used by unit tests without touching global state).
#[cfg(test)]
fn dispatch_slice(hooks: &[Box<dyn VrHook>], input: &VrFrameInput) -> VrFrameOutput {
    let mut out = VrFrameOutput::default();
    for hook in hooks {
        hook.on_vr_frame(input, &mut out);
    }
    out
}

#[cfg(test)]
fn dispatch_draw_slice(hooks: &[Box<dyn VrHook>], canvas: &mut dyn VrOverlayCanvas) {
    for hook in hooks {
        hook.draw_wrist_overlay(canvas);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestHook {
        id: &'static str,
        tp: bool,
        wrist: bool,
    }

    impl VrHook for TestHook {
        fn id(&self) -> &'static str {
            self.id
        }

        fn on_vr_frame(&self, _input: &VrFrameInput, out: &mut VrFrameOutput) {
            if self.tp {
                out.force_teleport_aim = true;
                out.actions
                    .push(VrAction::QuickAction(VrQuickAction::SwapOffhand));
            }
            if self.wrist {
                out.wrist_overlay = Some(VrOverlaySpec {
                    room_pos: [0.1, 0.2, 0.3],
                    rot: [0.0, 0.0, 0.0, 1.0],
                    width: 0.36,
                    height: 0.2025,
                    gui_scale: 2,
                    opacity: 1.0,
                    attach: Some(VrOverlayAttach {
                        hand: VrHand::Off,
                        offset: [-0.07, -0.081, 0.20],
                        rot: [-0.707_106_8, 0.0, 0.707_106_8, 0.0],
                    }),
                });
                out.hide_shield_hand = Some(VrHand::Off);
                out.overlay_ray_lengths[0] = Some(0.45);
                out.captured_buttons[0].trigger = true;
                out.captured_buttons[0].suppress_swing = true;
                out.actions.push(VrAction::InventoryPress {
                    slot: Some(9),
                    outside: false,
                    right: false,
                    shift: true,
                });
            }
        }

        fn draw_wrist_overlay(&self, canvas: &mut dyn VrOverlayCanvas) {
            if self.wrist {
                canvas.fill([1.0, 2.0, 3.0, 4.0], 0xFF11_2233);
                canvas.text(5.0, 6.0, self.id, 0xFFFF_FFFF, true);
            }
        }
    }

    #[derive(Default)]
    struct MockCanvas {
        fills: Vec<([f32; 4], u32)>,
        texts: Vec<String>,
    }

    impl VrOverlayCanvas for MockCanvas {
        fn size(&self) -> (f32, f32) {
            (640.0, 360.0)
        }
        fn fill(&mut self, rect: [f32; 4], argb: u32) {
            self.fills.push((rect, argb));
        }
        fn outline(&mut self, _rect: [f32; 4], _argb: u32) {}
        fn sprite(
            &mut self,
            _name: &str,
            _dst: [f32; 4],
            _src: Option<[f32; 4]>,
            _tex_size: Option<[f32; 2]>,
            _tint: u32,
        ) {
        }
        fn text(&mut self, _x: f32, _y: f32, text: &str, _argb: u32, _shadow: bool) {
            self.texts.push(text.to_owned());
        }
        fn text_width(&self, text: &str) -> f32 {
            text.len() as f32 * 6.0
        }
        fn draw_slot(&mut self, _internal_slot: u16, _x: f32, _y: f32, _hovered: bool) {}
        fn draw_carried(&mut self, _x: f32, _y: f32) {}
        fn draw_slot_tooltip(&mut self, _internal_slot: u16, _x: f32, _y: f32) {}
        fn draw_player_preview(&mut self, _rect: [f32; 4], _scale: f32, _look_at: [f32; 2]) {}
        fn draw_status_hud(&mut self, _rect: [f32; 4]) {}
        fn draw_potion_effects(&mut self, _x: f32, _y: f32) {}
    }

    fn sample_input() -> VrFrameInput {
        VrFrameInput {
            time_ms: 1000,
            world_scale: 1.0,
            left_handed: false,
            head: VrPose::default(),
            aim: [None, None],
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

    #[test]
    fn empty_dispatch_returns_default() {
        let out = dispatch_slice(&[], &sample_input());
        assert_eq!(out, VrFrameOutput::default());
    }

    #[test]
    fn dispatch_runs_hooks_in_order_and_merges_output() {
        let hooks: Vec<Box<dyn VrHook>> = vec![
            Box::new(TestHook {
                id: "first",
                tp: true,
                wrist: false,
            }),
            Box::new(TestHook {
                id: "second",
                tp: false,
                wrist: true,
            }),
        ];
        let out = dispatch_slice(&hooks, &sample_input());
        assert!(out.force_teleport_aim);
        assert_eq!(out.hide_shield_hand, Some(VrHand::Off));
        assert_eq!(out.overlay_ray_lengths, [Some(0.45), None]);
        assert!(out.captured_buttons[0].trigger);
        assert!(out.captured_buttons[0].suppress_swing);
        assert!(!out.captured_buttons[1].trigger);
        assert!(out.wrist_overlay.is_some());
        assert_eq!(out.actions.len(), 2);

        let mut canvas = MockCanvas::default();
        dispatch_draw_slice(&hooks, &mut canvas);
        assert_eq!(canvas.fills, vec![([1.0, 2.0, 3.0, 4.0], 0xFF11_2233)]);
        assert_eq!(canvas.texts, vec!["second"]);
    }

    #[test]
    fn global_register_and_sprites_are_idempotent() {
        register(Box::new(TestHook {
            id: "unit_test_hook",
            tp: true,
            wrist: false,
        }));
        register(Box::new(TestHook {
            id: "unit_test_hook",
            tp: false,
            wrist: true,
        }));
        let ids = registered_ids();
        assert_eq!(ids.iter().filter(|id| **id == "unit_test_hook").count(), 1);
        let out = dispatch_frame(&sample_input());
        assert!(out.force_teleport_aim);
        assert!(out.wrist_overlay.is_none());

        register_sprite(VrSprite {
            name: "unit_test/sprite",
            png: &[1, 2, 3],
        });
        register_sprite(VrSprite {
            name: "unit_test/sprite",
            png: &[4, 5, 6],
        });
        let sprites = registered_sprites();
        let matches: Vec<_> = sprites
            .iter()
            .filter(|s| s.name == "unit_test/sprite")
            .collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].png, &[1, 2, 3]);
    }
}
