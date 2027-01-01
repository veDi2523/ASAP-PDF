//! Cropping, normalized four-corner management, perspective homography warp, and undo/redo history.

use crate::error::{AsapError, Result};
use image::{DynamicImage, Rgb, RgbImage};
use serde::{Deserialize, Serialize};

/// Normalized 2D coordinate (`x` and `y` in `0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point2D {
    pub x: f32,
    pub y: f32,
}

impl Point2D {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// Clamps coordinates inside image boundaries `[0.0, 1.0]`.
    pub fn clamped(self) -> Self {
        Self {
            x: self.x.clamp(0.0, 1.0),
            y: self.y.clamp(0.0, 1.0),
        }
    }

    /// Euclidean distance to another point in pixel space scaled by `(width, height)`.
    pub fn distance_px(self, other: Self, width: f32, height: f32) -> f32 {
        let dx = (self.x - other.x) * width;
        let dy = (self.y - other.y) * height;
        (dx * dx + dy * dy).sqrt()
    }
}

/// Ordered quadrilateral defining a document's four corners in normalized image coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CropQuad {
    pub top_left: Point2D,
    pub top_right: Point2D,
    pub bottom_right: Point2D,
    pub bottom_left: Point2D,
}

impl Default for CropQuad {
    fn default() -> Self {
        Self::full_frame()
    }
}

impl CropQuad {
    /// Returns a quad covering the entire image frame.
    pub const fn full_frame() -> Self {
        Self {
            top_left: Point2D::new(0.0, 0.0),
            top_right: Point2D::new(1.0, 0.0),
            bottom_right: Point2D::new(1.0, 1.0),
            bottom_left: Point2D::new(0.0, 1.0),
        }
    }

    /// Clamps all four corners inside `[0.0, 1.0]`, preventing accidental out-of-bounds crops.
    pub fn clamped(self) -> Self {
        Self {
            top_left: self.top_left.clamped(),
            top_right: self.top_right.clamped(),
            bottom_right: self.bottom_right.clamped(),
            bottom_left: self.bottom_left.clamped(),
        }
    }

    /// Moves a single corner by index (`0=TL, 1=TR, 2=BR, 3=BL`), clamped to bounds.
    pub fn set_corner(&mut self, index: usize, pt: Point2D) {
        let clamped = pt.clamped();
        match index {
            0 => self.top_left = clamped,
            1 => self.top_right = clamped,
            2 => self.bottom_right = clamped,
            3 => self.bottom_left = clamped,
            _ => {}
        }
    }

    /// Signed area using the shoelace formula (positive for clockwise order in image coords).
    pub fn signed_area(&self) -> f32 {
        let pts = [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ];
        let mut sum = 0.0f32;
        for i in 0..4 {
            let a = pts[i];
            let b = pts[(i + 1) % 4];
            sum += a.x * b.y - b.x * a.y;
        }
        0.5 * sum
    }

    /// Unsigned area in normalized units (`0.0..=1.0`).
    pub fn area(&self) -> f32 {
        self.signed_area().abs()
    }

    /// Checks that the quadrilateral is convex and has non-trivial area.
    pub fn is_valid(&self) -> bool {
        if self.area() < 0.005 {
            return false;
        }
        let pts = [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ];
        let mut sign = 0.0f32;
        for i in 0..4 {
            let a = pts[i];
            let b = pts[(i + 1) % 4];
            let c = pts[(i + 2) % 4];
            let cross = (b.x - a.x) * (c.y - b.y) - (b.y - a.y) * (c.x - b.x);
            if cross.abs() < 1e-6 {
                return false;
            }
            if sign == 0.0 {
                sign = cross.signum();
            } else if cross.signum() != sign {
                return false;
            }
        }
        true
    }

    /// Returns `true` if this quad represents the unmodified full image.
    pub fn is_full_frame(&self) -> bool {
        const EPS: f32 = 1e-3;
        (self.top_left.x).abs() < EPS
            && (self.top_left.y).abs() < EPS
            && (self.top_right.x - 1.0).abs() < EPS
            && (self.top_right.y).abs() < EPS
            && (self.bottom_right.x - 1.0).abs() < EPS
            && (self.bottom_right.y - 1.0).abs() < EPS
            && (self.bottom_left.x).abs() < EPS
            && (self.bottom_left.y - 1.0).abs() < EPS
    }
}

/// Undo/Redo history stack for manual crop adjustments.
#[derive(Debug, Clone)]
pub struct CropHistory {
    undo_stack: Vec<CropQuad>,
    redo_stack: Vec<CropQuad>,
    current: CropQuad,
    auto_detected: CropQuad,
}

