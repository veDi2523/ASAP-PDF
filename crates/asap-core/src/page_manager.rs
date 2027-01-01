//! Page configuration, physical paper dimensions, and multi-page document management.

use crate::crop::CropQuad;
use crate::error::{AsapError, Result};
use crate::filters::{FilterAdjustments, FilterKind};
use crate::image_processing::QualityPreset;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use uuid::Uuid;

/// Conversion factor from millimeters to PDF points (`1 in = 25.4 mm = 72 pt`).
pub const MM_TO_PT: f32 = 72.0 / 25.4;

/// Supported paper sizes.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaperSize {
    Original,
    A3,
    #[default]
    A4,
    A5,
    Letter,
    Legal,
    Custom {
        width_mm: f32,
        height_mm: f32,
    },
}

impl PaperSize {
    /// Returns portrait physical dimensions in millimeters, or `None` for `Original`.
    pub fn dimensions_mm(self) -> Result<Option<(f32, f32)>> {
        let dims = match self {
            PaperSize::Original => return Ok(None),
            PaperSize::A3 => (297.0, 420.0),
            PaperSize::A4 => (210.0, 297.0),
            PaperSize::A5 => (148.0, 210.0),
            PaperSize::Letter => (215.9, 279.4),
            PaperSize::Legal => (215.9, 355.6),
            PaperSize::Custom {
                width_mm,
                height_mm,
            } => {
                if !width_mm.is_finite()
                    || !height_mm.is_finite()
                    || width_mm < 10.0
                    || height_mm < 10.0
                    || width_mm > 5000.0
                    || height_mm > 5000.0
                {
                    return Err(AsapError::InvalidPageDimensions {
                        width_mm,
                        height_mm,
                    });
                }
                (width_mm, height_mm)
            }
        };
        Ok(Some(dims))
    }

    pub fn label(self) -> &'static str {
        match self {
            PaperSize::Original => "Original",
            PaperSize::A3 => "A3",
            PaperSize::A4 => "A4",
            PaperSize::A5 => "A5",
            PaperSize::Letter => "Letter",
            PaperSize::Legal => "Legal",
            PaperSize::Custom { .. } => "Custom",
        }
    }
}

/// Page orientation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageOrientation {
    Portrait,
    Landscape,
    #[default]
    Auto,
}

/// Image scaling mode within a PDF page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageScaling {
    #[default]
    FitToPage,
    FillPage,
    PreserveProportions,
}

/// Resolved PDF page dimensions and image placement rectangle in PDF points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedPageLayout {
    pub page_width_pt: f32,
    pub page_height_pt: f32,
    pub draw_x_pt: f32,
    pub draw_y_pt: f32,
    pub draw_width_pt: f32,
    pub draw_height_pt: f32,
}

/// Per-page layout and processing configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageConfig {
    pub paper_size: PaperSize,
    pub orientation: PageOrientation,
    pub scaling: PageScaling,
    pub quality: QualityPreset,
    /// Optional custom max long-edge dimension in pixels (overrides preset when set).
    #[serde(default)]
    pub custom_max_edge_px: Option<u32>,
    /// Optional custom JPEG quality in `30..=100` (overrides preset when set).
    #[serde(default)]
    pub custom_jpeg_quality: Option<u8>,
    pub filter: FilterKind,
    pub adjustments: FilterAdjustments,
    pub crop_quad: CropQuad,
    pub quarter_turns: u8,
    pub fine_rotation_deg: f32,
}

impl Default for PageConfig {
    fn default() -> Self {
        Self {
            paper_size: PaperSize::A4,
            orientation: PageOrientation::Auto,
            scaling: PageScaling::FitToPage,
            quality: QualityPreset::High,
            custom_max_edge_px: None,
            custom_jpeg_quality: None,
            filter: FilterKind::AutoColor,
            adjustments: FilterAdjustments::default(),
            crop_quad: CropQuad::full_frame(),
            quarter_turns: 0,
            fine_rotation_deg: 0.0,
        }
    }
}

impl PageConfig {
    /// Effective max long-edge pixel resolution for export.
    pub fn effective_max_edge_px(&self) -> u32 {
        self.custom_max_edge_px
            .unwrap_or_else(|| self.quality.max_long_edge())
            .clamp(480, 4800)
    }

