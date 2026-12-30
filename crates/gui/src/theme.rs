//! Material 3 Expressive Theme Engine & Dynamic Color Token Generator.
//!
//! Generates GTK 4.14-compatible `@define-color` tokens for all 5 M3 Tonal
//! Palettes (`primary`, `secondary`, `tertiary`, `neutral`, `neutralVariant`),
//! 5-level tonal surface containers, WCAG-verified Light/Dark color schemes,
//! and role-aware state layers. Exposes live RGBA colors for Cairo widgets
//! (such as `SlidingNavPill`) so zero RGB values are hardcoded outside this file.

use gtk4 as gtk;
use gtk4::gdk;
use libadwaita as adw;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::PathBuf;

/// User-selectable color scheme mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

impl ThemeMode {
    #[allow(dead_code)]
    pub const ALL: [ThemeMode; 3] = [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System];

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::Dark => crate::i18n::tr("settings.theme_dark"),
            ThemeMode::Light => crate::i18n::tr("settings.theme_light"),
            ThemeMode::System => crate::i18n::tr("settings.theme_system"),
        }
    }

    pub fn to_adw(self) -> adw::ColorScheme {
        match self {
            ThemeMode::Dark => adw::ColorScheme::ForceDark,
            ThemeMode::Light => adw::ColorScheme::ForceLight,
            ThemeMode::System => adw::ColorScheme::Default,
        }
    }
}

/// Curated M3 Source Color palettes (each expands into full Light & Dark schemes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorPalette {
    #[default]
    PeriwinkleIndigo,
    UltraEmerald,
    OrchidRose,
    SkySlate,
}

impl ColorPalette {
    pub const ALL: [ColorPalette; 4] = [
        ColorPalette::PeriwinkleIndigo,
        ColorPalette::UltraEmerald,
        ColorPalette::OrchidRose,
        ColorPalette::SkySlate,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ColorPalette::PeriwinkleIndigo => "Periwinkle Indigo",
            ColorPalette::UltraEmerald => "Ultra Emerald",
            ColorPalette::OrchidRose => "Orchid Rose",
            ColorPalette::SkySlate => "Sky Slate",
        }
    }
}

/// Persisted UI theme preference (purely presentation layer; independent of daemon).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ThemePreference {
    pub mode: ThemeMode,
    pub palette: ColorPalette,
}

impl ThemePreference {
    fn config_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("oplus-ultra").join("ui_theme.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&self) {
            let _ = std::fs::write(path, json);
        }
    }
}

/// Lightweight RGBA color value for both GTK CSS emission and Cairo rendering.
#[derive(Clone, Copy, Debug)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: f64,
}

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    pub const fn new(r: u8, g: u8, b: u8, a: f64) -> Self {
        Self { r, g, b, a }
    }

    pub const fn with_alpha(self, a: f64) -> Self {
        Self { a, ..self }
    }

    /// Blends `overlay` onto `self` using standard source-over alpha compositing.
    pub fn blend(self, overlay: Rgba) -> Self {
        let oa = overlay.a.clamp(0.0, 1.0);
        let inv = 1.0 - oa;
        let r = (f64::from(overlay.r) * oa + f64::from(self.r) * inv).round() as u8;
        let g = (f64::from(overlay.g) * oa + f64::from(self.g) * inv).round() as u8;
        let b = (f64::from(overlay.b) * oa + f64::from(self.b) * inv).round() as u8;
        Self { r, g, b, a: self.a }
    }

    pub fn to_css(self) -> String {
        if (self.a - 1.0).abs() < 0.001 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("rgba({}, {}, {}, {:.3})", self.r, self.g, self.b, self.a)
        }
    }

    pub fn as_cairo(self) -> (f64, f64, f64, f64) {
        (
            f64::from(self.r) / 255.0,
            f64::from(self.g) / 255.0,
            f64::from(self.b) / 255.0,
            self.a,
        )
    }
}

/// Complete Material 3 Color Roles + Surface Hierarchy + State Layer tokens.
#[derive(Clone, Copy, Debug)]
pub struct ColorSchemeTokens {
    pub is_dark: bool,

    // 5-level Tonal Surface Hierarchy + base roles
    pub surface: Rgba,
    pub surface_dim: Rgba,
    pub surface_bright: Rgba,
    pub surface_container_lowest: Rgba,
    pub surface_container_low: Rgba,
    pub surface_container: Rgba,
    pub surface_container_high: Rgba,
    pub surface_container_highest: Rgba,

    // Primary
    pub primary: Rgba,
    pub on_primary: Rgba,
    pub primary_container: Rgba,
    pub on_primary_container: Rgba,

    // Secondary
    pub secondary: Rgba,
    pub on_secondary: Rgba,
    pub secondary_container: Rgba,
    pub on_secondary_container: Rgba,

    // Tertiary
    pub tertiary: Rgba,
    pub on_tertiary: Rgba,
    pub tertiary_container: Rgba,
    pub on_tertiary_container: Rgba,

    // Semantic Online Status (connected indicator)
    pub online: Rgba,
    pub on_online: Rgba,
    pub online_container: Rgba,
    pub on_online_container: Rgba,

    // Error
    pub error: Rgba,
    pub on_error: Rgba,
    pub error_container: Rgba,
    pub on_error_container: Rgba,

    // Content, Outlines & Inverse
    pub on_surface: Rgba,
    pub on_surface_variant: Rgba,
    pub outline: Rgba,
    pub outline_variant: Rgba,
    pub inverse_surface: Rgba,
    pub inverse_on_surface: Rgba,
    pub inverse_primary: Rgba,
    pub scrim: Rgba,
}

