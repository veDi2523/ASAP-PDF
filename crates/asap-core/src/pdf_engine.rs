//! Multi-page PDF generation engine built in pure Rust using `lopdf`.
//!
//! Embeds processed page images as DCTDecode (JPEG) XObjects with exact
//! physical page dimensions, PDF metadata, and zero blank pages.

use crate::error::{AsapError, Result};
use crate::image_processing::{downscale_if_needed, encode_jpeg_bytes, load_image, QualityPreset};
use crate::page_manager::{Document, DocumentPage, PageOrientation, PageScaling, PaperSize};
use crate::process_page_image;
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document as PdfDocument, Object, Stream};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Metadata embedded in exported PDF files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfMetadata {
    pub title: String,
    pub author: String,
    pub creator: String,
    pub subject: String,
}

impl Default for PdfMetadata {
    fn default() -> Self {
        Self {
            title: "ASAP-PDF Scan".to_string(),
            author: String::new(),
            creator: "ASAP-PDF Scanner".to_string(),
            subject: "Scanned document".to_string(),
        }
    }
}

/// Export configuration overriding or supplementing per-page settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfExportOptions {
    pub output_path: PathBuf,
    pub metadata: PdfMetadata,
    pub paper_size_override: Option<PaperSize>,
    pub orientation_override: Option<PageOrientation>,
    pub scaling_override: Option<PageScaling>,
    pub quality_override: Option<QualityPreset>,
    /// When `true`, skips downscaling and encodes at full native resolution (Q100).
    #[serde(default)]
    pub no_compression: bool,
}

/// Result returned after successfully exporting a PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfExportResult {
    pub output_path: PathBuf,
    pub page_count: usize,
    pub file_size_bytes: u64,
}

/// Generates a multi-page PDF from a [`Document`], processing one page at a time
/// to keep peak memory bounded even for 100+ page documents.
pub fn export_document_to_pdf(
    doc: &Document,
    options: &PdfExportOptions,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<PdfExportResult> {
    if doc.pages.is_empty() {
        return Err(AsapError::PdfGeneration(
            "Cannot generate PDF: document contains no pages".to_string(),
        ));
    }

    let mut pdf = PdfDocument::with_version("1.5");
    let pages_id = pdf.new_object_id();
    let mut page_ids = Vec::with_capacity(doc.pages.len());
    let total = doc.pages.len();

    for (idx, page) in doc.pages.iter().enumerate() {
        let page_id = embed_page(&mut pdf, pages_id, page, options)?;
        page_ids.push(Object::Reference(page_id));
        on_progress(idx + 1, total);
    }

    let pages = dictionary! {
        "Type" => "Pages",
        "Kids" => page_ids,
        "Count" => total as i64,
    };
    pdf.objects.insert(pages_id, Object::Dictionary(pages));

    let catalog_id = pdf.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    pdf.trailer.set("Root", catalog_id);

    let info_id = pdf.add_object(dictionary! {
        "Title" => Object::string_literal(options.metadata.title.as_bytes().to_vec()),
        "Author" => Object::string_literal(options.metadata.author.as_bytes().to_vec()),
        "Creator" => Object::string_literal(options.metadata.creator.as_bytes().to_vec()),
        "Producer" => Object::string_literal(b"ASAP-PDF Rust Engine".to_vec()),
        "Subject" => Object::string_literal(options.metadata.subject.as_bytes().to_vec()),
    });
    pdf.trailer.set("Info", info_id);

    pdf.compress();

    if let Some(parent) = options.output_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AsapError::io(parent, e))?;
    }
    pdf.save(&options.output_path)
        .map_err(|e| AsapError::PdfGeneration(e.to_string()))?;

    let file_size_bytes = std::fs::metadata(&options.output_path)
        .map_err(|e| AsapError::io(&options.output_path, e))?
        .len();

    Ok(PdfExportResult {
        output_path: options.output_path.clone(),
        page_count: total,
        file_size_bytes,
    })
}

/// Validates that an already-exported PDF exists and parses cleanly.
pub fn verify_pdf(path: &Path) -> Result<usize> {
    let loaded = PdfDocument::load(path).map_err(|e| AsapError::PdfGeneration(e.to_string()))?;
    Ok(loaded.get_pages().len())
}

fn embed_page(
    pdf: &mut PdfDocument,
    pages_id: lopdf::ObjectId,
    page: &DocumentPage,
    options: &PdfExportOptions,
) -> Result<lopdf::ObjectId> {
    let original = load_image(&page.original_path)?;
    let processed = process_page_image(&original, &page.config)?;

    let mut cfg = page.config.clone();
    if let Some(ps) = options.paper_size_override {
        cfg.paper_size = ps;
    }
    if let Some(ori) = options.orientation_override {
        cfg.orientation = ori;
    }
    if let Some(sc) = options.scaling_override {
        cfg.scaling = sc;
    }
    if let Some(q) = options.quality_override {
        cfg.quality = q;
    }

    let (export_img, jpeg_q) = if options.no_compression {
        (processed, 100u8)
    } else if options.quality_override.is_some() {
        (
            downscale_if_needed(&processed, cfg.quality.max_long_edge()),
            cfg.quality.jpeg_quality(),
        )
    } else {
        (
            downscale_if_needed(&processed, cfg.effective_max_edge_px()),
            cfg.effective_jpeg_quality(),
        )
    };
    let jpeg_bytes = encode_jpeg_bytes(&export_img, jpeg_q)?;
    let layout = cfg.resolve_layout(export_img.width(), export_img.height())?;

    let image_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => export_img.width() as i64,
        "Height" => export_img.height() as i64,
        "ColorSpace" => "DeviceRGB",
        "BitsPerComponent" => 8,
        "Filter" => "DCTDecode",
    };
    let image_stream = Stream::new(image_dict, jpeg_bytes);
    let image_id = pdf.add_object(image_stream);

    // Draw image with clipping rectangle matching the MediaBox so FillPage never overflows.
    let content = Content {
        operations: vec![
            Operation::new("q", vec![]),
            Operation::new(
                "re",
                vec![
                    0.0.into(),
                    0.0.into(),
                    layout.page_width_pt.into(),
                    layout.page_height_pt.into(),
                ],
            ),
            Operation::new("W", vec![]),
            Operation::new("n", vec![]),
            Operation::new(
                "cm",
                vec![
                    layout.draw_width_pt.into(),
                    0.0.into(),
                    0.0.into(),
                    layout.draw_height_pt.into(),
                    layout.draw_x_pt.into(),
                    layout.draw_y_pt.into(),
                ],
            ),
            Operation::new("Do", vec!["Im0".into()]),
            Operation::new("Q", vec![]),
        ],
    };
    let content_bytes = content
        .encode()
        .map_err(|e| AsapError::PdfGeneration(e.to_string()))?;
    let content_id = pdf.add_object(Stream::new(dictionary! {}, content_bytes));

    let resources_id = pdf.add_object(dictionary! {
        "XObject" => dictionary! {
            "Im0" => image_id,
        },
    });

    let page_id = pdf.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![
            0.0.into(),
            0.0.into(),
            layout.page_width_pt.into(),
            layout.page_height_pt.into(),
        ],
        "Resources" => resources_id,
        "Contents" => content_id,
    });

    Ok(page_id)
}