    /// Effective JPEG compression quality (`30..=100`) for export.
    pub fn effective_jpeg_quality(&self) -> u8 {
        self.custom_jpeg_quality
            .unwrap_or_else(|| self.quality.jpeg_quality())
            .clamp(30, 100)
    }
    /// Calculates physical PDF page size and image draw box in points (`pt`).
    pub fn resolve_layout(&self, img_w: u32, img_h: u32) -> Result<ResolvedPageLayout> {
        let iw = img_w.max(1) as f32;
        let ih = img_h.max(1) as f32;
        let img_is_landscape = iw > ih;

        let (page_w_pt, page_h_pt) = match self.paper_size.dimensions_mm()? {
            None => {
                // Original size mapped at 200 DPI for physical sanity.
                const DEFAULT_DPI: f32 = 200.0;
                (iw / DEFAULT_DPI * 72.0, ih / DEFAULT_DPI * 72.0)
            }
            Some((w_mm, h_mm)) => {
                let (short_mm, long_mm) = if w_mm <= h_mm {
                    (w_mm, h_mm)
                } else {
                    (h_mm, w_mm)
                };
                let use_landscape = match self.orientation {
                    PageOrientation::Portrait => false,
                    PageOrientation::Landscape => true,
                    PageOrientation::Auto => img_is_landscape,
                };
                if use_landscape {
                    (long_mm * MM_TO_PT, short_mm * MM_TO_PT)
                } else {
                    (short_mm * MM_TO_PT, long_mm * MM_TO_PT)
                }
            }
        };

        let (draw_w, draw_h) = match self.scaling {
            PageScaling::FitToPage | PageScaling::PreserveProportions => {
                let scale = (page_w_pt / iw).min(page_h_pt / ih);
                (iw * scale, ih * scale)
            }
            PageScaling::FillPage => {
                let scale = (page_w_pt / iw).max(page_h_pt / ih);
                (iw * scale, ih * scale)
            }
        };

        Ok(ResolvedPageLayout {
            page_width_pt: page_w_pt,
            page_height_pt: page_h_pt,
            draw_x_pt: (page_w_pt - draw_w) * 0.5,
            draw_y_pt: (page_h_pt - draw_h) * 0.5,
            draw_width_pt: draw_w,
            draw_height_pt: draw_h,
        })
    }
}

/// A single scanned or imported page inside a document.
///
/// Always retains `original_path` untouched so edits are non-destructive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentPage {
    pub id: String,
    pub original_path: PathBuf,
    pub thumbnail_path: Option<PathBuf>,
    pub config: PageConfig,
}

impl DocumentPage {
    pub fn new(original_path: PathBuf, config: PageConfig) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            original_path,
            thumbnail_path: None,
            config,
        }
    }
}

/// Multi-page scanned document supporting 100+ pages cleanly.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Document {
    pub id: String,
    pub title: String,
    pub pages: Vec<DocumentPage>,
    #[serde(skip)]
    selected_ids: HashSet<String>,
}

impl Document {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            title: title.into(),
            pages: Vec::new(),
            selected_ids: HashSet::new(),
        }
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn add_page(&mut self, page: DocumentPage) -> &DocumentPage {
        self.pages.push(page);
        self.pages.last().expect("just pushed")
    }

    pub fn replace_page_image(&mut self, page_id: &str, new_original_path: PathBuf) -> Result<()> {
        let page = self
            .pages
            .iter_mut()
            .find(|p| p.id == page_id)
            .ok_or_else(|| AsapError::PageNotFound(page_id.to_string()))?;
        page.original_path = new_original_path;
        page.thumbnail_path = None;
        Ok(())
    }

    pub fn delete_page(&mut self, page_id: &str) -> Result<DocumentPage> {
        let idx = self
            .pages
            .iter()
            .position(|p| p.id == page_id)
            .ok_or_else(|| AsapError::PageNotFound(page_id.to_string()))?;
        self.selected_ids.remove(page_id);
        Ok(self.pages.remove(idx))
    }

    pub fn duplicate_page(&mut self, page_id: &str) -> Result<String> {
        let idx = self
            .pages
            .iter()
            .position(|p| p.id == page_id)
            .ok_or_else(|| AsapError::PageNotFound(page_id.to_string()))?;
        let mut copy = self.pages[idx].clone();
        copy.id = Uuid::new_v4().to_string();
        let new_id = copy.id.clone();
        self.pages.insert(idx + 1, copy);
        Ok(new_id)
    }

    /// Reorders a page from `from_index` to `to_index`, preserving all other pages' order.
    pub fn reorder_page(&mut self, from_index: usize, to_index: usize) -> bool {
        if from_index >= self.pages.len() || to_index >= self.pages.len() || from_index == to_index
        {
            return false;
        }
        let page = self.pages.remove(from_index);
        self.pages.insert(to_index, page);
        true
    }

    pub fn toggle_select(&mut self, page_id: &str) -> bool {
        if self.selected_ids.contains(page_id) {
            self.selected_ids.remove(page_id);
            false
        } else {
            self.selected_ids.insert(page_id.to_string());
            true
        }
    }

    pub fn selected_ids(&self) -> &HashSet<String> {
        &self.selected_ids
    }

    pub fn clear_selection(&mut self) {
        self.selected_ids.clear();
    }

    /// Applies layout settings (paper size, orientation, scaling, quality) to all pages.
    pub fn apply_layout_to_all(
        &mut self,
        paper_size: PaperSize,
        orientation: PageOrientation,
        scaling: PageScaling,
        quality: QualityPreset,
    ) {
        for page in &mut self.pages {
            page.config.paper_size = paper_size;
            page.config.orientation = orientation;
            page.config.scaling = scaling;
            page.config.quality = quality;
        }
    }
}
