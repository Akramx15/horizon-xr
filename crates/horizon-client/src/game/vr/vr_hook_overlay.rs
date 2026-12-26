//! Renders an active `horizon_hooks::vr` wrist-inventory overlay onto `OVERLAY_WRIST_INVENTORY`
//! (`1280x720` rendered at `GuiScale = 2` -> `640x360` logical pixels) while staying in
//! `Screen::Playing`.

use super::{Game, HudBatch};
use horizon_client::hud::GuiScale;
use horizon_client::hud::rgba;
use horizon_client::hud_layout::abgr;
use horizon_client::{headset, inventory_effects};
use horizon_hooks::vr::VrOverlayCanvas;

/// Fixed logical scale for independent wrist-inventory overlays (`1280x720` -> `640x360`).
const WRIST_GUI_SCALE: GuiScale = GuiScale {
    requested: 2,
    unicode: false,
};

struct HookCanvas<'a, 'b> {
    game: &'a mut Game<'b>,
    batch: &'a mut HudBatch,
}

impl HookCanvas<'_, '_> {
    fn draw_nine_icon_row(
        &mut self,
        x: f32,
        y: f32,
        value: f32,
        max_value: f32,
        empty: &str,
        half: &str,
        full: &str,
    ) {
        let icons = (max_value / 2.0).ceil().clamp(1.0, 10.0) as i32;
        let scaled = (value * (icons as f32 * 2.0) / max_value.max(1.0)).round() as i32;
        for i in 0..icons {
            let ix = x + i as f32 * 8.0;
            self.batch.sprite(&self.game.gui.atlas, empty, ix, y);
            let threshold = i * 2 + 1;
            if scaled > threshold {
                self.batch.sprite(&self.game.gui.atlas, full, ix, y);
            } else if scaled == threshold {
                self.batch.sprite(&self.game.gui.atlas, half, ix, y);
            }
        }
    }
}

impl VrOverlayCanvas for HookCanvas<'_, '_> {
    fn size(&self) -> (f32, f32) {
        (self.batch.width, self.batch.height)
    }

    fn fill(&mut self, [x, y, w, h]: [f32; 4], argb: u32) {
        self.batch
            .fill(&self.game.gui.atlas, x, y, w, h, abgr(argb));
    }