impl ColorSchemeTokens {
    pub fn resolve(palette: ColorPalette, is_dark: bool) -> Self {
        match (palette, is_dark) {
            (ColorPalette::PeriwinkleIndigo, true) => Self {
                is_dark: true,
                surface: Rgba::new(15, 16, 22, 0.86),
                surface_dim: Rgba::new(11, 12, 18, 0.90),
                surface_bright: Rgba::new(52, 56, 74, 0.96),
                surface_container_lowest: Rgba::new(10, 11, 16, 0.88),
                surface_container_low: Rgba::new(20, 22, 30, 0.92),
                surface_container: Rgba::new(26, 29, 40, 0.94),
                surface_container_high: Rgba::new(34, 38, 52, 0.96),
                surface_container_highest: Rgba::new(45, 50, 68, 0.97),

                primary: Rgba::rgb(0xb4, 0xc5, 0xff),
                on_primary: Rgba::rgb(0x16, 0x2b, 0x63),
                primary_container: Rgba::rgb(0x2e, 0x42, 0x7c),
                on_primary_container: Rgba::rgb(0xdc, 0xe2, 0xff),

                secondary: Rgba::rgb(0xc2, 0xc5, 0xdd),
                on_secondary: Rgba::rgb(0x2b, 0x30, 0x42),
                secondary_container: Rgba::rgb(0x3b, 0x3f, 0x57),
                on_secondary_container: Rgba::rgb(0xdf, 0xe1, 0xf9),

                tertiary: Rgba::rgb(0xe8, 0xb6, 0xdc),
                on_tertiary: Rgba::rgb(0x46, 0x26, 0x40),
                tertiary_container: Rgba::rgb(0x5d, 0x3a, 0x56),
                on_tertiary_container: Rgba::rgb(0xff, 0xd7, 0xf5),

                online: Rgba::rgb(0x7d, 0xd3, 0xfc),
                on_online: Rgba::rgb(0x06, 0x33, 0x4a),
                online_container: Rgba::rgb(0x17, 0x3f, 0x59),
                on_online_container: Rgba::rgb(0xcb, 0xee, 0xff),

                error: Rgba::rgb(0xff, 0xb4, 0xab),
                on_error: Rgba::rgb(0x69, 0x00, 0x05),
                error_container: Rgba::rgb(0x6e, 0x1c, 0x27),
                on_error_container: Rgba::rgb(0xff, 0xda, 0xd6),

                on_surface: Rgba::rgb(0xe4, 0xe5, 0xf0),
                on_surface_variant: Rgba::rgb(0xb2, 0xb7, 0xce),
                outline: Rgba::rgb(0x7e, 0x83, 0x9b),
                outline_variant: Rgba::new(178, 183, 206, 0.18),
                inverse_surface: Rgba::rgb(0xe4, 0xe5, 0xf0),
                inverse_on_surface: Rgba::rgb(0x1c, 0x1e, 0x28),
                inverse_primary: Rgba::rgb(0x3e, 0x57, 0xa0),
                scrim: Rgba::new(0, 0, 0, 0.56),
            },
            (ColorPalette::PeriwinkleIndigo, false) => Self {
                is_dark: false,
                surface: Rgba::new(247, 248, 255, 0.96),
                surface_dim: Rgba::rgb(0xdc, 0xdf, 0xec),
                surface_bright: Rgba::rgb(0xfc, 0xfc, 0xff),
                surface_container_lowest: Rgba::rgb(0xff, 0xff, 0xff),
                surface_container_low: Rgba::rgb(0xf1, 0xf3, 0xfb),
                surface_container: Rgba::rgb(0xea, 0xed, 0xf7),
                surface_container_high: Rgba::rgb(0xe2, 0xe6, 0xf2),
                surface_container_highest: Rgba::rgb(0xd9, 0xde, 0xec),

                primary: Rgba::rgb(0x3e, 0x57, 0xa0),
                on_primary: Rgba::rgb(0xff, 0xff, 0xff),
                primary_container: Rgba::rgb(0xdc, 0xe2, 0xff),
                on_primary_container: Rgba::rgb(0x0f, 0x22, 0x59),

                secondary: Rgba::rgb(0x55, 0x5c, 0x73),
                on_secondary: Rgba::rgb(0xff, 0xff, 0xff),
                secondary_container: Rgba::rgb(0xd9, 0xe0, 0xf8),
                on_secondary_container: Rgba::rgb(0x15, 0x1b, 0x2e),

                tertiary: Rgba::rgb(0x76, 0x50, 0x6e),
                on_tertiary: Rgba::rgb(0xff, 0xff, 0xff),
                tertiary_container: Rgba::rgb(0xff, 0xd7, 0xf5),
                on_tertiary_container: Rgba::rgb(0x2c, 0x11, 0x28),

                online: Rgba::rgb(0x03, 0x69, 0xa1),
                on_online: Rgba::rgb(0xff, 0xff, 0xff),
                online_container: Rgba::rgb(0xd1, 0xee, 0xff),
                on_online_container: Rgba::rgb(0x07, 0x35, 0x52),

                error: Rgba::rgb(0xba, 0x1a, 0x1a),
                on_error: Rgba::rgb(0xff, 0xff, 0xff),
                error_container: Rgba::rgb(0xff, 0xda, 0xd6),
                on_error_container: Rgba::rgb(0x41, 0x00, 0x02),

                on_surface: Rgba::rgb(0x19, 0x1b, 0x23),
                on_surface_variant: Rgba::rgb(0x46, 0x4a, 0x5b),
                outline: Rgba::rgb(0x75, 0x79, 0x8b),
                outline_variant: Rgba::new(70, 74, 91, 0.16),
                inverse_surface: Rgba::rgb(0x2c, 0x2f, 0x3a),
                inverse_on_surface: Rgba::rgb(0xf0, 0xf1, 0xf9),
                inverse_primary: Rgba::rgb(0xb4, 0xc5, 0xff),
                scrim: Rgba::new(15, 18, 28, 0.36),
            },
            (ColorPalette::UltraEmerald, true) => Self {
                is_dark: true,
                surface: Rgba::new(14, 19, 18, 0.88),
                surface_dim: Rgba::new(10, 14, 13, 0.90),
                surface_bright: Rgba::new(48, 59, 55, 0.96),
                surface_container_lowest: Rgba::new(9, 13, 12, 0.88),
                surface_container_low: Rgba::new(19, 25, 24, 0.92),
                surface_container: Rgba::new(25, 33, 31, 0.94),
                surface_container_high: Rgba::new(33, 43, 40, 0.96),
                surface_container_highest: Rgba::new(43, 55, 51, 0.97),

                primary: Rgba::rgb(0x66, 0xf0, 0xab),
                on_primary: Rgba::rgb(0x00, 0x38, 0x1e),
                primary_container: Rgba::rgb(0x0d, 0x54, 0x34),
                on_primary_container: Rgba::rgb(0xb5, 0xfc, 0xd4),

                secondary: Rgba::rgb(0xb4, 0xcc, 0xbe),
                on_secondary: Rgba::rgb(0x1f, 0x35, 0x2a),
                secondary_container: Rgba::rgb(0x33, 0x4b, 0x40),
                on_secondary_container: Rgba::rgb(0xd1, 0xe8, 0xda),

                tertiary: Rgba::rgb(0x7b, 0xd6, 0xf5),
                on_tertiary: Rgba::rgb(0x00, 0x35, 0x46),
                tertiary_container: Rgba::rgb(0x12, 0x4a, 0x5e),
                on_tertiary_container: Rgba::rgb(0xc5, 0xee, 0xff),

                online: Rgba::rgb(0x5d, 0xe6, 0xac),
                on_online: Rgba::rgb(0x00, 0x38, 0x21),
                online_container: Rgba::rgb(0x0e, 0x52, 0x35),
                on_online_container: Rgba::rgb(0xb8, 0xfb, 0xd8),

                error: Rgba::rgb(0xff, 0xb4, 0xab),
                on_error: Rgba::rgb(0x69, 0x00, 0x05),
                error_container: Rgba::rgb(0x6e, 0x1c, 0x27),
                on_error_container: Rgba::rgb(0xff, 0xda, 0xd6),

                on_surface: Rgba::rgb(0xe1, 0xe9, 0xe5),
                on_surface_variant: Rgba::rgb(0xa9, 0xbc, 0xb3),
                outline: Rgba::rgb(0x74, 0x87, 0x7e),
                outline_variant: Rgba::new(169, 188, 179, 0.18),
                inverse_surface: Rgba::rgb(0xe1, 0xe9, 0xe5),
                inverse_on_surface: Rgba::rgb(0x19, 0x21, 0x1e),
                inverse_primary: Rgba::rgb(0x00, 0x6c, 0x3e),
                scrim: Rgba::new(0, 0, 0, 0.56),
            },
            (ColorPalette::UltraEmerald, false) => Self {
                is_dark: false,
                surface: Rgba::new(244, 250, 247, 0.96),
                surface_dim: Rgba::rgb(0xd7, 0xe1, 0xdc),
                surface_bright: Rgba::rgb(0xf9, 0xfd, 0xfb),
                surface_container_lowest: Rgba::rgb(0xff, 0xff, 0xff),
                surface_container_low: Rgba::rgb(0xee, 0xf6, 0xf2),
                surface_container: Rgba::rgb(0xe7, 0xf0, 0xec),
                surface_container_high: Rgba::rgb(0xdf, 0xe9, 0xe4),
                surface_container_highest: Rgba::rgb(0xd6, 0xe2, 0xdc),

                primary: Rgba::rgb(0x00, 0x6c, 0x3e),
                on_primary: Rgba::rgb(0xff, 0xff, 0xff),
                primary_container: Rgba::rgb(0x9b, 0xfb, 0xc7),
                on_primary_container: Rgba::rgb(0x00, 0x21, 0x10),

                secondary: Rgba::rgb(0x4c, 0x63, 0x57),
                on_secondary: Rgba::rgb(0xff, 0xff, 0xff),
                secondary_container: Rgba::rgb(0xcf, 0xe9, 0xda),
                on_secondary_container: Rgba::rgb(0x0a, 0x20, 0x16),

                tertiary: Rgba::rgb(0x00, 0x66, 0x84),
                on_tertiary: Rgba::rgb(0xff, 0xff, 0xff),
                tertiary_container: Rgba::rgb(0xc5, 0xee, 0xff),
                on_tertiary_container: Rgba::rgb(0x00, 0x1f, 0x2a),

                online: Rgba::rgb(0x00, 0x6c, 0x45),
                on_online: Rgba::rgb(0xff, 0xff, 0xff),
                online_container: Rgba::rgb(0x9f, 0xf8, 0xcb),
                on_online_container: Rgba::rgb(0x00, 0x21, 0x13),

                error: Rgba::rgb(0xba, 0x1a, 0x1a),
                on_error: Rgba::rgb(0xff, 0xff, 0xff),
                error_container: Rgba::rgb(0xff, 0xda, 0xd6),
                on_error_container: Rgba::rgb(0x41, 0x00, 0x02),

                on_surface: Rgba::rgb(0x17, 0x1d, 0x1a),
                on_surface_variant: Rgba::rgb(0x3f, 0x49, 0x43),
                outline: Rgba::rgb(0x6f, 0x79, 0x73),
                outline_variant: Rgba::new(63, 73, 67, 0.16),
                inverse_surface: Rgba::rgb(0x2b, 0x32, 0x2e),
                inverse_on_surface: Rgba::rgb(0xec, 0xf2, 0xee),
                inverse_primary: Rgba::rgb(0x66, 0xf0, 0xab),
                scrim: Rgba::new(10, 20, 15, 0.36),
            },
            (ColorPalette::OrchidRose, true) => Self {
                is_dark: true,
                surface: Rgba::new(20, 15, 20, 0.88),
                surface_dim: Rgba::new(14, 11, 15, 0.90),
                surface_bright: Rgba::new(63, 52, 62, 0.96),
                surface_container_lowest: Rgba::new(13, 10, 14, 0.88),
                surface_container_low: Rgba::new(26, 20, 26, 0.92),
                surface_container: Rgba::new(34, 26, 34, 0.94),
                surface_container_high: Rgba::new(44, 34, 44, 0.96),
                surface_container_highest: Rgba::new(56, 44, 56, 0.97),

                primary: Rgba::rgb(0xf0, 0xb3, 0xe0),
                on_primary: Rgba::rgb(0x4b, 0x1d, 0x42),
                primary_container: Rgba::rgb(0x65, 0x34, 0x5a),
                on_primary_container: Rgba::rgb(0xff, 0xd7, 0xf3),

                secondary: Rgba::rgb(0xd8, 0xc0, 0xd0),
                on_secondary: Rgba::rgb(0x3c, 0x2b, 0x37),
                secondary_container: Rgba::rgb(0x52, 0x40, 0x4d),
                on_secondary_container: Rgba::rgb(0xf5, 0xdc, 0xed),

                tertiary: Rgba::rgb(0xb4, 0xc5, 0xff),
                on_tertiary: Rgba::rgb(0x16, 0x2b, 0x63),
                tertiary_container: Rgba::rgb(0x2e, 0x42, 0x7c),
                on_tertiary_container: Rgba::rgb(0xdc, 0xe2, 0xff),

                online: Rgba::rgb(0x7d, 0xd3, 0xfc),
                on_online: Rgba::rgb(0x06, 0x33, 0x4a),
                online_container: Rgba::rgb(0x17, 0x3f, 0x59),
                on_online_container: Rgba::rgb(0xcb, 0xee, 0xff),

                error: Rgba::rgb(0xff, 0xb4, 0xab),
                on_error: Rgba::rgb(0x69, 0x00, 0x05),
                error_container: Rgba::rgb(0x6e, 0x1c, 0x27),
                on_error_container: Rgba::rgb(0xff, 0xda, 0xd6),

                on_surface: Rgba::rgb(0xee, 0xe2, 0xec),
                on_surface_variant: Rgba::rgb(0xc6, 0xb4, 0xc1),
                outline: Rgba::rgb(0x8e, 0x7c, 0x8a),
                outline_variant: Rgba::new(198, 180, 193, 0.18),
                inverse_surface: Rgba::rgb(0xee, 0xe2, 0xec),
                inverse_on_surface: Rgba::rgb(0x25, 0x1d, 0x24),
                inverse_primary: Rgba::rgb(0x82, 0x4b, 0x75),
                scrim: Rgba::new(0, 0, 0, 0.56),
            },
            (ColorPalette::OrchidRose, false) => Self {
                is_dark: false,
                surface: Rgba::new(254, 247, 252, 0.96),
                surface_dim: Rgba::rgb(0xe5, 0xd9, 0xe2),
                surface_bright: Rgba::rgb(0xff, 0xfb, 0xfe),
                surface_container_lowest: Rgba::rgb(0xff, 0xff, 0xff),
                surface_container_low: Rgba::rgb(0xf8, 0xef, 0xf5),
                surface_container: Rgba::rgb(0xf3, 0xe8, 0xef),
                surface_container_high: Rgba::rgb(0xec, 0xe0, 0xe8),
                surface_container_highest: Rgba::rgb(0xe4, 0xd7, 0xe0),

                primary: Rgba::rgb(0x82, 0x4b, 0x75),
                on_primary: Rgba::rgb(0xff, 0xff, 0xff),
                primary_container: Rgba::rgb(0xff, 0xd7, 0xf3),
                on_primary_container: Rgba::rgb(0x35, 0x09, 0x2d),

                secondary: Rgba::rgb(0x6c, 0x58, 0x67),
                on_secondary: Rgba::rgb(0xff, 0xff, 0xff),
                secondary_container: Rgba::rgb(0xf5, 0xdc, 0xed),
                on_secondary_container: Rgba::rgb(0x25, 0x16, 0x22),

                tertiary: Rgba::rgb(0x3e, 0x57, 0xa0),
                on_tertiary: Rgba::rgb(0xff, 0xff, 0xff),
                tertiary_container: Rgba::rgb(0xdc, 0xe2, 0xff),
                on_tertiary_container: Rgba::rgb(0x0f, 0x22, 0x59),

                online: Rgba::rgb(0x03, 0x69, 0xa1),
                on_online: Rgba::rgb(0xff, 0xff, 0xff),
                online_container: Rgba::rgb(0xd1, 0xee, 0xff),
                on_online_container: Rgba::rgb(0x07, 0x35, 0x52),

                error: Rgba::rgb(0xba, 0x1a, 0x1a),
                on_error: Rgba::rgb(0xff, 0xff, 0xff),
                error_container: Rgba::rgb(0xff, 0xda, 0xd6),
                on_error_container: Rgba::rgb(0x41, 0x00, 0x02),

                on_surface: Rgba::rgb(0x20, 0x19, 0x1f),
                on_surface_variant: Rgba::rgb(0x4e, 0x43, 0x4c),
                outline: Rgba::rgb(0x80, 0x72, 0x7d),
                outline_variant: Rgba::new(78, 67, 76, 0.16),
                inverse_surface: Rgba::rgb(0x36, 0x2d, 0x34),
                inverse_on_surface: Rgba::rgb(0xfb, 0xee, 0xf7),
                inverse_primary: Rgba::rgb(0xf0, 0xb3, 0xe0),
                scrim: Rgba::new(24, 14, 22, 0.36),
            },
            (ColorPalette::SkySlate, true) => Self {
                is_dark: true,
                surface: Rgba::new(14, 18, 22, 0.88),
                surface_dim: Rgba::new(10, 13, 17, 0.90),
                surface_bright: Rgba::new(49, 57, 66, 0.96),
                surface_container_lowest: Rgba::new(9, 12, 16, 0.88),
                surface_container_low: Rgba::new(19, 24, 30, 0.92),
                surface_container: Rgba::new(25, 31, 39, 0.94),
                surface_container_high: Rgba::new(33, 41, 51, 0.96),
                surface_container_highest: Rgba::new(43, 53, 66, 0.97),

                primary: Rgba::rgb(0x8e, 0xd1, 0xfc),
                on_primary: Rgba::rgb(0x00, 0x34, 0x4d),
                primary_container: Rgba::rgb(0x0b, 0x4b, 0x6d),
                on_primary_container: Rgba::rgb(0xc9, 0xe8, 0xff),

                secondary: Rgba::rgb(0xb8, 0xc8, 0xd8),
                on_secondary: Rgba::rgb(0x23, 0x32, 0x3e),
                secondary_container: Rgba::rgb(0x39, 0x48, 0x56),
                on_secondary_container: Rgba::rgb(0xd4, 0xe4, 0xf4),

                tertiary: Rgba::rgb(0xd0, 0xbc, 0xf3),
                on_tertiary: Rgba::rgb(0x36, 0x26, 0x53),
                tertiary_container: Rgba::rgb(0x4d, 0x3d, 0x6b),
                on_tertiary_container: Rgba::rgb(0xec, 0xdd, 0xff),

                online: Rgba::rgb(0x7d, 0xd3, 0xfc),
                on_online: Rgba::rgb(0x06, 0x33, 0x4a),
                online_container: Rgba::rgb(0x17, 0x3f, 0x59),
                on_online_container: Rgba::rgb(0xcb, 0xee, 0xff),

                error: Rgba::rgb(0xff, 0xb4, 0xab),
                on_error: Rgba::rgb(0x69, 0x00, 0x05),
                error_container: Rgba::rgb(0x6e, 0x1c, 0x27),
                on_error_container: Rgba::rgb(0xff, 0xda, 0xd6),

                on_surface: Rgba::rgb(0xe1, 0xe7, 0xee),
                on_surface_variant: Rgba::rgb(0xa9, 0xb6, 0xc4),
                outline: Rgba::rgb(0x74, 0x81, 0x8f),
                outline_variant: Rgba::new(169, 182, 196, 0.18),
                inverse_surface: Rgba::rgb(0xe1, 0xe7, 0xee),
                inverse_on_surface: Rgba::rgb(0x19, 0x20, 0x27),
                inverse_primary: Rgba::rgb(0x0e, 0x63, 0x8e),
                scrim: Rgba::new(0, 0, 0, 0.56),
            },
            (ColorPalette::SkySlate, false) => Self {
                is_dark: false,
                surface: Rgba::new(245, 249, 253, 0.96),
                surface_dim: Rgba::rgb(0xd8, 0xe0, 0xe8),
                surface_bright: Rgba::rgb(0xfa, 0xfc, 0xff),
                surface_container_lowest: Rgba::rgb(0xff, 0xff, 0xff),
                surface_container_low: Rgba::rgb(0xef, 0xf4, 0xf9),
                surface_container: Rgba::rgb(0xe8, 0xef, 0xf6),
                surface_container_high: Rgba::rgb(0xe0, 0xe8, 0xf1),
                surface_container_highest: Rgba::rgb(0xd7, 0xe1, 0xeb),

                primary: Rgba::rgb(0x0e, 0x63, 0x8e),
                on_primary: Rgba::rgb(0xff, 0xff, 0xff),
                primary_container: Rgba::rgb(0xc9, 0xe8, 0xff),
                on_primary_container: Rgba::rgb(0x00, 0x1e, 0x2f),

                secondary: Rgba::rgb(0x50, 0x60, 0x6f),
                on_secondary: Rgba::rgb(0xff, 0xff, 0xff),
                secondary_container: Rgba::rgb(0xd4, 0xe4, 0xf4),
                on_secondary_container: Rgba::rgb(0x0d, 0x1d, 0x2a),

                tertiary: Rgba::rgb(0x65, 0x54, 0x85),
                on_tertiary: Rgba::rgb(0xff, 0xff, 0xff),
                tertiary_container: Rgba::rgb(0xec, 0xdd, 0xff),
                on_tertiary_container: Rgba::rgb(0x21, 0x10, 0x3e),

                online: Rgba::rgb(0x03, 0x69, 0xa1),
                on_online: Rgba::rgb(0xff, 0xff, 0xff),
                online_container: Rgba::rgb(0xd1, 0xee, 0xff),
                on_online_container: Rgba::rgb(0x07, 0x35, 0x52),

                error: Rgba::rgb(0xba, 0x1a, 0x1a),
                on_error: Rgba::rgb(0xff, 0xff, 0xff),
                error_container: Rgba::rgb(0xff, 0xda, 0xd6),
                on_error_container: Rgba::rgb(0x41, 0x00, 0x02),

                on_surface: Rgba::rgb(0x17, 0x1c, 0x21),
                on_surface_variant: Rgba::rgb(0x41, 0x4b, 0x54),
                outline: Rgba::rgb(0x71, 0x7b, 0x85),
                outline_variant: Rgba::new(65, 75, 84, 0.16),
                inverse_surface: Rgba::rgb(0x2c, 0x32, 0x38),
                inverse_on_surface: Rgba::rgb(0xed, 0xf2, 0xf7),
                inverse_primary: Rgba::rgb(0x8e, 0xd1, 0xfc),
                scrim: Rgba::new(10, 18, 28, 0.36),
            },
        }
    }

