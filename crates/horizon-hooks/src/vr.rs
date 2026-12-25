//! VR/XR extension hooks for code above the engine (such as `visor-essentials-rs`).
//!
//! Plain arrays/primitives are used here so lower layers (`horizon-client-input`,
//! `horizon-xr`, `horizon-client`) share a single vocabulary without pulling heavy math
//! crates into `horizon-hooks`. With no VR hooks registered (e.g. flat desktop runs),
//! [`dispatch_frame`] takes one relaxed atomic load and returns [`VrFrameOutput::default`].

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

/// Screen category exposed to VR hooks so they stay passive on unrelated screens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VrScreenState {
    Playing,
    /// Player's own inventory (`Screen::Inventory` with no external container/station open).
    Inventory,
    /// Any other screen (chest, station, creative, pause, chat, options, etc.).
    Other,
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
    /// Controller buttons indexed `[Main, Off]`.
    pub buttons: [VrHandButtons; 2],
    pub screen: VrScreenState,
    pub title_or_paused: bool,
    pub pointer_hitting_panel: bool,
    pub pointer_trigger_held: bool,
    pub cursor_holding_item: bool,
    pub teleport_button_held: bool,
}

/// Explicit world/room-space panel pose override (replaces default menu quad placement).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VrPanelOverride {
    pub centre: [f32; 3],
    pub rot: [f32; 4],
    pub width: f32,
}

/// Policy flags for the active menu panel while a VR hook owns it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VrScreenPolicy {
    pub wrist_attached: bool,
    pub allow_locomotion: bool,
    pub suppress_handles: bool,
    pub suppress_backdrop: bool,
    pub suppress_off_panel_close: bool,
    pub force_pointer_hand: Option<VrHand>,
}

/// Screen transition requested by a VR hook (executed cleanly via the game's normal key path).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VrScreenRequest {
    OpenInventory,
    CloseInventory,
}

/// Combined output collected from all registered [`VrHook`]s for the current frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VrFrameOutput {
    pub screen_request: Option<VrScreenRequest>,
    pub panel_override: Option<VrPanelOverride>,
    pub screen_policy: VrScreenPolicy,
    pub force_teleport_aim: bool,
    /// Optional haptic pulses `(strength 0..1, duration seconds)` indexed `[Main, Off]`.
    pub haptic_pulse: [Option<(f32, f32)>; 2],
}

/// Extension trait implemented by VR gameplay/UI modules (e.g. `visor-essentials-rs`).
///
/// Hooks may keep mutable state behind an internal `Mutex`; they run on the game thread
/// once per VR frame and must return quickly without panicking.
pub trait VrHook: Send + Sync {
    fn id(&self) -> &'static str;
    fn on_vr_frame(&self, input: &VrFrameInput, out: &mut VrFrameOutput);
}

static HAS_HOOKS: AtomicBool = AtomicBool::new(false);
static VR_HOOKS: OnceLock<Mutex<Vec<Box<dyn VrHook>>>> = OnceLock::new();

fn hooks_lock() -> &'static Mutex<Vec<Box<dyn VrHook>>> {
    VR_HOOKS.get_or_init(|| Mutex::new(Vec::new()))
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
            }
            if self.wrist {
                out.screen_policy.wrist_attached = true;
                out.screen_policy.allow_locomotion = true;
                out.screen_request = Some(VrScreenRequest::OpenInventory);
                out.panel_override = Some(VrPanelOverride {
                    centre: [0.1, 0.2, 0.3],
                    rot: [0.0, 0.0, 0.0, 1.0],
                    width: 0.6,
                });
            }
        }
    }

    fn sample_input() -> VrFrameInput {
        VrFrameInput {
            time_ms: 1000,
            world_scale: 1.0,
            left_handed: false,
            head: VrPose::default(),
            aim: [None, None],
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
        assert!(out.screen_policy.wrist_attached);
        assert!(out.screen_policy.allow_locomotion);
        assert_eq!(out.screen_request, Some(VrScreenRequest::OpenInventory));
        assert!(out.panel_override.is_some());
    }

    #[test]
    fn global_register_is_idempotent() {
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
        assert!(!out.screen_policy.wrist_attached);
    }
}
