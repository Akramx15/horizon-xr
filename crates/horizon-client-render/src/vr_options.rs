// SPDX-License-Identifier: LGPL-3.0-or-later
//! The VR options pages' options (`Opt::Vr`): Vivecraft's `VrOptions` over the
//! `vivecraft-client-config.json` table (`Settings::vr`), shown with Vivecraft's names, values
//! and ranges. The page structure, the display strings and the slider mappings are
//! `horizon_vivecraft::{pages, options}` (ports of `org.vivecraft.client.gui.settings.*` and
//! `VRSettings.VrOptions`). The pages show only while a headset is installed.
//! Copyright (c) Vivecraft contributors; LGPL-3.0-or-later (see LICENSE-LGPL-3.0).
use crate::settings::Settings;
use crate::text::Text;
use horizon_vivecraft::options::{self, OPTS, OptInfo, Shown};
use std::sync::Arc;

/// Sentinel index for `horizonSuperResolution`, which lives in `settings_table.rs`
/// rather than Vivecraft's upstream `options_table.rs`.
const SUPER_RESOLUTION: u16 = u16::MAX;
const SUPER_RESOLUTION_KEY: &str = "horizonSuperResolution";

/// Keys that take effect only on restart (kept in sync with `graphics_preset::RESTART_KEYS`,
/// verified against `crate::graphics::restart_pending` by unit tests).
const RESTART_KEYS: &[&str] = &[
    "renderScaleFactor",
    "horizonFoveation",
    "horizonMultiview",
    "horizonNativeStereo",
    "horizonFoveatedMultiview",
    "horizonLeanOpaque",
    "horizonLeanCutout",
    "horizonOcclusionCulling",
    "horizonMergeFaces",
    "horizonAggressiveMesh",
    "horizonShrinkPlants",
    "horizonPlantDensity",
    "horizonNearestLightmap",
    "horizonPlantDistance",
    "horizonSplitStreams",
    "horizonFlatDraws",
    "horizonPinBigCores",
];

/// An option of the table: its index in [`OPTS`], or [`SUPER_RESOLUTION`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VrOpt(u16);

impl VrOpt {
    /// The option editing a config key.
    pub fn by_key(key: &str) -> Option<Self> {
        if key == SUPER_RESOLUTION_KEY {
            return Some(Self(SUPER_RESOLUTION));
        }
        OPTS.iter()
            .position(|o| o.key == key)
            .map(|i| Self(i as u16))
    }

    pub fn by_name(name: &str) -> Option<Self> {
        if name == "HORIZON_SUPER_RESOLUTION" {
            return Some(Self(SUPER_RESOLUTION));
        }
        OPTS.iter()
            .position(|o| o.name == name)
            .map(|i| Self(i as u16))
    }

    fn is_super_resolution(self) -> bool {
        self.0 == SUPER_RESOLUTION
    }

