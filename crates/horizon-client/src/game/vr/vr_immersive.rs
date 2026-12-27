// game-module-visibility: pub(crate)
//! ImmersiveMC's immersives, ported from ImmersiveMC by hammy275 (LGPL-3.0,
//! github.com/hammy275/immersive-mc) and adapted for standalone Quest 3 (`horizon-xr-ve`).
//!
//! Works 100% client-side on vanilla singleplayer & multiplayer via vanilla `UseItemOn` +
//! hidden `Screen::Inventory` `menu_ops` clicks (with optional `immersivemc:network2`
//! server-assisted throw/ranged-grab).
//!
//! Quest 3 mobile optimizations:
//! - Lock-free `AtomicBool` idle guards (`OPEN_ACTIVE`, `HIDE_ACTIVE`, `LID_HOLD_ACTIVE`,
//!   `VR_HELD_LID_ACTIVE`, `VR_HIDDEN_LECTERN_ACTIVE`, etc.) -> zero mutex locks & zero
//!   allocations per frame when no immersive container/lectern/lid is active.
//! - `Arc<ImSettings>` + atomic bitmasks from `vr_immersive_settings`.
//! - `OnceLock`-cached bag & crafting table `ModelPart`s (zero per-frame mesh baking).
//! - Direct `block_entity_render::push_text` world labels (zero per-slot `HudBatch` allocations).
//! - Paged 9-slot view (`0 -> 1 -> 2 -> 0` wrap cycling) and all guide vertices on `layer: 0`.
use super::Game;
use super::vr_immersive_settings::{
    BagMode, Crouch, Guide, Im, Reach, im_active, im_no_step_up, im_on, im_rumble, im_settings,
};
use horizon_client::first_person::Hand;
use horizon_client::headset;
use horizon_vivecraft::vr_data::VrData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// `VRRumble.rumbleIfVR` with `doVRControllerRumble`, adapted to Quest 3 `headset::pulse`.
fn rumble(c: usize, micros: u32) {
    if im_rumble() && headset::active() {
        let (strength, secs) = match micros {
            0..=175 => (0.25, 0.02),
            176..=300 => (0.40, 0.03),
            301..=400 => (0.45, 0.04),
            _ => (0.60, 0.05),
        };
        headset::pulse(c == 0, strength, secs);
    }
}

/// `CrouchMode.BYPASS_IMMERSIVE` while crouching: the immersives step aside.
fn bypassed(game: &Game<'_>) -> bool {
    im_settings().crouch == Crouch::Bypass && game.player.as_ref().is_some_and(|p| p.shift_key_down)
}

#[inline]
fn im_hmd_pos(d: &VrData) -> [f64; 3] {
    d.hmd().position().to_array()
}
#[inline]
fn im_hmd_dir(d: &VrData) -> glam::Vec3 {
    d.hmd().direction()
}
#[inline]
fn im_ctrl_pos(d: &VrData, c: usize) -> [f64; 3] {
    d.controller(c).position().to_array()
}
#[inline]
fn im_ctrl_dir(d: &VrData, c: usize) -> glam::Vec3 {
    d.controller(c).direction()
}
#[inline]
fn im_ctrl_vec(d: &VrData, c: usize, axis: glam::Vec3) -> glam::Vec3 {
    d.controller(c).custom_vector(axis)
}
#[inline]
fn im_hand_pos(d: &VrData, c: usize) -> [f64; 3] {
    d.hand(c).position().to_array()
}

/// Vivecraft's hand-in-block use leaves this block to an immersive (`headset_touch`).
#[allow(dead_code)]
pub(super) fn vr_immersive_takes(name: &str) -> bool {
    vr_container_kind(name).is_some()
        || name.ends_with("jukebox") && im_on(Im::Jukebox)
        || name.ends_with("chiseled_bookshelf") && im_on(Im::ChiseledBookshelf)
        || name.ends_with("_button") && im_on(Im::Button)
}

/// Lock-free query of whether ImmersiveMC claims each hand's trigger this tick (`[main, off]`).
#[allow(dead_code)]
#[inline]
pub(super) fn vr_immersive_touch() -> [bool; 2] {
    [
        TOUCH_ACTIVE[0].load(Ordering::Relaxed),
        TOUCH_ACTIVE[1].load(Ordering::Relaxed),
    ]
}

/// An axis-aligned box, min then max, in world coordinates.
type Box3 = [[f64; 3]; 2];

/// An oriented box: its centre and three half-extent vectors.
struct Obb {
    c: [f64; 3],
    axes: [[f64; 3]; 3],
}
impl Obb {
    fn contains(&self, h: [f64; 3]) -> bool {
        let d = [h[0] - self.c[0], h[1] - self.c[1], h[2] - self.c[2]];
        self.axes.iter().all(|a| {
            let l2 = a[0] * a[0] + a[1] * a[1] + a[2] * a[2];
            l2 > 0.0 && (d[0] * a[0] + d[1] * a[1] + d[2] * a[2]).abs() <= l2
        })
    }
}

/// `AABB.ofSize`.
fn of_size(c: [f64; 3], s: [f64; 3]) -> Box3 {
    [
        [c[0] - s[0] / 2.0, c[1] - s[1] / 2.0, c[2] - s[2] / 2.0],
        [c[0] + s[0] / 2.0, c[1] + s[1] / 2.0, c[2] + s[2] / 2.0],
    ]
}
fn inflate(b: Box3, x: f64, y: f64, z: f64) -> Box3 {
    [
        [b[0][0] - x, b[0][1] - y, b[0][2] - z],
        [b[1][0] + x, b[1][1] + y, b[1][2] + z],
    ]
}
fn contains(b: &Box3, p: [f64; 3]) -> bool {
    (0..3).all(|i| p[i] >= b[0][i] && p[i] < b[1][i])
}
/// A box from block-pixel bounds (`Block.box`) at `pos`.
fn px(pos: [i32; 3], a: [f64; 3], b: [f64; 3]) -> Box3 {
    let o = pos.map(f64::from);
    [
        [
            o[0] + a[0] / 16.0,
            o[1] + a[1] / 16.0,
            o[2] + a[2] / 16.0,
        ],
        [
            o[0] + b[0] / 16.0,
            o[1] + b[1] / 16.0,
            o[2] + b[2] / 16.0,
        ],
    ]
}
fn dir(name: &str) -> [f64; 3] {
    match name {
        "north" => [0.0, 0.0, -1.0],
        "south" => [0.0, 0.0, 1.0],
        "west" => [-1.0, 0.0, 0.0],
        "east" => [1.0, 0.0, 0.0],
        "up" => [0.0, 1.0, 0.0],
        _ => [0.0, -1.0, 0.0],
    }
}
fn add(a: [f64; 3], d: [f64; 3], k: f64) -> [f64; 3] {
    [a[0] + d[0] * k, a[1] + d[1] * k, a[2] + d[2] * k]
}
/// `Direction.getClockWise` (seen from above).
fn cw(d: &str) -> &'static str {
    match d {
        "north" => "east",
        "east" => "south",
        "south" => "west",
        _ => "north",
    }
}
fn ccw(d: &str) -> &'static str {
    cw(cw(cw(d)))
}
/// The shape of a closed door or open trapdoor against side `d` (`DoorBlock` / `TrapDoorBlock` AABBs).
fn side_slab(pos: [i32; 3], d: &str) -> Box3 {
    match d {
        "north" => px(pos, [0.0, 0.0, 13.0], [16.0, 16.0, 16.0]),
        "south" => px(pos, [0.0, 0.0, 0.0], [16.0, 16.0, 3.0]),
        "west" => px(pos, [13.0, 0.0, 0.0], [16.0, 16.0, 16.0]),
        _ => px(pos, [0.0, 0.0, 0.0], [3.0, 16.0, 16.0]),
    }
}

/// `AbstractDragImmersive`'s per-block info: its hitboxes, the box a drag starts from, and the
/// boxes that keep a drag going but never count as its ends (`AutoDragSettings.nonInteractables`).
struct Drag {
    kind: DragKind,
    boxes: Vec<Box3>,
    start: i8,
    non_interactable: Option<i8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragKind {
    Lever,
    Repeater,
    Door,
    Trapdoor,
}

/// Per-tick mutable ImmersiveMC runtime state (stored in `IM_STATE` so `VrRuntime` needs zero
/// layout edits in Phase 2A and hot-path reads stay lock-free via atomics).
#[derive(Default)]
struct ImmersiveState {
    grabbed: Vec<([i32; 3], [i8; 2])>,
    /// Each hand (main, off) on a container or a slot this tick: its trigger is ours.
    touch: [bool; 2],
    last_trigger: [bool; 2],
    /// Each hand's unified slot action (`RT`/`B` for main, `LT` for off) on the previous tick.
    last_act: [bool; 2],
    /// The triggers before this tick (`last_trigger` holds this tick's once the containers ran).
    prev_trigger: [bool; 2],
    /// Last tick's hand positions, for their speed (`VRUtil.changeForVelocity`).
    last_hand: Option<[[f64; 3]; 2]>,
    /// The hands two ticks ago (`VRPoseHistory.netMovement(hand, 2)`).
    hand_2ago: Option<[[f64; 3]; 2]>,
    /// `PetTicker`'s cooldown per hand (`setCooldown`), ticks.
    pet_cool: [u8; 2],
    /// `ThrowTicker.holdTime`.
    throw_hold: u32,
    /// Ticks until the next reel (one flick, one reel).
    reel_cooldown: u32,
    /// `RangedGrabTickerClient.selected`: the dropped item the main hand points at.
    grab: Option<u32>,
    /// `WrittenBookImmersive`: the held book's open page.
    book_page: usize,
    /// What each hand touched last tick (`vr_world_hand_tick`): one use per touch.
    world_touch: [Option<(u8, [i32; 3])>; 2],
    /// `CampfireTicker.CookInfo`: ticks each hand has held food over a lit campfire.
    cook: [u32; 2],
    ticks: u32,
    /// Each hand at the bag's spot last tick (for entry haptics and no-button reach).
    bag_reach: [bool; 2],
    /// Each hand's grip state last tick (for rising-edge bag toggle).
    last_bag_grip: [bool; 2],
    /// True while a grip press that toggled the bag is still held (suppresses hotbar wheel).
    bag_grip_held: [bool; 2],
    /// Bitmask of crafting input slots visited during the current trigger hold, per hand.
    craft_drag_seen: [u16; 2],
    /// Container identity `(pos, kind)` the current trigger drag belongs to.
    craft_drag_open: Option<([i32; 3], Container)>,
    /// Bitmask of crafting input slots visited while holding right-click (`questBindUse`) laser.
    laser_drag_seen: u16,
    /// Container identity `(pos, kind)` the current laser drag belongs to.
    laser_drag_open: Option<([i32; 3], Container)>,
    /// True while holding main/off use after opening, closing, or flipping a station, so repeats
    /// do not double-fire or reopen the vanilla menu until released.
    closed_hold: [bool; 2],
    /// 90 Hz release-neutral capture guards so releasing a button after leaving a slot or closing
    /// a station never leaks into world attack/use/hotbar wheel.
    guards: ReleaseGuards,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ReleaseGuards {
    trigger: [bool; 2],
    secondary: [bool; 2],
    grip: [bool; 2],
}

impl ReleaseGuards {
    fn any_armed(&self) -> bool {
        self.trigger[0]
            || self.trigger[1]
            || self.secondary[0]
            || self.secondary[1]
            || self.grip[0]
            || self.grip[1]
    }

    fn update(
        &mut self,
        cap: &mut [horizon_hooks::vr::VrCapturedButtons; 2],
        buttons: [headset::HandButtons; 2],
    ) {
        for c in 0..2 {
            if self.trigger[c] && buttons[c].trigger <= 0.15 {
                self.trigger[c] = false;
            }
            if cap[c].trigger && buttons[c].trigger > 0.15 {
                self.trigger[c] = true;
            }
            if self.trigger[c] {
                cap[c].trigger = true;
            }

            if self.secondary[c] && !buttons[c].secondary {
                self.secondary[c] = false;
            }
            if cap[c].secondary && buttons[c].secondary {
                self.secondary[c] = true;
            }
            if self.secondary[c] {
                cap[c].secondary = true;
            }

            if self.grip[c] && buttons[c].grip <= 0.30 {
                self.grip[c] = false;
            }
            if cap[c].grip && buttons[c].grip > 0.30 {
                self.grip[c] = true;
            }
            if self.grip[c] {
                cap[c].grip = true;
                cap[c].suppress_hotbar_wheel = true;
            }
        }
    }
}

static IM_STATE: OnceLock<Mutex<ImmersiveState>> = OnceLock::new();
static TOUCH_ACTIVE: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static TICK_TOUCH: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static FRAME_TOUCH: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static BAG_REACH: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static BAG_GRIP_HELD: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static CLOSED_HOLD: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static IMC_GUARD_ACTIVE: AtomicBool = AtomicBool::new(false);
static LASER_DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
static BOOK_PAGE_ATOMIC: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn im_state() -> std::sync::MutexGuard<'static, ImmersiveState> {
    IM_STATE
        .get_or_init(|| Mutex::new(ImmersiveState::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn sync_touch_atomics(touch: [bool; 2]) {
    for c in 0..2 {
        TICK_TOUCH[c].store(touch[c], Ordering::Relaxed);
        let merged = touch[c] || FRAME_TOUCH[c].load(Ordering::Relaxed);
        if TOUCH_ACTIVE[c].load(Ordering::Relaxed) != merged {
            TOUCH_ACTIVE[c].store(merged, Ordering::Relaxed);
        }
    }
}

fn sync_frame_touch_atomics(touch: [bool; 2]) {
    for c in 0..2 {
        if FRAME_TOUCH[c].load(Ordering::Relaxed) != touch[c] {
            FRAME_TOUCH[c].store(touch[c], Ordering::Relaxed);
        }
        let merged = touch[c] || TICK_TOUCH[c].load(Ordering::Relaxed);
        if TOUCH_ACTIVE[c].load(Ordering::Relaxed) != merged {
            TOUCH_ACTIVE[c].store(merged, Ordering::Relaxed);
        }
    }
}

fn set_closed_hold(c: usize, held: bool) {
    CLOSED_HOLD[c].store(held, Ordering::Relaxed);
    im_state().closed_hold[c] = held;
}

/// Clears 90 Hz frame release guards when headset tracking stops or resets.
pub(super) fn vr_immersive_reset_frame_guards() {
    if IMC_GUARD_ACTIVE.swap(false, Ordering::Relaxed) {
        im_state().guards = ReleaseGuards::default();
    }
    sync_frame_touch_atomics([false; 2]);
}

fn sync_bag_atomics(reach: [bool; 2], grip_held: [bool; 2]) {
    BAG_REACH[0].store(reach[0], Ordering::Relaxed);
    BAG_REACH[1].store(reach[1], Ordering::Relaxed);
    BAG_GRIP_HELD[0].store(grip_held[0], Ordering::Relaxed);
    BAG_GRIP_HELD[1].store(grip_held[1], Ordering::Relaxed);
}

/// What a hand can touch for `vr_world_hand_tick`, by kind.
const T_ARMOR: u8 = 0;
const T_BUTTON: u8 = 1;
const T_CAULDRON: u8 = 2;
const T_FLUID: u8 = 3;
const T_VAULT: u8 = 4;
const T_FEED: u8 = 5;
const T_CAMPFIRE: u8 = 6;

/// Vivecraft's `VRBodyPartData.getRoll`: the controller's turn about its aim, radians, 0 upright.
fn hand_roll(data: &VrData, c: usize) -> f64 {
    let d = im_ctrl_dir(data, c);
    let up = im_ctrl_vec(data, c, glam::Vec3::Y);
    let (d, up) = (
        [d.x as f64, d.y as f64, d.z as f64],
        [up.x as f64, up.y as f64, up.z as f64],
    );
    // Right of the aim, and the aim's own up with no roll.
    let right = [-d[2], 0.0, d[0]];
    let l = (right[0] * right[0] + right[2] * right[2]).sqrt();
    if l < 1e-6 {
        return 0.0;
    }
    let right = [right[0] / l, 0.0, right[2] / l];
    let flat = [
        right[1] * d[2] - right[2] * d[1],
        right[2] * d[0] - right[0] * d[2],
        right[0] * d[1] - right[1] * d[0],
    ];
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    dot(up, right).atan2(dot(up, flat))
}

/// `ButtonBlock`'s unpressed shape in its block (`face`, `facing`), in blocks.
fn button_shape(face: &str, facing: &str) -> Box3 {
    let p = |a: [f64; 3], b: [f64; 3]| [a.map(|v| v / 16.0), b.map(|v| v / 16.0)];
    let ns = matches!(facing, "north" | "south");
    match face {
        "floor" if ns => p([5.0, 0.0, 6.0], [11.0, 2.0, 10.0]),
        "floor" => p([6.0, 0.0, 5.0], [10.0, 2.0, 11.0]),
        "ceiling" if ns => p([5.0, 14.0, 6.0], [11.0, 16.0, 10.0]),
        "ceiling" => p([6.0, 14.0, 5.0], [10.0, 16.0, 11.0]),
        _ => match facing {
            "north" => p([5.0, 6.0, 14.0], [11.0, 10.0, 16.0]),
            "south" => p([5.0, 6.0, 0.0], [11.0, 10.0, 2.0]),
            "west" => p([14.0, 6.0, 5.0], [16.0, 10.0, 11.0]),
            _ => p([0.0, 6.0, 5.0], [2.0, 10.0, 11.0]),
        },
    }
}

fn armor_slot(item: &str) -> Option<usize> {
    let n = item.trim_start_matches("minecraft:");
    // `getEquipmentSlotForItem`: heads and the carved pumpkin are worn too.
    Some(
        if n.ends_with("_helmet")
            || n.ends_with("_head")
            || n.ends_with("_skull")
            || n == "carved_pumpkin"
        {
            0
        } else if n.ends_with("_chestplate") || n == "elytra" {
            1
        } else if n.ends_with("_leggings") {
            2
        } else if n.ends_with("_boots") {
            3
        } else {
            return None;
        },
    )
}

/// ImmersiveMC's server channel (`NetworkPacket.ID`): an int packet id (`NetworkChannel`
/// registration order, `ImmersiveMC.java`), then the packet.
#[allow(dead_code)]
pub(crate) const IMC_CHANNEL: &str = "immersivemc:network2";
const IMC_GRAB: i32 = 3;
const IMC_CONFIG: i32 = 4;
const IMC_THROW: i32 = 7;

/// What a server with ImmersiveMC said in its `ConfigSyncPacket`; None: no ImmersiveMC there.
#[derive(Clone, Copy, Default)]
struct ImcServer {
    throw: bool,
    grab: bool,
}
static IMC_ACTIVE: AtomicBool = AtomicBool::new(false);
static IMC: Mutex<Option<ImcServer>> = Mutex::new(None);

#[inline]
fn imc() -> Option<ImcServer> {
    if !IMC_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    *IMC.lock().unwrap_or_else(|e| e.into_inner())
}

/// Joining or respawning on a server: until it says so, it has no ImmersiveMC.
#[allow(dead_code)]
pub(crate) fn vr_imc_reset() {
    if IMC_ACTIVE.swap(false, Ordering::AcqRel) {
        *IMC.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// `RegistryFriendlyByteBuf.writeUtf`: a varint length, then UTF-8.
fn put_utf(b: &mut Vec<u8>, s: &str) {
    let mut n = s.len() as u32;
    loop {
        let byte = (n & 0x7F) as u8;
        n >>= 7;
        b.push(if n == 0 { byte } else { byte | 0x80 });
        if n == 0 {
            break;
        }
    }
    b.extend_from_slice(s.as_bytes());
}

/// `ConfigSyncPacket.decode` of the server's config: (fieldsHash, its JSON).
fn read_config(data: &[u8]) -> Option<(i32, String)> {
    let hash = i32::from_be_bytes(data.get(1..5)?.try_into().ok()?);
    let (mut len, mut shift, mut i) = (0usize, 0, 5);
    loop {
        let b = *data.get(i)?;
        len |= ((b & 0x7F) as usize) << shift;
        i += 1;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            return None;
        }
    }
    let json = std::str::from_utf8(data.get(i..i + len)?).ok()?;
    Some((hash, json.to_owned()))
}

/// The client's answer (`ConfigSyncPacket` C2S): a client config with the server's own field
/// hash and values (the client-only fields keep their defaults), and no handler ids.
fn config_reply(hash: i32, json: &str) -> Vec<u8> {
    let mut b = IMC_CONFIG.to_be_bytes().to_vec();
    b.push(1);
    b.extend_from_slice(&hash.to_be_bytes());
    put_utf(&mut b, json);
    b.extend_from_slice(&0i32.to_be_bytes());
    b
}

/// Items `ThrowTicker` throws with a swing.
fn throwable(item: &str) -> bool {
    matches!(
        item.trim_start_matches("minecraft:"),
        // `Util.isThrowableItem`; `EggItem` is the three eggs.
        "experience_bottle"
            | "egg"
            | "blue_egg"
            | "brown_egg"
            | "ender_pearl"
            | "splash_potion"
            | "lingering_potion"
            | "snowball"
            | "trident"
            | "fishing_rod"
    )
}

/// Plain text in lines of about `width` characters, at spaces and new lines.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for w in para.split(' ') {
            if line.len() + w.len() > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(w);
        }
        lines.push(line);
    }
    lines
}

/// The slab test: where along `d` (unit) from `o` the ray enters `b`, within `len`.
fn ray_box(o: [f64; 3], d: [f64; 3], len: f64, b: &Box3) -> Option<f64> {
    let (mut t0, mut t1) = (0.0f64, len);
    for i in 0..3 {
        if d[i].abs() < 1e-9 {
            if o[i] < b[0][i] || o[i] > b[1][i] {
                return None;
            }
            continue;
        }
        let (a, c) = ((b[0][i] - o[i]) / d[i], (b[1][i] - o[i]) / d[i]);
        t0 = t0.max(a.min(c));
        t1 = t1.min(a.max(c));
    }
    (t0 <= t1).then_some(t0)
}

#[derive(Clone, Copy)]
struct Open {
    pos: [i32; 3],
    kind: Container,
    /// `ChestInfo.rowNum`: which nine of a chest's slots are on top.
    page: usize,
    /// Ticks since the use: a server's menu takes a moment to come.
    age: u32,
    /// The beacon's chosen powers (`BeaconScreen`'s primary and secondary).
    sel: [Option<usize>; 2],
    /// The bag's place and facing (`ImmersiveBag`: where it was opened, in front of the player).
    anchor: [f64; 3],
    fwd: [f64; 3],
}

impl Open {
    fn new(pos: [i32; 3], kind: Container) -> Self {
        Open {
            pos,
            kind,
            page: 0,
            age: 0,
            sel: [None; 2],
            anchor: [0.0; 3],
            fwd: [0.0; 3],
        }
    }
}

/// The container immersives (`ImmersiveChest`, `ImmersiveBarrel`, `ImmersiveShulker`,
/// `ImmersiveHopper`, `ImmersiveFurnace`, `ImmersiveCrafting`, `ImmersiveBrewing` in
/// `client/immersive/Immersives.java` and their `common/immersive/handler` handlers).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Container {
    /// Chests, ender chests, barrels, shulker boxes, hoppers.
    Chest,
    Furnace,
    Crafting,
    Brewing,
    /// `Immersives.immersiveAnvil`: two inputs and the result along the anvil.
    Anvil,
    /// `immersiveSmithingTable`: template, base, addition, the result above.
    Smithing,
    /// `immersiveGrindstone`: two inputs, the result above.
    Grindstone,
    /// `immersiveETable`: the item and lapis, the three enchantments floating above.
    Enchanting,
    /// `ImmersiveBeacon`: the payment on top, the powers around it, then confirm.
    Beacon,
    /// `ImmersiveLectern`: the open book's page above the lectern, turned by hand.
    Lectern,
    /// `ImmersiveBag`: the player's own inventory and 2x2 crafting, opened behind the back.
    Bag,
}

/// The container immersive of a block, if its switch is on.
pub(super) fn vr_container_kind(name: &str) -> Option<Container> {
    let n = name.trim_start_matches("minecraft:");
    let (kind, im) = match n {
        "chest" | "trapped_chest" | "ender_chest" => (Container::Chest, Im::Chest),
        "barrel" => (Container::Chest, Im::Barrel),
        "hopper" => (Container::Chest, Im::Hopper),
        _ if n.ends_with("shulker_box") => (Container::Chest, Im::Shulker),
        "furnace" | "smoker" | "blast_furnace" => (Container::Furnace, Im::Furnace),
        "crafting_table" => (Container::Crafting, Im::Crafting),
        "brewing_stand" => (Container::Brewing, Im::Brewing),
        "anvil" | "chipped_anvil" | "damaged_anvil" => (Container::Anvil, Im::Anvil),
        "smithing_table" => (Container::Smithing, Im::SmithingTable),
        "grindstone" => (Container::Grindstone, Im::Grindstone),
        "enchanting_table" => (Container::Enchanting, Im::EnchantingTable),
        "beacon" => (Container::Beacon, Im::Beacon),
        "lectern" => (Container::Lectern, Im::Lectern),
        _ => return None,
    };
    im_on(im).then_some(kind)
}

/// Fast atomic idle guard for `OPEN`: zero mutex locks per frame when no immersive is open.
pub(crate) static OPEN_ACTIVE: AtomicBool = AtomicBool::new(false);

/// The container a hand (or, without VR, the mouse) opened, its screen hidden
/// (`AbstractBlockBasedImmersive`'s tracked info).
static OPEN: Mutex<Option<Open>> = Mutex::new(None);

#[inline]
fn open_now() -> Option<Open> {
    if !OPEN_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    *OPEN.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn set_open(o: Option<Open>) {
    if o.is_none() && !OPEN_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = o;
    OPEN_ACTIVE.store(o.is_some(), Ordering::Release);
}

#[inline]
fn take_open() -> Option<Open> {
    if !OPEN_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    let taken = OPEN.lock().unwrap_or_else(|e| e.into_inner()).take();
    OPEN_ACTIVE.store(false, Ordering::Release);
    taken
}

/// A server's lectern menu a hand opened: its block, pages (plain) and page; its screen stays shut.
static HIDDEN_LECTERN_ACTIVE: AtomicBool = AtomicBool::new(false);
static HIDDEN_LECTERN: Mutex<Option<((i32, i32, i32), Vec<horizon_client::text::Text>, usize)>> =
    Mutex::new(None);

fn hidden_lectern()
-> std::sync::MutexGuard<'static, Option<((i32, i32, i32), Vec<horizon_client::text::Text>, usize)>>
{
    HIDDEN_LECTERN.lock().unwrap_or_else(|e| e.into_inner())
}

/// `remote_open_lectern`'s first word: true takes the menu without its screen.
#[allow(dead_code)]
pub(crate) fn vr_lectern_hide(key: (i32, i32, i32)) -> bool {
    if !vr_hide_menu() {
        return false;
    }
    *hidden_lectern() = Some((key, Vec::new(), 0));
    HIDDEN_LECTERN_ACTIVE.store(true, Ordering::Release);
    true
}

#[allow(dead_code)]
pub(crate) fn vr_lectern_pages(pages: Vec<horizon_client::text::Text>) -> bool {
    if !HIDDEN_LECTERN_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let mut h = hidden_lectern();
    let Some(h) = h.as_mut() else {
        return false;
    };
    h.1 = pages;
    h.2 = h.2.min(h.1.len().saturating_sub(1));
    true
}

#[allow(dead_code)]
pub(crate) fn vr_lectern_page(value: i32) -> bool {
    if !HIDDEN_LECTERN_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let mut h = hidden_lectern();
    let Some(h) = h.as_mut() else {
        return false;
    };
    h.2 = (value.max(0) as usize).min(h.1.len().saturating_sub(1));
    true
}

pub(crate) fn vr_lectern_closed() -> bool {
    if !HIDDEN_LECTERN_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let had = hidden_lectern().take().is_some();
    HIDDEN_LECTERN_ACTIVE.store(false, Ordering::Release);
    had
}

/// The lectern's page turn under way: when it started and whether to the next pages.
static TURN_ACTIVE: AtomicBool = AtomicBool::new(false);
static TURN: Mutex<Option<(std::time::Instant, bool)>> = Mutex::new(None);

/// `CommonBookData.pageTurnerHandIndex`, the way (`RIGHT_TO_LEFT` is to the next pages) and
/// how far the hand has taken the page, 0..1.
static HAND_TURN_ACTIVE: AtomicBool = AtomicBool::new(false);
static HAND_TURN: Mutex<Option<(usize, bool, f32)>> = Mutex::new(None);

/// `CommonBookData`'s sizes (`scaleSize` 1).
const PAGE_W: f64 = 0.3;
const PAGE_HALF_H: f64 = 0.25;
const TEXT_UP: f64 = 0.1875 / 2.0;
const TEXT_PX: f64 = 0.0025;

/// The turn's progress 0..1 (0.05 a tick, `CommonBookData.tick`) and its way, while it runs.
fn lectern_turn() -> Option<(f32, bool)> {
    if TURN_ACTIVE.load(Ordering::Acquire) {
        let mut t = TURN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, next)) = *t {
            let p = at.elapsed().as_secs_f32();
            if p >= 1.0 {
                *t = None;
                TURN_ACTIVE.store(false, Ordering::Release);
                return None;
            }
            return Some((p, next));
        }
        TURN_ACTIVE.store(false, Ordering::Release);
    }
    if HAND_TURN_ACTIVE.load(Ordering::Acquire) {
        return HAND_TURN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|(_, next, p)| (p, next));
    }
    None
}

