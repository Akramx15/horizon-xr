//! Verified `258x156` VisorEssentials / VEQ wrist inventory layout on a
//! `640x360` logical canvas (`GuiScale = 2` on `1280x720` swapchain).
//!
//! Slot IDs follow Horizon's internal numbering verbatim (top-down armor!):
//! - Armor: `500` Helm, `501` Chest, `502` Legs, `503` Boots
//! - Offhand: `504`
//! - Hotbar (3x3 wheel): `0..=8`
//! - 2x2 Crafting grid: `100..=103`
//! - Crafting output: `200`
//! - Main inventory (9x3): `9..=35`

use crate::config::VisorEssentialsConfig;

pub const GUI_SCALE: u32 = 2;
pub const LOGICAL_W: f32 = 640.0;
pub const LOGICAL_H: f32 = 360.0;
pub const PANEL_W: f32 = 258.0;
pub const PANEL_H: f32 = 156.0;
pub const LEFT_POS: f32 = 191.0; // (640 - 258) / 2
pub const TOP_POS: f32 = 102.0; // (360 - 156) / 2

/// Exact VEQ physical density: `1.5 * scale * (640 / 504)`.
/// At `scale = 0.5`: `0.952381 x 0.535714 m`, making the `258px` panel `~0.384 m` wide.
pub const WIDTH_ROOM_PER_SCALE: f32 = 1.5 * (LOGICAL_W / 504.0);
pub const HEIGHT_ROOM_PER_SCALE: f32 = WIDTH_ROOM_PER_SCALE * (LOGICAL_H / LOGICAL_W);

pub const SLOT_HIT_SIZE: f32 = 18.0;
pub const PLAYER_PREVIEW_REL: [f32; 4] = [26.0, 8.0, 49.0, 70.0];
pub const OFFHAND_FRAME_REL: [f32; 4] = [75.0, 61.0, 18.0, 18.0];
pub const OFFHAND_FILL_ARGB: u32 = 0xFF37_3737;
pub const OFFHAND_OUTLINE_ARGB: u32 = 0xFF8B_8B8B;

pub const QA_SIZE: f32 = 20.0;
pub const QA_GAP: f32 = 2.0;
pub const QA_PITCH: f32 = QA_SIZE + QA_GAP;
pub const MAX_QUICK_ACTIONS: usize = 12;

/// Bottom status HUD strip relative to `(LEFT_POS, TOP_POS)`.
pub const STATUS_BOTTOM_REL: [f32; 4] = [42.0, 155.0, 174.0, 33.0];
/// Top status HUD strip (e.g. XP bar) relative to `(LEFT_POS, TOP_POS)`.
pub const STATUS_TOP_REL: [f32; 4] = [42.0, -16.0, 174.0, 16.0];

/// Potion effects anchor X offset from `LEFT_POS`, and full card width.
pub const POTION_OFFSET_X: f32 = 260.0;
pub const POTION_MAX_WIDTH: f32 = 120.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotDef {
    pub id: u16,
    /// Panel-relative X coordinate of the 16x16 item sprite.
    pub x: f32,
    /// Panel-relative Y coordinate of the 16x16 item sprite.
    pub y: f32,
}