    /// Cairo fill color for the spring-animated sliding navigation pill.
    pub fn nav_pill_fill(&self) -> (f64, f64, f64, f64) {
        self.primary_container.with_alpha(0.95).as_cairo()
    }

    /// Cairo rim color for subtle specular edge on the sliding pill.
    pub fn nav_pill_rim(&self) -> (f64, f64, f64, f64) {
        let a = if self.is_dark { 0.16 } else { 0.12 };
        self.on_primary_container.with_alpha(a).as_cairo()
    }

    /// Emits GTK 4.14-compatible `@define-color` declarations (no `var(--*)`).
    pub fn to_gtk_css(self) -> String {
        let hover_filled = self.primary.blend(self.on_primary.with_alpha(0.08));
        let pressed_filled = self.primary.blend(self.on_primary.with_alpha(0.14));

        let hover_tonal = self
            .secondary_container
            .blend(self.on_secondary_container.with_alpha(0.08));
        let pressed_tonal = self
            .secondary_container
            .blend(self.on_secondary_container.with_alpha(0.14));

        let hover_error_tonal = self
            .error_container
            .blend(self.on_error_container.with_alpha(0.08));
        let pressed_error_tonal = self
            .error_container
            .blend(self.on_error_container.with_alpha(0.14));

        let state_hover = self.on_surface.with_alpha(0.08);
        let state_focus = self.on_surface.with_alpha(0.10);
        let state_pressed = self.on_surface.with_alpha(0.12);
        let state_dragged = self.on_surface.with_alpha(0.16);

        let state_hover_primary = self.primary.with_alpha(0.09);
        let state_pressed_primary = self.primary.with_alpha(0.14);

        let state_disabled_container = self.on_surface.with_alpha(0.12);
        let state_disabled_content = self.on_surface.with_alpha(0.38);

        let surface_rim = if self.is_dark {
            self.on_surface.with_alpha(0.05)
        } else {
            Rgba::new(255, 255, 255, 0.70)
        };
        let hero_rim = if self.is_dark {
            self.on_primary_container.with_alpha(0.14)
        } else {
            self.primary.with_alpha(0.14)
        };
        let hero_tint = self
            .surface_container_high
            .blend(self.primary_container.with_alpha(if self.is_dark { 0.42 } else { 0.32 }));

        let dropzone_border = self.primary.with_alpha(if self.is_dark { 0.34 } else { 0.42 });
        let dropzone_window_bg = self
            .surface_container
            .blend(self.primary_container.with_alpha(0.45));
        let dropzone_window_border = self.primary.with_alpha(0.80);
        let dropzone_active_bg = self
            .surface_container
            .blend(self.primary_container.with_alpha(0.72));

        let media_scrim = Rgba::new(10, 11, 16, 0.76);
        let media_scrim_fg = Rgba::rgb(0xff, 0xff, 0xff);
        let media_check_border = Rgba::new(255, 255, 255, 0.84);
        let cast_backdrop = Rgba::rgb(0x00, 0x00, 0x00);
        let elevation_shadow = if self.is_dark {
            Rgba::new(0, 0, 0, 0.36)
        } else {
            Rgba::new(15, 20, 35, 0.14)
        };

        let popover_bg = self.surface_container_high.with_alpha(1.0);
        let dialog_bg = self.surface_container.with_alpha(1.0);

        format!(
            "/* Generated by Oplus Ultra M3 Theme Engine (GTK 4.14 @define-color only) */\n\
@define-color accent_bg_color {primary};\n\
@define-color accent_fg_color {on_primary};\n\
@define-color accent_color {primary};\n\
@define-color window_bg_color {surface};\n\
@define-color window_fg_color {on_surface};\n\
@define-color view_bg_color {surface};\n\
@define-color view_fg_color {on_surface};\n\
@define-color headerbar_bg_color transparent;\n\
@define-color headerbar_fg_color {on_surface};\n\
@define-color headerbar_backdrop_color transparent;\n\
@define-color sidebar_bg_color {sc_low};\n\
@define-color sidebar_fg_color {on_surface};\n\
@define-color sidebar_backdrop_color {sc_low};\n\
@define-color card_bg_color {sc};\n\
@define-color card_fg_color {on_surface};\n\
@define-color popover_bg_color {popover_bg};\n\
@define-color popover_fg_color {on_surface};\n\
@define-color dialog_bg_color {dialog_bg};\n\
@define-color dialog_fg_color {on_surface};\n\
\n\
@define-color m3_surface {surface};\n\
@define-color m3_surface_dim {surface_dim};\n\
@define-color m3_surface_bright {surface_bright};\n\
@define-color m3_surface_container_lowest {sc_lowest};\n\
@define-color m3_surface_container_low {sc_low};\n\
@define-color m3_surface_container {sc};\n\
@define-color m3_surface_container_high {sc_high};\n\
@define-color m3_surface_container_highest {sc_highest};\n\
\n\
@define-color m3_primary {primary};\n\
@define-color m3_on_primary {on_primary};\n\
@define-color m3_primary_container {primary_container};\n\
@define-color m3_on_primary_container {on_primary_container};\n\
\n\
@define-color m3_secondary {secondary};\n\
@define-color m3_on_secondary {on_secondary};\n\
@define-color m3_secondary_container {secondary_container};\n\
@define-color m3_on_secondary_container {on_secondary_container};\n\
\n\
@define-color m3_tertiary {tertiary};\n\
@define-color m3_on_tertiary {on_tertiary};\n\
@define-color m3_tertiary_container {tertiary_container};\n\
@define-color m3_on_tertiary_container {on_tertiary_container};\n\
\n\
@define-color m3_online {online};\n\
@define-color m3_on_online {on_online};\n\
@define-color m3_online_container {online_container};\n\
@define-color m3_on_online_container {on_online_container};\n\
\n\
@define-color m3_error {error};\n\
@define-color m3_on_error {on_error};\n\
@define-color m3_error_container {error_container};\n\
@define-color m3_on_error_container {on_error_container};\n\
\n\
@define-color m3_on_surface {on_surface};\n\
@define-color m3_on_surface_variant {on_surface_variant};\n\
@define-color m3_outline {outline};\n\
@define-color m3_outline_variant {outline_variant};\n\
@define-color m3_inverse_surface {inverse_surface};\n\
@define-color m3_inverse_on_surface {inverse_on_surface};\n\
@define-color m3_inverse_primary {inverse_primary};\n\
@define-color m3_scrim {scrim};\n\
\n\
@define-color m3_state_hover {state_hover};\n\
@define-color m3_state_focus {state_focus};\n\
@define-color m3_state_pressed {state_pressed};\n\
@define-color m3_state_dragged {state_dragged};\n\
@define-color m3_state_hover_primary {state_hover_primary};\n\
@define-color m3_state_pressed_primary {state_pressed_primary};\n\
@define-color m3_state_disabled_container {state_disabled_container};\n\
@define-color m3_state_disabled_content {state_disabled_content};\n\
\n\
@define-color m3_filled_hover {hover_filled};\n\
@define-color m3_filled_pressed {pressed_filled};\n\
@define-color m3_tonal_hover {hover_tonal};\n\
@define-color m3_tonal_pressed {pressed_tonal};\n\
@define-color m3_error_tonal_hover {hover_error_tonal};\n\
@define-color m3_error_tonal_pressed {pressed_error_tonal};\n\
\n\
@define-color m3_surface_rim {surface_rim};\n\
@define-color m3_hero_rim {hero_rim};\n\
@define-color m3_hero_surface {hero_tint};\n\
@define-color m3_dropzone_border {dropzone_border};\n\
@define-color m3_dropzone_window_bg {dropzone_window_bg};\n\
@define-color m3_dropzone_window_border {dropzone_window_border};\n\
@define-color m3_dropzone_active_bg {dropzone_active_bg};\n\
@define-color m3_media_scrim {media_scrim};\n\
@define-color m3_media_scrim_fg {media_scrim_fg};\n\
@define-color m3_media_check_border {media_check_border};\n\
@define-color m3_cast_backdrop {cast_backdrop};\n\
@define-color m3_elevation_shadow {elevation_shadow};\n",
            primary = self.primary.to_css(),
            on_primary = self.on_primary.to_css(),
            surface = self.surface.to_css(),
            surface_dim = self.surface_dim.to_css(),
            surface_bright = self.surface_bright.to_css(),
            sc_lowest = self.surface_container_lowest.to_css(),
            sc_low = self.surface_container_low.to_css(),
            sc = self.surface_container.to_css(),
            sc_high = self.surface_container_high.to_css(),
            sc_highest = self.surface_container_highest.to_css(),
            popover_bg = popover_bg.to_css(),
            dialog_bg = dialog_bg.to_css(),
            primary_container = self.primary_container.to_css(),
            on_primary_container = self.on_primary_container.to_css(),
            secondary = self.secondary.to_css(),
            on_secondary = self.on_secondary.to_css(),
            secondary_container = self.secondary_container.to_css(),
            on_secondary_container = self.on_secondary_container.to_css(),
            tertiary = self.tertiary.to_css(),
            on_tertiary = self.on_tertiary.to_css(),
            tertiary_container = self.tertiary_container.to_css(),
            on_tertiary_container = self.on_tertiary_container.to_css(),
            online = self.online.to_css(),
            on_online = self.on_online.to_css(),
            online_container = self.online_container.to_css(),
            on_online_container = self.on_online_container.to_css(),
            error = self.error.to_css(),
            on_error = self.on_error.to_css(),
            error_container = self.error_container.to_css(),
            on_error_container = self.on_error_container.to_css(),
            on_surface = self.on_surface.to_css(),
            on_surface_variant = self.on_surface_variant.to_css(),
            outline = self.outline.to_css(),
            outline_variant = self.outline_variant.to_css(),
            inverse_surface = self.inverse_surface.to_css(),
            inverse_on_surface = self.inverse_on_surface.to_css(),
            inverse_primary = self.inverse_primary.to_css(),
            scrim = self.scrim.to_css(),
            state_hover = state_hover.to_css(),
            state_focus = state_focus.to_css(),
            state_pressed = state_pressed.to_css(),
            state_dragged = state_dragged.to_css(),
            state_hover_primary = state_hover_primary.to_css(),
            state_pressed_primary = state_pressed_primary.to_css(),
            state_disabled_container = state_disabled_container.to_css(),
            state_disabled_content = state_disabled_content.to_css(),
            hover_filled = hover_filled.to_css(),
            pressed_filled = pressed_filled.to_css(),
            hover_tonal = hover_tonal.to_css(),
            pressed_tonal = pressed_tonal.to_css(),
            hover_error_tonal = hover_error_tonal.to_css(),
            pressed_error_tonal = pressed_error_tonal.to_css(),
            surface_rim = surface_rim.to_css(),
            hero_rim = hero_rim.to_css(),
            hero_tint = hero_tint.to_css(),
            dropzone_border = dropzone_border.to_css(),
            dropzone_window_bg = dropzone_window_bg.to_css(),
            dropzone_window_border = dropzone_window_border.to_css(),
            dropzone_active_bg = dropzone_active_bg.to_css(),
            media_scrim = media_scrim.to_css(),
            media_scrim_fg = media_scrim_fg.to_css(),
            media_check_border = media_check_border.to_css(),
            cast_backdrop = cast_backdrop.to_css(),
            elevation_shadow = elevation_shadow.to_css(),
        )
    }
}