/// `LecternData.getLecternPosRot` and `CommonBookData`'s left / right / away vectors.
struct BookFrame {
    pos: [f64; 3],
    yaw: f32,
    pitch: f32,
    left: [f64; 3],
    right: [f64; 3],
    away: [f64; 3],
    up: [f64; 3],
}

/// A character's width in font pixels as `Font.width` counts it (bold one more).
fn glyph_width(
    font: &horizon_client::font::Font,
    c: char,
    style: &horizon_client::text::Style,
) -> f32 {
    let g = font.glyph_styled(c, style);
    g.advance + if style.is_bold() { g.offset } else { 0.0 }
}

/// `Font.split(text, width)`: lines of styled runs, broken at the last space that fits (or
/// mid-word when none does) and at line breaks.
fn split_styled(
    font: &horizon_client::font::Font,
    text: &horizon_client::text::Text,
    width: f32,
) -> Vec<Vec<(String, horizon_client::text::Style)>> {
    let chars: Vec<(char, horizon_client::text::Style)> = text
        .clone()
        .into_spans()
        .into_iter()
        .flat_map(|s| {
            s.text
                .chars()
                .map(|c| (c, s.style.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    let mut lines: Vec<Vec<(char, horizon_client::text::Style)>> = vec![Vec::new()];
    let mut w = 0.0;
    for (c, st) in chars {
        if c == '\n' {
            lines.push(Vec::new());
            w = 0.0;
            continue;
        }
        let cw = glyph_width(font, c, &st);
        if w + cw > width && !lines.last().is_some_and(|l| l.is_empty()) {
            let cur = lines.last_mut().expect("a line");
            // Break after the last space, carrying the word over.
            let carry = match cur.iter().rposition(|(ch, _)| *ch == ' ') {
                Some(sp) if c != ' ' => cur.split_off(sp + 1),
                _ => Vec::new(),
            };
            w = carry.iter().map(|(ch, s)| glyph_width(font, *ch, s)).sum();
            lines.push(carry);
            if c == ' ' {
                continue;
            }
        }
        w += cw;
        lines.last_mut().expect("a line").push((c, st));
    }
    // Consecutive characters of one style as one run.
    lines
        .into_iter()
        .map(|l| {
            let mut runs: Vec<(String, horizon_client::text::Style)> = Vec::new();
            for (c, st) in l {
                match runs.last_mut() {
                    Some((t, s)) if *s == st => t.push(c),
                    _ => runs.push((c.to_string(), st)),
                }
            }
            runs
        })
        .collect()
}

/// Blocks a hand opens by their lid: chests (`ImmersiveChest`) and barrels.
fn lid_block(name: &str) -> bool {
    match name.trim_start_matches("minecraft:") {
        // `rightClickChestInteractions`: chests open on a use instead.
        "chest" | "trapped_chest" | "ender_chest" => !im_settings().right_click_chest,
        "barrel" => true,
        _ => false,
    }
}

/// The hands' places last tick and each hand's grinding run (`GrindHand`: ticks in a row).
static LAST_HANDS: Mutex<Option<[[f64; 3]; 2]>> = Mutex::new(None);
static GRIND: Mutex<[(u32, u32); 2]> = Mutex::new([(0, 0); 2]);

/// `HeldImageImmersive` for the beacon: the hand holding a power's picture and which.
static BEACON_HELD_ACTIVE: AtomicBool = AtomicBool::new(false);
static BEACON_HELD: Mutex<Option<(usize, usize)>> = Mutex::new(None);

fn set_beacon_held(val: Option<(usize, usize)>) {
    if val.is_none() && !BEACON_HELD_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    *BEACON_HELD.lock().unwrap_or_else(|e| e.into_inner()) = val;
    BEACON_HELD_ACTIVE.store(val.is_some(), Ordering::Release);
}

fn beacon_held() -> Option<(usize, usize)> {
    if !BEACON_HELD_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    *BEACON_HELD.lock().unwrap_or_else(|e| e.into_inner())
}

/// `ImmersiveBeacon.useGrabBeacon`: in VR with `useGrabBeaconInVR`.
fn grab_beacon() -> bool {
    im_settings().grab_beacon && headset::active()
}

/// The chest lid a hand holds: the hand, the chest and the lid's openness.
static LID_HOLD_ACTIVE: AtomicBool = AtomicBool::new(false);
static LID_HOLD: Mutex<Option<(usize, [i32; 3], f32)>> = Mutex::new(None);

/// A ground item's hand, waiting for the grindstone's result (a server's comes a tick later).
static GRIND_TAKE_ACTIVE: AtomicBool = AtomicBool::new(false);
static GRIND_TAKE: Mutex<Option<(usize, std::time::Instant)>> = Mutex::new(None);

/// `ImmersiveBag`'s frame on the bag hand: where the model sits, its top centre, and the
/// hand's look, down and right (scaled 0.25, mirrored for a right-hand bag).
struct BagFrame {
    render: [f64; 3],
    top: [f64; 3],
    look: [f64; 3],
    down: [f64; 3],
    right: [f64; 3],
}

impl BagFrame {
    /// Right-handed orthonormal basis `[right, up, back]` aligned to the bag mesh.
    fn basis(&self) -> [[f64; 3]; 3] {
        let norm = |v: [f64; 3]| {
            let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-9);
            v.map(|x| x / l)
        };
        let ax = norm(self.right);
        let ay = norm(self.down.map(|x| -x));
        let az = [
            ax[1] * ay[2] - ax[2] * ay[1],
            ax[2] * ay[0] - ax[0] * ay[2],
            ax[0] * ay[1] - ax[1] * ay[0],
        ];
        [ax, ay, norm(az)]
    }
}

fn lectern_frame(pos: [i32; 3], facing: [f64; 3]) -> BookFrame {
    let at = add(
        [pos[0] as f64 + 0.5, pos[1] as f64 + 1.0, pos[2] as f64 + 0.5],
        facing,
        0.1,
    );
    // `lecternDir.getOpposite().toYRot()`.
    let yaw = facing[0].atan2(-facing[2]) as f32;
    let pitch = std::f32::consts::FRAC_PI_8;
    let rot = glam::Mat3::from_rotation_y(-yaw) * glam::Mat3::from_rotation_x(-pitch);
    let v = |x: glam::Vec3| [f64::from(x.x), f64::from(x.y), f64::from(x.z)];
    let side = |deg: f32| v(rot * glam::Mat3::from_rotation_y(-deg.to_radians()) * glam::Vec3::Z);
    // `getDir` of `getLookAngle(-pi/8, -yaw)`.
    let up = [
        f64::from((-yaw).sin() * pitch.cos()),
        f64::from(pitch.sin()),
        f64::from((-yaw).cos() * pitch.cos()),
    ];
    BookFrame {
        pos: at,
        yaw,
        pitch,
        left: side(270.0),
        right: side(90.0),
        away: v(rot * glam::Vec3::Y),
        up,
    }
}

/// Our own use on a container (the open), which the use hook lets through.
static OWN_USE: AtomicBool = AtomicBool::new(false);

/// Next row page for a chest-like container (`None` if it has only one row and should close).
fn next_chest_page(page: usize, size: usize) -> Option<usize> {
    let pages = size.min(27).div_ceil(9);
    (pages > 1).then(|| (page + 1) % pages)
}

/// Returns `hit` when an output slot holds an item, or `0.0` when empty so it never blocks inputs.
fn output_slot_hit(occupied: bool, hit: f64) -> f64 {
    if occupied { hit } else { 0.0 }
}

/// Emits the crafting `Clear` pseudo-slot (`750`) only when at least one grid input is occupied.
fn should_emit_crafting_clear(any_input_occupied: bool) -> bool {
    any_input_occupied
}

/// Bitmask entry for crafting input slots that support click-and-hold drag placement.
fn crafting_drag_bit(kind: Container, slot: usize) -> Option<u16> {
    let ok = matches!(
        (kind, slot),
        (Container::Crafting, 100..=108) | (Container::Bag, 100..=103)
    );
    ok.then_some(1u16 << (slot - 100))
}

/// Resolves the `(menu_slot, swap_button)` for hand `c` (0 main, 1 offhand).
/// In two-handed VR, the offhand uses its selected hotbar slot instead of vanilla slot 40.
fn resolve_hand_slot(
    c: usize,
    selected: usize,
    two_handed: bool,
    offhand_slot: Option<usize>,
) -> (usize, i32) {
    if c == 0 {
        (selected, selected as i32)
    } else if two_handed && let Some(s) = offhand_slot {
        (s, s as i32)
    } else {
        (504, 40)
    }
}

/// Returns the paired block position of a double chest half, matching `vr_container_layout`.
fn double_chest_peer_pos(pos: [i32; 3], facing: &str, chest_type: &str) -> Option<[i32; 3]> {
    let bf = dir(facing);
    let d = match chest_type {
        "left" => cw_v(bf),
        "right" => ccw_v(bf),
        _ => return None,
    };
    Some([pos[0] + d[0] as i32, pos[1], pos[2] + d[2] as i32])
}

/// Only the player inventory / Bag menu exposes slot 504; block container menus must use
/// `Input::Swap` with button 40 for vanilla offhand slot 504.
fn can_pickup_hand_slot(kind: Container, hand: usize) -> bool {
    hand != 504 || kind == Container::Bag
}

/// True if `name` is a block that opens a vanilla container or workstation screen.
fn is_vanilla_menu_block(name: &str) -> bool {
    let n = name.trim_start_matches("minecraft:");
    matches!(
        n,
        "chest"
            | "trapped_chest"
            | "ender_chest"
            | "barrel"
            | "hopper"
            | "furnace"
            | "smoker"
            | "blast_furnace"
            | "crafting_table"
            | "brewing_stand"
            | "anvil"
            | "chipped_anvil"
            | "damaged_anvil"
            | "smithing_table"
            | "grindstone"
            | "enchanting_table"
            | "beacon"
            | "lectern"
            | "dispenser"
            | "dropper"
            | "crafter"
            | "loom"
            | "stonecutter"
            | "cartography_table"
    ) || n.ends_with("shulker_box")
}

/// True when `hand` is inside the behind-back or over-shoulder bag reach zone relative to `head`.
fn bag_reach_zone(mode: Reach, head: [f64; 3], hmd_dir: glam::Vec3, hand: [f64; 3]) -> bool {
    if mode == Reach::None {
        return false;
    }
    let flat = [hmd_dir.x as f64, 0.0, hmd_dir.z as f64];
    let l = (flat[0] * flat[0] + flat[2] * flat[2]).sqrt();
    if l < 1e-4 {
        return false;
    }
    let (fx, fz) = (flat[0] / l, flat[2] / l);
    let rel = [hand[0] - head[0], hand[1] - head[1], hand[2] - head[2]];
    let behind = rel[0] * fx + rel[2] * fz;
    let side = (-fz * rel[0] + fx * rel[2]).abs();
    if side > 0.55 {
        return false;
    }
    // BEHIND_BACK: waist/back box; OVER_SHOULDER: shoulder & behind-above-head box.
    let at_back = behind < -0.08 && behind > -0.75 && rel[1] > -0.95 && rel[1] < 0.15;
    let shoulder = behind < -0.03 && behind > -0.75 && rel[1] > -0.20 && rel[1] < 0.45;
    match mode {
        Reach::BehindBack => at_back,
        Reach::OverShoulder => shoulder,
        Reach::Both => at_back || shoulder,
        Reach::None => false,
    }
}

/// Pure coexistence decision for `vr_bag_takes_grip` (unit-tested independently).
fn bag_grip_allowed(
    bag_enabled: bool,
    in_menu: bool,
    wrist_overlay_active: bool,
    radial_shown: bool,
    wheel_open: bool,
    captured: [horizon_hooks::vr::VrCapturedButtons; 2],
    hand: usize,
) -> bool {
    if !bag_enabled || in_menu || wrist_overlay_active || radial_shown || wheel_open {
        return false;
    }
    if captured[hand].grip
        || captured[hand].suppress_hotbar_wheel
        || captured[0].grip
        || captured[0].suppress_hotbar_wheel
    {
        return false;
    }
    true
}

/// Set just before a hand's use opens a container: its menu comes without its screen.
/// `ClientConstants.defaultCooldownTicks` (8 ticks): a use the hook took holds off the next
/// (held use repeats every 4 ticks), so one click does one thing.
static COOLDOWN_ACTIVE: AtomicBool = AtomicBool::new(false);
static COOLDOWN_UNTIL: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static HIDE_ACTIVE: AtomicBool = AtomicBool::new(false);
static HIDE_UNTIL: Mutex<Option<std::time::Instant>> = Mutex::new(None);

fn set_hide_until(until: Option<std::time::Instant>) {
    if until.is_none() && !HIDE_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    *HIDE_UNTIL.lock().unwrap_or_else(|e| e.into_inner()) = until;
    HIDE_ACTIVE.store(until.is_some(), Ordering::Release);
}

fn set_cooldown_until(until: Option<std::time::Instant>) {
    if until.is_none() && !COOLDOWN_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    *COOLDOWN_UNTIL.lock().unwrap_or_else(|e| e.into_inner()) = until;
    COOLDOWN_ACTIVE.store(until.is_some(), Ordering::Release);
}

/// `set_screen`'s question: is the container screen coming one a hand opened?
/// Fast atomic idle guard: zero mutex locks when no hidden container open is pending.
pub(crate) fn vr_hide_menu() -> bool {
    if !HIDE_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let mut g = HIDE_UNTIL.lock().unwrap_or_else(|e| e.into_inner());
    // Not taken: a server's open comes as more than one `set_screen` (seen in single player).
    let active = g.is_some_and(|t| std::time::Instant::now() < t);
    if !active {
        *g = None;
        HIDE_ACTIVE.store(false, Ordering::Release);
    }
    active
}

// `ClientConstants.itemScaleSize*`: an item's drawn size, in blocks.
const CRAFTING: f32 = 3.0 / 16.0;
const CHEST: f32 = 0.25;
const BARREL: f32 = 0.2;
const SHULKER: f32 = 0.15;
const HOPPER: f32 = 0.15;
const FURNACE: f32 = 0.5;
const BREWING: f32 = 1.0 / 3.0;
const ANVIL: f32 = 0.3333;
const GRINDSTONE: f32 = 0.25;
const ETABLE: f32 = 0.42;
const BEACON: f32 = 0.42;
const BAG: f32 = 0.2;
/// `ClientConstants.sizeScaleForHover`.
const HOVER: f32 = 1.25;

/// How a slot's item is drawn (`ImmersiveRenderHelpersImpl.renderItem`'s `facing` / `upDown`).
#[derive(Clone, Copy)]
enum Look {
    /// Lying on its face (`upDown` UP), its top toward the direction (FIXED).
    Flat([f64; 3]),
    /// Lying flat in a full 3D frame (`look` forward, `down` into the surface), e.g. the bag.
    BagFlat { look: [f64; 3], down: [f64; 3] },
    /// Face down under a block's bottom (`upDown` DOWN), its top toward the direction.
    FlatDown([f64; 3]),
    /// Standing, its front toward the direction (FIXED).
    Upright([f64; 3]),
    /// Standing and spinning (`itemSpins`).
    Spin,
    /// Turned to the viewer (`facing` null, GROUND).
    Face,
}

/// One slot of an open immersive: its game slot, hitbox centre and size, drawn size and look;
/// `input` slots show the item guide when empty.
#[derive(Clone, Copy)]
struct Slot {
    id: usize,
    at: [f64; 3],
    hit: f64,
    size: f32,
    look: Look,
    input: bool,
    /// Optional right-handed orthonormal basis `[x, y, z]` for oriented slots (the bag).
    axes: Option<[[f64; 3]; 3]>,
}

impl Slot {
    fn obb(&self, half: f64) -> Option<Obb> {
        let basis = self.axes?;
        Some(Obb {
            c: self.at,
            axes: basis.map(|a| a.map(|v| v * half)),
        })
    }
    fn contains_point(&self, p: [f64; 3]) -> bool {
        if self.hit <= 0.0 {
            return false;
        }
        match self.obb(self.hit / 2.0) {
            Some(obb) => obb.contains(p),
            None => contains(&of_size(self.at, [self.hit; 3]), p),
        }
    }
    fn ray_hit(&self, o: [f64; 3], d: [f64; 3], len: f64) -> Option<f64> {
        if self.hit <= 0.0 {
            return None;
        }
        let half = self.hit / 2.0;
        match self.axes {
            Some(basis) => {
                let rel = [o[0] - self.at[0], o[1] - self.at[1], o[2] - self.at[2]];
                let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
                let lo = [dot(rel, basis[0]), dot(rel, basis[1]), dot(rel, basis[2])];
                let ld = [dot(d, basis[0]), dot(d, basis[1]), dot(d, basis[2])];
                ray_box(lo, ld, len, &[[-half; 3], [half; 3]])
            }
            None => ray_box(o, d, len, &of_size(self.at, [self.hit; 3])),
        }
    }
}

/// `Direction.getCounterClockWise` / `getClockWise` of a horizontal unit vector.
fn ccw_v(d: [f64; 3]) -> [f64; 3] {
    [d[2], 0.0, -d[0]]
}
fn cw_v(d: [f64; 3]) -> [f64; 3] {
    [-d[2], 0.0, d[0]]
}

// ---------------------------------------------------------------------------
// Cached 3D Bag & Crafting Table ModelParts (Quest 3 mobile optimization: OnceLock)
// ---------------------------------------------------------------------------
fn convert_model_part(p: &mod_api::ModelPart) -> horizon_client::block_entity_render::ModelPart {
    horizon_client::block_entity_render::ModelPart {
        pose: [
            p.x, p.y, p.z, p.x_rot, p.y_rot, p.z_rot, p.x_scale, p.y_scale, p.z_scale,
        ],
        polygons: p
            .polygons
            .iter()
            .map(|q| q.vertices.map(|v| [v.pos[0], v.pos[1], v.pos[2], v.u, v.v]))
            .collect(),
        children: p
            .children()
            .map(|(n, c)| (n.to_owned(), convert_model_part(c)))
            .collect(),
    }
}

fn bundle_bag_model() -> &'static horizon_client::block_entity_render::ModelPart {
    static MODEL: OnceLock<horizon_client::block_entity_render::ModelPart> = OnceLock::new();
    MODEL.get_or_init(|| {
        use mod_api::{CubeListBuilder as C, LayerDefinition, MeshDefinition, PartPose};
        let mut bundle = MeshDefinition::new();
        let root = bundle.root();
        bundle.add_or_replace_child(
            root,
            "bone",
            C::create()
                .tex_offs(0, 0)
                .add_box([-7.0, -1.0, -7.0], [14.0, 1.0, 14.0])
                .tex_offs(40, 37)
                .add_box([-7.0, -11.0, -7.0], [14.0, 10.0, 1.0])
                .tex_offs(36, 15)
                .add_box([-7.0, -11.0, 6.0], [14.0, 10.0, 1.0])
                .tex_offs(36, 30)
                .add_box([-7.0, -11.0, 7.0], [14.0, 3.0, 1.0])
                .tex_offs(36, 26)
                .add_box([-7.0, -11.0, -8.0], [14.0, 3.0, 1.0])
                .tex_offs(18, 18)
                .add_box([-8.0, -11.0, -8.0], [1.0, 3.0, 16.0])
                .tex_offs(0, 15)
                .add_box([7.0, -11.0, -8.0], [1.0, 3.0, 16.0])
                .tex_offs(26, 37)
                .add_box([6.0, -11.0, -6.0], [1.0, 10.0, 12.0])
                .tex_offs(0, 34)
                .add_box([-7.0, -11.0, -6.0], [1.0, 10.0, 12.0]),
            PartPose::offset_and_rotation(0.0, 35.0, 0.0, 0.0, -1.5708, 0.0),
        );
        convert_model_part(&LayerDefinition::create(bundle, 128, 128).bake_root())
    })
}

fn bucket_bag_model(low: bool) -> &'static horizon_client::block_entity_render::ModelPart {
    static HI: OnceLock<horizon_client::block_entity_render::ModelPart> = OnceLock::new();
    static LO: OnceLock<horizon_client::block_entity_render::ModelPart> = OnceLock::new();
    let cell = if low { &LO } else { &HI };
    cell.get_or_init(|| {
        use mod_api::{CubeListBuilder as C, LayerDefinition, MeshDefinition, PartPose};
        let mut m = MeshDefinition::new();
        let root = m.root();
        let wall = m.add_or_replace_child(root, "wall", C::create(), PartPose::offset(0.0, 24.0, 0.0));
        if low {
            m.add_or_replace_child(
                wall,
                "lower",
                C::create()
                    .tex_offs(42, 13)
                    .add_box([-7.0, 0.0, -8.0], [14.0, 11.0, 1.0])
                    .tex_offs(36, 0)
                    .add_box([-7.0, 0.0, 7.0], [14.0, 11.0, 1.0])
                    .tex_offs(14, 23)
                    .add_box([-8.0, 0.0, -7.0], [1.0, 11.0, 14.0])
                    .tex_offs(0, 13)
                    .add_box([7.0, 0.0, -7.0], [1.0, 11.0, 14.0]),
                PartPose::ZERO,
            );
            m.add_or_replace_child(
                root,
                "bb_main",
                C::create()
                    .tex_offs(0, 0)
                    .add_box([-7.0, 11.0, -7.0], [14.0, 1.0, 14.0]),
                PartPose::offset(0.0, 24.0, 0.0),
            );
        } else {
            m.add_or_replace_child(
                wall,
                "lower",
                C::create()
                    .tex_offs(42, 13)
                    .add_box([-6.0, 1.0, -7.0], [12.0, 10.0, 1.0])
                    .tex_offs(36, 0)
                    .add_box([-6.0, 1.0, 6.0], [12.0, 10.0, 1.0])
                    .tex_offs(14, 23)
                    .add_box([-7.0, 1.0, -6.0], [1.0, 10.0, 12.0])
                    .tex_offs(0, 13)
                    .add_box([6.0, 1.0, -6.0], [1.0, 10.0, 12.0]),
                PartPose::ZERO,
            );
            m.add_or_replace_child(
                wall,
                "upper",
                C::create()
                    .tex_offs(3, 3)
                    .add_box([-7.0, 0.0, -7.0], [1.0, 1.0, 1.0])
                    .tex_offs(3, 1)
                    .add_box([6.0, 0.0, -7.0], [1.0, 1.0, 1.0])
                    .tex_offs(0, 2)
                    .add_box([6.0, 0.0, 6.0], [1.0, 1.0, 1.0])
                    .tex_offs(0, 0)
                    .add_box([-7.0, 0.0, 6.0], [1.0, 1.0, 1.0])
                    .tex_offs(14, 15)
                    .add_box([-6.0, 0.0, -8.0], [12.0, 1.0, 1.0])
                    .tex_offs(14, 13)
                    .add_box([-6.0, 0.0, 7.0], [12.0, 1.0, 1.0])
                    .tex_offs(28, 33)
                    .add_box([-8.0, 0.0, -6.0], [1.0, 1.0, 12.0])
                    .tex_offs(28, 13)
                    .add_box([7.0, 0.0, -6.0], [1.0, 1.0, 12.0]),
                PartPose::ZERO,
            );
            m.add_or_replace_child(
                root,
                "bb_main",
                C::create()
                    .tex_offs(0, 0)
                    .add_box([-6.0, 11.0, -6.0], [12.0, 1.0, 12.0]),
                PartPose::offset(0.0, 24.0, 0.0),
            );
        }
        convert_model_part(&LayerDefinition::create(m, 128, 128).bake_root())
    })
}

fn bag_table_model() -> &'static horizon_client::block_entity_render::ModelPart {
    static MODEL: OnceLock<horizon_client::block_entity_render::ModelPart> = OnceLock::new();
    MODEL.get_or_init(|| {
        use mod_api::{CubeListBuilder as C, LayerDefinition, MeshDefinition, PartPose};
        let mut table = MeshDefinition::new();
        let root = table.root();
        table.add_or_replace_child(
            root,
            "table",
            C::create()
                .tex_offs(0, 0)
                .add_box([-4.0, -4.0, -4.0], [8.0, 8.0, 8.0]),
            PartPose::offset(0.0, 24.0, 0.0),
        );
        convert_model_part(&LayerDefinition::create(table, 32, 32).bake_root())
    })
}

