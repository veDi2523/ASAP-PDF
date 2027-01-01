//! ASAP-PDF core engine.
//!
//! Offline-first, pure-Rust document scanning pipeline providing:
//! - Automatic document boundary and corner detection
//! - Perspective homography crop and Undo/Redo history
//! - Straightening, 90° and fine rotation, and auto-deskew
//! - 5 document filters + brightness/contrast/sharpness/threshold adjustments
//! - Quality presets (Low / Medium / High) without upscaling
//! - Multi-page document management & physical paper layouts
//! - Pure-Rust multi-page PDF generation with metadata and compression
//! - Centralized Material You / Material Design 3 theme and colour engine
//! - Persistent JSON settings and local storage management

pub mod crop;
pub mod document_detection;
pub mod error;
pub mod filters;
pub mod image_processing;
pub mod page_manager;
pub mod pdf_engine;
pub mod settings;
pub mod storage;
pub mod straighten;
pub mod theme;
pub mod worker;

pub use error::{AsapError, Result};

use crop::apply_perspective_crop;
use filters::apply_filter;
use image::DynamicImage;
use page_manager::PageConfig;
use straighten::rotate_document;

/// Runs the complete non-destructive image pipeline for a single page:
/// 1. Perspective crop
/// 2. Rotation / straightening
/// 3. Filter preset + adjustments
pub fn process_page_image(original: &DynamicImage, config: &PageConfig) -> Result<DynamicImage> {
    let cropped = apply_perspective_crop(original, &config.crop_quad)?;
    let straightened = rotate_document(&cropped, config.quarter_turns, config.fine_rotation_deg);
    Ok(apply_filter(&straightened, config.filter, config.adjustments))
}
