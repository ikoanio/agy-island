use crate::quota::QuotaTone;
use gpui_kit::{Font, FontFallbacks, FontFeatures, FontStyle, FontWeight, Hsla, Rgba, SharedString, WindowAppearance};

fn hex(v: u32) -> Hsla {
    hexa(v, 1.0)
}

fn hexa(v: u32, a: f32) -> Hsla {
    let c = |s: u32| ((v >> s) & 0xFF) as f32 / 255.0;
    Rgba {
        r: c(16),
        g: c(8),
        b: c(0),
        a,
    }
    .into()
}

pub const SANS: &str = "Microsoft YaHei UI";
pub const MONO: &str = "Cascadia Mono";

#[derive(Clone)]
pub struct IslandTheme {
    pub is_dark: bool,
    pub island_bg: Hsla,
    pub island_border: Hsla,
    pub card_bg: Hsla,
    pub card_border: Hsla,
    pub surface_subtle: Hsla,
    pub badge_border: Hsla,
    pub track: Hsla,
    pub ring_track: Hsla,
    pub ring_track_inner: Hsla,
    pub rule: Hsla,
    pub hover_bg: Hsla,
    pub active_bg: Hsla,
    pub ink: Hsla,
    pub ink_secondary: Hsla,
    pub ink_muted: Hsla,
    pub ink_dim: Hsla,
    pub win_accent: Hsla,
    pub wsl_accent: Hsla,
    pub pace_line: Hsla,
    pub pace_halo: Hsla,
    pub tick_track: Hsla,
    pub heat_l0: Hsla,
    pub heat_l1: Hsla,
    pub heat_l2: Hsla,
    pub heat_l3: Hsla,
    pub heat_l4: Hsla,
    pub tooltip_bg: Hsla,
    pub tooltip_border: Hsla,
    pub tooltip_shadow: Hsla,
    pub ok: Hsla,
    pub warn: Hsla,
    pub crit: Hsla,
    #[allow(dead_code)]
    pub shadow: Hsla,
    pub sans: SharedString,
    pub mono: Font,
}

impl IslandTheme {
    pub fn resolve(pref: &str, appearance: WindowAppearance) -> Self {
        let dark = match pref {
            "light" => false,
            "dark" => true,
            _ => matches!(
                appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        };
        if dark {
            Self::dark()
        } else {
            Self::light()
        }
    }

    pub fn dark() -> Self {
        Self {
            is_dark: true,
            island_bg: hexa(0x09090B, 0.97),
            island_border: hexa(0xFFFFFF, 0.11),
            card_bg: hexa(0x111114, 0.96),
            card_border: hexa(0xFFFFFF, 0.075),
            surface_subtle: hex(0x18181B),
            badge_border: hexa(0xFFFFFF, 0.10),
            track: hexa(0xFFFFFF, 0.10),
            ring_track: hexa(0xFFFFFF, 0.13),
            ring_track_inner: hexa(0xFFFFFF, 0.085),
            rule: hexa(0xFFFFFF, 0.075),
            hover_bg: hexa(0xFFFFFF, 0.10),
            active_bg: hexa(0xFFFFFF, 0.15),
            ink: hex(0xFAFAFA),
            ink_secondary: hex(0xD4D4D8),
            ink_muted: hex(0xA1A1AA),
            ink_dim: hex(0x8A8A94),
            win_accent: hex(0x818CF8),
            wsl_accent: hex(0x38BDF8),
            pace_line: hexa(0xFAFAFA, 0.72),
            pace_halo: hex(0x111114),
            tick_track: hexa(0xFFFFFF, 0.13),
            heat_l0: hex(0x1A1A1F),
            heat_l1: hex(0x252947),
            heat_l2: hex(0x3A4180),
            heat_l3: hex(0x5C66C9),
            heat_l4: hex(0xA5B4FC),
            tooltip_bg: hex(0x1D1D23),
            tooltip_border: hexa(0xFFFFFF, 0.14),
            tooltip_shadow: hexa(0x000000, 0.55),
            ok: hex(0x10B981),
            warn: hex(0xF59E0B),
            crit: hex(0xF43F5E),
            shadow: hexa(0x000000, 0.45),
            sans: SANS.into(),
            mono: make_mono(),
        }
    }

    pub fn light() -> Self {
        Self {
            is_dark: false,
            island_bg: hexa(0xFFFFFF, 0.98),
            island_border: hexa(0x09090B, 0.12),
            card_bg: hexa(0xFAFAFA, 0.98),
            card_border: hexa(0x09090B, 0.08),
            surface_subtle: hex(0xF4F4F5),
            badge_border: hexa(0x09090B, 0.10),
            track: hexa(0x09090B, 0.10),
            ring_track: hexa(0x09090B, 0.11),
            ring_track_inner: hexa(0x09090B, 0.075),
            rule: hexa(0x09090B, 0.08),
            hover_bg: hexa(0x09090B, 0.07),
            active_bg: hexa(0x09090B, 0.11),
            ink: hex(0x09090B),
            ink_secondary: hex(0x3F3F46),
            ink_muted: hex(0x71717A),
            ink_dim: hex(0x6E6E79),
            win_accent: hex(0x4F46E5),
            wsl_accent: hex(0x0284C7),
            pace_line: hexa(0x09090B, 0.65),
            pace_halo: hex(0xFAFAFA),
            tick_track: hexa(0x09090B, 0.11),
            heat_l0: hex(0xE6E7EB),
            heat_l1: hex(0xCCD3FA),
            heat_l2: hex(0xB3BDF8),
            heat_l3: hex(0x7E8DF2),
            heat_l4: hex(0x4338CA),
            tooltip_bg: hex(0xFFFFFF),
            tooltip_border: hexa(0x09090B, 0.10),
            tooltip_shadow: hexa(0x09090B, 0.16),
            ok: hex(0x059669),
            warn: hex(0xD97706),
            crit: hex(0xE11D48),
            shadow: hexa(0x09090B, 0.16),
            sans: SANS.into(),
            mono: make_mono(),
        }
    }

    pub fn tone_color(&self, tone: QuotaTone) -> Hsla {
        match tone {
            QuotaTone::Ok => self.ok,
            QuotaTone::Warning => self.warn,
            QuotaTone::Critical => self.crit,
        }
    }

    pub fn weekly_ring_color(&self, tone: QuotaTone, accent: Hsla) -> Hsla {
        match tone {
            QuotaTone::Ok => accent,
            QuotaTone::Warning => self.warn,
            QuotaTone::Critical => self.crit,
        }
    }

    pub fn heat_color(&self, level: u8) -> Hsla {
        match level {
            0 => self.heat_l0,
            1 => self.heat_l1,
            2 => self.heat_l2,
            3 => self.heat_l3,
            _ => self.heat_l4,
        }
    }
}

fn make_mono() -> Font {
    Font {
        family: MONO.into(),
        features: FontFeatures::default(),
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "Consolas".into(),
            SANS.into(),
        ])),
        weight: FontWeight::SEMIBOLD,
        style: FontStyle::Normal,
    }
}
