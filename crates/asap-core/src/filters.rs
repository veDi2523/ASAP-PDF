//! Document image filters and manual adjustments.
//!
//! All filters operate non-destructively on a source image so switching
//! filters never loses original pixel data or prior edits.

use image::{DynamicImage, Luma, Rgb, RgbImage};
use imageproc::filter::gaussian_blur_f32;
use serde::{Deserialize, Serialize};

/// Available document filter presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    /// Unmodified original appearance.
    OriginalColor,
    /// Automatic colour balance and contrast enhancement.
    #[default]
    AutoColor,
    /// Monochrome grayscale document.
    Grayscale,
    /// High-contrast adaptive black-and-white document.
    BlackAndWhite,
    /// Brightened background with enhanced ink/writing contrast.
    Whiteboard,
}

impl FilterKind {
    pub fn label(self) -> &'static str {
        match self {
            FilterKind::OriginalColor => "Original Color",
            FilterKind::AutoColor => "Auto Color",
            FilterKind::Grayscale => "Grayscale",
            FilterKind::BlackAndWhite => "Black & White",
            FilterKind::Whiteboard => "Whiteboard",
        }
    }
}

/// Fine-grained adjustments applied on top of the selected filter.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FilterAdjustments {
    /// Brightness offset in `-1.0..=1.0` (0.0 = neutral).
    pub brightness: f32,
    /// Contrast multiplier in `0.5..=2.0` (1.0 = neutral).
    pub contrast: f32,
    /// Gentle unsharp mask strength in `0.0..=1.0` (0.0 = off).
    pub sharpness: f32,
    /// Threshold bias for Black & White / Whiteboard in `0.0..=1.0` (0.5 = balanced).
    pub threshold: f32,
}

impl Default for FilterAdjustments {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            sharpness: 0.15,
            threshold: 0.5,
        }
    }
}

impl FilterAdjustments {
    /// Clamps every parameter to its safe operating range.
    pub fn clamped(self) -> Self {
        Self {
            brightness: self.brightness.clamp(-1.0, 1.0),
            contrast: self.contrast.clamp(0.5, 2.0),
            sharpness: self.sharpness.clamp(0.0, 1.0),
            threshold: self.threshold.clamp(0.0, 1.0),
        }
    }
}

/// Applies the chosen filter preset and fine adjustments to `img`.
pub fn apply_filter(
    img: &DynamicImage,
    filter: FilterKind,
    adjustments: FilterAdjustments,
) -> DynamicImage {
    let adj = adjustments.clamped();
    let base = match filter {
        FilterKind::OriginalColor => img.to_rgb8(),
        FilterKind::AutoColor => auto_color_enhance(&img.to_rgb8()),
        FilterKind::Grayscale => grayscale_rgb(img),
        FilterKind::BlackAndWhite => adaptive_black_and_white(img, adj.threshold),
        FilterKind::Whiteboard => whiteboard_enhance(&img.to_rgb8(), adj.threshold),
    };

    let adjusted = apply_brightness_contrast(&base, adj.brightness, adj.contrast);

    // Avoid sharpening already-binarized B&W output or negligible values.
    let final_img = if filter != FilterKind::BlackAndWhite && adj.sharpness > 0.02 {
        unsharp_mask_gentle(&adjusted, adj.sharpness)
    } else {
        adjusted
    };

    DynamicImage::ImageRgb8(final_img)
}

/// Converts to grayscale stored as 3-channel RGB for uniform downstream encoding.
fn grayscale_rgb(img: &DynamicImage) -> RgbImage {
    let luma = img.to_luma8();
    let (w, h) = luma.dimensions();
    let mut out = RgbImage::new(w, h);
    for (x, y, p) in luma.enumerate_pixels() {
        let v = p[0];
        out.put_pixel(x, y, Rgb([v, v, v]));
    }
    out
}

/// Automatic percentile contrast stretch per channel for crisp, natural scans.
fn auto_color_enhance(src: &RgbImage) -> RgbImage {
    let mut hist = [[0u32; 256]; 3];
    let total = (src.width() as u64 * src.height() as u64).max(1);
    for p in src.pixels() {
        hist[0][p[0] as usize] += 1;
        hist[1][p[1] as usize] += 1;
        hist[2][p[2] as usize] += 1;
    }

    let mut lut = [[0u8; 256]; 3];
    let low_cut = (total as f64 * 0.01) as u64;
    let high_cut = (total as f64 * 0.99) as u64;

    for c in 0..3 {
        let mut cum = 0u64;
        let mut low = 0u8;
        let mut high = 255u8;
        for v in 0..256 {
            cum += hist[c][v] as u64;
            if cum <= low_cut {
                low = v as u8;
            }
            if cum <= high_cut {
                high = v as u8;
            }
        }
        let span = (high.saturating_sub(low) as f32).max(1.0);
        for v in 0..256 {
            let stretched = ((v as f32 - low as f32) / span * 255.0).clamp(0.0, 255.0);
            // Blend 80% stretched + 20% original to avoid harsh clipping.
            lut[c][v] = (stretched * 0.8 + v as f32 * 0.2).round() as u8;
        }
    }

    let mut out = src.clone();
    for p in out.pixels_mut() {
        p[0] = lut[0][p[0] as usize];
        p[1] = lut[1][p[1] as usize];
        p[2] = lut[2][p[2] as usize];
    }
    out
}

