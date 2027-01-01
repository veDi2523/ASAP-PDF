use asap_core::crop::{apply_perspective_crop, CropHistory, CropQuad, Point2D};
use asap_core::document_detection::detect_document;
use asap_core::filters::{apply_filter, FilterAdjustments, FilterKind};
use asap_core::image_processing::{
    downscale_if_needed, encode_jpeg_with_preset, save_jpeg, QualityPreset,
};
use asap_core::page_manager::{
    Document, DocumentPage, PageConfig, PageOrientation, PageScaling, PaperSize, MM_TO_PT,
};
use asap_core::pdf_engine::{export_document_to_pdf, verify_pdf, PdfExportOptions, PdfMetadata};
use asap_core::settings::AppSettings;
use asap_core::storage::{format_file_size, sanitize_filename, StorageManager};
use asap_core::straighten::{estimate_skew_angle, rotate_document};
use asap_core::theme::{Rgb, ThemeManager, ThemeMode, ACCENT_PRESETS, DEFAULT_ACCENT_HEX};
use image::{DynamicImage, Rgb as ImgRgb, RgbImage};
use tempfile::tempdir;

fn make_document_scene(w: u32, h: u32) -> DynamicImage {
    // Dark desk background with a bright white sheet containing dark text lines.
    let mut img = RgbImage::from_pixel(w, h, ImgRgb([35, 38, 42]));
    let x0 = (w as f32 * 0.15) as u32;
    let x1 = (w as f32 * 0.85) as u32;
    let y0 = (h as f32 * 0.12) as u32;
    let y1 = (h as f32 * 0.88) as u32;
    for y in y0..y1 {
        for x in x0..x1 {
            img.put_pixel(x, y, ImgRgb([245, 245, 240]));
        }
    }
    // Simulated horizontal text bars
    for row in (y0 + 30..y1 - 30).step_by(24) {
        for y in row..(row + 5).min(y1) {
            for x in (x0 + 25)..(x1 - 25) {
                img.put_pixel(x, y, ImgRgb([25, 25, 30]));
            }
        }
    }
    DynamicImage::ImageRgb8(img)
}

#[test]
fn test_rotation_and_fine_straightening() {
    let src = DynamicImage::ImageRgb8(RgbImage::from_pixel(200, 100, ImgRgb([250, 250, 250])));
    let r90 = rotate_document(&src, 1, 0.0);
    assert_eq!((r90.width(), r90.height()), (100, 200));

    let r180 = rotate_document(&src, 2, 0.0);
    assert_eq!((r180.width(), r180.height()), (200, 100));

    let r270 = rotate_document(&src, 3, 0.0);
    assert_eq!((r270.width(), r270.height()), (100, 200));

    let fine = rotate_document(&src, 0, 10.0);
    assert!(fine.width() > 200 && fine.height() > 100);
}

#[test]
fn test_auto_deskew_on_level_page() {
    let scene = make_document_scene(320, 420);
    let skew = estimate_skew_angle(&scene);
    assert!(skew.abs() <= 2.0, "expected near-zero skew, got {skew}");
}

#[test]
fn test_crop_quad_clamping_and_undo_redo() {
    let mut quad = CropQuad {
        top_left: Point2D::new(-0.2, -0.1),
        top_right: Point2D::new(1.2, 0.1),
        bottom_right: Point2D::new(0.9, 1.3),
        bottom_left: Point2D::new(0.1, 0.9),
    }
    .clamped();
    assert_eq!(quad.top_left, Point2D::new(0.0, 0.0));
    assert_eq!(quad.top_right, Point2D::new(1.0, 0.1));
    assert_eq!(quad.bottom_right, Point2D::new(0.9, 1.0));

    let initial = CropQuad::full_frame();
    let mut history = CropHistory::new(initial);
    assert!(!history.can_undo());
    assert!(!history.can_redo());

    quad.set_corner(0, Point2D::new(0.1, 0.1));
    history.push(quad);
    assert!(history.can_undo());
    assert_eq!(history.undo(), Some(initial));
    assert!(history.can_redo());
    assert_eq!(history.redo(), Some(quad));

    history.reset_to_auto();
    assert_eq!(history.current(), initial);
}

#[test]
fn test_perspective_correction_warps_quad() {
    let scene = make_document_scene(400, 500);
    let quad = CropQuad {
        top_left: Point2D::new(0.16, 0.13),
        top_right: Point2D::new(0.84, 0.14),
        bottom_right: Point2D::new(0.85, 0.87),
        bottom_left: Point2D::new(0.15, 0.86),
    };
    let warped = apply_perspective_crop(&scene, &quad).expect("valid warp");
    assert!(warped.width() >= 260 && warped.height() >= 350);

    // Invalid self-intersecting / zero-area quad must error cleanly.
    let bad_quad = CropQuad {
        top_left: Point2D::new(0.5, 0.5),
        top_right: Point2D::new(0.5, 0.5),
        bottom_right: Point2D::new(0.5, 0.5),
        bottom_left: Point2D::new(0.5, 0.5),
    };
    assert!(apply_perspective_crop(&scene, &bad_quad).is_err());
}

