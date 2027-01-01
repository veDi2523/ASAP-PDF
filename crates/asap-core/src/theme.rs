//! Centralized Material You / Material Design 3 theme and colour engine.
//!
//! Generates complete light and dark semantic colour role palettes from any
//! user-selected accent HEX value while guaranteeing readable contrast.

use crate::error::{AsapError, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Default accent colour (Blue).
pub const DEFAULT_ACCENT_HEX: &str = "#2563EB";

/// Supported theme modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    Light,
    Dark,
    #[default]
    System,
}

/// RGBA/RGB sRGB colour represented as 8-bit channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Parses `#RRGGBB` or `RRGGBB` (case-insensitive).
    pub fn from_hex(hex: &str) -> Result<Self> {
        let trimmed = hex.trim().trim_start_matches('#');
        if trimmed.len() != 6 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(AsapError::InvalidHexColor(hex.to_string()));
        }
        let r = u8::from_str_radix(&trimmed[0..2], 16)
            .map_err(|_| AsapError::InvalidHexColor(hex.to_string()))?;
        let g = u8::from_str_radix(&trimmed[2..4], 16)
            .map_err(|_| AsapError::InvalidHexColor(hex.to_string()))?;
        let b = u8::from_str_radix(&trimmed[4..6], 16)
            .map_err(|_| AsapError::InvalidHexColor(hex.to_string()))?;
        Ok(Self { r, g, b })
    }

    /// Formats as uppercase `#RRGGBB`.
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// Converts to normalized `(r, g, b)` tuple in `0.0..=1.0`.
    pub fn to_f32(self) -> (f32, f32, f32) {
        (
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
        )
    }

    /// Relative luminance per WCAG 2.1.
    pub fn relative_luminance(self) -> f32 {
        fn linearize(v: f32) -> f32 {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        let (r, g, b) = self.to_f32();
        0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
    }

    /// Contrast ratio between two colours (`1.0..=21.0`).
    pub fn contrast_ratio(self, other: Self) -> f32 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (bright, dark) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (bright + 0.05) / (dark + 0.05)
    }

    /// Linearly blends `self` toward `other` by `t` (`0.0..=1.0`).
    pub fn blend(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| -> u8 {
            ((a as f32) * (1.0 - t) + (b as f32) * t).round().clamp(0.0, 255.0) as u8
        };
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
        }
    }

    /// Selects black or white foreground with higher WCAG contrast.
    pub fn accessible_on_color(self) -> Self {
        let white = Rgb::new(0xFF, 0xFF, 0xFF);
        let black = Rgb::new(0x11, 0x11, 0x11);
        if self.contrast_ratio(white) >= self.contrast_ratio(black) {
            white
        } else {
            black
        }
    }
}

/// Named Material You accent preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentPreset {
    pub name: &'static str,
    pub hex: &'static str,
}

/// Nine built-in Material You accent presets.
pub const ACCENT_PRESETS: &[AccentPreset] = &[
    AccentPreset { name: "Blue", hex: "#2563EB" },
    AccentPreset { name: "Purple", hex: "#8B5CF6" },
    AccentPreset { name: "Green", hex: "#16A34A" },
    AccentPreset { name: "Teal", hex: "#0D9488" },
    AccentPreset { name: "Pink", hex: "#EC4899" },
    AccentPreset { name: "Red", hex: "#DC2626" },
    AccentPreset { name: "Orange", hex: "#EA580C" },
    AccentPreset { name: "Yellow", hex: "#CA8A04" },
    AccentPreset { name: "Indigo", hex: "#4F46E5" },
];

/// Semantic Material 3 colour roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorPalette {
    pub primary: Rgb,
    pub on_primary: Rgb,
    pub primary_container: Rgb,
    pub on_primary_container: Rgb,
    pub secondary: Rgb,
    pub background: Rgb,
    pub on_background: Rgb,
    pub surface: Rgb,
    pub on_surface: Rgb,
    pub surface_variant: Rgb,
    pub card: Rgb,
    pub secondary_text: Rgb,
    pub icon: Rgb,
    pub outline: Rgb,
    pub error: Rgb,
}

impl ColorPalette {
    /// Generates the light Material 3 tonal palette for the given accent colour.
    pub fn light(accent: Rgb) -> Self {
        let white = Rgb::new(0xFF, 0xFF, 0xFF);
        let primary_container = accent.blend(white, 0.84);
        let on_primary_container = accent.blend(Rgb::new(0x00, 0x00, 0x00), 0.55);
        let secondary = accent.blend(Rgb::new(0x64, 0x74, 0x8B), 0.45);
        Self {
            primary: accent,
            on_primary: accent.accessible_on_color(),
            primary_container,
            on_primary_container,
            secondary,
            background: Rgb::new(0xFF, 0xFF, 0xFF),
            on_background: Rgb::new(0x11, 0x11, 0x11),
            surface: Rgb::new(0xF5, 0xF5, 0xF5),
            on_surface: Rgb::new(0x11, 0x11, 0x11),
            surface_variant: Rgb::new(0xEB, 0xEB, 0xEE),
            card: Rgb::new(0xFF, 0xFF, 0xFF),
            secondary_text: Rgb::new(0x55, 0x55, 0x55),
            icon: Rgb::new(0x22, 0x22, 0x22),
            outline: Rgb::new(0xCB, 0xD5, 0xE1),
            error: Rgb::new(0xDC, 0x26, 0x26),
        }
    }

