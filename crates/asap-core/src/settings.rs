//! Persistent application settings stored offline as JSON.

use crate::error::{AsapError, Result};
use crate::filters::FilterKind;
use crate::image_processing::QualityPreset;
use crate::page_manager::{PageOrientation, PaperSize};
use crate::theme::{ThemeManager, ThemeMode};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Scanning default preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanningPreferences {
    pub default_quality: QualityPreset,
    pub default_filter: FilterKind,
    pub auto_crop: bool,
    pub auto_capture: bool,
}

impl Default for ScanningPreferences {
    fn default() -> Self {
        Self {
            default_quality: QualityPreset::High,
            default_filter: FilterKind::AutoColor,
            auto_crop: true,
            auto_capture: false,
        }
    }
}

/// PDF export default preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfPreferences {
    pub default_paper_size: PaperSize,
    pub default_orientation: PageOrientation,
    pub default_filename_format: String,
    pub default_export_quality: QualityPreset,
}

impl Default for PdfPreferences {
    fn default() -> Self {
        Self {
            default_paper_size: PaperSize::A4,
            default_orientation: PageOrientation::Auto,
            default_filename_format: "ASAP_Scan_{date}_{time}".to_string(),
            default_export_quality: QualityPreset::High,
        }
    }
}

/// Root persisted application configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AppSettings {
    pub theme: ThemeManager,
    pub scanning: ScanningPreferences,
    pub pdf: PdfPreferences,
}

impl AppSettings {
    /// Saves settings atomically to a JSON file.
    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| AsapError::io(parent, e))?;
        }
        let tmp_path = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp_path, json).map_err(|e| AsapError::io(&tmp_path, e))?;
        std::fs::rename(&tmp_path, path).map_err(|e| AsapError::io(path, e))
    }

    /// Loads settings from JSON, returning defaults if the file does not exist yet.
    pub fn load_from_file(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let contents = std::fs::read_to_string(path).map_err(|e| AsapError::io(path, e))?;
        Ok(serde_json::from_str(&contents)?)
    }

    /// Convenience helper to update theme mode.
    pub fn set_theme_mode(&mut self, mode: ThemeMode) {
        self.theme.set_mode(mode);
    }

    /// Convenience helper to update accent colour HEX.
    pub fn set_accent_hex(&mut self, hex: &str) -> Result<()> {
        self.theme.set_accent_hex(hex)
    }
}
