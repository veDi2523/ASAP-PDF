//! Image quality presets, aspect-preserving downscaling, and JPEG encoding.

use crate::error::{AsapError, Result};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat};
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::path::Path;

/// User-selectable picture quality presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityPreset {
    /// Smaller file size: stronger compression and reduced dimensions.
    Low,
    /// Balanced quality and storage.
    Medium,
    /// Maximum practical document clarity with minimal compression.
    #[default]
    High,
}

impl QualityPreset {
    /// Maximum long-edge pixel dimension for this preset.
    /// Images smaller than this are never upscaled.
    pub fn max_long_edge(self) -> u32 {
        match self {
            QualityPreset::Low => 1240,    // ~150 DPI A4
            QualityPreset::Medium => 1754, // ~200 DPI A4
            QualityPreset::High => 2480,   // ~300 DPI A4
        }
    }

    /// JPEG encoder quality (1..=100).
    pub fn jpeg_quality(self) -> u8 {
        match self {
            QualityPreset::Low => 60,
            QualityPreset::Medium => 78,
            QualityPreset::High => 92,
        }
    }

    /// Human-readable label for UI display.
    pub fn label(self) -> &'static str {
        match self {
            QualityPreset::Low => "Low",
            QualityPreset::Medium => "Medium",
            QualityPreset::High => "High",
        }
    }
}

/// Loads an image from disk, verifying the format is supported.
pub fn load_image(path: &Path) -> Result<DynamicImage> {
    let bytes = std::fs::read(path).map_err(|e| AsapError::io(path, e))?;
    load_image_from_bytes(&bytes)
}

/// Decodes an image from memory bytes, rejecting unsupported formats cleanly.
pub fn load_image_from_bytes(bytes: &[u8]) -> Result<DynamicImage> {
    let format = image::guess_format(bytes)
        .map_err(|_| AsapError::UnsupportedFormat("Unrecognized image signature".to_string()))?;
    match format {
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP | ImageFormat::Bmp => {
            Ok(image::load_from_memory_with_format(bytes, format)?)
        }
        other => Err(AsapError::UnsupportedFormat(format!("{other:?}"))),
    }
}

/// Downscales an image so its longer edge is at most `max_long_edge`.
/// Never upscales images that are already smaller.
pub fn downscale_if_needed(img: &DynamicImage, max_long_edge: u32) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    let long_edge = w.max(h);
    if long_edge <= max_long_edge || max_long_edge == 0 {
        return img.clone();
    }
    let scale = max_long_edge as f64 / long_edge as f64;
    let new_w = ((w as f64) * scale).round().max(1.0) as u32;
    let new_h = ((h as f64) * scale).round().max(1.0) as u32;
    img.resize_exact(new_w, new_h, FilterType::Triangle)
}

/// Creates a memory-efficient thumbnail image (default max edge: 240px).
pub fn generate_thumbnail(img: &DynamicImage, max_edge: u32) -> DynamicImage {
    downscale_if_needed(img, max_edge)
}

/// Applies quality preset scaling and encodes the image as baseline JPEG bytes.
pub fn encode_jpeg_with_preset(img: &DynamicImage, preset: QualityPreset) -> Result<Vec<u8>> {
    let resized = downscale_if_needed(img, preset.max_long_edge());
    encode_jpeg_bytes(&resized, preset.jpeg_quality())
}

/// Encodes an image to JPEG bytes at the given quality (1..=100).
pub fn encode_jpeg_bytes(img: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let rgb = img.to_rgb8();
    let mut buffer = Vec::new();
    let mut cursor = Cursor::new(&mut buffer);
    let mut encoder = JpegEncoder::new_with_quality(&mut cursor, quality.clamp(1, 100));
    encoder.encode_image(&DynamicImage::ImageRgb8(rgb))?;
    Ok(buffer)
}

/// Saves an image to disk as JPEG at the specified quality.
pub fn save_jpeg(img: &DynamicImage, path: &Path, quality: u8) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AsapError::io(parent, e))?;
    }
    let bytes = encode_jpeg_bytes(img, quality)?;
    std::fs::write(path, bytes).map_err(|e| AsapError::io(path, e))
}