    /// Generates the dark Material 3 tonal palette for the given accent colour.
    pub fn dark(accent: Rgb) -> Self {
        let white = Rgb::new(0xFF, 0xFF, 0xFF);
        let dark_base = Rgb::new(0x12, 0x12, 0x12);
        // Gently lift very dark accents for dark mode legibility.
        let primary = if accent.relative_luminance() < 0.12 {
            accent.blend(white, 0.30)
        } else {
            accent
        };
        let primary_container = accent.blend(dark_base, 0.65);
        let on_primary_container = accent.blend(white, 0.80);
        let secondary = primary.blend(Rgb::new(0x94, 0xA3, 0xB8), 0.45);
        Self {
            primary,
            on_primary: primary.accessible_on_color(),
            primary_container,
            on_primary_container,
            secondary,
            background: Rgb::new(0x12, 0x12, 0x12),
            on_background: Rgb::new(0xFF, 0xFF, 0xFF),
            surface: Rgb::new(0x1E, 0x1E, 0x1E),
            on_surface: Rgb::new(0xFF, 0xFF, 0xFF),
            surface_variant: Rgb::new(0x2C, 0x2C, 0x30),
            card: Rgb::new(0x25, 0x25, 0x25),
            secondary_text: Rgb::new(0xBD, 0xBD, 0xBD),
            icon: Rgb::new(0xFF, 0xFF, 0xFF),
            outline: Rgb::new(0x47, 0x55, 0x69),
            error: Rgb::new(0xF8, 0x71, 0x71),
        }
    }
}

/// Centralized, persistent theme manager independent of the scanner engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeManager {
    pub mode: ThemeMode,
    pub accent_hex: String,
    pub light_palette: ColorPalette,
    pub dark_palette: ColorPalette,
}

impl Default for ThemeManager {
    fn default() -> Self {
        Self::new(ThemeMode::System, DEFAULT_ACCENT_HEX)
            .expect("default accent hex is always valid")
    }
}

impl ThemeManager {
    /// Creates a new theme manager from a mode and accent HEX string.
    pub fn new(mode: ThemeMode, accent_hex: &str) -> Result<Self> {
        let accent = Rgb::from_hex(accent_hex)?;
        Ok(Self {
            mode,
            accent_hex: accent.to_hex(),
            light_palette: ColorPalette::light(accent),
            dark_palette: ColorPalette::dark(accent),
        })
    }

    /// Updates the accent colour and regenerates both light and dark palettes.
    pub fn set_accent_hex(&mut self, hex: &str) -> Result<()> {
        let accent = Rgb::from_hex(hex)?;
        self.accent_hex = accent.to_hex();
        self.light_palette = ColorPalette::light(accent);
        self.dark_palette = ColorPalette::dark(accent);
        Ok(())
    }

    /// Resets accent colour to the default blue (`#2563EB`).
    pub fn reset_accent(&mut self) {
        self.set_accent_hex(DEFAULT_ACCENT_HEX)
            .expect("default accent hex is always valid");
    }

    /// Updates the theme mode.
    pub fn set_mode(&mut self, mode: ThemeMode) {
        self.mode = mode;
    }

    /// Returns whether dark mode is active given the OS dark-mode flag.
    pub fn is_dark(&self, system_is_dark: bool) -> bool {
        match self.mode {
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
            ThemeMode::System => system_is_dark,
        }
    }

    /// Resolves the active semantic palette for the given OS dark-mode flag.
    pub fn active_palette(&self, system_is_dark: bool) -> &ColorPalette {
        if self.is_dark(system_is_dark) {
            &self.dark_palette
        } else {
            &self.light_palette
        }
    }

    /// Persists theme configuration to JSON.
    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| AsapError::io(parent, e))?;
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json).map_err(|e| AsapError::io(path, e))
    }

    /// Loads theme configuration from JSON, falling back to default if missing.
    pub fn load_from_file(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let data = std::fs::read_to_string(path).map_err(|e| AsapError::io(path, e))?;
        let mut manager: Self = serde_json::from_str(&data)?;
        // Always ensure palettes match the stored HEX value.
        let accent = Rgb::from_hex(&manager.accent_hex)?;
        manager.accent_hex = accent.to_hex();
        manager.light_palette = ColorPalette::light(accent);
        manager.dark_palette = ColorPalette::dark(accent);
        Ok(manager)
    }
}