    fn info(self) -> &'static OptInfo {
        &OPTS[usize::from(self.0)]
    }

    /// The serialized config key this option edits.
    pub fn key(self) -> &'static str {
        if self.is_super_resolution() {
            SUPER_RESOLUTION_KEY
        } else {
            self.info().key
        }
    }

    pub fn caption(self) -> &'static str {
        if self.is_super_resolution() {
            "Super Resolution"
        } else {
            self.info().lang
        }
    }

    /// Whether changing this key only takes effect after restarting Horizon.
    pub fn requires_restart(self) -> bool {
        RESTART_KEYS.contains(&self.key())
    }

    /// Whether this option requires a restart and currently differs from startup.
    pub fn restart_pending(self, s: &Settings) -> bool {
        crate::graphics::restart_pending(s).contains(&self.key())
    }

    /// Whether the active Vivecraft server is currently overriding or clamping this key.
    pub fn is_server_overridden(self, s: &Settings) -> bool {
        let key = self.key();
        horizon_client_input::headset::active()
            && horizon_vivecraft::overrides::OVERRIDABLE.contains(&key)
            && horizon_client_input::headset::settings().raw_value(key) != s.vr.raw_value(key)
    }

    fn refresh_rates(self) -> Option<Vec<f32>> {
        if self.is_super_resolution() || self.info().key != "horizonRefreshRate" {
            return None;
        }
        let known = horizon_client_input::headset_display::snapshot()
            .map(|info| horizon_client_input::headset_display::render_rates(&info));
        Some(known.filter(|rates| !rates.is_empty()).unwrap_or_else(|| {
            horizon_vivecraft::refresh::RATES
                .into_iter()
                .filter(|r| *r >= 72.)
                .collect()
        }))
    }

    /// The slider's position (0..1), or `None` for a button that cycles.
    pub fn slider(self, s: &Settings) -> Option<f32> {
        if self.is_super_resolution() {
            return None;
        }
        if let Some(rates) = self.refresh_rates() {
            let value = horizon_vivecraft::refresh::requested(s.vr.float(self.info().key)).render;
            let i = rates
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| (*a - value).abs().total_cmp(&(*b - value).abs()))
                .map_or(0, |(i, _)| i);
            return Some(i as f32 / rates.len().saturating_sub(1).max(1) as f32);
        }
        options::slider(&s.vr, self.info()).map(|(at, _)| at)
    }

    pub fn steps(self) -> Option<u32> {
        if self.is_super_resolution() {
            return None;
        }
        if let Some(rates) = self.refresh_rates() {
            return Some(rates.len().saturating_sub(1).max(1) as u32);
        }
        // The slider's detents are Vivecraft's step over the range.
        Some(options::slider(&Default::default(), self.info())?.1)
    }

    pub fn set_slider(self, s: &mut Settings, at: f32) {
        if self.is_super_resolution() {
            return;
        }
        if let Some(rates) = self.refresh_rates() {
            let index = (at.clamp(0., 1.) * rates.len().saturating_sub(1) as f32).round() as usize;
            Arc::make_mut(&mut s.vr).set_float(self.info().key, rates[index]);
            horizon_vivecraft::refresh::edited_in_ui();
            return;
        }
        options::set_slider(Arc::make_mut(&mut s.vr), self.info(), at, None);
    }

    pub fn cycle(self, s: &mut Settings, back: bool) {
        if self.is_super_resolution() {
            let on = !s.vr.bool(SUPER_RESOLUTION_KEY);
            Arc::make_mut(&mut s.vr).set_bool(SUPER_RESOLUTION_KEY, on);
            return;
        }
        options::cycle(Arc::make_mut(&mut s.vr), self.info(), back);
    }

    /// The button's text: its caption and effective value, including server override badges,
    /// restart tags, and honest runtime-status notes.
    pub fn label(self, s: &Settings) -> Text {
        let key = self.key();
        let live_effective = horizon_client_input::headset::active()
            .then(horizon_client_input::headset::settings);
        let server_overridden = live_effective.as_ref().is_some_and(|eff| {
            horizon_vivecraft::overrides::OVERRIDABLE.contains(&key)
                && eff.raw_value(key) != s.vr.raw_value(key)
        });
        let shown_vr = if server_overridden {
            live_effective.as_deref().unwrap_or(&s.vr)
        } else {
            &s.vr
        };
        self.format_label(s, shown_vr, server_overridden)
    }

    /// [`Self::label`] evaluated against an explicit Vivecraft [`ServerOverrides`] table.
    pub fn label_with_overrides(
        self,
        s: &Settings,
        overrides: &horizon_vivecraft::overrides::ServerOverrides,
    ) -> Text {
        let key = self.key();
        if overrides.is_overridden(key) {
            let eff = overrides.effective(&s.vr);
            self.format_label(s, &eff, true)
        } else {
            self.format_label(s, &s.vr, false)
        }
    }

    fn format_label(
        self,
        s: &Settings,
        shown_vr: &horizon_client_input::headset::VrSettings,
        server_overridden: bool,
    ) -> Text {
        let tr = |key: &str| Text::translate(key, &[]);
        let key = self.key();
        if self.is_super_resolution() {
            let unsupported = horizon_client_input::headset_display::snapshot()
                .is_some_and(|i| !i.super_resolution_supported);
            let value = if unsupported {
                Text::literal("Unsupported")
            } else if shown_vr.bool(SUPER_RESOLUTION_KEY) {
                tr("options.on")
            } else {
                tr("options.off")
            };
            return Text::translate("options.generic_value", &[tr(self.caption()), value]);
        }
        let mode = if key == "horizonRefreshRate" {
            horizon_vivecraft::refresh::requested(shown_vr.float("horizonRefreshRate"))
        } else {
            horizon_vivecraft::refresh::mode(90.)
        };
        let value = if key == "horizonRefreshRate" && mode.spacewarp {
            Text::translate(
                if horizon_client_input::headset_display::snapshot()
                    .is_some_and(|i| !i.spacewarp_supported)
                {
                    "horizon.vr.spacewarp_unavailable"
                } else {
                    "horizon.vr.spacewarp_mode"
                },
                &[
                    Text::literal(format!("{:.0}", mode.render)),
                    Text::literal(format!("{:.0}", mode.display)),
                ],
            )
        } else {
            match options::shown(shown_vr, self.info()) {
                Shown::Literal(text) => Text::literal(text),
                Shown::Lang(key) => tr(&key),
                Shown::LangArg(key, arg) => Text::translate(&key, &[Text::literal(arg)]),
            }
        };
        let value = if options::binding_conflict(shown_vr, key) {
            Text::translate("horizon.vr.binding.shared", &[value])
        } else {
            value
        };
        let value = if server_overridden {
            value.append(Text::literal(" [Server]"))
        } else {
            value
        };
        // Surface honest runtime conditions so toggles never look active while ignored.
        let value = match key {
            "walkUpBlocks" if !shown_vr.bool("horizonVivecraftRoomWalk") => {
                value.append(Text::literal(" (needs Room Walk)"))
            }
            "visorMovementMode" if shown_vr.enum_name("questBindTeleport") != "NONE" => {
                value.append(Text::literal(" (+TP bind)"))
            }
            "horizonTwoHandedPlay" if horizon_client_input::headset::active() => {
                let active = horizon_client_input::headset::two_handed();
                if shown_vr.bool(key) && !active {
                    value.append(Text::literal(" (Visor only)"))
                } else if !shown_vr.bool(key) && active {
                    value.append(Text::literal(" (Server on)"))
                } else {
                    value
                }
            }
            _ => value,
        };
        let pending = self.restart_pending(s);
        let value = if pending {
            value.append(Text::literal(" (restart pending)"))
        } else {
            value
        };
        let mut caption = tr(self.caption());
        if self.requires_restart()
            && !pending
            && !matches!(key, "horizonFoveation" | "horizonOcclusionCulling")
        {
            caption = caption.append(Text::literal(" (restart)"));
        }
        Text::translate("options.generic_value", &[caption, value])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliders_and_cycles_edit_the_table() {
        let mut s = Settings::default();
        let dist = VrOpt::by_key("hudDistance").unwrap();
        dist.set_slider(&mut s, 1.0);
        assert!((s.vr.float("hudDistance") - 5.0).abs() < 1e-4);
        assert_eq!(dist.slider(&s), Some(1.0));
        let lock = VrOpt::by_key("vrHudLockMode").unwrap();
        assert!(lock.slider(&s).is_none());
        // Horizon starts with the HUD on the wrist; the next constants are HAND, then HEAD, which
        // wraps to WRIST.
        assert_eq!(s.vr.enum_name("vrHudLockMode"), "WRIST");
        lock.cycle(&mut s, false);
        assert_eq!(s.vr.enum_name("vrHudLockMode"), "HAND");
        lock.cycle(&mut s, false);
        lock.cycle(&mut s, false);
        assert_eq!(s.vr.enum_name("vrHudLockMode"), "WRIST");
        let rot = VrOpt::by_key("vrWorldRotationIncrement").unwrap();
        assert_eq!(rot.steps(), Some(5));
    }

    #[test]
    fn super_resolution_toggles_and_restart_and_honesty_tags_surface() {
        let mut s = Settings::default();
        s.startup_vr = s.vr.clone();

        let sr = VrOpt::by_key("horizonSuperResolution").unwrap();
        assert!(sr.slider(&s).is_none());
        assert!(!s.vr.bool("horizonSuperResolution"));
        sr.cycle(&mut s, false);
        assert!(s.vr.bool("horizonSuperResolution"));
        assert!(sr.label(&s).plain().contains("Super Resolution"));

        // Experiments key shows (restart) before change and (restart pending) after change.
        let merge = VrOpt::by_key("horizonMergeFaces").unwrap();
        assert!(merge.requires_restart());
        assert!(!merge.restart_pending(&s));
        assert!(merge.label(&s).plain().contains("(restart)"));
        merge.cycle(&mut s, false);
        assert!(merge.restart_pending(&s));
        assert!(merge.label(&s).plain().contains("(restart pending)"));

        // walkUpBlocks notes Room Walk requirement when disabled.
        let walk = VrOpt::by_key("walkUpBlocks").unwrap();
        assert!(walk.label(&s).plain().contains("needs Room Walk"));
        Arc::make_mut(&mut s.vr).set_bool("horizonVivecraftRoomWalk", true);
        assert!(!walk.label(&s).plain().contains("needs Room Walk"));

        // visorMovementMode notes active dedicated teleport bind.
        let mv = VrOpt::by_key("visorMovementMode").unwrap();
        Arc::make_mut(&mut s.vr).set("questBindTeleport", "OFF_PRIMARY");
        assert!(mv.label(&s).plain().contains("+TP bind"));
        Arc::make_mut(&mut s.vr).set("questBindTeleport", "NONE");
        assert!(!mv.label(&s).plain().contains("+TP bind"));

        // ServerOverrides shows effective value and [Server] badge.
        let mut ov = horizon_vivecraft::overrides::ServerOverrides::default();
        ov.apply(&[("worldScale.max".into(), "1.5".into())], false);
        Arc::make_mut(&mut s.vr).set_float("worldScale", 3.0);
        let ws = VrOpt::by_key("worldScale").unwrap();
        let text = ws.label_with_overrides(&s, &ov).plain();
        assert!(text.contains("1.5"), "{text}");
        assert!(text.contains("[Server]"), "{text}");
    }
}
