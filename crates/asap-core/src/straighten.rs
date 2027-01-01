//! Document straightening, 90-degree rotation, fine rotation, and auto-deskew.

use crate::image_processing::downscale_if_needed;
use image::{DynamicImage, Rgb, RgbImage};

/// Applies a quarter-turn rotation (`0`, `90`, `180`, `270` degrees clockwise)
/// followed by an optional fine rotation angle in degrees (`-45.0..=45.0`).
///
/// Expands the output canvas on fine rotation to prevent unnecessary cropping.
pub fn rotate_document(img: &DynamicImage, quarter_turns: u8, fine_degrees: f32) -> DynamicImage {
    let base = match quarter_turns % 4 {
        1 => img.rotate90(),
        2 => img.rotate180(),
        3 => img.rotate270(),
        _ => img.clone(),
    };

    if fine_degrees.abs() < 0.05 {
        return base;
    }

    rotate_arbitrary_expand(&base, fine_degrees.clamp(-45.0, 45.0))
}

/// Estimates the skew angle in degrees (`-15.0..=15.0`) that best aligns
/// horizontal text/document lines using projection profile variance.
pub fn estimate_skew_angle(img: &DynamicImage) -> f32 {
    let small = downscale_if_needed(img, 360);
    let gray = small.to_luma8();
    let (w, h) = (gray.width() as i32, gray.height() as i32);
    if w < 16 || h < 16 {
        return 0.0;
    }

    // Coarse search: -15°..=15° in 1.0° steps.
    let mut best_angle = 0.0f32;
    let mut best_score = -1.0f64;
    for step in -15..=15 {
        let angle = step as f32;
        let score = projection_variance(&gray, w, h, angle);
        if score > best_score {
            best_score = score;
            best_angle = angle;
        }
    }

    // Fine search around best_angle in 0.25° steps.
    for sub in -4..=4 {
        let angle = best_angle + sub as f32 * 0.25;
        let score = projection_variance(&gray, w, h, angle);
        if score > best_score {
            best_score = score;
            best_angle = angle;
        }
    }

    best_angle
}

fn projection_variance(gray: &image::GrayImage, w: i32, h: i32, degrees: f32) -> f64 {
    let rad = degrees.to_radians();
    let sin = rad.sin();
    let cos = rad.cos();
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;

    let mut row_sums = vec![0.0f64; h as usize];
    for y in (0..h).step_by(2) {
        let dy = y as f32 - cy;
        for x in (0..w).step_by(2) {
            let dx = x as f32 - cx;
            let ry = (dx * sin + dy * cos + cy).round() as i32;
            if ry >= 0 && ry < h {
                // Invert so dark ink contributes high energy to rows.
                let ink = 255.0 - gray.get_pixel(x as u32, y as u32)[0] as f64;
                row_sums[ry as usize] += ink;
            }
        }
    }

    let n = row_sums.len() as f64;
    let mean = row_sums.iter().sum::<f64>() / n.max(1.0);
    row_sums
        .iter()
        .map(|&v| {
            let d = v - mean;
            d * d
        })
        .sum::<f64>()
        / n.max(1.0)
}

/// Rotates an image clockwise by `degrees` expanding the canvas so no corners are clipped.
/// Background pixels outside the original bounds are filled with white.
fn rotate_arbitrary_expand(img: &DynamicImage, degrees: f32) -> DynamicImage {
    let src = img.to_rgb8();
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    let rad = degrees.to_radians();
    let cos = rad.cos();
    let sin = rad.sin();

    let out_w = (sw * cos.abs() + sh * sin.abs()).ceil().max(1.0) as u32;
    let out_h = (sw * sin.abs() + sh * cos.abs()).ceil().max(1.0) as u32;

    let src_cx = (sw - 1.0) * 0.5;
    let src_cy = (sh - 1.0) * 0.5;
    let dst_cx = (out_w as f32 - 1.0) * 0.5;
    let dst_cy = (out_h as f32 - 1.0) * 0.5;

    let white = Rgb([255, 255, 255]);
    let mut out = RgbImage::from_pixel(out_w, out_h, white);

    for y in 0..out_h {
        let dy = y as f32 - dst_cy;
        for x in 0..out_w {
            let dx = x as f32 - dst_cx;
            let sx = cos * dx + sin * dy + src_cx;
            let sy = -sin * dx + cos * dy + src_cy;

            if sx >= 0.0 && sy >= 0.0 && sx <= sw - 1.0 && sy <= sh - 1.0 {
                let x0 = sx.floor() as u32;
                let y0 = sy.floor() as u32;
                let x1 = (x0 + 1).min(src.width() - 1);
                let y1 = (y0 + 1).min(src.height() - 1);
                let fx = sx - x0 as f32;
                let fy = sy - y0 as f32;

                let p00 = src.get_pixel(x0, y0).0;
                let p10 = src.get_pixel(x1, y0).0;
                let p01 = src.get_pixel(x0, y1).0;
                let p11 = src.get_pixel(x1, y1).0;

                let mut px = [0u8; 3];
                for c in 0..3 {
                    let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
                    let bot = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
                    px[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
                }
                out.put_pixel(x, y, Rgb(px));
            }
        }
    }

    DynamicImage::ImageRgb8(out)
}