struct ThemeEngineState {
    pref: ThemePreference,
    provider: Option<gtk::CssProvider>,
    tokens: ColorSchemeTokens,
    listeners: Vec<Box<dyn Fn()>>,
}

thread_local! {
    static ENGINE: RefCell<ThemeEngineState> = RefCell::new(ThemeEngineState {
        pref: ThemePreference::default(),
        provider: None,
        tokens: ColorSchemeTokens::resolve(ColorPalette::PeriwinkleIndigo, true),
        listeners: Vec::new(),
    });
}

/// Initializes the M3 Theme Engine on GTK startup: loads saved preferences,
/// syncs `AdwStyleManager`, installs the unified `CssProvider`, and listens
/// for system dark/light switches.
pub fn init() {
    let pref = ThemePreference::load();
    let style_mgr = adw::StyleManager::default();
    style_mgr.set_color_scheme(pref.mode.to_adw());

    let provider = gtk::CssProvider::new();
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
    }

    ENGINE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.pref = pref;
        st.provider = Some(provider);
    });

    apply_current_theme();

    style_mgr.connect_dark_notify(|_| {
        apply_current_theme();
    });
}

/// Returns the active resolved Material 3 color tokens (safe for Cairo draw hooks).
pub fn current_tokens() -> ColorSchemeTokens {
    ENGINE.with(|cell| cell.borrow().tokens)
}

