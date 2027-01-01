//! Typed errors for the ASAP-PDF core engine.

use std::path::PathBuf;
use thiserror::Error;

/// Unified error type returned across all `asap-core` modules.
#[derive(Debug, Error)]
pub enum AsapError {
    #[error("I/O error at {path:?}: {source}")]
    Io {
        path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },

    #[error("Image processing error: {0}")]
    Image(#[from] image::ImageError),

    #[error("Unsupported image format: {0}")]
    UnsupportedFormat(String),

    #[error("Document boundary detection failed: {0}")]
    DetectionFailed(String),

    #[error("Invalid crop quadrilateral: {0}")]
    InvalidCrop(String),

    #[error("Invalid custom page dimensions: width={width_mm}mm, height={height_mm}mm")]
    InvalidPageDimensions { width_mm: f32, height_mm: f32 },

    #[error("Invalid accent colour HEX value: {0}")]
    InvalidHexColor(String),

    #[error("PDF generation failed: {0}")]
    PdfGeneration(String),

    #[error("Page not found: {0}")]
    PageNotFound(String),

    #[error("Insufficient storage: required {required_bytes} bytes, available {available_bytes} bytes")]
    InsufficientStorage {
        required_bytes: u64,
        available_bytes: u64,
    },

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("Camera error: {0}")]
    Camera(String),

    #[error("Camera permission denied")]
    PermissionDenied,
}

impl AsapError {
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: Some(path.into()),
            source,
        }
    }
}

pub type Result<T> = std::result::Result<T, AsapError>;