/// Adaptive local thresholding using integral images for crisp text even under shadows.
fn adaptive_black_and_white(img: &DynamicImage, threshold_param: f32) -> RgbImage {
    let gray = img.to_luma8();
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    let integral = build_integral_image(&gray);

    // Local window radius scaled gently with image size.
    let radius = ((w.min(h) / 32).clamp(8, 36)) as isize;
    // Map threshold_param (0.0..=1.0) to relative darkness bias (0.02..=0.22).
    let bias = 0.02 + (1.0 - threshold_param.clamp(0.0, 1.0)) * 0.20;

    let mut out = RgbImage::new(w as u32, h as u32);
    for y in 0..h {
        let y0 = (y as isize - radius).max(0) as usize;
        let y1 = (y as isize + radius).min(h as isize - 1) as usize;
        for x in 0..w {
            let x0 = (x as isize - radius).max(0) as usize;
            let x1 = (x as isize + radius).min(w as isize - 1) as usize;
            let area = ((x1 - x0 + 1) * (y1 - y0 + 1)) as f32;
            let sum = rect_sum(&integral, w + 1, x0, y0, x1, y1) as f32;
            let local_mean = sum / area;
            let px = gray.get_pixel(x as u32, y as u32)[0] as f32;
            let v = if px < local_mean * (1.0 - bias) { 0u8 } else { 255u8 };
            out.put_pixel(x as u32, y as u32, Rgb([v, v, v]));
        }
    }
    out
}

/// Brightens the background (division normalization) while preserving ink colors.
fn whiteboard_enhance(src: &RgbImage, threshold_param: f32) -> RgbImage {
    let (w, h) = src.dimensions();
    let gray = DynamicImage::ImageRgb8(src.clone()).to_luma8();
    let sigma = ((w.min(h) as f32) * 0.04).clamp(6.0, 28.0);
    let bg = gaussian_blur_f32(&gray, sigma);
    let boost = 0.90 + threshold_param.clamp(0.0, 1.0) * 0.20;

    let mut out = RgbImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let bg_val = (bg.get_pixel(x, y)[0] as f32).max(16.0);
            let p = src.get_pixel(x, y).0;
            let scale = (255.0 / bg_val) * boost;
            let r = (p[0] as f32 * scale).clamp(0.0, 255.0) as u8;
            let g = (p[1] as f32 * scale).clamp(0.0, 255.0) as u8;
            let b = (p[2] as f32 * scale).clamp(0.0, 255.0) as u8;
            out.put_pixel(x, y, Rgb([r, g, b]));
        }
    }
    out
}

fn apply_brightness_contrast(src: &RgbImage, brightness: f32, contrast: f32) -> RgbImage {
    if brightness.abs() < 1e-3 && (contrast - 1.0).abs() < 1e-3 {
        return src.clone();
    }
    let b_offset = brightness * 128.0;
    let mut lut = [0u8; 256];
    for v in 0..256 {
        let centered = (v as f32 - 128.0) * contrast + 128.0 + b_offset;
        lut[v] = centered.round().clamp(0.0, 255.0) as u8;
    }
    let mut out = src.clone();
    for p in out.pixels_mut() {
        p[0] = lut[p[0] as usize];
        p[1] = lut[p[1] as usize];
        p[2] = lut[p[2] as usize];
    }
    out
}

/// Gentle unsharp mask keeping small text legible without harsh ringing/halos.
fn unsharp_mask_gentle(src: &RgbImage, strength: f32) -> RgbImage {
    let amount = strength.clamp(0.0, 1.0) * 0.75; // cap to prevent excessive sharpening
    let (w, h) = src.dimensions();
    let blurred = gaussian_blur_f32(&DynamicImage::ImageRgb8(src.clone()).to_luma8(), 1.0);
    let mut out = src.clone();
    for y in 0..h {
        for x in 0..w {
            let p = src.get_pixel(x, y).0;
            let luma_orig = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            let luma_blur = blurred.get_pixel(x, y)[0] as f32;
            let delta = (luma_orig - luma_blur) * amount;
            let r = (p[0] as f32 + delta).round().clamp(0.0, 255.0) as u8;
            let g = (p[1] as f32 + delta).round().clamp(0.0, 255.0) as u8;
            let b = (p[2] as f32 + delta).round().clamp(0.0, 255.0) as u8;
            out.put_pixel(x, y, Rgb([r, g, b]));
        }
    }
    out
}

fn build_integral_image(gray: &image::ImageBuffer<Luma<u8>, Vec<u8>>) -> Vec<u64> {
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    let stride = w + 1;
    let mut integral = vec![0u64; stride * (h + 1)];
    for y in 0..h {
        let mut row_sum = 0u64;
        for x in 0..w {
            row_sum += gray.get_pixel(x as u32, y as u32)[0] as u64;
            integral[(y + 1) * stride + (x + 1)] = integral[y * stride + (x + 1)] + row_sum;
        }
    }
    integral
}

fn rect_sum(integral: &[u64], stride: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> u64 {
    let a = integral[y0 * stride + x0];
    let b = integral[y0 * stride + (x1 + 1)];
    let c = integral[(y1 + 1) * stride + x0];
    let d = integral[(y1 + 1) * stride + (x1 + 1)];
    d + a - b - c
}