impl Game<'_> {
    // -----------------------------------------------------------------------
    // horizon-xr-ve Adapters (block state, hand items, VR poses, uses)
    // -----------------------------------------------------------------------

    fn vr_immersive_data(&self) -> Option<VrData> {
        (headset::active() && headset::room().is_some())
            .then(|| *self.pad.headset.vr.player.world())
    }

    fn vr_block_name(&self, pos: [i32; 3]) -> String {
        let state = self.world.block(pos[0], pos[1], pos[2]);
        self.res.facts().get(state).name.to_string()
    }

    fn vr_block_property(&self, pos: [i32; 3], key: &str) -> Option<String> {
        let state = self.world.block(pos[0], pos[1], pos[2]);
        self.pack
            .assets
            .registry
            .state(state)
            .and_then(|s| s.properties.get(key).cloned())
    }

    fn vr_hand_stack(&self, c: usize) -> Option<horizon_client::items::ItemStack> {
        if c == 0 {
            self.stack_in(self.selected).cloned()
        } else {
            self.stack_in(super::shield::OFFHAND_SLOT).cloned()
        }
    }

    fn vr_hotbar_wheel_open(&self, hand: usize) -> bool {
        self.pad.headset.wheels.hands[hand].is_some()
    }

    fn vr_gui_owns_hand(&self, hand: usize) -> bool {
        self.pad_in_menu()
            || self.pad.headset.wrist_overlay_active
            || self.vr_radial_shown()
            || self.visor_keyboard_hand_over(hand == 1)
    }

    /// True when `hand`'s grip belongs to the behind-back / over-shoulder 3D Bag instead of
    /// Visor's hotbar wheel. Always yields to `VisorEssentials v2` wrist inventory, menus,
    /// radial menu, and active hotbar wheels.
    #[allow(dead_code)]
    pub(super) fn vr_bag_takes_grip(&self, hand: usize) -> bool {
        if !im_active() || !im_on(Im::Bag) {
            return false;
        }
        let captured = self.pad.headset.wrist_captured;
        if !bag_grip_allowed(
            true,
            self.pad_in_menu() || headset::menu(),
            self.pad.headset.wrist_overlay_active,
            self.vr_radial_shown(),
            self.vr_hotbar_wheel_open(hand),
            captured,
            hand,
        ) {
            return false;
        }
        let im = im_settings();
        let bag_hand = usize::from(!im.swap_bag_hand);
        if hand != bag_hand || !im.bag_trigger {
            return false;
        }
        if BAG_REACH[hand].load(Ordering::Relaxed) || BAG_GRIP_HELD[hand].load(Ordering::Relaxed) {
            return true;
        }
        // Same-tick check so entering the zone and pressing grip on the exact same tick suppresses
        // `headset_hotbar_wheel` before `vr_immersive_tick` runs.
        let Some(data) = self.vr_immersive_data() else {
            return false;
        };
        bag_reach_zone(
            im.reach,
            im_hmd_pos(&data),
            im_hmd_dir(&data),
            im_ctrl_pos(&data, hand),
        )
    }

    /// `MultiPlayerGameMode.useItemOn` at a roomscale touch: uses `hand` on the block `hit`.
    fn vr_use_on(&mut self, hit: super::Hit, hand: Hand) -> horizon_client::Result<()> {
        if self.visor_two_handed() {
            self.visor.active_main = hand == Hand::Main;
        }
        let saved = self.tick_hit.get();
        self.tick_hit.set(Some(Some(hit)));
        if self.remote.is_some() {
            let forced = self.forced_hit.replace(hit);
            if self.visor_two_handed() {
                self.remote_use_block(hand);
            } else {
                self.remote_use(mod_api::InteractionAttempt::Press);
            }
            self.forced_hit = forced;
            self.tick_hit.set(saved);
            return Ok(());
        }
        // Clear any leftover swing/destroy flag during the singleplayer open call so a recent
        // swing never aborts opening a Crafting Table or station.
        let saved_destroying = self.clicks.destroying.active;
        self.clicks.destroying.active = false;
        let r = self.use_with_hand();
        self.clicks.destroying.active = saved_destroying;
        self.tick_hit.set(saved);
        r
    }

    /// `MultiPlayerGameMode.interact` on the mob `index` a hand is in (`EntityInteractionModule`).
    fn vr_interact_mob(&mut self, index: usize) -> horizon_client::Result<()> {
        let Some(m) = self.mobs.get(index) else {
            return Ok(());
        };
        let c = m.bounds().center();
        let saved = (self.tick_mob, self.tick_hit.get());
        self.tick_mob = Some(Some((index, 0.0, [c.x, c.y, c.z])));
        self.tick_hit.set(Some(None));
        let r = if self.remote.is_some() {
            self.remote_use(mod_api::InteractionAttempt::Press);
            Ok(())
        } else {
            self.use_with_hand()
        };
        self.tick_mob = saved.0;
        self.tick_hit.set(saved.1);
        r
    }

    /// The drag immersive at `pos`, if its block has one.
    fn vr_drag_at(&self, pos: [i32; 3]) -> Option<Drag> {
        let name = self.vr_block_name(pos);
        let prop = |k: &str| self.vr_block_property(pos, k).unwrap_or_default();
        let center = [pos[0] as f64 + 0.5, pos[1] as f64 + 0.5, pos[2] as f64 + 0.5];
        if name == "minecraft:lever" && im_on(Im::Lever) {
            // `ImmersiveLever.buildInfo`.
            let facing = prop("facing");
            let (base, on) = match prop("face").as_str() {
                "wall" => (dir(&facing).map(|v| -v), dir("down")),
                "ceiling" => (dir("up"), dir(&facing)),
                _ => (dir("down"), dir(&facing)),
            };
            let c = add(center, base, 0.25);
            return Some(Drag {
                kind: DragKind::Lever,
                boxes: vec![
                    of_size(add(c, on, -0.25), [0.5; 3]),
                    of_size(add(c, on, 0.25), [0.5; 3]),
                ],
                start: if prop("powered") == "true" { 1 } else { 0 },
                non_interactable: None,
            });
        }
        if name == "minecraft:repeater" && im_on(Im::Repeater) {
            // `ImmersiveRepeater.makeHitboxes`: four boxes along the torch's track.
            let forward = dir(&prop("facing")).map(|v| -v);
            let c = [center[0], pos[1] as f64 + 1.0 - 0.675, center[2]];
            let boxes = [1.0, -1.0, -3.0, -5.0]
                .map(|k| {
                    inflate(
                        of_size(add(c, forward, k / 16.0), [1.0 / 7.0; 3]),
                        0.0,
                        0.2,
                        0.0,
                    )
                })
                .to_vec();
            let delay: i8 = prop("delay").parse().unwrap_or(1);
            return Some(Drag {
                kind: DragKind::Repeater,
                boxes,
                start: delay - 1,
                non_interactable: None,
            });
        }
        if name.ends_with("_door") && name != "minecraft:iron_door" && im_on(Im::Door) {
            // `ImmersiveDoor.makeHitboxes`: from the door's shape out into the rest of its block.
            let facing = prop("facing");
            let side = match (prop("open") == "true", prop("hinge") == "right") {
                (false, _) => facing.clone(),
                (true, true) => ccw(&facing).to_string(),
                (true, false) => cw(&facing).to_string(),
            };
            let shape = side_slab(pos, &side);
            let block = inflate(px(pos, [0.0; 3], [16.0; 3]), 0.0001, 0.0001, 0.0001);
            return Some(Drag {
                kind: DragKind::Door,
                boxes: vec![inflate(shape, 0.1, 0.1, 0.1), block],
                start: 0,
                non_interactable: None,
            });
        }
        // `BlockTags.WOODEN_TRAPDOORS`: not iron or copper.
        if name.ends_with("_trapdoor")
            && name != "minecraft:iron_trapdoor"
            && !name.contains("copper")
            && im_on(Im::Trapdoor)
        {
            // `ImmersiveTrapdoor.makeHitboxes`: from its shape to where it would swing to.
            let facing = prop("facing");
            let top = prop("half") == "top";
            let open = prop("open") == "true";
            let shape = match (open, top) {
                (true, _) => side_slab(pos, &facing),
                (false, true) => px(pos, [0.0, 13.0, 0.0], [16.0, 16.0, 16.0]),
                (false, false) => px(pos, [0.0; 3], [16.0, 3.0, 16.0]),
            };
            let bottom = [center[0], pos[1] as f64, center[2]];
            let end = if open {
                of_size(
                    add(
                        bottom,
                        [0.0, 1.0, 0.0],
                        if top { 13.0 / 16.0 } else { 3.0 / 16.0 },
                    ),
                    [1.0, 6.0 / 16.0, 1.0],
                )
            } else {
                let wall = dir(&facing).map(|v| -v);
                let x = if wall[0] != 0.0 { 6.0 / 16.0 } else { 1.0 };
                let z = if x == 1.0 { 6.0 / 16.0 } else { 1.0 };
                of_size(
                    add(add(bottom, wall, 5.0 / 16.0), [0.0, 1.0, 0.0], 0.5),
                    [x, 1.0, z],
                )
            };
            let e = 0.0001;
            return Some(Drag {
                kind: DragKind::Trapdoor,
                boxes: vec![
                    inflate(shape, e, e, e),
                    inflate(end, e, e, e),
                    inflate(px(pos, [0.0; 3], [16.0; 3]), 0.001, 0.001, 0.001),
                ],
                start: 0,
                non_interactable: Some(2),
            });
        }
        None
    }

    /// One tick of every immersive (ImmersiveMC's `Immersives` list, ticked by `ClientLogic`).
    /// Call from VR tick loop (Phase 2B hook).
    #[allow(dead_code)]
    pub(super) fn vr_immersive_tick(&mut self) -> horizon_client::Result<()> {
        let data = self.vr_immersive_data();
        let on = im_active()
            && self.screen == super::Screen::Playing
            && !self.spectator()
            && !headset::menu()
            && data.is_some();
        if !on {
            let had_open = OPEN_ACTIVE.load(Ordering::Acquire);
            let had_touch = TOUCH_ACTIVE[0].load(Ordering::Relaxed)
                || TOUCH_ACTIVE[1].load(Ordering::Relaxed);
            let had_bag = BAG_REACH[0].load(Ordering::Relaxed)
                || BAG_REACH[1].load(Ordering::Relaxed)
                || BAG_GRIP_HELD[0].load(Ordering::Relaxed)
                || BAG_GRIP_HELD[1].load(Ordering::Relaxed);
            if had_open
                || had_touch
                || had_bag
                || CLOSED_HOLD[0].load(Ordering::Relaxed)
                || CLOSED_HOLD[1].load(Ordering::Relaxed)
            {
                let mut s = im_state();
                s.grabbed.clear();
                s.touch = [false; 2];
                s.last_trigger = [false; 2];
                s.last_act = [false; 2];
                s.craft_drag_seen = [0; 2];
                s.craft_drag_open = None;
                s.laser_drag_seen = 0;
                s.laser_drag_open = None;
                s.closed_hold = [false; 2];
                s.bag_reach = [false; 2];
                s.last_bag_grip = [false; 2];
                s.bag_grip_held = [false; 2];
                drop(s);
                sync_frame_touch_atomics([false; 2]);
                sync_touch_atomics([false; 2]);
                sync_bag_atomics([false; 2], [false; 2]);
                CLOSED_HOLD[0].store(false, Ordering::Relaxed);
                CLOSED_HOLD[1].store(false, Ordering::Relaxed);
                LASER_DRAG_ACTIVE.store(false, Ordering::Relaxed);
            }
            if let Some(o) = take_open() {
                if self.screen != super::Screen::Inventory {
                    self.vr_close_open_immersive(o);
                } else {
                    set_hide_until(None);
                }
            }
            horizon_client::block_entity_anim::set_vr_held_lid(None);
            horizon_client::block_entity_render::set_vr_hidden_lectern(None);
            return Ok(());
        }
        let data = data.expect("checked above");
        self.vr_drag_tick(data)?;
        self.vr_container_tick(data)?;
        self.vr_hand_items_tick(data)
    }

    /// ImmersiveMC's hand tickers and item immersives: `ThrowTicker` (hold the trigger, swing,
    /// let go), `FishingReelTicker` (flick the rod up to reel in), `RangedGrabTickerClient`
    /// (point at a dropped item, hold the trigger and flick up: it comes to the hand) and
    /// `WrittenBookImmersive` (a held book's page above it; the other hand's trigger at its
    /// left or right turns it).
    fn vr_hand_items_tick(&mut self, data: VrData) -> horizon_client::Result<()> {
        // A server with ImmersiveMC runs these itself from the hand poses Vivecraft's channel sends.
        if !(self.remote.is_some() && imc().is_some()) {
            self.vr_world_hand_tick(&data)?;
        }
        let hands = [im_ctrl_pos(&data, 0), im_ctrl_pos(&data, 1)];
        let buttons = headset::hand_buttons();
        let captured = headset::captured_buttons();
        let radial_triggers = self.vr_radial_triggers();
        let now = [0, 1].map(|c| !captured[c].trigger && !radial_triggers[c] && buttons[c].trigger > 0.5);
        let (net2, vel, mut hold, mut reel, pressed) = {
            let mut s = im_state();
            let last = s.last_hand.replace(hands).unwrap_or(hands);
            let two = s.hand_2ago.replace(last).unwrap_or(last);
            let vel = [0, 1].map(|c| {
                [
                    hands[c][0] - last[c][0],
                    hands[c][1] - last[c][1],
                    hands[c][2] - last[c][2],
                ]
            });
            s.reel_cooldown = s.reel_cooldown.saturating_sub(1);
            let net = [0, 1].map(|c| {
                [
                    hands[c][0] - two[c][0],
                    hands[c][1] - two[c][1],
                    hands[c][2] - two[c][2],
                ]
            });
            (net, vel, s.throw_hold, s.reel_cooldown, s.prev_trigger)
        };
        let speed2 = |v: [f64; 3]| v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
        let main = self.held().map(|s| s.item.to_string()).unwrap_or_default();
        let mut take_main = false;
        // `FishingReelTicker`: 0.175 a tick squared, upward.
        if im_on(Im::Throw)
            && self.main_hand_rod()
            && self.hook.is_some()
            && reel == 0
            && vel[0][1] > 0.0
            && speed2(vel[0]) >= 0.175
        {
            self.vr_use_in_air()?;
            reel = 10;
            rumble(0, 250);
        }
        // `ThrowTicker`: the use waits for the swing; the throw is the hand's net movement over
        // two ticks, and a trident goes where the hand points.
        if throwable(&main) && im_on(Im::Throw) && !self.vr_gui_owns_hand(0) {
            if now[0] {
                hold += 1;
                take_main = true;
            } else {
                let net = net2[0];
                let l = speed2(net).sqrt();
                let aim = im_ctrl_dir(&data, 0);
                let dir = if main.ends_with("trident") {
                    [aim.x as f64, aim.y as f64, aim.z as f64]
                } else {
                    net.map(|v| v / l)
                };
                if hold > 4 && l > 0.0 && self.remote.is_some() && imc().is_some_and(|s| s.throw) {
                    // `ThrowPacket`: the server throws.
                    let mut b = IMC_THROW.to_be_bytes().to_vec();
                    for v in net.into_iter().chain(dir) {
                        b.extend_from_slice(&v.to_be_bytes());
                    }
                    self.vr_imc_send(b);
                    rumble(0, 250);
                } else if hold > 4 && l > 0.0 {
                    let before = self
                        .creatures
                        .projectiles
                        .iter()
                        .map(|q| q.id)
                        .max()
                        .unwrap_or(0);
                    self.vr_use_in_air()?;
                    self.vr_throw_speed(before, net, dir);
                    rumble(0, 250);
                }
                hold = 0;
            }
        } else {
            hold = 0;
        }
        // `RangedGrabTickerClient`: in this process's world only (a server's items need
        // ImmersiveMC's GrabItemPacket).
        let mut grab = None;
        let server_grab = self.remote.is_some() && imc().is_some_and(|s| s.grab);
        let settings = im_settings();
        // `rangedGrabRange`: blocks, or -1 for the reach.
        let range = match settings.ranged_grab_range {
            -1 => 4.5,
            r => f64::from(r),
        };
        // `ImmersiveMC.RANGED_GRAB_KEY`: grabs at once, no flick.
        let key = horizon_client::keybinds::key_code(&settings.grab_key)
            .is_some_and(|k| self.physical_keys.contains(&k));
        if im_on(Im::RangedGrab)
            && !self.vr_gui_owns_hand(0)
            && (self.remote.is_none() || server_grab)
        {
            let o = hands[0];
            let d = im_ctrl_dir(&data, 0);
            let d = [d.x as f64, d.y as f64, d.z as f64];
            let r = 0.125 + 1.0 / 3.0;
            grab = self
                .dropped
                .iter()
                .filter_map(|it| {
                    let q = it.position;
                    let b = [
                        [q.x - r, q.y - r + 0.125, q.z - r],
                        [q.x + r, q.y + r + 0.125, q.z + r],
                    ];
                    ray_box(o, d, range, &b).map(|t| (t, it.id))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|x| x.1);
            if let Some(id) = grab
                && (key || now[0] && vel[0][1] > 0.1)
                && server_grab
            {
                // `GrabItemPacket`: the server pulls it to the hand.
                let mut b = IMC_GRAB.to_be_bytes().to_vec();
                b.extend_from_slice(&(id as i32).to_be_bytes());
                self.vr_imc_send(b);
                rumble(0, 250);
                grab = None;
            } else if let Some(id) = grab
                && (key || now[0] && vel[0][1] > 0.1)
                && let Some(it) = self.dropped.iter_mut().find(|it| it.id == id)
            {
                let h = hands[0];
                it.position = horizon_core::geometry::Vec3::new(h[0], h[1] - 0.2, h[2]);
                it.previous = it.position;
                it.velocity = horizon_core::geometry::Vec3::ZERO;
                rumble(0, 250);
                grab = None;
            }
        }
        // `WrittenBookImmersive`: pages turn with the other hand's trigger.
        let book_hand = (0..2)
            .find(|&c| self.vr_book_in(c).is_some())
            .filter(|_| im_on(Im::WrittenBook));
        let mut turn = 0i32;
        if let Some(bh) = book_hand {
            let other = 1 - bh;
            let (anchor, right) = self.vr_book_frame(&data, bh);
            for (k, side) in [(-1, -0.2), (1, 0.2)] {
                let p = add(anchor, right, side);
                if contains(&of_size(p, [0.2; 3]), hands[other]) {
                    take_main |= other == 0;
                    if now[other] && !pressed[other] {
                        turn = k;
                    }
                }
            }
        }
        // `RangedGrabTickerClient`: a dust particle over the item pointed at, in the
        // ranged grab colour, its alpha the dust's scale.
        if let Some(it) = grab.and_then(|id| self.dropped.iter().find(|it| it.id == id)) {
            let c = settings
                .guide_colors(self.started.elapsed().as_millis() as u64)
                .2;
            let rgb = [16, 8, 0].map(|sh| (c >> sh & 0xFF) as f32 / 255.0);
            let dust = horizon_client::particles::ParticleOptions::dust(
                rgb,
                (c >> 24) as f32 / 255.0,
            );
            let p = [it.position.x, it.position.y + 0.2, it.position.z];
            self.add_particle(&dust, p, [0.01, 0.01, 0.01]);
        }
        {
            let mut s = im_state();
            s.throw_hold = hold;
            s.reel_cooldown = reel;
            s.grab = grab;
            s.touch[0] |= take_main;
            let touch = s.touch;
            if book_hand.is_none() {
                s.book_page = 0;
            } else if turn != 0 {
                s.book_page = (s.book_page as i32 + turn).max(0) as usize;
            }
            let page = s.book_page;
            drop(s);
            sync_touch_atomics(touch);
            BOOK_PAGE_ATOMIC.store(page, Ordering::Relaxed);
        }
        Ok(())
    }

    /// A payload on ImmersiveMC's channel. Only the config handshake comes to a client that
    /// isn't tracking anything (`ServerSubscriber.onPlayerJoin`); it's answered as
    /// `ConfigSyncPacket.handle` does.
    #[allow(dead_code)]
    pub(crate) fn vr_imc_receive(&mut self, data: &[u8]) {
        let Some(id) = data
            .get(..4)
            .map(|b| i32::from_be_bytes(b.try_into().unwrap_or_default()))
        else {
            return;
        };
        if id != IMC_CONFIG {
            return;
        }
        let Some((hash, json)) = read_config(&data[4..]) else {
            return;
        };
        let v: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
        let on = |k: &str| v.get(k).and_then(serde_json::Value::as_bool).unwrap_or(false);
        *IMC.lock().unwrap_or_else(|e| e.into_inner()) = Some(ImcServer {
            throw: on("useThrowingImmersive"),
            grab: on("useRangedGrabImmersive"),
        });
        IMC_ACTIVE.store(true, Ordering::Release);
        log::info!("Horizon VR: the server has ImmersiveMC");
        self.vr_imc_send(config_reply(hash, &json));
    }

    fn vr_imc_send(&self, data: Vec<u8>) {
        use horizon_protocol::packets::{configuration::CustomPayload, play::Serverbound as S};
        self.send(S::CustomPayload(CustomPayload {
            channel: IMC_CHANNEL.into(),
            data,
        }));
    }

    /// `ThrowRedirect.shootFromRotation` in this process's world: the projectile vanilla just
    /// shot goes along `dir` at its own speed times `getVelocityMod` (with
    /// `allowThrowingBeyondVanillaMaxRange`, on by default), no inaccuracy, plus the
    /// player's movement (not its fall when on the ground).
    fn vr_throw_speed(&mut self, before: u32, net: [f64; 3], dir: [f64; 3]) {
        if self.remote.is_some() {
            return;
        }
        let v = (net[0] * net[0] + net[1] * net[1] + net[2] * net[2]).sqrt();
        let m = (v.min(0.175) * std::f64::consts::FRAC_PI_2 / 0.175).sin()
            + ((v - 0.175) / 4.0).min(0.05);
        let Some((pv, ground)) = self
            .player
            .as_ref()
            .map(|p| (p.velocity, p.ground.on_ground))
        else {
            return;
        };
        let add = horizon_core::geometry::Vec3::new(pv.x, if ground { 0.0 } else { pv.y }, pv.z);
        self.creatures.projectiles.for_each_mut(|q| {
            if q.id > before && q.owner == Some(horizon_client::mobs::Who::Player) {
                // Vanilla's `shoot` speed, without the movement it added.
                let o = [
                    q.velocity.x - add.x,
                    q.velocity.y - add.y,
                    q.velocity.z - add.z,
                ];
                let speed = (o[0] * o[0] + o[1] * o[1] + o[2] * o[2]).sqrt() * m;
                q.velocity = horizon_core::geometry::Vec3::new(
                    dir[0] * speed + add.x,
                    dir[1] * speed + add.y,
                    dir[2] * speed + add.z,
                );
            }
        });
    }

    /// ImmersiveMC's server hand tickers, done here with vanilla uses so they work on any server:
    /// `ArmorTicker`, `ButtonPushTicker`, `CauldronTicker`, `BottleAndBucketTicker`,
    /// `VaultTicker`, `FeedAnimalsTicker`, `CampfireTicker`, and `PetTicker`.
    fn vr_world_hand_tick(&mut self, data: &VrData) -> horizon_client::Result<()> {
        if bypassed(self) {
            return Ok(());
        }
        let (last, mut cook, ticks, before, mut pet_cool) = {
            let mut s = im_state();
            s.ticks = s.ticks.wrapping_add(1);
            s.pet_cool = s.pet_cool.map(|t| t.saturating_sub(1));
            (s.world_touch, s.cook, s.ticks, s.last_hand, s.pet_cool)
        };
        let Some(feet) = self
            .player
            .as_ref()
            .map(|p| [p.position.x, p.position.y, p.position.z])
        else {
            return Ok(());
        };
        let eye = self.eye_position().unwrap_or(feet);
        let mut touch = [None; 2];
        for c in 0..2 {
            let h = im_ctrl_pos(data, c);
            let hand = if c == 0 { Hand::Main } else { Hand::Off };
            let stack = self.vr_hand_stack(c);
            let item = stack
                .as_ref()
                .map(|s| s.item.to_string())
                .unwrap_or_default();
            let pos = h.map(|v| v.floor() as i32);
            let name = self.vr_block_name(pos);
            let below = self.vr_block_name([pos[0], pos[1] - 1, pos[2]]);
            let d2 = |a: [f64; 3], b: [f64; 3]| (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>();
            let hit = |p: [i32; 3]| super::Hit {
                pos: p,
                face: [0, 1, 0],
                point: h,
                inside: true,
            };
            // `ArmorTicker`: the hand in the player's box at the slot's spot, the slot empty.
            if c == 0
                && im_on(Im::Armor)
                && let Some(slot) = armor_slot(&item)
                && self.armor[3 - slot].is_none()
            {
                let (at, r) = match slot {
                    0 => (eye, 0.5),
                    1 => ([feet[0], feet[1] + 1.2, feet[2]], 0.5),
                    2 => ([feet[0], feet[1] + 0.7, feet[2]], 0.375),
                    _ => (feet, 0.5),
                };
                // `shouldTickHand`: the hand in the player's box.
                let in_box = self.player.as_ref().is_some_and(|p| {
                    p.bounds()
                        .contains(horizon_core::geometry::Vec3::new(h[0], h[1], h[2]))
                });
                if in_box && d2(h, at) <= r * r {
                    touch[c] = Some((T_ARMOR, pos));
                    if last[c] != touch[c] {
                        self.vr_use_in_air()?;
                        rumble(c, 500);
                    }
                    continue;
                }
            }
            let roll = hand_roll(data, c).abs();
            let local = [
                h[0] - pos[0] as f64,
                h[1] - pos[1] as f64,
                h[2] - pos[2] as f64,
            ];
            // `CauldronTicker`: in the cauldron, or in the air just over it.
            let cauldron = if name.ends_with("cauldron") {
                Some(pos)
            } else if below.ends_with("cauldron") && (name.is_empty() || name.ends_with("air")) {
                Some([pos[0], pos[1] - 1, pos[2]])
            } else {
                None
            };
            let n = item.trim_start_matches("minecraft:");
            let filled =
                n.ends_with("_bucket") && !matches!(n, "milk_bucket") || n == "potion";
            let cauldron_use = cauldron
                .filter(|_| im_on(Im::Cauldron) && !n.is_empty())
                .filter(|&cp| {
                    let inside = cp == pos;
                    if inside && matches!(n, "glass_bottle" | "bucket") {
                        // Empty, upright, to scoop.
                        roll < std::f64::consts::FRAC_PI_2
                    } else if filled {
                        // Full, upside down (20 degrees from it), to pour.
                        roll > std::f64::consts::PI - 20f64.to_radians()
                    } else {
                        // Anything else the cauldron takes (dyed armor, banners), dipped in.
                        inside
                    }
                });
            let kind = if name.ends_with("_button")
                && im_on(Im::Button)
                && self.vr_block_property(pos, "powered").as_deref() != Some("true")
            {
                // `ButtonPushTicker`: the hand in the button's shape.
                let face = self.vr_block_property(pos, "face").unwrap_or_default();
                let facing = self.vr_block_property(pos, "facing").unwrap_or_default();
                let b = button_shape(&face, &facing);
                let inside = (0..3).all(|i| {
                    local[i] >= b[0][i] - if i == 1 { 0.01 } else { 0.0 }
                        && local[i] <= b[1][i] + if i == 1 { 0.01 } else { 0.0 }
                });
                inside.then_some((T_BUTTON, pos))
            } else if let Some(cp) = cauldron_use {
                Some((T_CAULDRON, cp))
            } else if im_on(Im::BottleBucket)
                && roll < std::f64::consts::FRAC_PI_2
                && (item == "minecraft:bucket"
                    && (name == "minecraft:water"
                        || name == "minecraft:lava"
                        || name == "minecraft:powder_snow")
                    && (name == "minecraft:powder_snow"
                        || self.vr_block_property(pos, "level").as_deref() == Some("0"))
                    || item == "minecraft:glass_bottle"
                        && name == "minecraft:water"
                        && self.vr_block_property(pos, "level").as_deref() == Some("0"))
            {
                Some((T_FLUID, pos))
            } else if name == "minecraft:vault" && im_on(Im::Vault) && item.ends_with("trial_key") {
                Some((T_VAULT, pos))
            } else {
                None
            };
            if let Some((k, p)) = kind {
                touch[c] = Some((k, p));
                if last[c] != touch[c] {
                    match k {
                        T_FLUID if c == 0 => self.vr_use_in_air()?,
                        T_FLUID => {}
                        _ => self.vr_use_on(hit(p), hand)?,
                    }
                    rumble(c, 500);
                }
                continue;
            }
            // `CampfireTicker`: a lit campfire at or under the hand, the food held there a while.
            let fire = [pos, [pos[0], pos[1] - 1, pos[2]]]
                .into_iter()
                .zip([&name, &below])
                .find(|(_, n)| n.ends_with("campfire"))
                .map(|(p, _)| p)
                .filter(|p| self.vr_block_property(*p, "lit").as_deref() == Some("true"));
            if let Some(f) = fire
                && im_on(Im::Campfire)
                && stack.is_some()
            {
                touch[c] = Some((T_CAMPFIRE, f));
                cook[c] += 1;
                if cook[c] == 20 {
                    self.vr_use_on(hit(f), hand)?;
                    rumble(c, 500);
                } else if cook[c] % 5 == 0 {
                    let smoke = horizon_client::particles::ParticleOptions::simple(
                        horizon_client::particles::ParticleType::Smoke,
                    );
                    self.add_particle(&smoke, h, [0.0, 0.02, 0.0]);
                }
                continue;
            }
            cook[c] = 0;
            // The mob the hand is in (`PetTicker`'s box grown by 0.2).
            let point = horizon_core::geometry::Vec3::new(h[0], h[1], h[2]);
            let vehicle = self.riding;
            let mob = self.mobs.iter().enumerate().find(|(_, m)| {
                !m.removed
                    && Some(m.id) != vehicle
                    && m.bounds()
                        .inflate(horizon_core::geometry::Vec3::new(0.2, 0.2, 0.2))
                        .contains(point)
            });
            let Some((k, m)) = mob else {
                continue;
            };
            let animal = horizon_client::mobs::drops::is_animal(m.species());
            let (tame, id, species, baby) = (m.extra.tame, m.id, m.species(), m.is_baby());
            let mob_at = [m.position.x, m.position.y, m.position.z];
            // `FeedAnimalsTicker`: both hands at the mouth (`getMouthHitbox`: at the eyes,
            // 2.25 widths across, half the height), within 0.5 of each other.
            let mouth = {
                let (z, c) = (m.bounds().size(), m.bounds().center());
                of_size([c.x, m.eye_y(), c.z], [z.x * 2.25, z.y * 0.5, z.x * 2.25])
            };
            let other = im_ctrl_pos(data, 1 - c);
            let fed = contains(&mouth, h) && contains(&mouth, other) && d2(h, other) < 0.5;
            if c == 0
                && animal
                && fed
                && (stack.is_some() || self.offhand.is_some())
                && im_on(Im::FeedAnimals)
            {
                touch[c] = Some((T_FEED, [id as i32, 0, 0]));
                if last[c] != touch[c] {
                    self.vr_interact_mob(k)?;
                    rumble(c, 250);
                }
                continue;
            }
            // `PetTicker`: a moving hand on a tame animal, 1 tick in 20 at random.
            // `THRESHOLD`: 0.02 a tick.
            let moved = before.is_some_and(|b| d2(h, b[c]) >= 0.02 * 0.02);
            let _ = ticks;
            // `allowPettingAnythingLiving`: any mob, not only tame ones.
            use horizon_core::random::RandomSource;
            let (roll20, hearts, roll5) = {
                let rng = self.particles.level_random();
                (
                    rng.next_int_bound(20).unwrap_or(1),
                    rng.next_int_bound(5).unwrap_or(0) + 1,
                    rng.next_int_bound(5).unwrap_or(1),
                )
            };
            let cooling = pet_cool[c] > 0;
            if (tame || im_settings().pet_any)
                && moved
                && roll20 == 0
                && !cooling
                && im_on(Im::Pet)
            {
                // `sendParticles(HEART, 1 to 5, spread 0.25 / 0.1 / 0.25)`.
                let heart = horizon_client::particles::ParticleOptions::simple(
                    horizon_client::particles::ParticleType::Heart,
                );
                for _ in 0..hearts {
                    let (dx, dy, dz) = {
                        let rng = self.particles.level_random();
                        (
                            rng.next_gaussian() * 0.25,
                            rng.next_gaussian() * 0.1,
                            rng.next_gaussian() * 0.25,
                        )
                    };
                    self.add_particle(&heart, [h[0] + dx, h[1] + dy, h[2] + dz], [0.0; 3]);
                }
                // `VanillaMobsPettingHandler.doPetEffect`: a tame pet's sound 1 in 5, then 10 ticks off.
                let sound = match species {
                    horizon_client::mobs::Species::Wolf => Some("entity.wolf.pant"),
                    horizon_client::mobs::Species::Cat => Some("entity.cat.purreow"),
                    horizon_client::mobs::Species::Horse if baby => {
                        Some("entity.baby_horse.ambient")
                    }
                    horizon_client::mobs::Species::Horse => Some("entity.horse.ambient"),
                    horizon_client::mobs::Species::Donkey => Some("entity.donkey.ambient"),
                    horizon_client::mobs::Species::Mule => Some("entity.mule.ambient"),
                    _ => None,
                };
                if tame && roll5 == 0 {
                    if let Some(snd) = sound {
                        self.audio
                            .play(&format!("minecraft:{snd}"), Some(mob_at), 1.0, 1.0);
                    }
                    pet_cool[c] = 10;
                }
                rumble(c, 250);
            }
        }
        {
            let mut s = im_state();
            s.world_touch = touch;
            s.cook = cook;
            s.pet_cool = pet_cool;
        }
        Ok(())
    }

    /// The main hand's item used in the air (no block, no mob aimed at), as the use key would.
    pub(super) fn vr_use_in_air(&mut self) -> horizon_client::Result<()> {
        let saved = (self.tick_mob, self.tick_hit.get());
        self.tick_mob = Some(None);
        self.tick_hit.set(Some(None));
        // A server's world (single player's too) takes uses only as its packets.
        let r = if self.remote.is_some() {
            // Not an immersive's use: the hook lets it through.
            OWN_USE.store(true, Ordering::Relaxed);
            self.remote_use(mod_api::InteractionAttempt::Press);
            OWN_USE.store(false, Ordering::Relaxed);
            Ok(())
        } else {
            self.use_with_hand()
        };
        self.tick_mob = saved.0;
        self.tick_hit.set(saved.1);
        r
    }

    /// The written or writable book in hand `c` (0 main, 1 off).
    fn vr_book_in(&self, c: usize) -> Option<horizon_client::items::ItemStack> {
        let s = self.vr_hand_stack(c)?;
        (s.item.ends_with("written_book") || s.item.ends_with("writable_book")).then_some(s)
    }

    /// Where a held book's page shows: above the hand, facing the head; and its right.
    fn vr_book_frame(&self, data: &VrData, c: usize) -> ([f64; 3], [f64; 3]) {
        let h = im_ctrl_pos(data, c);
        let head = im_hmd_pos(data);
        let to = [head[0] - h[0], 0.0, head[2] - h[2]];
        let l = (to[0] * to[0] + to[2] * to[2]).sqrt().max(1e-6);
        let f = [to[0] / l, 0.0, to[2] / l];
        (add(h, [0.0, 1.0, 0.0], 0.25), [f[2], 0.0, -f[0]])
    }

    /// `CommonBookData.tick`'s VR page turn: a hand at a page's edge takes it, carries it
    /// over the book (`pageTurnBoxes[2]`), and past the middle lets it fall the rest of the
    /// way; leaving the book drops it back.
    fn vr_lectern_hand_turn(&mut self, hands: [[f64; 3]; 2], open: &mut Option<Open>) {
        let Some(o) = open.as_mut().filter(|o| o.kind == Container::Lectern) else {
            if HAND_TURN_ACTIVE.swap(false, Ordering::AcqRel) {
                *HAND_TURN.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            return;
        };
        if TURN_ACTIVE.load(Ordering::Acquire) {
            return;
        }
        let Some((pages, page)) = self.vr_lectern_book(o.pos) else {
            return;
        };
        let bf = dir(self
            .vr_block_property(o.pos, "facing")
            .as_deref()
            .unwrap_or("south"));
        let f = lectern_frame(o.pos, bf);
        let mid = add(f.pos, f.away, TEXT_UP);
        let edges = [
            add(mid, f.left, PAGE_W * 1.25),
            add(mid, f.right, PAGE_W * 1.25),
        ];
        let (r, a) = (f.right, f.away);
        let spine = [
            r[1] * a[2] - r[2] * a[1],
            r[2] * a[0] - r[0] * a[2],
            r[0] * a[1] - r[1] * a[0],
        ];
        // In the book's frame: across, away from the pages, along the spine (the OBBs' axes).
        let inside = |c: [f64; 3], size: [f64; 3], h: [f64; 3]| {
            let d = [h[0] - c[0], h[1] - c[1], h[2] - c[2]];
            let dot = |v: [f64; 3]| d[0] * v[0] + d[1] * v[1] + d[2] * v[2];
            dot(r).abs() <= size[0] / 2.0
                && dot(a).abs() <= size[1] / 2.0
                && dot(spine).abs() <= size[2] / 2.0
        };
        let dist = |p: [f64; 3], h: [f64; 3]| {
            ((p[0] - h[0]).powi(2) + (p[1] - h[1]).powi(2) + (p[2] - h[2]).powi(2)).sqrt()
        };
        let held = if HAND_TURN_ACTIVE.load(Ordering::Acquire) {
            *HAND_TURN.lock().unwrap_or_else(|e| e.into_inner())
        } else {
            None
        };
        let next_state = match held {
            None => (0..2).find_map(|c| {
                if inside(edges[0], [0.2, 0.2, PAGE_HALF_H * 2.0], hands[c]) && page > 0 {
                    Some((c, false, 0.0))
                } else if inside(edges[1], [0.2, 0.2, PAGE_HALF_H * 2.0], hands[c])
                    && page + 2 < pages.len()
                {
                    Some((c, true, 0.0))
                } else {
                    None
                }
            }),
            Some((c, next, _)) => {
                let up = add(mid, f.away, PAGE_W * 0.5);
                let h = hands[c];
                if !inside(
                    up,
                    [PAGE_W * 11.0 / 3.0, PAGE_W * 2.0, PAGE_HALF_H * 2.25],
                    h,
                ) {
                    None
                } else {
                    let (dl, dr) = (dist(edges[0], h), dist(edges[1], h));
                    if next && dl < dr || !next && dr < dl {
                        // Past the middle: the page falls the rest of the way (0.05 a tick).
                        let p = if next {
                            dr / (dl + dr)
                        } else {
                            dl / (dl + dr)
                        } as f32;
                        let mut close_now = false;
                        self.vr_container_press(o, if next { 741 } else { 740 }, c, false, &mut close_now);
                        if let Some((at, _)) = TURN.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                        {
                            *at -= std::time::Duration::from_secs_f32(p.clamp(0.0, 0.99));
                        }
                        None
                    } else {
                        Some((
                            c,
                            next,
                            if next {
                                dr / (dl + dr)
                            } else {
                                dl / (dl + dr)
                            } as f32,
                        ))
                    }
                }
            }
        };
        *HAND_TURN.lock().unwrap_or_else(|e| e.into_inner()) = next_state;
        HAND_TURN_ACTIVE.store(next_state.is_some(), Ordering::Release);
    }

    fn vr_gesture_tick(
        &mut self,
        hands: [[f64; 3]; 2],
        trigger: [bool; 2],
        open: &mut Option<Open>,
    ) -> horizon_client::Result<()> {
        self.vr_lectern_hand_turn(hands, open);
        // `ImmersiveBeacon.setHitboxesAndPositions`: a weaker pyramid drops a power it can no
        // longer give (level 1 keeps the first two, level 2 the first four), and regeneration
        // below level 4.
        if let Some(o) = open.as_mut().filter(|o| o.kind == Container::Beacon) {
            let levels = self.beacon_levels();
            let kept = match levels {
                ..=0 => 0,
                1 => 2,
                2 => 4,
                _ => 5,
            };
            if o.sel[0].is_some_and(|e| e < 5 && e >= kept) {
                o.sel[0] = None;
            }
            if levels < 4 {
                o.sel[1] = None;
            }
        }
        // The ground item comes back to the hand it went from, once the result is there.
        if GRIND_TAKE_ACTIVE.load(Ordering::Acquire) {
            let take = *GRIND_TAKE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((c, at)) = take {
                let (held_slot, swap_btn) = self.vr_immersive_hand_slot(c);
                if at.elapsed().as_secs() >= 1
                    || open.is_none_or(|o| o.kind != Container::Grindstone)
                {
                    *GRIND_TAKE.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    GRIND_TAKE_ACTIVE.store(false, Ordering::Release);
                } else if self.slot_view(650).is_some() && self.slot_view(held_slot).is_none() {
                    use horizon_client::menu::Input;
                    let screen = std::mem::replace(&mut self.screen, super::Screen::Inventory);
                    self.menu_ops(&[(Some(650), swap_btn, Input::Swap)]);
                    self.screen = screen;
                    *GRIND_TAKE.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    GRIND_TAKE_ACTIVE.store(false, Ordering::Release);
                }
            }
        }
        let prev = LAST_HANDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(hands);
        let Some(prev) = prev else {
            return Ok(());
        };
        self.vr_lid_hold_tick(hands, prev, trigger, open)?;
        for c in 0..2 {
            let (h, p) = (hands[c], prev[c]);
            let d = [h[0] - p[0], h[1] - p[1], h[2] - p[2]];
            // A chest's lid: the 0.3 thick box on top when shut, the space above it when open.
            for pos in [
                h.map(|v| v.floor() as i32),
                [
                    h[0].floor() as i32,
                    h[1].floor() as i32 - 1,
                    h[2].floor() as i32,
                ],
            ] {
                let name = self.vr_block_name(pos);
                let n = name.trim_start_matches("minecraft:");
                let is_open = open.is_some_and(|o| o.pos == pos);
                // `ChestLidInteractModule.isActive`: the trigger in `openCloseHitboxes` takes the lid.
                if matches!(n, "chest" | "trapped_chest" | "ender_chest")
                    && im_on(Im::Chest)
                    && lid_block(n)
                    && self.vr_in_lid(pos, h)
                {
                    let mut held = LID_HOLD.lock().unwrap_or_else(|e| e.into_inner());
                    if trigger[c] && held.is_none() && (is_open || open.is_none()) {
                        *held = Some((c, pos, 0.0));
                        LID_HOLD_ACTIVE.store(true, Ordering::Release);
                        rumble(c, 150);
                    }
                    break;
                }
                if n == "barrel" && im_on(Im::Barrel) {
                    let facing = self.vr_block_property(pos, "facing").unwrap_or_default();
                    let f = dir(&facing);
                    let c0 = [
                        pos[0] as f64 + 0.5,
                        pos[1] as f64 + 0.5,
                        pos[2] as f64 + 0.5,
                    ];
                    // `immersiveBarrel`'s lid box: (0.25, 1/16, 0.15) on the face, 0.35 x 0.35 x 0.5.
                    let x = if f[1] == 0.0 {
                        ccw_v(f)
                    } else {
                        [-1.0, 0.0, 0.0]
                    };
                    let y = if f[1] == 0.0 {
                        [0.0, 1.0, 0.0]
                    } else {
                        [0.0, 0.0, 1.0]
                    };
                    let at = add(
                        add(add(add(c0, f, 0.5), x, 0.25), y, 1.0 / 16.0),
                        f,
                        0.15,
                    );
                    let rel = [h[0] - at[0], h[1] - at[1], h[2] - at[2]];
                    let along = d[0] * f[0] + d[1] * f[1] + d[2] * f[2];
                    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
                    if dot(rel, x).abs() < 0.175
                        && dot(rel, y).abs() < 0.175
                        && dot(rel, f).abs() < 0.25
                        && along.abs() >= 0.05
                    {
                        if is_open {
                            *open = None;
                            self.close_container();
                        } else if open.is_none() {
                            self.vr_container_act(
                                open,
                                c,
                                None,
                                Some((pos, Container::Chest)),
                                false,
                            )?;
                        }
                        rumble(c, 250);
                    }
                    break;
                }
            }
            // The grindstone: its 0.875 box over the wheel.
            if let Some(o) = open.filter(|o| o.kind == Container::Grindstone && im_settings().grind_motion) {
                let bf = dir(self
                    .vr_block_property(o.pos, "facing")
                    .as_deref()
                    .unwrap_or("south"));
                let face = self.vr_block_property(o.pos, "face").unwrap_or_default();
                let c0 = [
                    o.pos[0] as f64 + 0.5,
                    o.pos[1] as f64 + 0.5,
                    o.pos[2] as f64 + 0.5,
                ];
                let at = if face == "wall" {
                    add(add(c0, [0.0, 1.0, 0.0], -0.5), bf, 0.125)
                } else {
                    let f = [-bf[0], 0.0, -bf[2]];
                    add(
                        add(
                            add(c0, f, 0.5),
                            [0.0, 1.0, 0.0],
                            if face == "ceiling" { -0.125 } else { 0.125 },
                        ),
                        f,
                        -0.5,
                    )
                };
                let (held_slot, button) = self.vr_immersive_hand_slot(c);
                let moving = d.iter().any(|v| v.abs() >= 0.03);
                let mut g = GRIND.lock().unwrap_or_else(|e| e.into_inner());
                g[c].1 += 1;
                if contains(&of_size(at, [0.875; 3]), h)
                    && moving
                    && self.slot_view(held_slot).is_some()
                {
                    // `GrindHand.grindTick`: a run allows a tick's gap.
                    g[c] = if g[c].1 <= 2 { (g[c].0 + 1, 0) } else { (1, 0) };
                    if g[c].0 < 10 {
                        // `ELECTRIC_SPARK`s at the hand: 1 to 4, flying up and out at random.
                        use horizon_core::random::RandomSource;
                        let options = horizon_client::particles::ParticleOptions::simple(
                            horizon_client::particles::ParticleType::ElectricSpark,
                        );
                        let rng = self.particles.level_random();
                        let n = rng.next_int_bound(4).unwrap_or(0) + 1;
                        let sparks: Vec<[f64; 3]> = (0..n)
                            .map(|_| [rng.next_double() - 0.5, 0.2, rng.next_double() - 0.5])
                            .collect();
                        for v in sparks {
                            self.particles.add(&options, h, v);
                        }
                    }
                    if g[c].0 >= 10 {
                        g[c] = (0, 0);
                        drop(g);
                        // `GrindstoneHandler.swap` slot 3: the held item in, the result to the hand.
                        use horizon_client::menu::Input;
                        let screen = std::mem::replace(&mut self.screen, super::Screen::Inventory);
                        self.menu_ops(&[(Some(600), button, Input::Swap)]);
                        self.screen = screen;
                        *GRIND_TAKE.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some((c, std::time::Instant::now()));
                        GRIND_TAKE_ACTIVE.store(true, Ordering::Release);
                        rumble(c, 500);
                    }
                }
            }
        }
        Ok(())
    }

    /// `ImmersiveChest.tick`'s `openCloseHitboxes`: the lid's own box (0.9 across, 1.8 for a
    /// double chest, 0.3 thick, 1.2 long) turning with it, and when fully open the space
    /// above the chest.
    fn vr_lid_obbs(&self, pos: [i32; 3]) -> Vec<Obb> {
        let bf = dir(self
            .vr_block_property(pos, "facing")
            .as_deref()
            .unwrap_or("south"));
        let other = match self.vr_block_property(pos, "type").as_deref() {
            Some("left") => Some(cw_v(bf)),
            Some("right") => Some(ccw_v(bf)),
            _ => None,
        };
        let o = self
            .be_anims
            .chests
            .get(&pos)
            .map_or(0.0, |l| f64::from(l.openness));
        let o = 1.0 - (1.0 - o).powi(3);
        let x_rot = o * std::f64::consts::FRAC_PI_2;
        let lid = [bf[0] * x_rot.cos(), x_rot.sin(), bf[2] * x_rot.cos()];
        let back_top = [
            pos[0] as f64 + 0.5 - bf[0] * 0.5,
            pos[1] as f64 + 10.0 / 16.0,
            pos[2] as f64 + 0.5 - bf[2] * 0.5,
        ];
        let mut at = add(back_top, lid, 0.5);
        if let Some(d) = other {
            at = add(at, d, 0.5);
        }
        let normal = [-bf[0] * x_rot.sin(), x_rot.cos(), -bf[2] * x_rot.sin()];
        let wide = if other.is_some() { 1.8 } else { 0.9 };
        let mut v = vec![Obb {
            c: at,
            axes: [
                cw_v(bf).map(|x| x * wide / 2.0),
                normal.map(|x| x * 0.15),
                lid.map(|x| x * 0.6),
            ],
        }];
        // Fully open: 0.425 up and 0.65 forward of the lid, 0.35 tall, 1 deep.
        if o >= 1.0 {
            let c = add(add(at, [0.0, 1.0, 0.0], 0.425), bf, 0.65);
            let (ax, az) = if bf[0] != 0.0 {
                (1.0, wide)
            } else {
                (wide, 1.0)
            };
            v.push(Obb {
                c,
                axes: [[ax / 2.0, 0.0, 0.0], [0.0, 0.175, 0.0], [0.0, 0.0, az / 2.0]],
            });
        }
        v
    }

    fn vr_in_lid(&self, pos: [i32; 3], h: [f64; 3]) -> bool {
        self.vr_lid_obbs(pos).iter().any(|b| b.contains(h))
    }

    /// An oriented box's twelve edges as thin bars (`OBBClientUtil.renderOBB`), always on `layer: 0`.
    fn vr_outline_obb(&self, camera: [f64; 3], b: &Obb, color: u32, out: &mut Vec<super::Vertex>) {
        let Some(white) = self.gui.atlas.sprites.get("horizon/white").copied() else {
            return;
        };
        let uv = [(white.u0 + white.u1) / 2.0, (white.v0 + white.v1) / 2.0];
        let light = horizon_client::block_entity_render::vertex_light(0xFF);
        let t = 0.003;
        let corner = |s: [f64; 3]| (0..3).fold(b.c, |p, i| add(p, b.axes[i], s[i]));
        let unit = |v: [f64; 3]| {
            let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-9);
            v.map(|x| x / l * t)
        };
        for i in 0..3 {
            let (j, k) = ((i + 1) % 3, (i + 2) % 3);
            let (u, w) = (unit(b.axes[j]), unit(b.axes[k]));
            for (sj, sk) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let mut s0 = [0.0; 3];
                s0[j] = sj;
                s0[k] = sk;
                let mut s1 = s0;
                s0[i] = -1.0;
                s1[i] = 1.0;
                let (p0, p1) = (corner(s0), corner(s1));
                let q = |p: [f64; 3], a: f64, c: f64| {
                    let v = add(add(p, u, a), w, c);
                    [v[0] - camera[0], v[1] - camera[1], v[2] - camera[2]].map(|x| x as f32)
                };
                // The bar's four long sides, each drawn both ways round.
                for (a0, c0, a1, c1) in [
                    (-1.0, -1.0, 1.0, -1.0),
                    (1.0, -1.0, 1.0, 1.0),
                    (1.0, 1.0, -1.0, 1.0),
                    (-1.0, 1.0, -1.0, -1.0),
                ] {
                    let quad = [q(p0, a0, c0), q(p0, a1, c1), q(p1, a1, c1), q(p1, a0, c0)];
                    for order in [[0, 1, 2, 3], [3, 2, 1, 0]] {
                        for n in order {
                            out.push(super::Vertex {
                                normal: [0; 4],
                                pos: quad[n],
                                uv,
                                layer: 0,
                                color,
                                light,
                                glint_uv: [0.0, 0.0],
                            });
                        }
                    }
                }
            }
        }
    }

    fn vr_lid_hold_tick(
        &mut self,
        hands: [[f64; 3]; 2],
        prev: [[f64; 3]; 2],
        trigger: [bool; 2],
        open: &mut Option<Open>,
    ) -> horizon_client::Result<()> {
        if !LID_HOLD_ACTIVE.load(Ordering::Acquire) {
            horizon_client::block_entity_anim::set_vr_held_lid(None);
            return Ok(());
        }
        let held = *LID_HOLD.lock().unwrap_or_else(|e| e.into_inner());
        let Some((c, pos, openness)) = held else {
            LID_HOLD_ACTIVE.store(false, Ordering::Release);
            horizon_client::block_entity_anim::set_vr_held_lid(None);
            return Ok(());
        };
        let name = self.vr_block_name(pos);
        if !matches!(
            name.trim_start_matches("minecraft:"),
            "chest" | "trapped_chest" | "ender_chest"
        ) {
            *LID_HOLD.lock().unwrap_or_else(|e| e.into_inner()) = None;
            LID_HOLD_ACTIVE.store(false, Ordering::Release);
            horizon_client::block_entity_anim::set_vr_held_lid(None);
            return Ok(());
        }
        let bf = dir(self
            .vr_block_property(pos, "facing")
            .as_deref()
            .unwrap_or("south"));
        let other = match self.vr_block_property(pos, "type").as_deref() {
            Some("left") => Some(cw_v(bf)),
            Some("right") => Some(ccw_v(bf)),
            _ => None,
        };
        let opos = other.map_or(pos, |o| [pos[0] + o[0] as i32, pos[1], pos[2] + o[2] as i32]);
        let mut bottom = [pos[0] as f64 + 0.5, pos[1] as f64, pos[2] as f64 + 0.5];
        if let Some(o) = other {
            bottom = add(bottom, o, 0.5);
        }
        if !trigger[c] {
            let rising = hands[c][1] - prev[c][1] >= 0.03;
            *LID_HOLD.lock().unwrap_or_else(|e| e.into_inner()) = None;
            LID_HOLD_ACTIVE.store(false, Ordering::Release);
            horizon_client::block_entity_anim::set_vr_held_lid(None);
            let is_open = open.is_some_and(|o| o.pos == pos || o.pos == opos);
            // The lid goes on from where the hand left it.
            for p in [pos, opos] {
                let lid = self.be_anims.chests.entry(p).or_default();
                (lid.openness, lid.o_openness) = (openness, openness);
            }
            if rising || openness >= 0.9 {
                if !is_open && open.is_none() {
                    self.vr_container_act(open, c, None, Some((pos, Container::Chest)), false)?;
                }
            } else if is_open {
                *open = None;
                self.close_container();
            }
            rumble(c, 250);
            return Ok(());
        }
        let start = add(add(bottom, [0.0, 1.0, 0.0], 0.625), bf, 0.5);
        let end = add(add(bottom, [0.0, 1.0, 0.0], 1.125), bf, -0.5);
        let line = [end[0] - start[0], end[1] - start[1], end[2] - start[2]];
        let len = (line[0] * line[0] + line[1] * line[1] + line[2] * line[2]).sqrt();
        let u = line.map(|v| v / len);
        let h = hands[c];
        let t = (h[0] - start[0]) * u[0] + (h[1] - start[1]) * u[1] + (h[2] - start[2]) * u[2];
        let at = add(start, u, t);
        let to_end =
            ((at[0] - end[0]).powi(2) + (at[1] - end[1]).powi(2) + (at[2] - end[2]).powi(2)).sqrt();
        let openness = ((len - to_end) / len).clamp(0.0, 1.0) as f32;
        *LID_HOLD.lock().unwrap_or_else(|e| e.into_inner()) = Some((c, pos, openness));
        horizon_client::block_entity_anim::set_vr_held_lid(Some(([pos, opos], openness)));
        Ok(())
    }

    /// `WrittenBookHelpers.BookTextRenderer`: each page's text split at 114 font pixels
    /// (`Font.split`) with its styles, black unless coloured, lying on the page from its top
    /// centre at x -56, y 32 + 9 a line, 0.0025 a pixel; the pages tilted 11 degrees up from
    /// the spine (`pageTilt`).
    fn vr_lectern_text(
        &self,
        camera: [f64; 3],
        pos: [i32; 3],
        f: &BookFrame,
        light: u32,
        out: &mut Vec<super::Vertex>,
    ) {
        let Some((pages, page)) = self.vr_lectern_book(pos) else {
            return;
        };
        let g = |v: [f64; 3]| glam::Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32);
        let (right, down, away) = (g(f.right), -g(f.up), g(f.away));
        let (tc, ts) = (11f32.to_radians().cos(), 11f32.to_radians().sin());
        let font = &self.gui.atlas.font;
        let px = TEXT_PX as f32;
        for (k, left) in [(0usize, true), (1, false)] {
            let Some(text) = pages.get(page + k) else {
                continue;
            };
            let x = if left {
                right * tc - away * ts
            } else {
                right * tc + away * ts
            };
            let side = if left { f.left } else { f.right };
            let top = add(
                add(add(f.pos, side, PAGE_W / 2.0), f.away, TEXT_UP),
                f.up,
                PAGE_HALF_H,
            );
            let o = g([
                top[0] - camera[0],
                top[1] - camera[1],
                top[2] - camera[2],
            ]);
            let matrix = glam::Mat4::from_cols(
                (x * px).extend(0.0),
                (down * px).extend(0.0),
                (away * px).extend(0.0),
                o.extend(1.0),
            );
            for (n, line) in split_styled(font, text, 114.0).into_iter().enumerate() {
                let mut pen = -56.0;
                for (chunk, style) in line {
                    let run = horizon_client::block_entity_render::TextRun {
                        matrix,
                        x: pen,
                        y: 32.0 + 9.0 * n as f32,
                        text: &chunk,
                        style: &style,
                        color: 0xFF00_0000 | style.color.unwrap_or(0),
                        outline: 0,
                        light,
                        tier: 0,
                    };
                    horizon_client::block_entity_render::push_text(
                        &|c| font.glyph_styled(c, &style),
                        Some(font.white()),
                        &run,
                        out,
                    );
                    pen += chunk
                        .chars()
                        .map(|c| glyph_width(font, c, &style))
                        .sum::<f32>();
                }
            }
        }
    }

    /// `ImmersiveBeacon.render`'s `renderImage`s, turned to the player: each power's effect
    /// icon 0.05 below its box (1.25 hovered, 1.5 chosen), the chosen one again by the beacon,
    /// regeneration and ImmersiveMC's "add" for level 4, and its tick to confirm once a power is
    /// chosen and paid for.
    fn vr_beacon_images(
        &self,
        camera: [f64; 3],
        open: Open,
        slots: &[Slot],
        out: &mut Vec<super::Vertex>,
    ) {
        let pf = self.vr_player_side(open.pos);
        let right = cw_v([-pf[0], 0.0, -pf[2]]);
        let at = add(
            [
                open.pos[0] as f64 + 0.5,
                open.pos[1] as f64 + 1.5,
                open.pos[2] as f64 + 0.5,
            ],
            [0.0, 1.0, 0.0],
            0.5,
        );
        let light = horizon_client::block_entity_render::vertex_light(self.world.light(
            at[0].floor() as i32,
            at[1].floor() as i32,
            at[2].floor() as i32,
        ));
        let looked = self.vr_hand_slot(0, slots);
        let data = self.vr_immersive_data();
        let hands = data.map(|d| [im_ctrl_pos(&d, 0), im_ctrl_pos(&d, 1)]);
        let hovered = |s: &Slot| {
            looked == Some(s.id) || hands.is_some_and(|h| h.iter().any(|h| s.contains_point(*h)))
        };
        let mut image = |center: [f64; 3], size: f64, sprite: &str| {
            let Some(r) = self.gui.atlas.sprites.get(sprite).copied() else {
                return;
            };
            let half = size / 2.0;
            let corners = [
                (-1.0, -1.0, r.u0, r.v1),
                (1.0, -1.0, r.u1, r.v1),
                (1.0, 1.0, r.u1, r.v0),
                (-1.0, 1.0, r.u0, r.v0),
            ];
            let quad: [super::Vertex; 4] = std::array::from_fn(|i| {
                let (x, y, u, v) = corners[i];
                let p = add(add(center, right, x * half), [0.0, 1.0, 0.0], y * half);
                super::Vertex {
                    normal: [0; 4],
                    pos: [
                        (p[0] - camera[0]) as f32,
                        (p[1] - camera[1]) as f32,
                        (p[2] - camera[2]) as f32,
                    ],
                    uv: [u, v],
                    layer: 0,
                    color: 0xFFFF_FFFF,
                    light,
                    glint_uv: [0.0, 0.0],
                }
            });
            // Both faces, so no culling hides it.
            out.extend_from_slice(&quad);
            for v in quad.iter().rev() {
                out.push(*v);
            }
        };
        let down = |p: [f64; 3], k: f64| add(p, [0.0, 1.0, 0.0], -k);
        for s in slots {
            let size = if hovered(s) { 1.25 } else { 1.0 };
            match s.id {
                710..=714 => {
                    let e = s.id - 710;
                    let chosen = open.sel[0] == Some(e);
                    image(
                        down(s.at, 0.05),
                        0.2 * if chosen { 1.5 } else { size },
                        &format!("mob_effect/{}", super::beacon::EFFECTS[e].0),
                    );
                }
                715 => image(down(s.at, 0.05), 0.2 * size, "mob_effect/regeneration"),
                716 => image(
                    down(s.at, 0.05),
                    0.2 * size,
                    "immersivemc:immersive/beacon/add",
                ),
                717 if open.sel[0].is_some() && self.slot_view(600).is_some() && !grab_beacon() => {
                    image(
                        down(s.at, 0.1),
                        f64::from(BEACON) * size,
                        "immersivemc:immersive/beacon/confirm",
                    );
                }
                _ => {}
            }
        }
        // A picture held in a hand (grab beacon), a third of a block.
        if let (Some((c, slot)), Some(d)) = (beacon_held(), data) {
            let sprite = match slot {
                710..=714 => format!("mob_effect/{}", super::beacon::EFFECTS[slot - 710].0),
                715 => "mob_effect/regeneration".into(),
                _ => "immersivemc:immersive/beacon/add".into(),
            };
            image(im_ctrl_pos(&d, c), 1.0 / 3.0, &sprite);
        }
        // The chosen power shown by the beacon (`effectSelectedDisplayPos`).
        if let Some(e) = open.sel[0].filter(|&e| e < 5 && !grab_beacon()) {
            let lv = cw_v(pf);
            let shown = add(
                add(
                    add(
                        add(
                            [
                                open.pos[0] as f64 + 0.5,
                                open.pos[1] as f64 + 0.5,
                                open.pos[2] as f64 + 0.5,
                            ],
                            [0.0, 1.0, 0.0],
                            1.125,
                        ),
                        lv,
                        -1.0 / 3.0,
                    ),
                    pf,
                    0.45,
                ),
                [0.0, 1.0, 0.0],
                -0.05,
            );
            image(shown, 0.2, &format!("mob_effect/{}", super::beacon::EFFECTS[e].0));
        }
    }

    /// The lid boxes a hand takes hold of (`ImmersiveChest.openCloseHitboxes`, the barrel's
    /// movement box), axis-aligned.
    fn vr_lid_boxes(&self, open: Open) -> Vec<Box3> {
        let pos = open.pos;
        let name = self.vr_block_name(pos);
        let c = [pos[0] as f64 + 0.5, pos[1] as f64 + 0.5, pos[2] as f64 + 0.5];
        match name.trim_start_matches("minecraft:") {
            "barrel" => {
                let f = dir(&self.vr_block_property(pos, "facing").unwrap_or_default());
                let x = if f[1] == 0.0 {
                    ccw_v(f)
                } else {
                    [-1.0, 0.0, 0.0]
                };
                let y = if f[1] == 0.0 {
                    [0.0, 1.0, 0.0]
                } else {
                    [0.0, 0.0, 1.0]
                };
                let at = add(
                    add(add(add(c, f, 0.5), x, 0.25), y, 1.0 / 16.0),
                    f,
                    0.15,
                );
                let size = [0usize, 1, 2].map(|i| {
                    0.35 * (x[i].abs() + y[i].abs()) + 0.5 * f[i].abs()
                });
                vec![of_size(at, size)]
            }
            _ => Vec::new(),
        }
    }

    /// A box's twelve edges as thin bars (`renderHitbox`), always on `layer: 0`.
    fn vr_outline(&self, camera: [f64; 3], b: Box3, color: u32, out: &mut Vec<super::Vertex>) {
        let Some(white) = self.gui.atlas.sprites.get("horizon/white").copied() else {
            return;
        };
        let uv = [(white.u0 + white.u1) / 2.0, (white.v0 + white.v1) / 2.0];
        let light = horizon_client::block_entity_render::vertex_light(0xFF);
        let t = 0.003;
        let c = [
            (b[0][0] + b[1][0]) / 2.0,
            (b[0][1] + b[1][1]) / 2.0,
            (b[0][2] + b[1][2]) / 2.0,
        ];
        let r = [
            (b[1][0] - b[0][0]) / 2.0,
            (b[1][1] - b[0][1]) / 2.0,
            (b[1][2] - b[0][2]) / 2.0,
        ];
        for i in 0..3 {
            let (u, v) = ((i + 1) % 3, (i + 2) % 3);
            for (a, bb) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let mut p = c;
                p[u] += a * r[u];
                p[v] += bb * r[v];
                let mut half = [t; 3];
                half[i] = r[i] + t;
                let o = [p[0] - camera[0], p[1] - camera[1], p[2] - camera[2]].map(|v| v as f32);
                let h = half.map(|v| v as f32);
                for (axis, sign) in [
                    (0, 1.0f32),
                    (0, -1.0),
                    (1, 1.0),
                    (1, -1.0),
                    (2, 1.0),
                    (2, -1.0),
                ] {
                    let (fu, fv) = ((axis + 1) % 3, (axis + 2) % 3);
                    for (x, y) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                        let mut q = o;
                        q[axis] += sign * h[axis];
                        q[fu] += x * h[fu] * sign;
                        q[fv] += y * h[fv];
                        out.push(super::Vertex {
                            normal: [0; 4],
                            pos: q,
                            uv,
                            layer: 0,
                            color,
                            light,
                            glint_uv: [0.0, 0.0],
                        });
                    }
                }
            }
        }
    }

    /// `ClientMixinProxy.collideDoPlayerMoveInRoomRedirect` (`dontAutoStepOnImmersiveBlocksInVR`):
    /// a box that reaches into, or stands on, a block with an immersive counts as blocked.
    #[allow(dead_code)]
    pub(super) fn vr_immersive_blocks(&self, min: [f64; 3], max: [f64; 3]) -> bool {
        if !im_active() || !im_no_step_up() {
            return false;
        }
        let (x0, y0, z0) = (
            min[0].floor() as i32,
            (min[1] - 0.500001).floor() as i32,
            min[2].floor() as i32,
        );
        let (x1, y1, z1) = (
            max[0].floor() as i32,
            max[1].floor() as i32,
            max[2].floor() as i32,
        );
        (x0..=x1).any(|x| {
            (y0..=y1).any(|y| {
                (z0..=z1).any(|z| vr_immersive_takes(&self.vr_block_name([x, y, z])))
            })
        })
    }

    /// `ImmersiveBag.calculatePositions`' frame: from the bag hand in VR, else where it opened.
    fn vr_bag_frame(&self, open: Open) -> BagFrame {
        let v = |x: glam::Vec3| [f64::from(x.x), f64::from(x.y), f64::from(x.z)];
        let c = if im_settings().swap_bag_hand { 0 } else { 1 };
        let (hand, look, down, mut right) = match self.vr_immersive_data() {
            Some(d) => (
                im_hand_pos(&d, c),
                v(im_ctrl_dir(&d, c)),
                v(im_ctrl_vec(&d, c, glam::Vec3::NEG_Y)),
                v(im_ctrl_vec(&d, c, glam::Vec3::X)),
            ),
            None => (
                add(open.anchor, [0.0, 1.0, 0.0], 0.75),
                open.fwd,
                [0.0, -1.0, 0.0],
                [-open.fwd[2], 0.0, open.fwd[0]],
            ),
        };
        right = right.map(|x| x * 0.25);
        // `leftHanded`: a bag on the right hand mirrors the layout.
        if c == 0 {
            right = right.map(|x| -x);
        }
        let render = add(add(add(hand, down, 0.75), look, -1.0 / 6.0), right, 1.0);
        BagFrame {
            render,
            top: add(render, down, -0.7),
            look,
            down,
            right,
        }
    }

    /// The horizontal side of `pos` the player is on (`getHorizontalBlockForward`).
    fn vr_player_side(&self, pos: [i32; 3]) -> [f64; 3] {
        let eye = self
            .eye_position()
            .unwrap_or([pos[0] as f64 + 0.5, 0.0, pos[2] as f64 + 1.5]);
        let (dx, dz) = (eye[0] - pos[0] as f64 - 0.5, eye[2] - pos[2] as f64 - 0.5);
        if dx.abs() > dz.abs() {
            [dx.signum(), 0.0, 0.0]
        } else {
            [0.0, 0.0, if dz < 0.0 { -1.0 } else { 1.0 }]
        }
    }

    /// Each slot's centre, hitbox and item look, from `Immersives.java` / `ImmersiveChest` and
    /// `RelativeHitboxInfoImpl.recalculate`'s positioning modes (sizes from `ClientConstants`).
    /// Keeps paged 9-slot view for Chest/Barrel/Shulker/Bag (Quest 3 mobile performance!).
    fn vr_container_layout(&self, open: Open) -> Vec<Slot> {
        let pos = open.pos;
        let c = [pos[0] as f64 + 0.5, pos[1] as f64 + 0.5, pos[2] as f64 + 0.5];
        let up = [0.0, 1.0, 0.0];
        let facing = self
            .vr_block_property(pos, "facing")
            .filter(|f| f != "up" && f != "down");
        let bf = dir(facing.as_deref().unwrap_or("south"));
        let pf = self.vr_player_side(pos);
        // `Vec3.atBottomCenterOf(pos).add(0, 1, 0)`: the top face's centre.
        let top = add(c, up, 0.5);
        let slot = |id, at, hit: f64, size: f32, look, input| Slot {
            id,
            at,
            hit,
            size,
            look,
            input,
            axes: None,
        };
        // `TOP_PLAYER_FACING` / `TOP_BLOCK_FACING`: x, y on the top face, z up.
        let on_top =
            |x: [f64; 3], y: [f64; 3], o: [f64; 3]| add(add(add(top, x, o[0]), y, o[1]), up, o[2]);
        // `HORIZONTAL_*_FACING`: x, y on the face toward `f`, z out of it.
        let on_face = |f: [f64; 3], o: [f64; 3]| {
            add(add(add(add(c, f, 0.5), ccw_v(f), o[0]), up, o[1]), f, o[2])
        };
        // `add3x3Grid`: row 0 at +y (far), column 0 at -x.
        let grid = |i: usize, s: f64| [((i % 3) as f64 - 1.0) * s, (1.0 - (i / 3) as f64) * s, 0.0];
        match open.kind {
            Container::Chest => {
                let n = self.open_container_size();
                let row = open.page % 3;
                let name = self.vr_block_name(pos);
                let name = name.trim_start_matches("minecraft:");
                let full = self.vr_block_property(pos, "facing").unwrap_or_default();
                let fv = dir(&full);
                // `Util.getForwardFromPlayerUpAndDown(FilterBlockFacing)`: up / down by the feet's height.
                let feet = self
                    .eye_position()
                    .map_or(pos[1] as f64, |e| e[1] - 1.62);
                let vert = |filter: bool| {
                    if filter && (full == "up" || full == "down") {
                        None
                    } else if feet >= pos[1] as f64 + 0.625 {
                        Some(1.0)
                    } else if feet <= pos[1] as f64 - 0.625 {
                        Some(-1.0)
                    } else {
                        None
                    }
                };
                let top_bottom = |f: [f64; 3], bottom: bool, o: [f64; 3]| {
                    let base = add(c, up, if bottom { -0.5 } else { 0.5 });
                    add(add(add(base, cw_v(f), o[0]), f, o[1]), up, o[2])
                };
                if name == "hopper" {
                    let k = f64::from(HOPPER);
                    let above = vert(false) == Some(1.0);
                    let (x, y) = (ccw_v(pf), [-pf[0], 0.0, -pf[2]]);
                    let offs: [[f64; 2]; 5] = if above {
                        [
                            [0.0, 3.0 / 16.0],
                            [-1.1 * k, 0.0],
                            [0.0, 0.0],
                            [1.1 * k, 0.0],
                            [0.0, -3.0 / 16.0],
                        ]
                    } else {
                        [
                            [-2.2 * k, 0.375],
                            [-1.1 * k, 0.375],
                            [0.0, 0.375],
                            [1.1 * k, 0.375],
                            [2.2 * k, 0.375],
                        ]
                    };
                    return offs
                        .iter()
                        .enumerate()
                        .take(n)
                        .map(|(i, o)| {
                            let (at, look) = if above {
                                (on_top(x, y, [o[0], o[1], 0.0]), Look::Flat(pf))
                            } else {
                                (on_face(pf, [o[0], o[1], 0.0]), Look::Upright(pf))
                            };
                            slot(300 + i, at, k, HOPPER, look, true)
                        })
                        .collect();
                }
                if name == "barrel" {
                    // `immersiveBarrel`, `BLOCK_FACING_NEG_X`: the current row's 3x3 on the lid.
                    return (row * 9..(row * 9 + 9).min(n))
                        .map(|i| {
                            let g = grid(i - row * 9, 3.0 / 16.0);
                            let (at, look) = if full == "up" || full == "down" {
                                (
                                    top_bottom([0.0, 0.0, 1.0], full == "down", g),
                                    if full == "down" {
                                        Look::FlatDown([0.0, 0.0, 1.0])
                                    } else {
                                        Look::Flat([0.0, 0.0, 1.0])
                                    },
                                )
                            } else {
                                (on_face(fv, g), Look::Upright(fv))
                            };
                            slot(300 + i, at, 0.175, BARREL, look, true)
                        })
                        .collect();
                }
                if name.ends_with("shulker_box") {
                    // `immersiveShulker`: paged 9 interactive slots in front, deeper rows non-interactive.
                    let lit = if full.is_empty() { up } else { fv };
                    let toward = vert(true).map(|s| [0.0, s, 0.0]);
                    return (0..n.min(27))
                        .map(|i| {
                            let r = i / 9;
                            let depth = (r + 3 - row) % 3;
                            let g = grid(i % 9, 0.15);
                            let o = [g[0], g[1] + 0.25, -(depth as f64) / 3.0];
                            let (at, look) = match toward {
                                Some(t) => (
                                    top_bottom(lit, t[1] < 0.0, o),
                                    if t[1] < 0.0 {
                                        Look::FlatDown(lit)
                                    } else {
                                        Look::Flat(lit)
                                    },
                                ),
                                None => {
                                    let xv = if lit[1] == 0.0 { up } else { ccw_v(pf) };
                                    (
                                        add(
                                            add(add(add(c, pf, 0.5), xv, o[0]), lit, o[1]),
                                            pf,
                                            o[2],
                                        ),
                                        Look::Upright(pf),
                                    )
                                }
                            };
                            slot(
                                300 + i,
                                at,
                                if depth == 0 { 0.14 } else { 0.0 },
                                SHULKER,
                                look,
                                depth == 0,
                            )
                        })
                        .collect();
                }
                // `ImmersiveChest`: paged 9-slot top row per half (`0 -> 1 -> 2 -> 0` wrap cycling).
                // A double chest's first 27 are the `type=right` half (`ChestBlock.getBlockType`).
                let ty = self.vr_block_property(pos, "type").unwrap_or_default();
                let other = match ty.as_str() {
                    "left" => Some(cw_v(bf)),
                    "right" => Some(ccw_v(bf)),
                    _ => None,
                };
                let mut halves = vec![c];
                if let Some(o) = other.filter(|_| n >= 54) {
                    let oc = add(c, o, 1.0);
                    halves = if ty == "right" {
                        vec![c, oc]
                    } else {
                        vec![oc, c]
                    };
                }
                let x = ccw_v(bf);
                let hit = f64::from(CHEST) / 3.0 * 2.2;
                let mut v = Vec::new();
                for (h, hc) in halves.iter().enumerate() {
                    let ht = add(*hc, up, 0.5);
                    for i in 0..27.min(n - h * 27) {
                        let depth = (i / 9 + 3 - row) % 3;
                        let g = grid(i % 9, 3.0 / 16.0);
                        let at = add(
                            add(add(ht, x, g[0]), [-bf[0], 0.0, -bf[2]], g[1]),
                            up,
                            -[0.2, 0.325, 0.45][depth],
                        );
                        v.push(slot(
                            300 + h * 27 + i,
                            at,
                            if depth == 0 { hit } else { 0.0 },
                            CHEST,
                            Look::Flat(bf),
                            depth == 0,
                        ));
                    }
                }
                v
            }
            Container::Crafting => {
                let (x, y) = (ccw_v(pf), [-pf[0], 0.0, -pf[2]]);
                let mut v: Vec<_> = (0..9)
                    .map(|i| {
                        let g = grid(i, 3.0 / 16.0);
                        slot(
                            100 + i,
                            on_top(x, y, [g[0], g[1], 0.065]),
                            0.165,
                            CRAFTING,
                            Look::Flat(pf),
                            true,
                        )
                    })
                    .collect();
                // Output floats well above the 3x3 grid and has hitbox 0.0 when empty.
                v.push(slot(
                    200,
                    on_top(x, y, [0.0, 0.0, 0.42]),
                    output_slot_hit(self.slot_view(200).is_some(), 0.26),
                    CRAFTING * 2.4,
                    Look::Spin,
                    false,
                ));
                if should_emit_crafting_clear((100..=108).any(|id| self.slot_view(id).is_some())) {
                    v.push(slot(
                        750,
                        on_top(x, y, [-0.42, -0.42, 0.14]),
                        0.14,
                        0.12,
                        Look::Face,
                        false,
                    ));
                }
                v.push(slot(
                    751,
                    on_top(x, y, [0.42, -0.42, 0.14]),
                    0.12,
                    0.10,
                    Look::Face,
                    false,
                ));
                v
            }
            Container::Furnace => {
                let h = f64::from(FURNACE) / 1.5;
                let s = im_settings();
                let z = if s.compat_3d { 1.0 / 16.0 } else { 0.0 };
                let (input, output) = (self.slot_view(300).is_some(), self.slot_view(302).is_some());
                let (inp, out): (Option<[f64; 2]>, Option<[f64; 2]>) = if s.center_furnace {
                    match (input, output) {
                        (_, false) => (Some([0.0, 0.25]), None),
                        (false, true) => (None, Some([0.0, 0.25])),
                        (true, true) => (Some([-0.25, 0.25]), Some([0.25, 0.25])),
                    }
                } else {
                    (Some([-0.25, 0.25]), output.then_some([0.25, 0.0]))
                };
                let fuel = if s.center_furnace {
                    [0.0, -0.25]
                } else {
                    [-0.25, -0.25]
                };
                let mut v = Vec::new();
                if let Some(o) = inp {
                    v.push(slot(
                        300,
                        on_face(bf, [o[0], o[1], z]),
                        h,
                        FURNACE,
                        Look::Upright(bf),
                        true,
                    ));
                }
                v.push(slot(
                    301,
                    on_face(bf, [fuel[0], fuel[1], z]),
                    h,
                    FURNACE,
                    Look::Upright(bf),
                    true,
                ));
                if let Some(o) = out {
                    v.push(slot(
                        302,
                        on_face(bf, [o[0], o[1], z]),
                        output_slot_hit(output, h),
                        FURNACE,
                        Look::Upright(bf),
                        false,
                    ));
                }
                v.push(slot(
                    751,
                    on_face(bf, [0.42, 0.42, z + 0.08]),
                    0.12,
                    0.10,
                    Look::Face,
                    false,
                ));
                v
            }
            Container::Brewing => {
                let h = f64::from(BREWING) / 1.5;
                let s = |id, x, y| slot(id, on_face(pf, [x, y, 0.0]), h, BREWING, Look::Upright(pf), true);
                if im_settings().center_brewing {
                    vec![
                        s(300, -0.25, -1.0 / 6.0),
                        s(301, 0.0, -1.0 / 6.0),
                        s(302, 0.25, -1.0 / 6.0),
                        s(303, 0.0, 0.1),
                        s(304, 0.0, 0.35),
                    ]
                } else {
                    vec![
                        s(300, -0.25, -1.0 / 6.0),
                        s(301, 0.0, -0.25),
                        s(302, 0.25, -1.0 / 6.0),
                        s(303, 0.0, 0.25),
                        s(304, -0.25, 0.25),
                    ]
                }
            }
            Container::Anvil => {
                let (x, look) = (cw_v(bf), Look::Flat(cw_v(bf)));
                let h = f64::from(ANVIL);
                vec![
                    slot(600, on_top(x, bf, [0.0, -1.0 / 3.0, 0.0]), h, ANVIL, look, true),
                    slot(601, on_top(x, bf, [0.0, 0.0, 0.0]), h, ANVIL, look, true),
                    slot(
                        650,
                        on_top(x, bf, [0.0, 1.0 / 3.0, 0.0]),
                        output_slot_hit(self.slot_view(650).is_some(), h),
                        ANVIL,
                        look,
                        false,
                    ),
                    slot(
                        751,
                        on_top(x, bf, [0.42, -0.42, 0.14]),
                        0.12,
                        0.10,
                        Look::Face,
                        false,
                    ),
                ]
            }
            Container::Smithing => {
                let (x, y) = (ccw_v(pf), [-pf[0], 0.0, -pf[2]]);
                let h = f64::from(ANVIL) / 1.025;
                let mut v: Vec<_> = (0..3)
                    .map(|i| {
                        slot(
                            600 + i,
                            on_top(x, y, [(i as f64 - 1.0) / 3.0, 0.0, 0.0]),
                            h,
                            ANVIL,
                            Look::Flat(pf),
                            true,
                        )
                    })
                    .collect();
                v.push(slot(
                    650,
                    on_top(x, y, [0.0, 0.0, 0.5]),
                    output_slot_hit(self.slot_view(650).is_some(), h),
                    ANVIL * 1.5,
                    Look::Spin,
                    false,
                ));
                v.push(slot(
                    751,
                    on_top(x, y, [0.42, -0.42, 0.14]),
                    0.12,
                    0.10,
                    Look::Face,
                    false,
                ));
                v
            }
            Container::Grindstone => {
                if im_settings().grind_motion && headset::active() {
                    return Vec::new();
                }
                let face = self.vr_block_property(pos, "face").unwrap_or_default();
                let h = f64::from(GRINDSTONE);
                let (at, look, rlook): (Box<dyn Fn([f64; 3]) -> [f64; 3]>, Look, Look) =
                    if face == "wall" {
                        let base = add(c, up, -0.5);
                        (
                            Box::new(move |o: [f64; 3]| {
                                add(add(add(base, ccw_v(bf), o[0]), bf, o[1]), up, -o[2])
                            }),
                            Look::Upright(bf),
                            Look::FlatDown(bf),
                        )
                    } else {
                        let f = [-bf[0], 0.0, -bf[2]];
                        let y = if face == "ceiling" { -1.0 } else { 1.0 };
                        (
                            Box::new(move |o: [f64; 3]| {
                                add(
                                    add(add(add(c, f, 0.5), ccw_v(f), o[0]), up, o[1] * y),
                                    f,
                                    o[2],
                                )
                            }),
                            if y < 0.0 {
                                Look::FlatDown(f)
                            } else {
                                Look::Flat(f)
                            },
                            Look::Upright(f),
                        )
                    };
                vec![
                    slot(600, at([0.0, 0.5, -0.65]), h, GRINDSTONE, look, true),
                    slot(601, at([0.0, 0.5, -0.35]), h, GRINDSTONE, look, true),
                    slot(
                        650,
                        at([0.0, 0.125, -0.125]),
                        output_slot_hit(self.slot_view(650).is_some(), h * 1.5),
                        GRINDSTONE * 2.0,
                        rlook,
                        false,
                    ),
                ]
            }
            Container::Enchanting => {
                let h = f64::from(ETABLE);
                let mut v = vec![slot(
                    600,
                    on_face(pf, [0.0, 0.9, -0.5]),
                    h,
                    ETABLE,
                    Look::Upright(pf),
                    true,
                )];
                let t = self.started.elapsed().as_secs_f64() * 20.0;
                for i in (0..3).filter(|_| self.slot_view(600).is_some()) {
                    let rad = std::f64::consts::TAU * ((t + 100.0 * i as f64) % 300.0 / 300.0);
                    let bob = (t % 40.0 / 40.0 * std::f64::consts::TAU).sin() * 0.05;
                    v.push(slot(
                        700 + i,
                        on_face(pf, [rad.sin(), 1.25 + bob, rad.cos() - 1.0]),
                        h,
                        ETABLE,
                        Look::Upright(pf),
                        false,
                    ));
                }
                v
            }
            Container::Beacon => {
                let clear = (-1..=1).all(|x| {
                    (1..=2).all(|y| {
                        (-1..=1).all(|z| {
                            let state = self.world.block(pos[0] + x, pos[1] + y, pos[2] + z);
                            self.res.facts().get(state).replaceable
                        })
                    })
                });
                if !clear {
                    return Vec::new();
                }
                let b = f64::from(BEACON);
                let lv = cw_v(pf);
                let pay = add(add(c, pf, 0.25 + b / 2.0), up, -0.5 + b / 2.0 + 0.01);
                let mut v = vec![slot(600, pay, b, BEACON, Look::Upright(pf), true)];
                let center = add(c, up, 1.0);
                let shown = add(
                    add(add(center, up, 0.125), lv, -1.0 / 3.0),
                    pf,
                    0.45,
                );
                let levels = self.beacon_levels();
                let r = 0.2;
                let fp = add(add(add(center, lv, 0.8), up, r), pf, 0.45);
                let flip = pf == [0.0, 0.0, 1.0] || pf == [-1.0, 0.0, 0.0];
                let a = if lv[0] != 0.0 { 0 } else { 2 };
                let rot = |t: f64| {
                    let t = if flip { -t } else { t };
                    let mut p = fp;
                    p[a] = fp[a] + r * t.cos() - r * t.sin();
                    p[1] = fp[1] - r + r * t.sin() + r * t.cos();
                    p
                };
                let n = match levels {
                    0 => 0,
                    1 => 2,
                    2 => 4,
                    _ => 5,
                };
                let r0 = (self.started.elapsed().as_millis() % 9000) as f64 / 9000.0
                    * std::f64::consts::TAU;
                for e in 0..n {
                    v.push(slot(
                        710 + e,
                        rot(r0 + e as f64 * std::f64::consts::TAU / n as f64),
                        0.2,
                        0.2,
                        Look::Face,
                        false,
                    ));
                }
                if levels >= 4 {
                    if grab_beacon() {
                        let g = add(add(shown, lv, -0.25), up, -0.1);
                        v.push(slot(715, add(g, lv, -0.11), 0.2, 0.2, Look::Face, false));
                        v.push(slot(716, add(g, lv, 0.11), 0.2, 0.2, Look::Face, false));
                    } else {
                        v.push(slot(
                            715,
                            add(shown, lv, -0.25),
                            0.2,
                            0.2,
                            Look::Face,
                            false,
                        ));
                        v.push(slot(
                            716,
                            add(shown, up, -0.25),
                            0.2,
                            0.2,
                            Look::Face,
                            false,
                        ));
                    }
                }
                if grab_beacon() {
                    v.push(slot(717, c, 1.002, BEACON, Look::Face, false));
                } else {
                    v.push(slot(
                        717,
                        add(pay, up, b / 2.0 + 0.25),
                        b,
                        BEACON,
                        Look::Face,
                        false,
                    ));
                }
                v
            }
            Container::Lectern => {
                let f = lectern_frame(pos, bf);
                let mid = add(f.pos, f.away, TEXT_UP);
                vec![
                    slot(
                        740,
                        add(mid, f.left, PAGE_W * 1.25),
                        0.2,
                        0.2,
                        Look::Face,
                        false,
                    ),
                    slot(
                        741,
                        add(mid, f.right, PAGE_W * 1.25),
                        0.2,
                        0.2,
                        Look::Face,
                        false,
                    ),
                ]
            }
            Container::Bag => {
                // `ImmersiveBag.calculatePositions`: paged 9-slot top row + 2x2 crafting + `>`.
                // Oriented OBB basis (`7b38ece`) + `-1.5 * f.right` cycle offset (`d844120`).
                let f = self.vr_bag_frame(open);
                let basis = f.basis();
                let bag_slot = |id, at, hit: f64, size: f32, look, input| Slot {
                    id,
                    at,
                    hit,
                    size,
                    look,
                    input,
                    axes: Some(basis),
                };
                let bag_look = Look::BagFlat {
                    look: f.look,
                    down: f.down,
                };
                let left = f.right.map(|x| -x);
                let (lo, ro) = (left.map(|x| x * 0.375), f.right.map(|x| x * 0.375));
                let (to, bo) = (
                    f.look.map(|x| x * 0.375 / 4.0),
                    f.look.map(|x| -x * 0.375 / 4.0),
                );
                let z = [0.0; 3];
                let grid = [
                    [lo, to],
                    [z, to],
                    [ro, to],
                    [lo, z],
                    [z, z],
                    [ro, z],
                    [lo, bo],
                    [z, bo],
                    [ro, bo],
                ];
                let up = f.down.map(|x| -x);
                let top = open.page % 3;
                let mut v: Vec<_> = (0..27)
                    .map(|i| {
                        let depth = (i / 9 + 3 - top) % 3;
                        let at = add(
                            add(add(f.top, grid[i % 9][0], 1.0), grid[i % 9][1], 1.0),
                            f.down,
                            0.105 * depth as f64,
                        );
                        bag_slot(
                            9 + i,
                            at,
                            if depth == 0 { 0.1 } else { 0.0 },
                            BAG,
                            bag_look,
                            depth == 0,
                        )
                    })
                    .collect();
                let craft = |k: f64| add(add(f.top, f.right, k * 4.0), up, 0.05);
                let (l, r) = (craft(0.3125), craft(0.4375));
                for (i, p) in [
                    add(l, to, 0.625),
                    add(r, to, 0.625),
                    add(l, bo, 0.625),
                    add(r, bo, 0.625),
                ]
                .into_iter()
                .enumerate()
                {
                    v.push(bag_slot(100 + i, p, 0.1, BAG, bag_look, true));
                }
                v.push(bag_slot(
                    200,
                    add(craft(0.375), up, 0.125),
                    0.1,
                    BAG,
                    Look::Spin,
                    false,
                ));
                // `f.right` is scaled by 0.25 m: place `>` at -0.375 m (symmetric with crafting),
                // clear of the 3x3 bag grid (`lo` at -0.375 * f.right) and the bag rim (-1.0 * f.right).
                v.push(bag_slot(
                    730,
                    add(f.top, f.right, -1.5),
                    0.12,
                    0.1,
                    Look::Face,
                    false,
                ));
                v
            }
        }
    }

    /// 90 Hz per-frame hover, laser ray lengths, and zero-leak release-neutral button capture.
    /// Reads `self.pad.headset.wrist_captured` directly so ImmersiveMC never masks itself.
    pub(super) fn vr_immersive_frame_update(
        &mut self,
    ) -> ([horizon_hooks::vr::VrCapturedButtons; 2], [Option<f32>; 2]) {
        use horizon_hooks::vr::VrCapturedButtons;
        let mut imc_cap = [VrCapturedButtons::default(); 2];
        let mut ray_lengths = [None; 2];
        let idle = !im_active()
            || self.pad_in_menu()
            || self.pad.headset.wrist_overlay_active
            || self.screen != super::Screen::Playing
            || self.spectator();
        if idle {
            sync_frame_touch_atomics([false; 2]);
            if IMC_GUARD_ACTIVE.load(Ordering::Relaxed) {
                let buttons = headset::hand_buttons();
                let mut s = im_state();
                s.guards.update(&mut imc_cap, buttons);
                IMC_GUARD_ACTIVE.store(s.guards.any_armed(), Ordering::Relaxed);
            }
            return (imc_cap, [None; 2]);
        }
        let Some(data) = self.vr_immersive_data() else {
            sync_frame_touch_atomics([false; 2]);
            if IMC_GUARD_ACTIVE.load(Ordering::Relaxed) {
                let buttons = headset::hand_buttons();
                let mut s = im_state();
                s.guards.update(&mut imc_cap, buttons);
                IMC_GUARD_ACTIVE.store(s.guards.any_armed(), Ordering::Relaxed);
            }
            return (imc_cap, [None; 2]);
        };
        let open = open_now();
        let crouch_down = self.player.as_ref().is_some_and(|p| p.shift_key_down);
        let bypass = crouch_down && im_settings().crouch == Crouch::Bypass;
        let mut frame_touch = [false; 2];
        if !bypass {
            let wrist_cap = self.pad.headset.wrist_captured;
            let buttons = headset::hand_buttons();
            let radial_shown = self.vr_radial_shown();
            let hands = [im_ctrl_pos(&data, 0), im_ctrl_pos(&data, 1)];
            let (slots, allow_main_laser) = if let Some(o) = open {
                (self.vr_container_layout(o), im_settings().right_click_vr)
            } else {
                (Vec::new(), false)
            };
            let mut any_slot_hover = false;
            for c in 0..2 {
                let hand_blocked = wrist_cap[c].suppress_touch
                    || wrist_cap[c].trigger
                    || radial_shown
                    || self.vr_hotbar_wheel_open(c)
                    || self.visor_keyboard_hand_over(c == 1);
                if hand_blocked {
                    continue;
                }
                let h = hands[c];
                let phys_slot = open
                    .and_then(|_| slots.iter().find(|s| s.contains_point(h)).map(|s| s.id));
                let laser_hit =
                    if phys_slot.is_none() && open.is_some() && (c == 1 || allow_main_laser) {
                        self.vr_hand_slot_hit(c, &slots)
                    } else {
                        None
                    };
                if let Some((_, t)) = laser_hit {
                    ray_lengths[c] = Some(t);
                }
                if phys_slot.is_some() || laser_hit.is_some() {
                    any_slot_hover = true;
                    imc_cap[c].trigger = true;
                    if c == 0 {
                        imc_cap[0].secondary = true;
                    }
                    frame_touch[c] = true;
                } else {
                    let block = h.map(|v| v.floor() as i32);
                    let state = self.world.block(block[0], block[1], block[2]);
                    let bname = &self.res.facts().get(state).name;
                    if vr_container_kind(bname).is_some() && !lid_block(bname) {
                        imc_cap[c].trigger = true;
                        frame_touch[c] = true;
                    }
                }
            }
            if any_slot_hover && !wrist_cap[0].grip && buttons[0].grip > 0.5 {
                imc_cap[0].grip = true;
                imc_cap[0].suppress_hotbar_wheel = true;
            }
        }
        sync_frame_touch_atomics(frame_touch);
        let any_cap = imc_cap
            .iter()
            .any(|c| c.trigger || c.secondary || c.grip || c.suppress_hotbar_wheel);
        if any_cap || IMC_GUARD_ACTIVE.load(Ordering::Relaxed) {
            let buttons = headset::hand_buttons();
            let mut s = im_state();
            s.guards.update(&mut imc_cap, buttons);
            IMC_GUARD_ACTIVE.store(s.guards.any_armed(), Ordering::Relaxed);
        }
        (imc_cap, ray_lengths)
    }

    /// The container immersives' tick: a hand in the block with the trigger opens it hidden;
    /// a hand in a slot with the trigger (`RT`/`B` on main, `LT` on off) places/takes/drags.
    fn vr_container_tick(&mut self, data: VrData) -> horizon_client::Result<()> {
        let hands = [im_ctrl_pos(&data, 0), im_ctrl_pos(&data, 1)];
        let buttons = headset::hand_buttons();
        // Always read raw hook captures (never `headset::captured_buttons()`) so ImmersiveMC
        // never masks its own trigger, B, or grip inputs.
        let wrist_cap = self.pad.headset.wrist_captured;
        let vr_settings = headset::settings();
        let wrist_active = self.pad.headset.wrist_overlay_active;
        let radial_shown = self.vr_radial_shown();
        let radial_triggers = self.vr_radial_triggers();
        let trig_now =
            [0, 1].map(|c| !wrist_cap[c].trigger && !radial_triggers[c] && buttons[c].trigger > 0.5);
        let act_down = [
            trig_now[0] || (!wrist_cap[0].secondary && buttons[0].secondary),
            trig_now[1],
        ];
        let shift = (!wrist_cap[0].grip && buttons[0].grip > 0.5) || self.has_shift_down();
        let grip = [0, 1].map(|c| {
            !wrist_cap[c].grip
                && !wrist_cap[c].suppress_hotbar_wheel
                && !wrist_active
                && !radial_shown
                && buttons[c].grip > 0.5
        });
        let (last_trig, last_act, last_grip, mut bag_grip_held) = {
            let mut s = im_state();
            let lt = s.last_trigger;
            let la = s.last_act;
            s.prev_trigger = lt;
            s.last_trigger = trig_now;
            s.last_act = act_down;
            let lg = s.last_bag_grip;
            s.last_bag_grip = grip;
            for c in 0..2 {
                if !grip[c] {
                    s.bag_grip_held[c] = false;
                }
            }
            (lt, la, lg, s.bag_grip_held)
        };
        let use_down = horizon_client_input::vr_bindings::uncaptured_buttons(
            &vr_settings,
            "questBindUse",
            buttons,
            wrist_cap,
        ) > 0.5;
        let off_use_down = horizon_client_input::vr_bindings::uncaptured_buttons(
            &vr_settings,
            "questBindOffUse",
            buttons,
            wrist_cap,
        ) > 0.5;
        if !use_down && !buttons[0].secondary {
            set_closed_hold(0, false);
        }
        if !off_use_down {
            set_closed_hold(1, false);
        }
        // Strict Wrist Watch priority: skip all ImmersiveMC clicks, opens, and drags while active.
        if wrist_active {
            let mut s = im_state();
            s.touch = [false; 2];
            s.craft_drag_seen = [0; 2];
            s.craft_drag_open = None;
            s.laser_drag_seen = 0;
            s.laser_drag_open = None;
            s.bag_reach = [false; 2];
            s.bag_grip_held = [false; 2];
            drop(s);
            sync_touch_atomics([false; 2]);
            sync_bag_atomics([false; 2], [false; 2]);
            LASER_DRAG_ACTIVE.store(false, Ordering::Relaxed);
            return Ok(());
        }
        let mut open = self.vr_container_still(open_now(), im_hmd_pos(&data));
        self.vr_gesture_tick(hands, trig_now, &mut open)?;
        let slots = open.map(|o| self.vr_container_layout(o)).unwrap_or_default();
        let im = im_settings();
        let bypass = bypassed(self);
        let cur_open = open.map(|o| (o.pos, o.kind));
        let (mut drag_seen, mut drag_open, mut last_back) = {
            let mut s = im_state();
            if s.craft_drag_open != cur_open {
                s.craft_drag_seen = [0; 2];
                s.craft_drag_open = cur_open;
            }
            if !use_down {
                s.laser_drag_seen = 0;
                s.laser_drag_open = None;
                set_cooldown_until(None);
            }
            (s.craft_drag_seen, s.craft_drag_open, s.bag_reach)
        };
        let mut touch = [false; 2];
        let mut acts = Vec::new();
        for c in 0..2 {
            let h = hands[c];
            let hand_blocked = wrist_cap[c].suppress_touch
                || wrist_cap[c].trigger
                || self.vr_gui_owns_hand(c)
                || self.vr_hotbar_wheel_open(c);
            let phys_slot = (!hand_blocked)
                .then(|| slots.iter().find(|s| s.contains_point(h)).map(|s| s.id))
                .flatten();
            let block = h.map(|v| v.floor() as i32);
            // Chests and barrels open by their lids (`ChestLidInteractModule`, the barrel's
            // movement hitbox), not a trigger in the block.
            let on_block = (!hand_blocked)
                .then(|| {
                    let bname = self.vr_block_name(block);
                    vr_container_kind(&bname)
                        .filter(|_| !lid_block(&bname))
                        .map(|k| (block, k))
                })
                .flatten();
            // `ImmersiveHitboxes` BAG_BACK: strictly behind-back / over-shoulder only,
            // and never active when VisorEssentials wrist inventory or hotbar wheel owns grip.
            let bag_hand = usize::from(!im.swap_bag_hand);
            let bag_ok = bag_grip_allowed(
                im_on(Im::Bag),
                self.pad_in_menu() || headset::menu(),
                wrist_active,
                radial_shown,
                self.vr_hotbar_wheel_open(c),
                wrist_cap,
                c,
            );
            let back = c == bag_hand
                && bag_ok
                && phys_slot.is_none()
                && on_block.is_none()
                && bag_reach_zone(im.reach, im_hmd_pos(&data), im_hmd_dir(&data), h);
            let laser_slot = if !hand_blocked
                && phys_slot.is_none()
                && !back
                && open.is_some()
                && (c == 1 || im.right_click_vr)
            {
                self.vr_hand_slot(c, &slots)
            } else {
                None
            };
            let slot = phys_slot.or(laser_slot);
            let direct = if !hand_blocked && slot.is_none() && !back {
                self.vr_direct_hit(h)
            } else {
                None
            };
            // `CrouchMode.BYPASS_IMMERSIVE`: the trigger is the block's own again.
            touch[c] = !bypass
                && (slot.is_some()
                    || on_block.is_some()
                    || direct.is_some()
                    || (back && !im.bag_trigger));
            let reached = back && !last_back[c];
            last_back[c] = back;
            if bypass {
                drag_seen[c] = 0;
                continue;
            }
            if !act_down[c] {
                drag_seen[c] = 0;
            }
            let bag_press = if im.bag_trigger {
                grip[c] && !last_grip[c] && !self.vr_hotbar_wheel_open(c)
            } else {
                reached
            };
            if back && bag_press {
                drag_seen[c] = 0;
                if im.bag_trigger {
                    bag_grip_held[c] = true;
                }
                if open.is_some_and(|o| o.kind == Container::Bag) {
                    open = None;
                } else {
                    if let Some(prev_open) = open.take() {
                        self.vr_close_open_immersive(prev_open);
                    }
                    if self.container.is_none() && self.station.is_none() {
                        let head = im_hmd_pos(&data);
                        let d = im_hmd_dir(&data);
                        let l = ((d.x * d.x + d.z * d.z) as f64).sqrt().max(1e-6);
                        let fwd = [d.x as f64 / l, 0.0, d.z as f64 / l];
                        let mut o = Open::new(head.map(|v| v.floor() as i32), Container::Bag);
                        o.anchor = add(add(head, fwd, 0.45), [0.0, 1.0, 0.0], -0.55);
                        o.fwd = fwd;
                        open = Some(o);
                    }
                }
                rumble(c, 500);
                continue;
            }
            // Entry haptic confirms the hand is inside the behind-back / over-shoulder grab zone.
            if reached && im.bag_trigger && !self.vr_hotbar_wheel_open(c) {
                rumble(c, 350);
            }
            let (hand_slot, _) = self.vr_immersive_hand_slot(c);
            if let Some(s) = slot {
                if act_down[c] && !last_act[c] {
                    if let Some(o) = open
                        && let Some(bit) = crafting_drag_bit(o.kind, s)
                        && self.slot_view(hand_slot).is_some()
                    {
                        drag_seen[c] = bit;
                        drag_open = Some((o.pos, o.kind));
                    } else {
                        drag_seen[c] = 0;
                    }
                    acts.push((c, Some(s), None));
                } else if act_down[c]
                    && last_act[c]
                    && let Some(o) = open
                    && drag_open == Some((o.pos, o.kind))
                    && drag_seen[c] != 0
                    && let Some(bit) = crafting_drag_bit(o.kind, s)
                    && drag_seen[c] & bit == 0
                    && self.slot_view(hand_slot).is_some()
                {
                    drag_seen[c] |= bit;
                    acts.push((c, Some(s), None));
                }
            } else if trig_now[c] && !last_trig[c] {
                drag_seen[c] = 0;
                if let Some(hit) = direct {
                    self.vr_use_on(hit, if c == 0 { Hand::Main } else { Hand::Off })?;
                    rumble(c, 250);
                    continue;
                }
                if on_block.is_some() {
                    acts.push((c, None, on_block));
                }
            }
        }
        for (c, slot, on_block) in acts {
            self.vr_container_act(&mut open, c, slot, on_block, shift)?;
        }
        set_open(open);
        {
            let mut s = im_state();
            let final_open = open.map(|o| (o.pos, o.kind));
            s.touch = touch;
            s.bag_reach = last_back;
            s.bag_grip_held = bag_grip_held;
            s.craft_drag_seen = if final_open == drag_open {
                drag_seen
            } else {
                [0; 2]
            };
            s.craft_drag_open = if final_open == drag_open {
                drag_open
            } else {
                None
            };
            s.laser_drag_seen = 0;
            s.laser_drag_open = None;
        }
        sync_touch_atomics(touch);
        sync_bag_atomics(last_back, bag_grip_held);
        LASER_DRAG_ACTIVE.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Still valid (`AbstractBlockBasedImmersive.shouldTrack`): the menu, the block, in reach
    /// of `head`; else it closes.
    fn vr_container_still(&mut self, mut open: Option<Open>, head: [f64; 3]) -> Option<Open> {
        if let Some(o) = open.as_mut() {
            o.age += 1;
        }
        let o = open?;
        let far = (0..3)
            .map(|i| (head[i] - (o.pos[i] as f64 + 0.5)).powi(2))
            .sum::<f64>()
            > 5.0 * 5.0;
        let menu = match o.kind {
            Container::Crafting => self.craft_size == 3,
            Container::Anvil
            | Container::Smithing
            | Container::Grindstone
            | Container::Enchanting
            | Container::Beacon => self.station.is_some(),
            Container::Lectern => self.vr_lectern_book(o.pos).is_some(),
            Container::Bag => self.container.is_none() && self.station.is_none(),
            _ => self.container.is_some(),
        };
        let (far, gone) = if o.kind == Container::Bag {
            let a = o.anchor;
            (
                (0..3).map(|i| (head[i] - a[i]).powi(2)).sum::<f64>() > 2.0 * 2.0,
                !menu,
            )
        } else {
            (
                far,
                vr_container_kind(&self.vr_block_name(o.pos)) != Some(o.kind)
                    || !menu && o.age > 40,
            )
        };
        if far || gone {
            if o.kind != Container::Bag
                && o.kind != Container::Lectern
                && (self.container.is_some() || self.craft_size == 3 || self.station.is_some())
            {
                self.close_container();
            }
            if o.kind == Container::Lectern && vr_lectern_closed() {
                self.close_container();
            }
            return None;
        }
        open
    }

    fn vr_immersive_hand_slot(&self, c: usize) -> (usize, i32) {
        resolve_hand_slot(
            c,
            self.selected,
            self.visor_two_handed(),
            self.visor_offhand_slot(),
        )
    }

    fn vr_same_container_block(&self, open: Open, pos: [i32; 3]) -> bool {
        if pos == open.pos {
            return true;
        }
        if open.kind != Container::Chest {
            return false;
        }
        let facing = self
            .vr_block_property(open.pos, "facing")
            .unwrap_or_default();
        let chest_type = self.vr_block_property(open.pos, "type").unwrap_or_default();
        double_chest_peer_pos(open.pos, &facing, &chest_type) == Some(pos)
    }

    fn vr_close_open_immersive(&mut self, o: Open) {
        if o.kind != Container::Bag
            && o.kind != Container::Lectern
            && (self.container.is_some()
                || self.craft_size == 3
                || self.station.is_some()
                || self
                    .remote
                    .as_ref()
                    .is_some_and(|r| r.menu.as_ref().is_some()))
        {
            self.close_container();
        }
        if o.kind == Container::Lectern && vr_lectern_closed() {
            self.close_container();
        }
        set_open(None);
        set_hide_until(None);
        {
            let mut s = im_state();
            s.craft_drag_seen = [0; 2];
            s.craft_drag_open = None;
            s.laser_drag_seen = 0;
            s.laser_drag_open = None;
        }
        LASER_DRAG_ACTIVE.store(false, Ordering::Relaxed);
    }

    /// A press (hand `c`'s trigger/B, or without VR the use key) on a slot or on a container block.
    fn vr_container_act(
        &mut self,
        open: &mut Option<Open>,
        c: usize,
        slot: Option<usize>,
        on_block: Option<([i32; 3], Container)>,
        shift: bool,
    ) -> horizon_client::Result<()> {
        match (slot, on_block) {
            (Some(s), _) => {
                let mut close_now = false;
                let acted = if let Some(o) = open.as_mut() {
                    self.vr_container_press(o, s, c, shift, &mut close_now)
                } else {
                    false
                };
                if close_now && let Some(o) = open.take() {
                    self.vr_close_open_immersive(o);
                }
                if acted {
                    rumble(c, 250);
                }
            }
            (None, Some((pos, kind))) => match *open {
                // `ChestInfo.nextRow`: the trigger on an open chest cycles its rows (0 -> 1 -> 2 -> 0)
                // instead of closing on the last row; single-row containers (e.g. hopper) close.
                Some(o)
                    if self.vr_same_container_block(o, pos)
                        && kind == Container::Chest
                        && next_chest_page(o.page, self.open_container_size()).is_some() =>
                {
                    let page = next_chest_page(o.page, self.open_container_size()).unwrap_or(0);
                    *open = Some(Open { page, ..o });
                }
                Some(o) if self.vr_same_container_block(o, pos) => {
                    if o.kind != Container::Lectern || vr_lectern_closed() {
                        self.close_container();
                    }
                    *open = None;
                }
                // `ImmersiveLectern`: a server's lectern book comes only with its screen.
                _ if kind == Container::Lectern => {
                    if self.has_singleplayer_server() && self.remote.is_none() {
                        *open = self.vr_lectern_book(pos).map(|_| Open::new(pos, kind));
                    } else {
                        // A server's lectern: its menu, the screen hidden (`vr_lectern_hide`).
                        set_hide_until(Some(
                            std::time::Instant::now() + std::time::Duration::from_secs(2),
                        ));
                        self.vr_immersive_use(pos, c)?;
                        *open = Some(Open::new(pos, kind));
                    }
                }
                _ => {
                    if open.is_some_and(|o| o.kind != Container::Bag && o.kind != Container::Lectern)
                    {
                        self.close_container();
                    }
                    set_hide_until(Some(
                        std::time::Instant::now() + std::time::Duration::from_secs(2),
                    ));
                    self.vr_immersive_use(pos, 0)?;
                    *open = Some(Open::new(pos, kind));
                    rumble(c, 500);
                }
            },
            (None, None) => {}
        }
        Ok(())
    }

    /// ImmersiveMC without VR (its desktop mode): a tick keeps the open container valid.
    #[allow(dead_code)]
    pub(crate) fn vr_immersive_desktop_tick(&mut self) {
        if !im_active() || headset::active() {
            return;
        }
        if !OPEN_ACTIVE.load(Ordering::Acquire) {
            return;
        }
        let Some(eye) = self.eye_position() else {
            return;
        };
        let open = if self.screen == super::Screen::Playing {
            self.vr_container_still(open_now(), eye)
        } else {
            None
        };
        set_open(open);
    }

    /// The ray for hand `c` in VR (0 main, 1 offhand), or the eye look for hand 0 on desktop.
    fn vr_hand_ray(&self, c: usize) -> Option<([f64; 3], [f64; 3])> {
        if let Some(d) = self.vr_immersive_data() {
            let v = im_ctrl_dir(&d, c);
            return Some((
                im_ctrl_pos(&d, c),
                [f64::from(v.x), f64::from(v.y), f64::from(v.z)],
            ));
        }
        if c != 0 {
            return None;
        }
        let eye = self.eye_position()?;
        let (y, p) = (
            f64::from(self.yaw).to_radians(),
            f64::from(self.pitch).to_radians(),
        );
        Some((eye, [-y.sin() * p.cos(), -p.sin(), y.cos() * p.cos()]))
    }

    /// The slot hand `c`'s laser (or desktop look) points at, nearest first, with hit distance `t`.
    fn vr_hand_slot_hit(&self, c: usize, slots: &[Slot]) -> Option<(usize, f32)> {
        let (o, d) = self.vr_hand_ray(c)?;
        slots
            .iter()
            .filter_map(|s| s.ray_hit(o, d, 5.0).map(|t| (t, s.id)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(t, id)| (id, t as f32))
    }

    /// The slot hand `c`'s laser (or desktop look) points at, nearest first.
    fn vr_hand_slot(&self, c: usize, slots: &[Slot]) -> Option<usize> {
        self.vr_hand_slot_hit(c, slots).map(|(id, _)| id)
    }

    /// Unified use hook for both `Hand::Main` (`B` / desktop right-click) and `Hand::Off` (`LT`):
    /// - Never closes an open station when pointing at a slot (leaves slot clicks to
    ///   `vr_container_tick` in VR, or handles them directly on desktop).
    /// - Clicking the same open block cycles multi-page containers or closes the station cleanly.
    /// - Clicking a supported ImmersiveMC block opens it; clicking a different vanilla menu block
    ///   closes the active station first so windows never stack.
    pub(crate) fn vr_immersive_use_hook(&mut self, hand: Hand) -> horizon_client::Result<bool> {
        if OWN_USE.load(Ordering::Relaxed)
            || !im_active()
            || self.screen != super::Screen::Playing
            || self.pad.headset.wrist_overlay_active
        {
            return Ok(false);
        }
        let crouch = self.player.as_ref().is_some_and(|p| p.shift_key_down);
        let im = im_settings();
        if crouch && im.crouch == Crouch::Bypass {
            return Ok(false);
        }
        let desktop = !headset::active();
        let c = usize::from(hand == Hand::Off);
        if !desktop && CLOSED_HOLD[c].load(Ordering::Relaxed) {
            return Ok(true);
        }
        let now = std::time::Instant::now();
        if desktop && COOLDOWN_ACTIVE.load(Ordering::Acquire) {
            let mut cd = COOLDOWN_UNTIL.lock().unwrap_or_else(|e| e.into_inner());
            if cd.is_some_and(|t| now < t) {
                return Ok(true);
            }
            *cd = None;
            COOLDOWN_ACTIVE.store(false, Ordering::Release);
        }
        let mut open = open_now();
        if let Some(o) = open {
            if let Some(s) = self.vr_hand_slot(c, &self.vr_container_layout(o)) {
                if desktop {
                    let shift = self.has_shift_down();
                    self.vr_container_act(&mut open, 0, Some(s), None, shift)?;
                    set_open(open);
                    set_cooldown_until(Some(now + std::time::Duration::from_millis(400)));
                }
                return Ok(true);
            }
            let hit = self
                .vr_hand_ray(c)
                .and_then(|(origin, dir)| self.clip_targeting_ray(origin, dir, self.block_reach));
            let Some(hit) = hit else {
                return Ok(false);
            };
            if self.vr_same_container_block(o, hit.pos) {
                if o.kind == Container::Chest
                    && let Some(page) = next_chest_page(o.page, self.open_container_size())
                {
                    set_open(Some(Open { page, ..o }));
                } else {
                    self.vr_close_open_immersive(o);
                }
                if !desktop {
                    set_closed_hold(c, true);
                    rumble(c, 250);
                } else {
                    set_cooldown_until(Some(now + std::time::Duration::from_millis(400)));
                }
                return Ok(true);
            }
            let bname = self.vr_block_name(hit.pos);
            if let Some(kind) = vr_container_kind(&bname)
                && (desktop || im.disable_vanilla)
                && (desktop || !lid_block(&bname) || im.right_click_chest)
            {
                self.vr_container_act(&mut open, c, None, Some((hit.pos, kind)), false)?;
                set_open(open);
                if !desktop {
                    set_closed_hold(c, true);
                } else {
                    set_cooldown_until(Some(now + std::time::Duration::from_millis(400)));
                }
                return Ok(true);
            }
            if is_vanilla_menu_block(&bname) {
                self.vr_close_open_immersive(o);
                return Ok(false);
            }
            return Ok(false);
        }
        if !desktop && !im.disable_vanilla {
            return Ok(false);
        }
        let hit = if desktop {
            self.pick()
        } else {
            self.vr_hand_ray(c)
                .and_then(|(origin, dir)| self.clip_targeting_ray(origin, dir, self.block_reach))
        };
        let Some(hit) = hit else {
            return Ok(false);
        };
        let bname = self.vr_block_name(hit.pos);
        let Some(kind) = vr_container_kind(&bname) else {
            return Ok(false);
        };
        let chest_or_barrel = matches!(
            bname.trim_start_matches("minecraft:"),
            "chest" | "trapped_chest" | "ender_chest" | "barrel"
        );
        if chest_or_barrel && !desktop && !im.right_click_chest {
            return Ok(false);
        }
        self.vr_container_act(&mut open, c, None, Some((hit.pos, kind)), false)?;
        set_open(open);
        if !desktop {
            set_closed_hold(c, true);
        } else {
            set_cooldown_until(Some(now + std::time::Duration::from_millis(400)));
        }
        Ok(true)
    }

    /// The immersives that are a use on a spot of the block, no menu: `immersiveJukebox` and
    /// `immersiveChiseledBookshelf`.
    fn vr_direct_hit(&self, h: [f64; 3]) -> Option<super::Hit> {
        let at = h.map(|v| v.floor() as i32);
        // The hitboxes reach out of their block: the hand's block and the ones around it.
        for o in [
            [0, 0, 0],
            [0, -1, 0],
            [1, 0, 0],
            [-1, 0, 0],
            [0, 0, 1],
            [0, 0, -1],
        ] {
            let pos = [at[0] + o[0], at[1] + o[1], at[2] + o[2]];
            let local = [
                h[0] - pos[0] as f64,
                h[1] - pos[1] as f64,
                h[2] - pos[2] as f64,
            ];
            match self.vr_block_name(pos).as_str() {
                // `TOP_LITERAL` box at the top's center, 0.125 x 0.125 x 0.625.
                "minecraft:jukebox"
                    if im_on(Im::Jukebox)
                        && (local[0] - 0.5).abs() <= 0.0625
                        && (local[1] - 1.0).abs() <= 0.0625
                        && (local[2] - 0.5).abs() <= 0.3125 =>
                {
                    return Some(super::Hit {
                        pos,
                        face: [0, 1, 0],
                        point: h,
                        inside: true,
                    });
                }
                "minecraft:chiseled_bookshelf" if im_on(Im::ChiseledBookshelf) => {
                    let f = dir(&self.vr_block_property(pos, "facing").unwrap_or_default());
                    // `slotOffsets`' boxes cover the front, 0.25 deep, centered on its face.
                    let depth = (0..3).map(|i| f[i] * (local[i] - 0.5)).sum::<f64>();
                    let side = (0..3).all(|i| f[i] != 0.0 || (0.0..=1.0).contains(&local[i]));
                    if !side || (depth - 0.5).abs() > 0.125 {
                        continue;
                    }
                    let point = std::array::from_fn(|i| {
                        if f[i] != 0.0 {
                            pos[i] as f64 + (f[i] + 1.0) / 2.0
                        } else {
                            h[i]
                        }
                    });
                    return Some(super::Hit {
                        pos,
                        face: f.map(|v| v as i32),
                        point,
                        inside: false,
                    });
                }
                _ => {}
            }
        }
        None
    }

    /// The book on a lectern of this world (its pages, and the open one).
    fn vr_lectern_book(&self, pos: [i32; 3]) -> Option<(Vec<horizon_client::text::Text>, usize)> {
        let key = (pos[0], pos[1], pos[2]);
        if HIDDEN_LECTERN_ACTIVE.load(Ordering::Acquire)
            && let Some((k, pages, page)) = hidden_lectern().as_ref()
            && *k == key
            && !pages.is_empty()
        {
            return Some((pages.clone(), *page));
        }
        let Some(horizon_client::containers::BlockEntity::Lectern(l)) =
            self.world.block_entities.get(&key)
        else {
            return None;
        };
        let book = l.book.as_ref()?;
        let pages = super::books::view_pages(book.data());
        let page = (l.page.max(0) as usize).min(pages.len().saturating_sub(1));
        Some((pages, page))
    }

    /// Returns every occupied crafting grid slot (`100..=108`) to inventory via `QuickMove`.
    fn vr_clear_crafting_grid(&mut self) -> bool {
        use horizon_client::menu::Input;
        let ops: Vec<_> = (100..=108)
            .filter(|&id| self.slot_view(id).is_some())
            .map(|id| (Some(id), 0, Input::QuickMove))
            .collect();
        if ops.is_empty() {
            return false;
        }
        let screen = std::mem::replace(&mut self.screen, super::Screen::Inventory);
        let ok = self.menu_ops(&ops);
        self.screen = screen;
        ok
    }

    /// A trigger on a slot or a pseudo slot of the open immersive. Returns whether it acted.
    fn vr_container_press(
        &mut self,
        o: &mut Open,
        slot: usize,
        c: usize,
        shift: bool,
        close_now: &mut bool,
    ) -> bool {
        // `setHeldImage`: with grab beacon a power's picture stays in the hand that chose it.
        if (710..=716).contains(&slot) && o.kind == Container::Beacon && grab_beacon() {
            set_beacon_held(Some((c, slot)));
        }
        match slot {
            // `ImmersiveBag`: the next row of the inventory (wraps 0 -> 1 -> 2 -> 0).
            730 => {
                o.page = (o.page + 1) % 3;
                true
            }
            // Crafting Table `Clear` pseudo-slot.
            750 => self.vr_clear_crafting_grid(),
            // Station `Close` pseudo-slot.
            751 => {
                *close_now = true;
                true
            }
            // `LecternMenu` buttons 1 (previous page) and 2 (next page).
            // ImmersiveMC shows two pages at a time, so a turn moves two.
            740 | 741 => {
                let Some((pages, page)) = self.vr_lectern_book(o.pos) else {
                    return false;
                };
                let next = slot == 741;
                if (next && page + 2 >= pages.len()) || (!next && page == 0) {
                    return false;
                }
                for _ in 0..if next {
                    2.min(pages.len() - 1 - page)
                } else {
                    2.min(page)
                } {
                    self.lectern_button((o.pos[0], o.pos[1], o.pos[2]), if next { 2 } else { 1 });
                }
                *TURN.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((std::time::Instant::now(), next));
                TURN_ACTIVE.store(true, Ordering::Release);
                true
            }
            // `BeaconScreen`'s power buttons, as `beacon_click` picks them.
            710..=715 => {
                let e = slot - 710;
                let levels = self.beacon_levels();
                let tier = super::beacon::EFFECTS[e].1;
                let primary = e < 5;
                if tier <= levels.min(if primary { 3 } else { 4 }) && (primary || levels >= 4) {
                    if primary {
                        if o.sel[1] != Some(e) {
                            o.sel[1] = None;
                        }
                        o.sel[0] = Some(e);
                    } else {
                        o.sel[1] = Some(e);
                    }
                    true
                } else {
                    false
                }
            }
            716 => {
                if self.beacon_levels() >= 4 && o.sel[0].is_some() {
                    o.sel[1] = o.sel[0];
                    true
                } else {
                    false
                }
            }
            717 => {
                // Grab beacon: only with a picture in hand, put into the beacon.
                if grab_beacon() && beacon_held().is_none() {
                    return false;
                }
                let paid = self.station.as_ref().is_some_and(|s| s.inputs[0].is_some());
                if paid && o.sel[0].is_some() {
                    self.confirm_beacon(o.sel);
                    self.close_container();
                    set_beacon_held(None);
                    true
                } else {
                    false
                }
            }
            _ => self.vr_container_swap(o.kind, slot, c, shift),
        }
    }

    /// What each pseudo slot says, and the other immersives' labels: (text, where).
    fn vr_immersive_texts(
        &self,
        open: Open,
        slots: &[Slot],
        hovered: &[bool],
    ) -> Vec<(String, [f64; 3])> {
        let mut out = Vec::new();
        let at = |id: usize| slots.iter().find(|x| x.id == id).map(|x| x.at);
        match open.kind {
            Container::Crafting => {
                if let Some(p) = at(750) {
                    out.push(("Clear".into(), p));
                }
            }
            // `immersivemc.immersive.anvil.levels_needed`.
            Container::Anvil => {
                let cost = self.station.as_ref().map_or(0, |s| s.anvil.cost);
                if cost > 0
                    && let Some(p) = at(650)
                {
                    out.push((format!("{cost} levels"), add(p, [0.0, 1.0, 0.0], 0.25)));
                }
            }
            Container::Enchanting => {
                // `textSupplier`: only on the offer looked at or touched, the levels above it and
                // the clue below; "no enchantment" where it has none.
                if let Some(s) = self.station.as_ref() {
                    for i in 0..3 {
                        let id = 700 + i;
                        let Some(idx) = slots.iter().position(|sl| sl.id == id) else {
                            continue;
                        };
                        if !hovered[idx] {
                            continue;
                        }
                        let p = slots[idx].at;
                        let cost = s.offers.costs[i];
                        if cost <= 0 {
                            let t = self.translate_with_fallback(
                                "immersivemc.immersive.etable.no_ench",
                                "No Enchantment!",
                            );
                            out.push((t, add(p, [0.0, 1.0, 0.0], -0.33)));
                            continue;
                        }
                        out.push((format!("{cost} ({})", i + 1), add(p, [0.0, 1.0, 0.0], 0.33)));
                        if let Some((eid, lvl)) = s.offers.clues[i].as_ref() {
                            let key = format!("enchantment.{}", eid.replace(':', "."));
                            out.push((
                                format!("{} {lvl}...?", self.translate_with_fallback(&key, eid)),
                                add(p, [0.0, 1.0, 0.0], -0.32),
                            ));
                        }
                    }
                }
            }
            // `ImmersiveBeacon.render` draws pictures, no text (`vr_beacon_images`).
            Container::Beacon => {}
            Container::Lectern => {
                // The pages' text is drawn flat on them (`vr_lectern_text`).
            }
            Container::Bag => {
                if let Some(p) = at(730) {
                    out.push((">".into(), p));
                }
            }
            _ => {}
        }
        if let Some(p) = at(751) {
            out.push(("X".into(), p));
        }
        out
    }

    /// `ChestHandler.swap` / `FurnaceHandler.swap` / `CraftingHandler.swap` as menu clicks:
    /// - `750` clears crafting grid slots `100..=108` via `QuickMove`.
    /// - `200` (Crafting/Bag output): `shift` quick-crafts all; otherwise crafts 1 result into
    ///   `hand` or inventory (dropping only if completely full) with `self.carried` always `None`.
    /// - `100..=108` / `100..=103`: `shift` places whole stack; otherwise places 1 item.
    /// - Other slots: `shift` quick-moves; otherwise merges or swaps.
    fn vr_container_swap(&mut self, kind: Container, slot: usize, c: usize, shift: bool) -> bool {
        use horizon_client::menu::Input;
        if slot == 750 {
            return self.vr_clear_crafting_grid();
        }
        let (hand, button) = if c == 1
            && self.visor_two_handed()
            && self.visor_offhand_slot().is_none()
            && self.slot_view(slot).is_some()
        {
            if let Some(s) = (0..9).find(|&s| s != self.selected && self.slot_view(s).is_none()) {
                self.visor.hotbar.slot_offhand = s as i32;
                (s, s as i32)
            } else {
                self.vr_immersive_hand_slot(c)
            }
        } else {
            self.vr_immersive_hand_slot(c)
        };
        let held = self.slot_view(hand).is_some();
        // `ETableHandler.swap` past the item slots: enchant with option `slot - 700`.
        if slot >= 700 {
            let need = (slot - 700) as u32 + 1;
            if self.slot_view(601).map_or(0, |l| l.count) < need
                && let Some(i) = (0..36).find(|&i| {
                    self.slot_view(i)
                        .is_some_and(|s| &*s.item == "minecraft:lapis_lazuli")
                })
            {
                let have = self.slot_view(601).map_or(0, |l| l.count);
                let mut ops = vec![(Some(i), 0, Input::Pickup)];
                ops.extend((have..need).map(|_| (Some(601), 1, Input::Pickup)));
                ops.push((Some(i), 0, Input::Pickup));
                let screen = std::mem::replace(&mut self.screen, super::Screen::Inventory);
                self.menu_ops(&ops);
                self.screen = screen;
            }
            self.click_enchant(slot - 700);
            return true;
        }
        let can_pickup = can_pickup_hand_slot(kind, hand);
        if matches!(kind, Container::Crafting | Container::Bag) && slot == 200 {
            if shift {
                let screen = std::mem::replace(&mut self.screen, super::Screen::Inventory);
                let ok = if self.remote.is_none() {
                    let before = self.craft_result();
                    self.click_inventory_slot(200, false, true);
                    before.is_some()
                } else {
                    self.menu_ops(&[(Some(200), 0, Input::QuickMove)])
                };
                self.screen = screen;
                return ok;
            }
            if self.remote.is_none() {
                let screen = std::mem::replace(&mut self.screen, super::Screen::Inventory);
                let before = self.craft_result();
                if before.is_some() {
                    self.click_inventory_slot(200, false, false);
                    if let Some(mut crafted) = self.carried.take() {
                        let mut deposited = false;
                        if hand < 36 || hand == 504 {
                            let max = horizon_client::menu::item_max_stack(
                                self.res.items(),
                                &crafted,
                            );
                            let target = self.slot_mut(hand);
                            match target {
                                None => {
                                    *target = Some(crafted.clone());
                                    crafted.count = 0;
                                    deposited = true;
                                }
                                Some(existing)
                                    if existing.same_item_same_components(&crafted)
                                        && existing.count < max =>
                                {
                                    let move_n = crafted.count.min(max - existing.count);
                                    existing.count += move_n;
                                    crafted.count -= move_n;
                                    deposited = move_n > 0;
                                }
                                _ => {}
                            }
                            if deposited {
                                self.hand_stack_replaced(if hand == 504 {
                                    super::shield::OFFHAND_SLOT
                                } else {
                                    hand
                                });
                                self.apply_equipment();
                            }
                        }
                        if crafted.count > 0 {
                            self.give_or_drop(crafted);
                        }
                    }
                }
                self.screen = screen;
                return before.is_some();
            }
            let Some(result) = self.slot_view(200) else {
                return false;
            };
            let max = horizon_client::menu::item_max_stack(self.res.items(), &result);
            let fits = |cur: Option<horizon_client::items::ItemStack>| match cur {
                None => true,
                Some(cur) => {
                    cur.same_item_same_components(&result)
                        && cur.count.saturating_add(result.count) <= max
                }
            };
            let dest = if can_pickup && fits(self.slot_view(hand)) {
                Some(hand)
            } else {
                (0..36)
                    .find(|&i| {
                        self.slot_view(i).is_some_and(|cur| {
                            cur.same_item_same_components(&result)
                                && cur.count.saturating_add(result.count) <= max
                        })
                    })
                    .or_else(|| (0..36).find(|&i| self.slot_view(i).is_none()))
            };
            let screen = std::mem::replace(&mut self.screen, super::Screen::Inventory);
            let ok = match dest {
                Some(d) => {
                    let ok = self.menu_ops(&[
                        (Some(200), 0, Input::Pickup),
                        (Some(d), 0, Input::Pickup),
                    ]);
                    if self.carried.is_some()
                        && let Some(empty) = (0..36).find(|&i| self.slot_view(i).is_none())
                    {
                        self.menu_ops(&[(Some(empty), 0, Input::Pickup)]);
                    }
                    ok
                }
                None => self.menu_ops(&[(Some(200), 0, Input::QuickMove)]),
            };
            self.screen = screen;
            return ok;
        }
        let ops: Vec<(Option<usize>, i32, Input)> = match (kind, slot) {
            (Container::Furnace, 302) | (_, 650) => {
                vec![(Some(slot), 0, Input::QuickMove)]
            }
            (Container::Crafting, 100..=108) | (Container::Bag, 100..=103)
                if held && can_pickup =>
            {
                let place_btn = if shift { 0 } else { 1 };
                vec![
                    (Some(hand), 0, Input::Pickup),
                    (Some(slot), place_btn, Input::Pickup),
                    (Some(hand), 0, Input::Pickup),
                ]
            }
            _ if shift => vec![(Some(slot), 0, Input::QuickMove)],
            // `SwapUtil.handleSwap` merges the same item into the slot: pick up, drop all on the
            // slot (it stacks), put the rest back.
            _ if held
                && can_pickup
                && self
                    .slot_view(slot)
                    .zip(self.slot_view(hand))
                    .is_some_and(|(s, h)| s.same_item_same_components(&h)) =>
            {
                vec![
                    (Some(hand), 0, Input::Pickup),
                    (Some(slot), 0, Input::Pickup),
                    (Some(hand), 0, Input::Pickup),
                ]
            }
            // `CrouchMode.SWAP_ALL`: standing puts one item in, crouching swaps the stacks.
            _ if held
                && can_pickup
                && im_settings().crouch == Crouch::SwapAll
                && !self.player.as_ref().is_some_and(|p| p.shift_key_down)
                && self.slot_view(slot).is_none() =>
            {
                vec![
                    (Some(hand), 0, Input::Pickup),
                    (Some(slot), 1, Input::Pickup),
                    (Some(hand), 0, Input::Pickup),
                ]
            }
            _ => vec![(Some(slot), button, Input::Swap)],
        };
        // A server's menu clicks are sent while its screen is up; it is, unseen.
        let screen = std::mem::replace(&mut self.screen, super::Screen::Inventory);
        let ok = self.menu_ops(&ops);
        self.screen = screen;
        ok
    }

    /// The open container's slot items, guides, bag model, and floating labels.
    /// Quest 3 fast idle path: zero mutex locks & zero allocations when no container is open
    /// and neither hand holds a written book or filled map.
    #[allow(dead_code)]
    pub(crate) fn vr_immersive_geometry(&mut self, camera: [f64; 3], out: &mut Vec<super::Vertex>) {
        if !im_active() {
            horizon_client::block_entity_render::set_vr_hidden_lectern(None);
            return;
        }
        let open_active = OPEN_ACTIVE.load(Ordering::Acquire);
        let data = self.vr_immersive_data();
        // Fast check for held book or filled map without touching any mutex.
        let has_held_visual = data.is_some()
            && (0..2).any(|c| {
                self.vr_hand_stack(c).is_some_and(|s| {
                    (im_on(Im::WrittenBook)
                        && (s.item.ends_with("written_book") || s.item.ends_with("writable_book")))
                        || super::maps::map_id(&s).is_some()
                })
            });
        if !open_active && !has_held_visual {
            horizon_client::block_entity_render::set_vr_hidden_lectern(None);
            return;
        }
        if has_held_visual && let Some(data) = data {
            if im_on(Im::WrittenBook)
                && let Some((c, book)) = (0..2).find_map(|c| self.vr_book_in(c).map(|b| (c, b)))
            {
                let page = BOOK_PAGE_ATOMIC.load(Ordering::Relaxed);
                let pages = super::books::view_pages(book.data());
                let (anchor, right) = self.vr_book_frame(&data, c);
                let page = page.min(pages.len().saturating_sub(1));
                let text = pages.get(page).map(|t| t.plain()).unwrap_or_default();
                let mut texts = Vec::with_capacity(17);
                let mut lines = vec![format!("{}/{}", page + 1, pages.len().max(1))];
                lines.extend(wrap(&text, 24).into_iter().take(14));
                for (i, l) in lines.into_iter().enumerate() {
                    texts.push((l, add(anchor, [0.0, 1.0, 0.0], 0.5 - 0.035 * i as f64)));
                }
                texts.push(("<".into(), add(anchor, right, -0.2)));
                texts.push((">".into(), add(anchor, right, 0.2)));
                self.vr_draw_texts(camera, &texts, 0.004, out);
            }
            // `HeldImageImmersive`: a held map shown big above the hand, facing the head.
            for c in 0..2 {
                let stack = self.vr_hand_stack(c);
                let Some(id) = stack.as_ref().and_then(super::maps::map_id) else {
                    continue;
                };
                let h = im_ctrl_pos(&data, c);
                let head = im_hmd_pos(&data);
                let at = glam::Vec3::new(
                    (h[0] - camera[0]) as f32,
                    (h[1] + 0.3 - camera[1]) as f32,
                    (h[2] - camera[2]) as f32,
                );
                let to = glam::Vec3::new((head[0] - h[0]) as f32, 0.0, (head[2] - h[2]) as f32)
                    .normalize_or(glam::Vec3::Z);
                let m = glam::Mat4::from_translation(at)
                    * glam::Mat4::from_quat(glam::Quat::from_rotation_arc(glam::Vec3::Z, to))
                    * glam::Mat4::from_scale(glam::Vec3::splat(1.2));
                let light = horizon_client::block_entity_render::vertex_light(0xFF);
                self.held_map(m, id, light, out);
            }
        }
        let Some(open) = open_now() else {
            horizon_client::block_entity_render::set_vr_hidden_lectern(None);
            return;
        };
        // The vanilla lectern book is skipped while ImmersiveMC's own is drawn.
        let lectern = (open.kind == Container::Lectern && self.vr_lectern_book(open.pos).is_some())
            .then_some(open.pos);
        horizon_client::block_entity_render::set_vr_hidden_lectern(lectern);
        let slots = self.vr_container_layout(open);
        if lectern.is_some() {
            // `BookDataRenderState.render`: the book model open 1.1, its pages turning.
            let bf = dir(self
                .vr_block_property(open.pos, "facing")
                .as_deref()
                .unwrap_or("south"));
            let f = lectern_frame(open.pos, bf);
            let o = glam::Vec3::new(
                (f.pos[0] - camera[0]) as f32,
                (f.pos[1] - camera[1]) as f32,
                (f.pos[2] - camera[2]) as f32,
            );
            let pose = glam::Mat4::from_translation(o)
                * glam::Mat4::from_rotation_y(-(f.yaw + std::f32::consts::FRAC_PI_2))
                * glam::Mat4::from_rotation_z(std::f32::consts::FRAC_PI_2 + f.pitch);
            let (p1, p2) = match lectern_turn() {
                Some((t, true)) => (0.0, 1.0 - t),
                Some((t, false)) => (t, 1.0),
                None => (0.0, 1.0),
            };
            let at = add(f.pos, [0.0, 1.0, 0.0], 0.2);
            let light = horizon_client::block_entity_render::vertex_light(self.world.light(
                at[0].floor() as i32,
                at[1].floor() as i32,
                at[2].floor() as i32,
            ));
            let mut sink = horizon_client::item_render::WorldSink {
                out: &mut *out,
                light,
                lights: Some(horizon_client::block_entity_render::diffuse_lights(
                    self.nether_lighting(),
                )),
                glint: self.glint(),
                tier: 0,
            };
            horizon_client::item_render::gui::submit_world_book(
                &self.pack.item_renderer,
                &self.gui.atlas.sprites,
                pose,
                1.1,
                p1,
                p2,
                &mut sink,
            );
            if p1 == 0.0 && p2 == 1.0 {
                self.vr_lectern_text(camera, open.pos, &f, light, out);
            }
        }
        if open.kind == Container::Bag {
            self.vr_backpack_geometry(camera, open, out);
        }
        if open.kind == Container::Beacon {
            self.vr_beacon_images(camera, open, &slots, out);
        }
        // F3+B (`renderHitbox` with entity hitboxes on): every hitbox, in white.
        if self.debug_entry("entity_hitboxes") {
            for s in slots.iter().filter(|s| s.hit > 0.0) {
                if let Some(obb) = s.obb(s.hit / 2.0) {
                    self.vr_outline_obb(camera, &obb, 0xFFFF_FFFF, out);
                } else {
                    self.vr_outline(camera, of_size(s.at, [s.hit; 3]), 0xFFFF_FFFF, out);
                }
            }
            for b in self.vr_lid_boxes(open) {
                self.vr_outline(camera, b, 0xFFFF_FFFF, out);
            }
            if matches!(
                self.vr_block_name(open.pos).trim_start_matches("minecraft:"),
                "chest" | "trapped_chest" | "ender_chest"
            ) {
                for b in self.vr_lid_obbs(open.pos) {
                    self.vr_outline_obb(camera, &b, 0xFFFF_FFFF, out);
                }
            }
        }
        let im = im_settings();
        let hands = data.map(|d| [im_ctrl_pos(&d, 0), im_ctrl_pos(&d, 1)]);
        let looked_main = if hands.is_none()
            || (im.right_click_vr
                && !self.vr_gui_owns_hand(0)
                && !self.vr_hotbar_wheel_open(0))
        {
            self.vr_hand_slot(0, &slots)
        } else {
            None
        };
        let looked_off = if hands.is_some()
            && !self.vr_gui_owns_hand(1)
            && !self.vr_hotbar_wheel_open(1)
        {
            self.vr_hand_slot(1, &slots)
        } else {
            None
        };
        let hovered: Vec<bool> = slots
            .iter()
            .map(|s| {
                looked_main == Some(s.id)
                    || looked_off == Some(s.id)
                    || hands.is_some_and(|h| h.iter().any(|h| s.contains_point(*h)))
            })
            .collect();
        let texts = self.vr_immersive_texts(open, &slots, &hovered);
        let mut counts = Vec::new();
        // `itemSpins`: `ticksExisted % 100 * 3.6` degrees.
        let spin = (self.started.elapsed().as_secs_f64() * 20.0 % 100.0 * 3.6).to_radians() as f32;
        for (s, &hover) in slots.iter().zip(&hovered) {
            let stack = if s.id >= 703 {
                None
            } else if s.id >= 700 {
                // `setExtraStorageConsumer`: the item (a book as an enchanted book), glinting where
                // that offer is; nothing when the table offers none.
                let costs = self.station.as_ref().map_or([0; 3], |st| st.offers.costs);
                self.slot_view(600)
                    .filter(|_| costs.iter().any(|&c| c > 0))
                    .map(|item| {
                        if &*item.item == "minecraft:book" {
                            return horizon_client::items::ItemStack::new(
                                "minecraft:enchanted_book",
                                1,
                            );
                        }
                        let mut shown = horizon_client::items::ItemStack::new(&item.item, 1);
                        if costs[s.id - 700] > 0 {
                            let glint = horizon_core::nbt::Tag::compound([(
                                "minecraft:enchantment_glint_override",
                                horizon_core::nbt::Tag::Byte(1),
                            )]);
                            (shown.damage, shown.extra) =
                                horizon_client::item_data::decode_components(Some(&glint));
                        }
                        shown
                    })
            } else {
                self.slot_view(s.id)
            };
            let Some(stack) = stack else {
                continue;
            };
            let o = glam::Vec3::new(
                (s.at[0] - camera[0]) as f32,
                (s.at[1] - camera[1]) as f32,
                (s.at[2] - camera[2]) as f32,
            );
            // `renderItem`: N 0, W 90, S 180, E 270 degrees about Y; UP lays it down 90 about X.
            let yaw = |d: [f64; 3]| glam::Mat4::from_rotation_y((-d[0]).atan2(-d[2]) as f32);
            let fixed = horizon_assets::item_model::DisplayContext::Fixed;
            let (rot, display, text_at) = match s.look {
                Look::Flat(d) => (
                    yaw(d) * glam::Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2),
                    fixed,
                    add(s.at, [0.0, 1.0, 0.0], 0.15),
                ),
                Look::BagFlat { look, down } => {
                    let g = |v: [f64; 3]| {
                        glam::Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32).normalize_or_zero()
                    };
                    let col1 = -g(look);
                    let col2 = g(down);
                    let col0 = col1.cross(col2).normalize_or_zero();
                    let col1 = col2.cross(col0).normalize_or_zero();
                    let rot = glam::Mat4::from_cols(
                        col0.extend(0.0),
                        col1.extend(0.0),
                        col2.extend(0.0),
                        glam::Vec4::W,
                    );
                    (rot, fixed, add(s.at, down, -0.15))
                }
                Look::FlatDown(d) => (
                    yaw(d) * glam::Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                    fixed,
                    add(s.at, [0.0, 1.0, 0.0], -0.15),
                ),
                Look::Upright(d) => (yaw(d), fixed, add(s.at, d, 0.15)),
                // `spinSomeImmersiveOutputs` off: the output stands still, turned to the player.
                Look::Spin if !im.spin_outputs => {
                    let to = [-f64::from(o.x), 0.0, -f64::from(o.z)];
                    (yaw([-to[0], 0.0, -to[2]]), fixed, s.at)
                }
                Look::Spin => (glam::Mat4::from_rotation_y(spin), fixed, s.at),
                Look::Face => {
                    let to = [-f64::from(o.x), 0.0, -f64::from(o.z)];
                    (
                        yaw([-to[0], 0.0, -to[2]]),
                        horizon_assets::item_model::DisplayContext::Ground,
                        s.at,
                    )
                }
            };
            let size = s.size * if hover { HOVER } else { 1.0 };
            let pose =
                glam::Mat4::from_translation(o) * glam::Mat4::from_scale(glam::Vec3::splat(size)) * rot;
            // Lit from the air in front of the face or above the top, not the block's inside.
            let lit = match s.look {
                Look::Upright(d) => add(s.at, d, 0.1),
                Look::BagFlat { down, .. } => add(s.at, down, -0.1),
                Look::FlatDown(_) => add(s.at, [0.0, 1.0, 0.0], -0.1),
                _ => add(s.at, [0.0, 1.0, 0.0], 0.1),
            };
            let light = horizon_client::block_entity_render::vertex_light(self.world.light(
                lit[0].floor() as i32,
                lit[1].floor() as i32,
                lit[2].floor() as i32,
            ));
            let state = self.resolve_item(&stack, display, None, 0);
            self.submit_item_world(&state, pose, light, out);
            if stack.count > 1 {
                counts.push((stack.count.to_string(), text_at));
            }
        }
        // Text, drawn directly into `out` via `block_entity_render::push_text` (zero HudBatch allocs).
        let unit = if open.kind == Container::Lectern {
            TEXT_PX as f32
        } else {
            0.008
        };
        self.vr_draw_texts(camera, &texts, unit, out);
        self.vr_draw_texts(camera, &counts, 0.004, out);
        self.vr_guide_geometry(camera, &slots, &hovered, out);
    }

    /// `ClientRenderSubscriber.renderItemGuide`: a translucent cube the hitbox's size at each
    /// empty input slot (CUBE), or its outline (OUTLINE); the slot a hand is in shows its
    /// outline in the selected colour. ALL guide vertices stay on `layer: 0`!
    fn vr_guide_geometry(
        &self,
        camera: [f64; 3],
        slots: &[Slot],
        hovered: &[bool],
        out: &mut Vec<super::Vertex>,
    ) {
        let s = im_settings();
        if s.guide == Guide::Off {
            return;
        }
        let Some(white) = self.gui.atlas.sprites.get("horizon/white").copied() else {
            return;
        };
        let uv = [(white.u0 + white.u1) / 2.0, (white.v0 + white.v1) / 2.0];
        let light = horizon_client::block_entity_render::vertex_light(0xFF);
        // The guide blends (`RenderTypes.entityTranslucent`).
        self.mark_translucent_entity(out.len(), "");
        let (color, selected, _) = s.guide_colors(self.started.elapsed().as_millis() as u64);
        // ARGB to the vertex's ABGR.
        let abgr = |c: u32| (c & 0xFF00_FF00) | (c >> 16 & 0xFF) | (c & 0xFF) << 16;
        const WORLD_AXES: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let mut cube = |c: [f64; 3], basis: [[f64; 3]; 3], half: [f64; 3], color: u32| {
            let o = [c[0] - camera[0], c[1] - camera[1], c[2] - camera[2]].map(|v| v as f32);
            let h = half.map(|v| v as f32);
            let ax = basis.map(|a| a.map(|v| v as f32));
            // Six faces, each from the bottom left round.
            for (axis, sign) in [
                (0, 1.0f32),
                (0, -1.0),
                (1, 1.0),
                (1, -1.0),
                (2, 1.0),
                (2, -1.0),
            ] {
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                for (a, b) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                    let s = sign * h[axis];
                    let su = a * h[u] * sign;
                    let sv = b * h[v];
                    let p = [
                        o[0] + ax[axis][0] * s + ax[u][0] * su + ax[v][0] * sv,
                        o[1] + ax[axis][1] * s + ax[u][1] * su + ax[v][1] * sv,
                        o[2] + ax[axis][2] * s + ax[u][2] * su + ax[v][2] * sv,
                    ];
                    out.push(super::Vertex {
                        normal: [0; 4],
                        pos: p,
                        uv,
                        layer: 0,
                        color: abgr(color),
                        light,
                        glint_uv: [0.0, 0.0],
                    });
                }
            }
        };
        for (slot, &hover) in slots.iter().zip(hovered) {
            if matches!(slot.id, 750 | 751) && slot.hit > 0.0 {
                let r = slot.hit / 2.0;
                let basis = slot.axes.unwrap_or(WORLD_AXES);
                let fill = match (slot.id, hover) {
                    (750, false) => 0x44FF_AA22,
                    (750, true) => 0x88FF_BB33,
                    (_, false) => 0x44EE_4444,
                    (_, true) => 0x88FF_5555,
                };
                cube(slot.at, basis, [r; 3], fill);
                if hover {
                    let t = 0.004;
                    for i in 0..3 {
                        for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                            let (u, v) = ((i + 1) % 3, (i + 2) % 3);
                            let p = add(add(slot.at, basis[u], a * r), basis[v], b * r);
                            let mut half = [t; 3];
                            half[i] = r + t;
                            cube(p, basis, half, selected);
                        }
                    }
                }
                continue;
            }
            // Only where an item can go and none is.
            if !slot.input || slot.hit <= 0.0 || self.slot_view(slot.id).is_some() {
                continue;
            }
            let size =
                slot.hit * f64::from(if hover { s.guide_selected_size } else { s.guide_size });
            let r = size / 2.0;
            let basis = slot.axes.unwrap_or(WORLD_AXES);
            if hover || s.guide == Guide::Outline {
                // The box's twelve edges, as thin bars (`renderHitbox`'s lines).
                let t = 0.004;
                for i in 0..3 {
                    for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                        let (u, v) = ((i + 1) % 3, (i + 2) % 3);
                        let p = add(add(slot.at, basis[u], a * r), basis[v], b * r);
                        let mut half = [t; 3];
                        half[i] = r + t;
                        cube(p, basis, half, if hover { selected } else { color });
                    }
                }
            } else {
                cube(slot.at, basis, [r; 3], color);
            }
        }
    }

    /// `ImmersiveBag.render`: cached `ModelPart`s (`OnceLock`) posed on the bag hand.
    fn vr_backpack_geometry(&self, camera: [f64; 3], open: Open, out: &mut Vec<super::Vertex>) {
        use horizon_client::block_entity_render::{Paint, draw_part};
        let im = im_settings();
        let mode = im.bag_mode;
        let (bag, bag_key) = match mode {
            BagMode::Bundle => (
                bundle_bag_model(),
                "immersivemc:immersive/bag/nahnotfox_bundle_bag",
            ),
            BagMode::BundleColorable => (
                bundle_bag_model(),
                "immersivemc:immersive/bag/nahnotfox_bundle_bag_colorable",
            ),
            BagMode::Original => (bucket_bag_model(false), "block/white_wool"),
            BagMode::OriginalLowDetail => (bucket_bag_model(true), "block/white_wool"),
        };
        let tint = if mode.colorable() {
            im.bag_color
        } else {
            0xFFFFFF
        };
        let table = bag_table_model();
        let sprites = &self.gui.atlas.sprites;
        let (Some(bag_tex), Some(table_tex)) = (
            sprites
                .get(bag_key)
                .or_else(|| sprites.get("horizon/white"))
                .copied(),
            sprites
                .get("immersivemc:immersive/bag/crafting")
                .or_else(|| sprites.get("horizon/white"))
                .copied(),
        ) else {
            return;
        };
        let f = self.vr_bag_frame(open);
        let lit = f.render;
        let light = horizon_client::block_entity_render::vertex_light(self.world.light(
            lit[0].floor() as i32,
            lit[1].floor() as i32,
            lit[2].floor() as i32,
        ));
        let lights = horizon_client::block_entity_render::diffuse_lights(self.nether_lighting());
        let g = |v: [f64; 3]| glam::Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32);
        // The hand's frame as Java's yaw / pitch / roll turn it: x left, y up, z forward.
        let left = g(f.right).normalize_or_zero() * -1.0;
        let up = g(f.down) * -1.0;
        let rot = glam::Mat4::from_cols(
            left.extend(0.0),
            up.extend(0.0),
            g(f.look).extend(0.0),
            glam::Vec4::W,
        );
        let o = g([
            f.render[0] - camera[0],
            f.render[1] - camera[1],
            f.render[2] - camera[2],
        ]);
        let m = glam::Mat4::from_translation(o)
            * glam::Mat4::from_scale(glam::Vec3::splat(0.5))
            * rot
            * glam::Mat4::from_rotation_z(std::f32::consts::PI)
            * glam::Mat4::from_translation(glam::Vec3::new(0.0, -3.0, 0.0));
        let paint = |sprite, tint| Paint {
            sprite,
            tint,
            light,
            lights,
            glow: None,
        };
        let none = |_: &str, _: &mut [f32; 9]| {};
        draw_part(bag, "root", m, &none, paint(bag_tex, tint), out);
        // `leftHanded` (a right-hand bag) puts the table on the other side.
        let side = if im.swap_bag_hand { -0.75 } else { 0.75 };
        draw_part(
            table,
            "root",
            m * glam::Mat4::from_translation(glam::Vec3::new(side, 0.25, 0.0)),
            &none,
            paint(table_tex, 0xFFFFFF),
            out,
        );
    }

    /// Lines of text at world points using direct `block_entity_render::push_text` (zero
    /// per-slot `HudBatch` or `Vec<Patch>` allocations on Quest 3).
    fn vr_draw_texts(
        &self,
        camera: [f64; 3],
        texts: &[(String, [f64; 3])],
        unit: f32,
        out: &mut Vec<super::Vertex>,
    ) {
        if texts.is_empty() {
            return;
        }
        let unit = unit * im_settings().text_scale;
        let light = horizon_client::block_entity_render::vertex_light(0xFF);
        let [view_yaw, view_pitch] = self.display_camera_angles();
        let (sy, cy) = (view_yaw.to_radians().sin(), view_yaw.to_radians().cos());
        let (sp, cp) = (view_pitch.to_radians().sin(), view_pitch.to_radians().cos());
        let forward = glam::Vec3::new(-sy * cp, -sp, cy * cp).normalize_or(glam::Vec3::Z);
        let right = forward.cross(glam::Vec3::Y).normalize_or(glam::Vec3::X);
        let up = right.cross(forward).normalize_or(glam::Vec3::Y);
        let font = &self.gui.atlas.font;
        let white = self.gui.atlas.sprites.get("horizon/white").copied();
        let style = horizon_client::text::Style::default();
        let away = forward * 0.002;
        for (text, p) in texts {
            if text.is_empty() {
                continue;
            }
            let width: f32 = text
                .chars()
                .map(|c| glyph_width(font, c, &style))
                .sum();
            let o = glam::Vec3::new(
                (p[0] - camera[0]) as f32,
                (p[1] - camera[1]) as f32,
                (p[2] - camera[2]) as f32,
            );
            // Translucent dark backdrop behind the glyphs (ABGR 0x3F00_0000).
            if let Some(wrect) = white {
                let uv = [(wrect.u0 + wrect.u1) * 0.5, (wrect.v0 + wrect.v1) * 0.5];
                let (x0, x1) = (-width * 0.5 - 1.0, width * 0.5 + 1.0);
                let (y0, y1) = (-1.0f32, 9.0f32);
                let base = o + away;
                let r = right * unit;
                let u = up * unit;
                let pts = [
                    (base + r * x0 - u * y1).to_array(),
                    (base + r * x1 - u * y1).to_array(),
                    (base + r * x1 - u * y0).to_array(),
                    (base + r * x0 - u * y0).to_array(),
                ];
                for pos in pts {
                    out.push(super::Vertex {
                        normal: [0; 4],
                        pos,
                        uv,
                        layer: 0,
                        color: 0x3F00_0000,
                        light,
                        glint_uv: [0.0, 0.0],
                    });
                }
            }
            let matrix = glam::Mat4::from_cols(
                (right * unit).extend(0.0),
                (-up * unit).extend(0.0),
                forward.extend(0.0),
                o.extend(1.0),
            );
            let run = horizon_client::block_entity_render::TextRun {
                matrix,
                x: -width * 0.5,
                y: 0.0,
                text,
                style: &style,
                color: 0xFFFF_FFFF,
                outline: 0,
                light,
                tier: 0,
            };
            horizon_client::block_entity_render::push_text(
                &|c| font.glyph_styled(c, &style),
                white,
                &run,
                out,
            );
        }
    }

    /// `AbstractDragImmersive.tick`: a hand moving from the start box into another box drags.
    fn vr_drag_tick(&mut self, data: VrData) -> horizon_client::Result<()> {
        if bypassed(self) {
            return Ok(());
        }
        let hands = [im_ctrl_pos(&data, 0), im_ctrl_pos(&data, 1)];
        // Blocks near either hand (door shapes reach 0.1 out of their block).
        let mut near: Vec<[i32; 3]> = Vec::new();
        for h in hands {
            let b = h.map(|v| v.floor() as i32);
            for d in [
                [0, 0, 0],
                [1, 0, 0],
                [-1, 0, 0],
                [0, 1, 0],
                [0, -1, 0],
                [0, 0, 1],
                [0, 0, -1],
            ] {
                let p = [b[0] + d[0], b[1] + d[1], b[2] + d[2]];
                if !near.contains(&p) {
                    near.push(p);
                }
            }
        }
        let old = std::mem::take(&mut im_state().grabbed);
        let mut kept = Vec::new();
        let mut actions = Vec::new();
        for pos in near {
            let Some(drag) = self.vr_drag_at(pos) else {
                continue;
            };
            let mut last = old
                .iter()
                .find(|(p, _)| *p == pos)
                .map_or([-1; 2], |(_, g)| *g);
            for (c, hand) in hands.iter().enumerate() {
                let grabbed = drag
                    .boxes
                    .iter()
                    .position(|b| contains(b, *hand))
                    .map_or(-1, |i| i as i8);
                let interactable = Some(grabbed) != drag.non_interactable;
                if last[c] == drag.start && grabbed > -1 && last[c] != grabbed && interactable {
                    actions.push((pos, drag.kind, c, grabbed));
                }
                if interactable {
                    last[c] = grabbed;
                }
            }
            if last != [-1; 2] {
                kept.push((pos, last));
            }
        }
        im_state().grabbed = kept;
        for (pos, kind, c, new) in actions {
            let uses = match kind {
                DragKind::Lever => 1,
                DragKind::Door | DragKind::Trapdoor => usize::from(new == 1),
                // `SetRepeaterPacket` needs ImmersiveMC's server; a use steps the delay by one.
                DragKind::Repeater => {
                    let now: i8 = self
                        .vr_block_property(pos, "delay")
                        .and_then(|d| d.parse().ok())
                        .unwrap_or(1);
                    (new + 1 - now).rem_euclid(4) as usize
                }
            };
            for _ in 0..uses {
                self.vr_immersive_use(pos, c)?;
            }
            if uses > 0 {
                rumble(c, 250);
            }
        }
        Ok(())
    }

    /// ImmersiveMC's `UsePacket`: a use on the block's center, as a click on it would.
    fn vr_immersive_use(&mut self, pos: [i32; 3], c: usize) -> horizon_client::Result<()> {
        let hit = super::Hit {
            pos,
            face: [0, 1, 0],
            point: [pos[0] as f64 + 0.5, pos[1] as f64 + 0.5, pos[2] as f64 + 0.5],
            inside: true,
        };
        OWN_USE.store(true, Ordering::Relaxed);
        let r = self.vr_use_on(hit, if c == 0 { Hand::Main } else { Hand::Off });
        OWN_USE.store(false, Ordering::Relaxed);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trip() {
        let mut b = vec![1];
        b.extend_from_slice(&123i32.to_be_bytes());
        let json = "x".repeat(200);
        put_utf(&mut b, &json);
        assert_eq!(read_config(&b), Some((123, json.clone())));
        let reply = config_reply(123, &json);
        assert_eq!(&reply[..4], &IMC_CONFIG.to_be_bytes());
        assert_eq!(read_config(&reply[4..]), Some((123, json)));
    }

    #[test]
    fn wrap_and_ray() {
        assert_eq!(wrap("aa bb cc", 5), ["aa bb", "cc"]);
        let b = [[1.0, -0.5, -0.5], [2.0, 0.5, 0.5]];
        assert_eq!(ray_box([0.0; 3], [1.0, 0.0, 0.0], 4.0, &b), Some(1.0));
        assert_eq!(ray_box([0.0; 3], [-1.0, 0.0, 0.0], 4.0, &b), None);
        assert!(
            throwable("minecraft:snowball")
                && throwable("minecraft:egg")
                && !throwable("minecraft:pig_spawn_egg")
        );
    }

    #[test]
    fn closed_door_north_is_at_the_south_edge() {
        let b = side_slab([0, 0, 0], "north");
        assert!(contains(&b, [0.5, 0.5, 0.9]) && !contains(&b, [0.5, 0.5, 0.5]));
        assert_eq!(ccw("north"), "west");
        assert_eq!(cw("west"), "north");
    }

    #[test]
    fn bag_frame_basis_and_oriented_slot_obb() {
        let rot = glam::Mat3::from_rotation_y(std::f32::consts::FRAC_PI_4)
            * glam::Mat3::from_rotation_x(0.4);
        let v = |x: glam::Vec3| [f64::from(x.x), f64::from(x.y), f64::from(x.z)];
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let cross = |a: [f64; 3], b: [f64; 3]| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        };
        for sign in [1.0, -1.0] {
            let f = BagFrame {
                render: [0.0; 3],
                top: [0.0; 3],
                look: v(rot * glam::Vec3::NEG_Z),
                down: v(rot * glam::Vec3::NEG_Y),
                right: v(rot * glam::Vec3::X).map(|x| x * 0.25 * sign),
            };
            let b = f.basis();
            for a in b {
                assert!((dot(a, a) - 1.0).abs() < 1e-6);
            }
            assert!(dot(b[0], b[1]).abs() < 1e-6);
            assert!(dot(b[1], b[2]).abs() < 1e-6);
            assert!(dot(b[0], b[2]).abs() < 1e-6);
            assert!(dot(cross(b[0], b[1]), b[2]) > 0.9999);
        }
        let yaw45 = glam::Mat3::from_rotation_y(std::f32::consts::FRAC_PI_4);
        let f = BagFrame {
            render: [0.0; 3],
            top: [0.0; 3],
            look: v(yaw45 * glam::Vec3::NEG_Z),
            down: v(yaw45 * glam::Vec3::NEG_Y),
            right: v(yaw45 * glam::Vec3::X).map(|x| x * 0.25),
        };
        let basis = f.basis();
        let slot = Slot {
            id: 9,
            at: [0.0; 3],
            hit: 0.1,
            size: BAG,
            look: Look::BagFlat {
                look: f.look,
                down: f.down,
            },
            input: true,
            axes: Some(basis),
        };
        let inside_p = add(add([0.0; 3], basis[0], 0.045), basis[1], 0.045);
        assert!(slot.contains_point(inside_p));
        // World-aligned corner inside an unrotated 0.1 AABB, but 0.0636 > 0.05 along the rotated axis.
        assert!(!slot.contains_point([0.045, 0.0, 0.045]));
        assert!(slot.ray_hit([0.0, 1.0, 0.0], [0.0, -1.0, 0.0], 5.0).is_some());
        assert!(slot.ray_hit([0.045, 1.0, 0.045], [0.0, -1.0, 0.0], 5.0).is_none());
    }

    #[test]
    fn chest_page_cycles_and_wraps() {
        assert_eq!(next_chest_page(0, 27), Some(1));
        assert_eq!(next_chest_page(1, 27), Some(2));
        assert_eq!(next_chest_page(2, 27), Some(0));
        assert_eq!(next_chest_page(2, 54), Some(0));
        assert_eq!(next_chest_page(0, 5), None);
        assert_eq!(next_chest_page(0, 0), None);
    }

    #[test]
    fn crafting_drag_bit_bounds() {
        assert_eq!(crafting_drag_bit(Container::Crafting, 100), Some(1));
        assert_eq!(crafting_drag_bit(Container::Crafting, 108), Some(1 << 8));
        assert_eq!(crafting_drag_bit(Container::Crafting, 200), None);
        assert_eq!(crafting_drag_bit(Container::Bag, 100), Some(1));
        assert_eq!(crafting_drag_bit(Container::Bag, 103), Some(1 << 3));
        assert_eq!(crafting_drag_bit(Container::Bag, 104), None);
        assert_eq!(crafting_drag_bit(Container::Bag, 9), None);
        assert_eq!(crafting_drag_bit(Container::Bag, 730), None);
        assert_eq!(crafting_drag_bit(Container::Chest, 100), None);
    }

    #[test]
    fn bag_cycle_slot_clear_of_grid() {
        let right = [0.25, 0.0, 0.0];
        let lo_center = right[0] * -0.375;
        let bag_rim = -right[0];
        let cycle_center = add([0.0; 3], right, -1.5)[0];
        let cycle_half = 0.12 / 2.0;
        let lo_half = 0.1 / 2.0;
        assert!(cycle_center + cycle_half < bag_rim);
        assert!(cycle_center + cycle_half < lo_center - lo_half);
    }

    #[test]
    fn offhand_slot_resolution_two_handed_and_vanilla() {
        assert_eq!(resolve_hand_slot(0, 3, true, Some(5)), (3, 3));
        assert_eq!(resolve_hand_slot(0, 3, false, None), (3, 3));
        assert_eq!(resolve_hand_slot(1, 3, true, Some(5)), (5, 5));
        assert_eq!(resolve_hand_slot(1, 3, true, None), (504, 40));
        assert_eq!(resolve_hand_slot(1, 3, false, Some(5)), (504, 40));
    }

    #[test]
    fn double_chest_peer_pos_matches_both_halves() {
        assert_eq!(double_chest_peer_pos([0, 64, 0], "north", "single"), None);
        let right = double_chest_peer_pos([0, 64, 0], "north", "right");
        assert_eq!(right, Some([-1, 64, 0]));
        assert_eq!(
            double_chest_peer_pos(right.unwrap(), "north", "left"),
            Some([0, 64, 0])
        );
        let south_right = double_chest_peer_pos([10, 64, 10], "south", "right");
        assert_eq!(south_right, Some([11, 64, 10]));
        assert_eq!(
            double_chest_peer_pos(south_right.unwrap(), "south", "left"),
            Some([10, 64, 10])
        );
    }

    #[test]
    fn pickup_hand_slot_guard_allows_504_only_in_bag() {
        assert!(!can_pickup_hand_slot(Container::Chest, 504));
        assert!(!can_pickup_hand_slot(Container::Crafting, 504));
        assert!(!can_pickup_hand_slot(Container::Furnace, 504));
        assert!(can_pickup_hand_slot(Container::Bag, 504));
        for kind in [
            Container::Chest,
            Container::Crafting,
            Container::Furnace,
            Container::Bag,
        ] {
            for slot in 0..9 {
                assert!(can_pickup_hand_slot(kind, slot));
            }
        }
    }

    #[test]
    fn vanilla_menu_block_classification() {
        for block in [
            "minecraft:chest",
            "minecraft:trapped_chest",
            "minecraft:ender_chest",
            "minecraft:barrel",
            "minecraft:white_shulker_box",
            "minecraft:hopper",
            "minecraft:furnace",
            "minecraft:smoker",
            "minecraft:blast_furnace",
            "minecraft:crafting_table",
            "minecraft:brewing_stand",
            "minecraft:anvil",
            "minecraft:chipped_anvil",
            "minecraft:damaged_anvil",
            "minecraft:smithing_table",
            "minecraft:grindstone",
            "minecraft:enchanting_table",
            "minecraft:beacon",
            "minecraft:lectern",
            "minecraft:dispenser",
            "minecraft:dropper",
            "minecraft:crafter",
            "minecraft:loom",
            "minecraft:stonecutter",
            "minecraft:cartography_table",
        ] {
            assert!(is_vanilla_menu_block(block), "{block}");
        }
        for block in [
            "minecraft:stone",
            "minecraft:sand",
            "minecraft:oak_leaves",
            "minecraft:oak_planks",
        ] {
            assert!(!is_vanilla_menu_block(block), "{block}");
        }
    }

    #[test]
    fn bag_reach_zone_covers_behind_back_and_over_shoulder() {
        let head = [0.0, 1.6, 0.0];
        let fwd = glam::Vec3::new(0.0, 0.0, -1.0); // looking north (-Z), behind is +Z
        // Behind lower back
        let lower_back = [-0.15, 1.2, 0.25];
        assert!(bag_reach_zone(Reach::BehindBack, head, fwd, lower_back));
        assert!(bag_reach_zone(Reach::Both, head, fwd, lower_back));
        assert!(!bag_reach_zone(Reach::OverShoulder, head, fwd, lower_back));
        // Over shoulder / behind from above head
        let over_shoulder = [-0.20, 1.95, 0.12];
        assert!(bag_reach_zone(Reach::OverShoulder, head, fwd, over_shoulder));
        assert!(bag_reach_zone(Reach::Both, head, fwd, over_shoulder));
        assert!(!bag_reach_zone(Reach::BehindBack, head, fwd, over_shoulder));
        // In front of face or way out to the side should not trigger
        assert!(!bag_reach_zone(Reach::Both, head, fwd, [-0.15, 1.4, -0.35]));
        assert!(!bag_reach_zone(Reach::Both, head, fwd, [-0.75, 1.4, 0.20]));
        assert!(!bag_reach_zone(Reach::None, head, fwd, lower_back));
    }

    #[test]
    fn bag_grip_yields_to_wrist_inventory_menus_and_captured_grip() {
        use horizon_hooks::vr::VrCapturedButtons;
        let none = [VrCapturedButtons::default(); 2];
        assert!(bag_grip_allowed(true, false, false, false, false, none, 1));
        assert!(!bag_grip_allowed(false, false, false, false, false, none, 1));
        assert!(!bag_grip_allowed(true, true, false, false, false, none, 1));
        assert!(!bag_grip_allowed(true, false, true, false, false, none, 1));
        assert!(!bag_grip_allowed(true, false, false, true, false, none, 1));
        assert!(!bag_grip_allowed(true, false, false, false, true, none, 1));
        let mut main_grip = none;
        main_grip[0].grip = true;
        assert!(!bag_grip_allowed(true, false, false, false, false, main_grip, 1));
        assert!(!bag_grip_allowed(true, false, false, false, false, main_grip, 0));
        let mut off_suppress = none;
        off_suppress[1].suppress_hotbar_wheel = true;
        assert!(!bag_grip_allowed(true, false, false, false, false, off_suppress, 1));
    }

    #[test]
    fn cached_bag_models_are_reused_by_pointer() {
        assert!(std::ptr::eq(bundle_bag_model(), bundle_bag_model()));
        assert!(std::ptr::eq(bucket_bag_model(false), bucket_bag_model(false)));
        assert!(std::ptr::eq(bucket_bag_model(true), bucket_bag_model(true)));
        assert!(std::ptr::eq(bag_table_model(), bag_table_model()));
    }

    #[test]
    fn empty_output_slot_hit_is_gated_to_zero() {
        assert_eq!(output_slot_hit(false, 0.26), 0.0);
        assert_eq!(output_slot_hit(true, 0.26), 0.26);
        assert_eq!(output_slot_hit(false, f64::from(FURNACE) / 1.5), 0.0);
        let empty = Slot {
            id: 200,
            at: [0.0, 1.42, 0.0],
            hit: output_slot_hit(false, 0.26),
            size: CRAFTING * 2.4,
            look: Look::Spin,
            input: false,
            axes: None,
        };
        assert!(!empty.contains_point([0.0, 1.42, 0.0]));
        assert_eq!(empty.ray_hit([0.0, 2.0, 0.0], [0.0, -1.0, 0.0], 5.0), None);
    }

    #[test]
    fn crafting_clear_emitted_only_when_inputs_occupied() {
        assert!(!should_emit_crafting_clear(false));
        assert!(should_emit_crafting_clear(true));
    }

    #[test]
    fn release_neutral_guards_hold_until_button_release() {
        use horizon_hooks::vr::VrCapturedButtons;
        let btn = |trigger: f32, secondary: bool, grip: f32| headset::HandButtons {
            trigger,
            grip,
            primary: false,
            secondary,
            stick_click: false,
        };
        let mut g = ReleaseGuards::default();
        // Sweeping over a slot with buttons released never arms guards.
        let mut cap = [VrCapturedButtons::default(); 2];
        cap[0].trigger = true;
        cap[0].secondary = true;
        g.update(&mut cap, [btn(0.0, false, 0.0), btn(0.0, false, 0.0)]);
        assert!(!g.any_armed());

        // Pressing RT, B, Grip on main and LT on off arms all respective guards.
        let mut cap = [VrCapturedButtons::default(); 2];
        cap[0].trigger = true;
        cap[0].secondary = true;
        cap[0].grip = true;
        cap[1].trigger = true;
        g.update(&mut cap, [btn(0.8, true, 0.9), btn(0.7, false, 0.0)]);
        assert!(g.any_armed());

        // After leaving the slot/closing station (empty raw cap), guards keep capturing above thresholds.
        let mut cap = [VrCapturedButtons::default(); 2];
        g.update(&mut cap, [btn(0.20, true, 0.35), btn(0.16, false, 0.0)]);
        assert!(cap[0].trigger && cap[0].secondary && cap[0].grip && cap[0].suppress_hotbar_wheel);
        assert!(cap[1].trigger);

        // Releasing below thresholds clears every guard cleanly.
        let mut cap = [VrCapturedButtons::default(); 2];
        g.update(&mut cap, [btn(0.15, false, 0.30), btn(0.10, false, 0.0)]);
        assert!(!g.any_armed());
        assert!(!cap[0].trigger && !cap[0].secondary && !cap[0].grip && !cap[0].suppress_hotbar_wheel);
        assert!(!cap[1].trigger);
    }
}