    fn outline(&mut self, [x, y, w, h]: [f32; 4], argb: u32) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let color = abgr(argb);
        let atlas = &self.game.gui.atlas;
        self.batch.fill(atlas, x, y, w, 1.0, color);
        if h > 1.0 {
            self.batch.fill(atlas, x, y + h - 1.0, w, 1.0, color);
        }
        if h > 2.0 {
            self.batch.fill(atlas, x, y + 1.0, 1.0, h - 2.0, color);
            if w > 1.0 {
                self.batch
                    .fill(atlas, x + w - 1.0, y + 1.0, 1.0, h - 2.0, color);
            }
        }
    }

    fn sprite(
        &mut self,
        name: &str,
        [x, y, w, h]: [f32; 4],
        src: Option<[f32; 4]>,
        tex_size: Option<[f32; 2]>,
        tint: u32,
    ) {
        let color = abgr(tint);
        let atlas = &self.game.gui.atlas;
        match (src, tex_size) {
            (Some(src), Some(ts)) => {
                self.batch
                    .sprite_sub(atlas, name, src, ts, [x, y, w, h], color);
            }
            (Some(src), None) => {
                if let Some(rect) = atlas.sprites.get(name).copied() {
                    let ts = [rect.w.max(1) as f32, rect.h.max(1) as f32];
                    self.batch
                        .sprite_sub(atlas, name, src, ts, [x, y, w, h], color);
                }
            }
            _ => {
                self.batch.sprite_scaled(atlas, name, x, y, w, h, color);
            }
        }
    }

    fn text(&mut self, x: f32, y: f32, text: &str, argb: u32, shadow: bool) {
        self.batch
            .text(&self.game.gui.atlas, text, x, y, abgr(argb), shadow);
    }

    fn text_width(&self, text: &str) -> f32 {
        HudBatch::text_width(&self.game.gui.atlas, text)
    }

    fn draw_slot(&mut self, internal_slot: u16, x: f32, y: f32, hovered: bool) {
        let slot = usize::from(internal_slot);
        if hovered {
            self.batch
                .fill(&self.game.gui.atlas, x, y, 16.0, 16.0, rgba(255, 255, 255, 80));
        }
        if slot == 504 && self.game.offhand.is_none() {
            self.batch.sprite(
                &self.game.gui.atlas,
                "gui/sprites/container/slot/shield",
                x,
                y,
            );
        } else if (500..504).contains(&slot) && self.game.armor[slot - 500].is_none() {
            let icon = ["helmet", "chestplate", "leggings", "boots"][slot - 500];
            self.batch.sprite(
                &self.game.gui.atlas,
                &format!("gui/sprites/container/slot/{icon}"),
                x,
                y,
            );
        }
        let drag = self.game.drag_view();
        let stack = self.game.slot_view(slot);
        self.game
            .draw_slot_item(self.batch, drag.as_ref(), slot, &stack, x, y);
        if hovered {
            self.outline([x, y, 16.0, 16.0], 0xA0FF_FFFF);
        }
    }

    fn draw_carried(&mut self, x: f32, y: f32) {
        let Some(mut stack) = self.game.carried.clone() else {
            return;
        };
        if let Some(left) = self.game.drag_view().and_then(|d| d.left) {
            if left == 0 {
                return;
            }
            stack.count = left;
        }
        self.game.draw_item(self.batch, &stack, x - 8.0, y - 8.0);
    }

    fn draw_slot_tooltip(&mut self, internal_slot: u16, x: f32, y: f32) {
        if self.game.carried.is_some() {
            return;
        }
        let Some(stack) = self.game.slot_view(usize::from(internal_slot)) else {
            return;
        };
        self.game.draw_stack_tooltip(self.batch, &stack, x, y);
    }

    fn draw_player_preview(&mut self, [x, y, w, h]: [f32; 4], scale: f32, look_at: [f32; 2]) {
        self.game
            .draw_player_preview_at(self.batch, x, y, x + w, y + h, scale, 0.0625, look_at);
    }

    fn draw_status_hud(&mut self, rect: [f32; 4]) {
        let stats = self.game.vr_hud_stats();
        let [rx, ry, rw, rh] = rect;
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }

        // Top strip: XP bar + green level above the panel (y = rect[1] - 171.0, h = 16.0).
        let xp_y = (ry - 171.0).max(2.0);
        let xp_h = 16.0;
        self.fill([rx, xp_y, rw, xp_h], 0xEC17_1717);
        self.outline([rx, xp_y, rw, xp_h], 0xFF9A_9A9A);
        let level_text = stats.xp_level.to_string();
        let level_w = self.text_width(&level_text);
        let bar_x = rx + 6.0;
        let bar_w = (rw - level_w - 18.0).max(32.0);
        let bar_y = xp_y + 5.5;
        let progress = stats.xp_progress.clamp(0.0, 1.0);
        self.batch.sprite_scaled(
            &self.game.gui.atlas,
            "gui/sprites/hud/experience_bar_background",
            bar_x,
            bar_y,
            bar_w,
            5.0,
            u32::MAX,
        );
        if progress > 0.0 {
            self.batch.sprite_sub(
                &self.game.gui.atlas,
                "gui/sprites/hud/experience_bar_progress",
                [0.0, 0.0, 182.0 * progress, 5.0],
                [182.0, 5.0],
                [bar_x, bar_y, bar_w * progress, 5.0],
                u32::MAX,
            );
        }
        self.text(bar_x + bar_w + 5.0, xp_y + 4.0, &level_text, 0xFF80_FF20, true);

        // Bottom strip: HP hearts + Hunger + Armor (2 rows x 87x16 cells).
        self.fill(rect, 0xEC17_1717);
        self.outline(rect, 0xFF9A_9A9A);
        let cell_w = 87.0;
        let row_h = 16.0;
        let left_x = rx + 4.0;
        let right_x = rx + cell_w + 4.0;
        let row0_y = ry + 3.5;
        let row1_y = ry + row_h + 3.5;

        self.draw_nine_icon_row(
            left_x,
            row0_y,
            stats.health.max(0.0),
            stats.max_health.max(1.0),
            "gui/sprites/hud/heart/container",
            "gui/sprites/hud/heart/half",
            "gui/sprites/hud/heart/full",
        );
        if right_x + 81.0 <= rx + rw {
            self.draw_nine_icon_row(
                right_x,
                row0_y,
                stats.food.max(0) as f32,
                20.0,
                "gui/sprites/hud/food_empty",
                "gui/sprites/hud/food_half",
                "gui/sprites/hud/food_full",
            );
        }
        if ry + row_h * 1.5 <= ry + rh {
            self.draw_nine_icon_row(
                left_x,
                row1_y,
                stats.armor.max(0) as f32,
                20.0,
                "gui/sprites/hud/armor_empty",
                "gui/sprites/hud/armor_half",
                "gui/sprites/hud/armor_full",
            );
            if stats.absorption > 0.0 && right_x + 12.0 <= rx + rw {
                let abs_text = format!("+{:.0}", stats.absorption);
                self.batch.sprite(
                    &self.game.gui.atlas,
                    "gui/sprites/hud/heart/absorbing_full",
                    right_x,
                    row1_y,
                );
                self.text(right_x + 11.0, row1_y + 0.5, &abs_text, 0xFFFF_D700, true);
            }
        }
    }

    fn draw_potion_effects(&mut self, x: f32, y: f32) {
        if self.game.potions.effects.list.is_empty() {
            return;
        }
        let space = inventory_effects::EffectsSpace {
            screen_width: self.batch.width as i32,
            origin: [(x - 2.0) as i32, y as i32],
            image_width: 0,
        };
        let layout = inventory_effects::EffectsLayout::vanilla(space.available());
        let panels = inventory_effects::panels(
            &space,
            &layout,
            &self.game.potions.effects.list,
            self.game.clock.rate(),
            &|key| self.game.pack.names.display_get(key),
            &|text| self.game.gui.atlas.font.width(text).ceil() as i32,
        );
        inventory_effects::paint(
            self.batch,
            &self.game.gui.atlas,
            &panels,
            [i32::MIN, i32::MIN],
        );
    }
}

impl Game<'_> {
    /// Draws registered VR hooks' wrist-inventory overlay into `OVERLAY_WRIST_INVENTORY` (slot 6).
    /// Returns `None` immediately when hidden or outside `Screen::Playing`.
    pub(super) fn vr_hook_wrist_overlay(&mut self, size: [u32; 2]) -> Option<HudBatch> {
        if !headset::active()
            || self.pad_in_menu()
            || self.title.is_some()
            || !self.pad.headset.wrist_overlay_active
        {
            return None;
        }
        let mut batch = HudBatch::new(size, WRIST_GUI_SCALE);
        batch.glint_colour = self.pvp_glint_texel();
        batch.glint_alpha = self.glint_frame.alpha;
        batch.game_time = ((self.world.game_time.rem_euclid(24000)) as f32
            + self.clock.fraction() as f32)
            / 24000.0;
        let mut canvas = HookCanvas {
            game: self,
            batch: &mut batch,
        };
        horizon_hooks::vr::dispatch_draw_wrist_overlay(&mut canvas);
        Some(batch)
    }
}