/// Returns the active user theme preference.
pub fn current_preference() -> ThemePreference {
    ENGINE.with(|cell| cell.borrow().pref)
}

/// Switches Dark / Light / System mode, persists preference, and hot-reloads CSS.
pub fn set_mode(mode: ThemeMode) {
    let pref = ENGINE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.pref.mode = mode;
        st.pref
    });
    pref.save();
    adw::StyleManager::default().set_color_scheme(mode.to_adw());
    apply_current_theme();
}

/// Switches the M3 Source Color palette, persists preference, and hot-reloads CSS.
pub fn set_palette(palette: ColorPalette) {
    let pref = ENGINE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.pref.palette = palette;
        st.pref
    });
    pref.save();
    apply_current_theme();
}

/// Registers a callback invoked whenever the active theme tokens change
/// (e.g. to queue redraws on Cairo `DrawingArea` indicators).
pub fn connect_theme_changed<F: Fn() + 'static>(cb: F) {
    ENGINE.with(|cell| {
        cell.borrow_mut().listeners.push(Box::new(cb));
    });
}

fn apply_current_theme() {
    let is_dark = adw::StyleManager::default().is_dark();

    ENGINE.with(|cell| {
        let mut st = cell.borrow_mut();
        let resolved_dark = match st.pref.mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => is_dark,
        };
        let tokens = ColorSchemeTokens::resolve(st.pref.palette, resolved_dark);
        st.tokens = tokens;

        if let Some(ref provider) = st.provider {
            let mut css = tokens.to_gtk_css();
            css.push('\n');
            css.push_str(include_str!("tokens.css"));
            css.push('\n');
            css.push_str(include_str!("style.css"));
            provider.load_from_string(&css);
        }
    });

    ENGINE.with(|cell| {
        let st = cell.borrow();
        for cb in &st.listeners {
            cb();
        }
    });
}
