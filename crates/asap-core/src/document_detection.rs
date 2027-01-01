//! Pure-Rust document boundary and four-corner detection.
//!
//! Uses grayscale downscaling, Gaussian smoothing, Canny edge detection, and
//! extreme-point convex hull scoring to locate a document quadrilateral while
//! remaining fast enough for live preview frames on Android ARM64.

use crate::crop::{CropQuad, Point2D};
use crate::error::{AsapError, Result};
use crate::image_processing::downscale_if_needed;
use image::DynamicImage;
use imageproc::edges::canny;
use imageproc::filter::gaussian_blur_f32;
use serde::{Deserialize, Serialize};

/// Result of running automatic document boundary detection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DetectionResult {
    /// Detected normalized quadrilateral (`TL, TR, BR, BL`).
    pub quad: CropQuad,
    /// Confidence score in `0.0..=1.0`.
    pub confidence: f32,
    /// `true` when detection fell back to the full frame (with inset margin).
    pub is_fallback: bool,
}

/// Detects the most likely document quadrilateral in `img`.
///
/// Always returns a valid normalized [`CropQuad`] — if no strong document edge
/// is found (e.g. blank wall or extreme low light), returns a safe inset
/// fallback quad with `is_fallback = true`.
pub fn detect_document(img: &DynamicImage) -> DetectionResult {
    match detect_document_strict(img) {
        Ok((quad, confidence)) => DetectionResult {
            quad,
            confidence,
            is_fallback: false,
        },
        Err(_) => DetectionResult {
            quad: CropQuad::full_frame(),
            confidence: 0.0,
            is_fallback: true,
        },
    }
}

/// Runs detection strictly, returning an error if no plausible document boundary is found.
pub fn detect_document_strict(img: &DynamicImage) -> Result<(CropQuad, f32)> {
    let small = downscale_if_needed(img, 512);
    let gray = small.to_luma8();
    let (w, h) = (gray.width(), gray.height());
    if w < 16 || h < 16 {
        return Err(AsapError::DetectionFailed("Image too small".to_string()));
    }

    // Smooth noise before edge detection (helps with low-light photos).
    let blurred = gaussian_blur_f32(&gray, 1.4);

    // Estimate adaptive Canny thresholds from median brightness / gradient spread.
    let (low_t, high_t) = adaptive_canny_thresholds(&blurred);
    let edges = canny(&blurred, low_t, high_t);

    // Collect strong edge pixel coordinates, skipping a 2px border to ignore sensor artifacts.
    let mut edge_pts: Vec<(f32, f32)> = Vec::new();
    let mut total_edge_pixels = 0usize;
    for y in 2..(h - 2) {
        for x in 2..(w - 2) {
            if edges.get_pixel(x, y)[0] > 0 {
                total_edge_pixels += 1;
                edge_pts.push((x as f32 / w as f32, y as f32 / h as f32));
            }
        }
    }

    // If too few edge pixels exist, no document boundary is present.
    let min_edges = ((w * h) as f32 * 0.008) as usize;
    if total_edge_pixels < min_edges {
        return Err(AsapError::DetectionFailed(
            "Insufficient edge contrast detected".to_string(),
        ));
    }

    // Find extreme corners using diagonal projections:
    //   TL minimizes (x + y)
    //   BR maximizes (x + y)
    //   TR maximizes (x - y)
    //   BL minimizes (x - y)
    // Use the 1% percentile band to reject isolated outlier speckles.
    let tl = extreme_corner(&edge_pts, |x, y| x + y, false);
    let br = extreme_corner(&edge_pts, |x, y| x + y, true);
    let tr = extreme_corner(&edge_pts, |x, y| x - y, true);
    let bl = extreme_corner(&edge_pts, |x, y| x - y, false);

    let quad = CropQuad {
        top_left: Point2D::new(tl.0, tl.1).clamped(),
        top_right: Point2D::new(tr.0, tr.1).clamped(),
        bottom_right: Point2D::new(br.0, br.1).clamped(),
        bottom_left: Point2D::new(bl.0, bl.1).clamped(),
    };

    let area = quad.area();
    if !(0.12..=0.995).contains(&area) || !quad.is_valid() {
        return Err(AsapError::DetectionFailed(format!(
            "Detected quad area ({area:.3}) outside valid document bounds"
        )));
    }

    // Confidence heuristic: prefers moderate-to-large well-formed quads.
    let area_score = ((area - 0.12) / 0.70).clamp(0.0, 1.0);
    let edge_density = (total_edge_pixels as f32 / (w * h) as f32).clamp(0.0, 0.2);
    let density_score = (edge_density / 0.08).clamp(0.0, 1.0);
    let confidence = (0.65 * area_score + 0.35 * density_score).clamp(0.0, 1.0);

    Ok((quad, confidence))
}

fn adaptive_canny_thresholds(gray: &image::GrayImage) -> (f32, f32) {
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let count = (gray.width() as f64) * (gray.height() as f64);
    for p in gray.pixels() {
        let v = p[0] as f64;
        sum += v;
        sum_sq += v * v;
    }
    let mean = sum / count.max(1.0);
    let variance = (sum_sq / count.max(1.0) - mean * mean).max(0.0);
    let std_dev = variance.sqrt() as f32;

    // Lower thresholds slightly for low-light scenes.
    let high = (std_dev * 1.4).clamp(25.0, 120.0);
    let low = (high * 0.45).clamp(10.0, 60.0);
    (low, high)
}

fn extreme_corner<F>(pts: &[(f32, f32)], score_fn: F, maximize: bool) -> (f32, f32)
where
    F: Fn(f32, f32) -> f32,
{
    let mut scored: Vec<(f32, f32, f32)> = pts
        .iter()
        .map(|&(x, y)| (score_fn(x, y), x, y))
        .collect();

    if maximize {
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    } else {
        scored.sort_by(|a, b| a.0.total_cmp(&b.0));
    }

    // Average the top few extreme points (up to 12) for robustness against single noisy pixels.
    let take = (scored.len() / 200).clamp(1, 12);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    for &(_, x, y) in scored.iter().take(take) {
        sx += x;
        sy += y;
    }
    (sx / take as f32, sy / take as f32)
}