#[test]
fn test_document_detection_and_fallback() {
    let scene = make_document_scene(400, 500);
    let det = detect_document(&scene);
    assert!(!det.is_fallback, "should detect white sheet on dark background");
    assert!(det.confidence > 0.2);
    assert!(det.quad.is_valid());

    // Flat blank image triggers safe fallback.
    let blank = DynamicImage::ImageRgb8(RgbImage::from_pixel(300, 300, ImgRgb([128, 128, 128])));
    let fallback = detect_document(&blank);
    assert!(fallback.is_fallback);
    assert!(fallback.quad.is_full_frame());
}

#[test]
fn test_all_five_filters_and_adjustments() {
    let scene = make_document_scene(180, 220);
    let adj = FilterAdjustments {
        brightness: 0.05,
        contrast: 1.15,
        sharpness: 0.3,
        threshold: 0.5,
    };

    for filter in [
        FilterKind::OriginalColor,
        FilterKind::AutoColor,
        FilterKind::Grayscale,
        FilterKind::BlackAndWhite,
        FilterKind::Whiteboard,
    ] {
        let out = apply_filter(&scene, filter, adj);
        assert_eq!((out.width(), out.height()), (scene.width(), scene.height()));

        if filter == FilterKind::Grayscale {
            let p = out.to_rgb8().get_pixel(90, 110).0;
            assert_eq!(p[0], p[1]);
            assert_eq!(p[1], p[2]);
        }
        if filter == FilterKind::BlackAndWhite {
            let p = out.to_rgb8().get_pixel(90, 110).0;
            assert!(p[0] == 0 || p[0] == 255);
        }
    }
}

#[test]
fn test_quality_presets_no_upscale_and_size_ordering() {
    let small = DynamicImage::ImageRgb8(RgbImage::from_pixel(400, 300, ImgRgb([200, 200, 200])));
    let kept = downscale_if_needed(&small, QualityPreset::High.max_long_edge());
    assert_eq!((kept.width(), kept.height()), (400, 300));

    let large = make_document_scene(1800, 2400);
    let low = encode_jpeg_with_preset(&large, QualityPreset::Low).unwrap();
    let med = encode_jpeg_with_preset(&large, QualityPreset::Medium).unwrap();
    let high = encode_jpeg_with_preset(&large, QualityPreset::High).unwrap();
    assert!(low.len() < med.len(), "low ({}) < med ({})", low.len(), med.len());
    assert!(med.len() < high.len(), "med ({}) < high ({})", med.len(), high.len());
}

#[test]
fn test_page_dimension_calculations() {
    let mut cfg = PageConfig {
        paper_size: PaperSize::A4,
        orientation: PageOrientation::Portrait,
        scaling: PageScaling::FitToPage,
        ..Default::default()
    };
    let a4 = cfg.resolve_layout(1000, 1414).unwrap();
    assert!((a4.page_width_pt - 210.0 * MM_TO_PT).abs() < 0.2);
    assert!((a4.page_height_pt - 297.0 * MM_TO_PT).abs() < 0.2);

    cfg.orientation = PageOrientation::Landscape;
    let a4_land = cfg.resolve_layout(1000, 1414).unwrap();
    assert!((a4_land.page_width_pt - 297.0 * MM_TO_PT).abs() < 0.2);
    assert!((a4_land.page_height_pt - 210.0 * MM_TO_PT).abs() < 0.2);

    cfg.paper_size = PaperSize::Custom {
        width_mm: -5.0,
        height_mm: 100.0,
    };
    assert!(cfg.resolve_layout(100, 100).is_err());

    cfg.paper_size = PaperSize::Letter;
    cfg.orientation = PageOrientation::Auto;
    let letter_land = cfg.resolve_layout(1200, 800).unwrap();
    assert!(letter_land.page_width_pt > letter_land.page_height_pt);
}

#[test]
fn test_theme_and_accent_persistence() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("theme.json");

    let mut manager = ThemeManager::default();
    assert_eq!(manager.mode, ThemeMode::System);
    assert_eq!(manager.accent_hex, DEFAULT_ACCENT_HEX);

    for preset in ACCENT_PRESETS {
        manager.set_accent_hex(preset.hex).unwrap();
        let light = manager.active_palette(false);
        let dark = manager.active_palette(true);
        assert!(light.on_background.contrast_ratio(light.background) > 10.0);
        assert!(dark.on_background.contrast_ratio(dark.background) > 10.0);
    }

    assert!(Rgb::from_hex("not-a-color").is_err());

    manager.set_mode(ThemeMode::Dark);
    manager.set_accent_hex("#0d9488").unwrap();
    manager.save_to_file(&path).unwrap();

    let reloaded = ThemeManager::load_from_file(&path).unwrap();
    assert_eq!(reloaded.mode, ThemeMode::Dark);
    assert_eq!(reloaded.accent_hex, "#0D9488");

    // Full AppSettings round-trip
    let settings_path = dir.path().join("settings.json");
    let mut settings = AppSettings::default();
    settings.set_theme_mode(ThemeMode::Light);
    settings.set_accent_hex("#8B5CF6").unwrap();
    settings.save_to_file(&settings_path).unwrap();
    let loaded = AppSettings::load_from_file(&settings_path).unwrap();
    assert_eq!(loaded.theme.mode, ThemeMode::Light);
    assert_eq!(loaded.theme.accent_hex, "#8B5CF6");
}