/// All 46 wrist inventory slots in deterministic draw order.
pub const SLOTS: [SlotDef; 46] = [
    // Armor (top-down: 500=Helm, 501=Chest, 502=Legs, 503=Boots)
    SlotDef {
        id: 500,
        x: 8.0,
        y: 8.0,
    },
    SlotDef {
        id: 501,
        x: 8.0,
        y: 26.0,
    },
    SlotDef {
        id: 502,
        x: 8.0,
        y: 44.0,
    },
    SlotDef {
        id: 503,
        x: 8.0,
        y: 62.0,
    },
    // Offhand
    SlotDef {
        id: 504,
        x: 76.0,
        y: 62.0,
    },
    // 3x3 Hotbar wheel (0 center, 1..=8 clockwise starting N)
    SlotDef {
        id: 0,
        x: 121.0,
        y: 38.0,
    },
    SlotDef {
        id: 1,
        x: 121.0,
        y: 11.0,
    },
    SlotDef {
        id: 2,
        x: 148.0,
        y: 11.0,
    },
    SlotDef {
        id: 3,
        x: 148.0,
        y: 38.0,
    },
    SlotDef {
        id: 4,
        x: 148.0,
        y: 65.0,
    },
    SlotDef {
        id: 5,
        x: 121.0,
        y: 65.0,
    },
    SlotDef {
        id: 6,
        x: 94.0,
        y: 65.0,
    },
    SlotDef {
        id: 7,
        x: 94.0,
        y: 38.0,
    },
    SlotDef {
        id: 8,
        x: 94.0,
        y: 11.0,
    },
    // 2x2 Crafting grid
    SlotDef {
        id: 100,
        x: 181.0,
        y: 26.0,
    },
    SlotDef {
        id: 101,
        x: 199.0,
        y: 26.0,
    },
    SlotDef {
        id: 102,
        x: 181.0,
        y: 44.0,
    },
    SlotDef {
        id: 103,
        x: 199.0,
        y: 44.0,
    },
    // Crafting output
    SlotDef {
        id: 200,
        x: 237.0,
        y: 36.0,
    },
    // 9x3 Main inventory (9..=35): x = 49 + col*18, y = 96 + row*18
    SlotDef {
        id: 9,
        x: 49.0,
        y: 96.0,
    },
    SlotDef {
        id: 10,
        x: 67.0,
        y: 96.0,
    },
    SlotDef {
        id: 11,
        x: 85.0,
        y: 96.0,
    },
    SlotDef {
        id: 12,
        x: 103.0,
        y: 96.0,
    },
    SlotDef {
        id: 13,
        x: 121.0,
        y: 96.0,
    },
    SlotDef {
        id: 14,
        x: 139.0,
        y: 96.0,
    },
    SlotDef {
        id: 15,
        x: 157.0,
        y: 96.0,
    },
    SlotDef {
        id: 16,
        x: 175.0,
        y: 96.0,
    },
    SlotDef {
        id: 17,
        x: 193.0,
        y: 96.0,
    },
    SlotDef {
        id: 18,
        x: 49.0,
        y: 114.0,
    },
    SlotDef {
        id: 19,
        x: 67.0,
        y: 114.0,
    },
    SlotDef {
        id: 20,
        x: 85.0,
        y: 114.0,
    },
    SlotDef {
        id: 21,
        x: 103.0,
        y: 114.0,
    },
    SlotDef {
        id: 22,
        x: 121.0,
        y: 114.0,
    },
    SlotDef {
        id: 23,
        x: 139.0,
        y: 114.0,
    },
    SlotDef {
        id: 24,
        x: 157.0,
        y: 114.0,
    },
    SlotDef {
        id: 25,
        x: 175.0,
        y: 114.0,
    },
    SlotDef {
        id: 26,
        x: 193.0,
        y: 114.0,
    },
    SlotDef {
        id: 27,
        x: 49.0,
        y: 132.0,
    },
    SlotDef {
        id: 28,
        x: 67.0,
        y: 132.0,
    },
    SlotDef {
        id: 29,
        x: 85.0,
        y: 132.0,
    },
    SlotDef {
        id: 30,
        x: 103.0,
        y: 132.0,
    },
    SlotDef {
        id: 31,
        x: 121.0,
        y: 132.0,
    },
    SlotDef {
        id: 32,
        x: 139.0,
        y: 132.0,
    },
    SlotDef {
        id: 33,
        x: 157.0,
        y: 132.0,
    },
    SlotDef {
        id: 34,
        x: 175.0,
        y: 132.0,
    },
    SlotDef {
        id: 35,
        x: 193.0,
        y: 132.0,
    },
];

/// Returns `(width_room, height_room)` in unscaled room metres for a pose profile `scale`.
pub fn quad_size_room(scale: f32) -> (f32, f32) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        0.5
    };
    (WIDTH_ROOM_PER_SCALE * s, HEIGHT_ROOM_PER_SCALE * s)
}