impl CropHistory {
    pub fn new(initial: CropQuad) -> Self {
        let clamped = initial.clamped();
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            current: clamped,
            auto_detected: clamped,
        }
    }

    pub fn current(&self) -> CropQuad {
        self.current
    }

    pub fn push(&mut self, next: CropQuad) {
        let clamped = next.clamped();
        if clamped != self.current {
            self.undo_stack.push(self.current);
            self.redo_stack.clear();
            self.current = clamped;
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> Option<CropQuad> {
        let prev = self.undo_stack.pop()?;
        self.redo_stack.push(self.current);
        self.current = prev;
        Some(self.current)
    }

    pub fn redo(&mut self) -> Option<CropQuad> {
        let next = self.redo_stack.pop()?;
        self.undo_stack.push(self.current);
        self.current = next;
        Some(self.current)
    }

    /// Resets back to the automatically detected crop quad.
    pub fn reset_to_auto(&mut self) {
        self.push(self.auto_detected);
    }
}

/// Applies perspective-corrected crop using a bilinear-sampled projective homography.
pub fn apply_perspective_crop(img: &DynamicImage, quad: &CropQuad) -> Result<DynamicImage> {
    let quad = quad.clamped();
    if quad.is_full_frame() {
        return Ok(img.clone());
    }
    if !quad.is_valid() {
        return Err(AsapError::InvalidCrop(
            "Crop corners must form a convex quadrilateral with non-zero area".to_string(),
        ));
    }

    let src = img.to_rgb8();
    let (sw, sh) = (src.width() as f32, src.height() as f32);

    let top_w = quad.top_left.distance_px(quad.top_right, sw, sh);
    let bot_w = quad.bottom_left.distance_px(quad.bottom_right, sw, sh);
    let left_h = quad.top_left.distance_px(quad.bottom_left, sw, sh);
    let right_h = quad.top_right.distance_px(quad.bottom_right, sw, sh);

    let out_w = top_w.max(bot_w).round().max(1.0) as u32;
    let out_h = left_h.max(right_h).round().max(1.0) as u32;

    let src_pts = [
        (quad.top_left.x * (sw - 1.0), quad.top_left.y * (sh - 1.0)),
        (quad.top_right.x * (sw - 1.0), quad.top_right.y * (sh - 1.0)),
        (
            quad.bottom_right.x * (sw - 1.0),
            quad.bottom_right.y * (sh - 1.0),
        ),
        (
            quad.bottom_left.x * (sw - 1.0),
            quad.bottom_left.y * (sh - 1.0),
        ),
    ];
    let dst_pts = [
        (0.0f32, 0.0f32),
        ((out_w - 1) as f32, 0.0),
        ((out_w - 1) as f32, (out_h - 1) as f32),
        (0.0, (out_h - 1) as f32),
    ];

    // Map destination pixel -> source pixel using inverse homography.
    let h = compute_homography(&dst_pts, &src_pts).ok_or_else(|| {
        AsapError::InvalidCrop("Degenerate quadrilateral; homography is singular".to_string())
    })?;

    let mut out = RgbImage::new(out_w, out_h);
    let max_x = (src.width() - 1) as f32;
    let max_y = (src.height() - 1) as f32;

    for y in 0..out_h {
        let dy = y as f64;
        for x in 0..out_w {
            let dx = x as f64;
            let denom = h[6] * dx + h[7] * dy + 1.0;
            if denom.abs() < 1e-9 {
                continue;
            }
            let sx = ((h[0] * dx + h[1] * dy + h[2]) / denom) as f32;
            let sy = ((h[3] * dx + h[4] * dy + h[5]) / denom) as f32;
            let px = sample_bilinear(&src, sx.clamp(0.0, max_x), sy.clamp(0.0, max_y));
            out.put_pixel(x, y, px);
        }
    }

    Ok(DynamicImage::ImageRgb8(out))
}

/// Solves for the 3x3 homography matrix `[h0..h7, 1.0]` mapping `from` -> `to`.
fn compute_homography(from: &[(f32, f32); 4], to: &[(f32, f32); 4]) -> Option<[f64; 8]> {
    let mut a = [[0.0f64; 9]; 8];
    for i in 0..4 {
        let (x, y) = (from[i].0 as f64, from[i].1 as f64);
        let (u, v) = (to[i].0 as f64, to[i].1 as f64);

        let r0 = 2 * i;
        a[r0] = [x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y, u];

        let r1 = 2 * i + 1;
        a[r1] = [0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y, v];
    }

    // Gaussian elimination with partial pivoting.
    for col in 0..8 {
        let mut pivot_row = col;
        let mut max_val = a[col][col].abs();
        for row in (col + 1)..8 {
            if a[row][col].abs() > max_val {
                max_val = a[row][col].abs();
                pivot_row = row;
            }
        }
        if max_val < 1e-12 {
            return None;
        }
        if pivot_row != col {
            a.swap(col, pivot_row);
        }
        let pivot = a[col][col];
        for k in col..9 {
            a[col][k] /= pivot;
        }
        for row in 0..8 {
            if row == col {
                continue;
            }
            let factor = a[row][col];
            for k in col..9 {
                a[row][k] -= factor * a[col][k];
            }
        }
    }

    let mut h = [0.0f64; 8];
    for i in 0..8 {
        h[i] = a[i][8];
    }
    Some(h)
}

fn sample_bilinear(img: &RgbImage, x: f32, y: f32) -> Rgb<u8> {
    let w = img.width() as i32;
    let h = img.height() as i32;
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let x0 = x0.max(0);
    let y0 = y0.max(0);

    let fx = x - x0 as f32;
    let fy = y - y0 as f32;

    let p00 = img.get_pixel(x0 as u32, y0 as u32).0;
    let p10 = img.get_pixel(x1 as u32, y0 as u32).0;
    let p01 = img.get_pixel(x0 as u32, y1 as u32).0;
    let p11 = img.get_pixel(x1 as u32, y1 as u32).0;

    let lerp = |a: u8, b: u8, t: f32| a as f32 * (1.0 - t) + b as f32 * t;
    let mut out = [0u8; 3];
    for c in 0..3 {
        let top = lerp(p00[c], p10[c], fx);
        let bot = lerp(p01[c], p11[c], fx);
        out[c] = lerp(top.round() as u8, bot.round() as u8, fy)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
    Rgb(out)
}