#[test]
fn test_multi_page_120_pages_and_ordering() {
    let mut doc = Document::new("Large Scan");
    for i in 0..120 {
        doc.add_page(DocumentPage::new(
            format!("/tmp/page_{i}.jpg").into(),
            PageConfig::default(),
        ));
    }
    assert_eq!(doc.page_count(), 120);

    let first_id = doc.pages[0].id.clone();
    let dup_id = doc.duplicate_page(&first_id).unwrap();
    assert_eq!(doc.page_count(), 121);
    assert_eq!(doc.pages[1].id, dup_id);

    assert!(doc.reorder_page(0, 5));
    assert_eq!(doc.pages[5].id, first_id);

    assert!(doc.toggle_select(&dup_id));
    assert_eq!(doc.selected_ids().len(), 1);
    doc.delete_page(&dup_id).unwrap();
    assert_eq!(doc.page_count(), 120);
    assert!(doc.selected_ids().is_empty());

    doc.apply_layout_to_all(
        PaperSize::Legal,
        PageOrientation::Portrait,
        PageScaling::FillPage,
        QualityPreset::Medium,
    );
    assert!(doc.pages.iter().all(|p| p.config.paper_size == PaperSize::Legal));
}

#[test]
fn test_pdf_generation_metadata_and_empty_error() {
    let dir = tempdir().unwrap();
    let storage = StorageManager::new(dir.path()).unwrap();

    // Empty document must fail cleanly (no blank PDFs).
    let empty_doc = Document::new("Empty");
    let empty_opts = PdfExportOptions {
        output_path: storage.pdf_path("empty"),
        metadata: PdfMetadata::default(),
        paper_size_override: None,
        orientation_override: None,
        scaling_override: None,
        quality_override: None,
        no_compression: false,
    };
    assert!(export_document_to_pdf(&empty_doc, &empty_opts, |_, _| {}).is_err());

    // Multi-page PDF export with 3 distinct pages.
    let mut doc = Document::new("Quarterly Receipt");
    for (idx, filter) in [
        FilterKind::OriginalColor,
        FilterKind::Grayscale,
        FilterKind::BlackAndWhite,
    ]
    .iter()
    .enumerate()
    {
        let img_path = storage.original_path(&format!("p{idx}"), "jpg");
        let img = make_document_scene(400, 560);
        save_jpeg(&img, &img_path, 90).unwrap();
        let mut cfg = PageConfig::default();
        cfg.filter = *filter;
        cfg.quality = QualityPreset::Medium;
        doc.add_page(DocumentPage::new(img_path, cfg));
    }

    let pdf_path = storage.pdf_path("my:unsafe/name");
    let mut progress_calls = 0usize;
    let opts = PdfExportOptions {
        output_path: pdf_path.clone(),
        metadata: PdfMetadata {
            title: "Quarterly Receipt".to_string(),
            author: "ASAP-PDF".to_string(),
            creator: "ASAP-PDF Test".to_string(),
            subject: "Integration Test".to_string(),
        },
        paper_size_override: Some(PaperSize::A4),
        orientation_override: Some(PageOrientation::Portrait),
        scaling_override: Some(PageScaling::FitToPage),
        quality_override: Some(QualityPreset::Medium),
        no_compression: false,
    };

    let result = export_document_to_pdf(&doc, &opts, |done, total| {
        assert!(done <= total);
        progress_calls += 1;
    })
    .unwrap();

    assert_eq!(result.page_count, 3);
    assert_eq!(progress_calls, 3);
    assert!(result.file_size_bytes > 500);
    assert_eq!(verify_pdf(&pdf_path).unwrap(), 3);
    assert_eq!(storage.list_saved_pdfs().unwrap().len(), 1);

    // Storage temp cleanup
    let temp_file = storage.temp_dir().join("scratch.bin");
    std::fs::write(&temp_file, vec![0u8; 4096]).unwrap();
    let freed = storage.cleanup_temp().unwrap();
    assert_eq!(freed, 4096);
    assert_eq!(sanitize_filename("a/b:c.pdf"), "a_b_c.pdf");
    assert_eq!(format_file_size(2048), "2.0 KB");
}