/// Returns `[x, y, w, h]` relative to `(LEFT_POS, TOP_POS)` for quick-action slot `index`.
pub fn quick_action_rect_rel(index: usize) -> Option<[f32; 4]> {
    if index >= MAX_QUICK_ACTIONS {
        return None;
    }
    let col = index / 3;
    let row = index % 3;
    let x = match col {
        0 => 20.0,
        1 => 218.0,
        2 => -2.0,
        3 => 240.0,
        _ => return None,
    };
    let y = 90.0 + row as f32 * QA_PITCH;
    Some([x, y, QA_SIZE, QA_SIZE])
}

pub fn uv_to_gui(u: f32, v: f32) -> [f32; 2] {
    [u * LOGICAL_W, v * LOGICAL_H]
}

/// Returns the internal Horizon slot ID under canvas-space `(gx, gy)`, using `18x18` hit boxes.
pub fn slot_at(gx: f32, gy: f32) -> Option<u16> {
    let px = gx - LEFT_POS;
    let py = gy - TOP_POS;
    for slot in SLOTS {
        let left = slot.x - 1.0;
        let top = slot.y - 1.0;
        if px >= left && px < left + SLOT_HIT_SIZE && py >= top && py < top + SLOT_HIT_SIZE {
            return Some(slot.id);
        }
    }
    None
}

/// Returns the quick-action index under canvas-space `(gx, gy)` for `count` active buttons.
pub fn quick_action_at(gx: f32, gy: f32, count: usize) -> Option<usize> {
    let px = gx - LEFT_POS;
    let py = gy - TOP_POS;
    let limit = count.min(MAX_QUICK_ACTIONS);
    for idx in 0..limit {
        if let Some([x, y, w, h]) = quick_action_rect_rel(idx)
            && px >= x
            && px < x + w
            && py >= y
            && py < y + h
        {
            return Some(idx);
        }
    }
    None
}

/// Conservative canvas-space content bounds `[min_x, min_y, max_x, max_y]` covering the
/// `258x156` panel plus active quick actions, status HUD strips, and potion card region.
pub fn content_bounds(cfg: &VisorEssentialsConfig) -> [f32; 4] {
    let mut min_x = LEFT_POS;
    let mut min_y = TOP_POS;
    let mut max_x = LEFT_POS + PANEL_W;
    let mut max_y = TOP_POS + PANEL_H;

    let qa_count = cfg.active_quick_action_count();
    for idx in 0..qa_count {
        if let Some([x, y, w, h]) = quick_action_rect_rel(idx) {
            min_x = min_x.min(LEFT_POS + x);
            min_y = min_y.min(TOP_POS + y);
            max_x = max_x.max(LEFT_POS + x + w);
            max_y = max_y.max(TOP_POS + y + h);
        }
    }

    if cfg.show_status_hud {
        for [x, y, w, h] in [STATUS_TOP_REL, STATUS_BOTTOM_REL] {
            min_x = min_x.min(LEFT_POS + x);
            min_y = min_y.min(TOP_POS + y);
            max_x = max_x.max(LEFT_POS + x + w);
            max_y = max_y.max(TOP_POS + y + h);
        }
    }

    if cfg.show_potion_effects {
        max_x = max_x.max(LEFT_POS + POTION_OFFSET_X + POTION_MAX_WIDTH);
    }

    [
        min_x.max(0.0),
        min_y.max(0.0),
        max_x.min(LOGICAL_W),
        max_y.min(LOGICAL_H),
    ]
}

/// Normalized UV content bounds `[min_u, min_v, max_u, max_v]` on the `640x360` quad.
pub fn content_uv_bounds(cfg: &VisorEssentialsConfig) -> [f32; 4] {
    let [min_x, min_y, max_x, max_y] = content_bounds(cfg);
    [
        min_x / LOGICAL_W,
        min_y / LOGICAL_H,
        max_x / LOGICAL_W,
        max_y / LOGICAL_H,
    ]
}

pub fn is_inside_content(gx: f32, gy: f32, cfg: &VisorEssentialsConfig) -> bool {
    let [min_x, min_y, max_x, max_y] = content_bounds(cfg);
    gx >= min_x && gx <= max_x && gy >= min_y && gy <= max_y
}

pub fn is_inside_canvas(gx: f32, gy: f32) -> bool {
    (0.0..LOGICAL_W).contains(&gx) && (0.0..LOGICAL_H).contains(&gy)
}
