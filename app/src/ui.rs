//! Binds the Slint Material You UI to `asap-core` state and background workers.

use crate::camera::CameraController;
use crate::{AccentPresetItem, MainWindow, PageRow, PageSummary, SavedPdfSummary, Theme};
use asap_core::crop::{CropHistory, CropQuad, Point2D};
use asap_core::document_detection::detect_document;
use asap_core::filters::{FilterAdjustments, FilterKind};
use asap_core::image_processing::{downscale_if_needed, encode_jpeg_bytes, load_image, QualityPreset};
use asap_core::page_manager::{
    Document, DocumentPage, PageConfig, PageOrientation, PageScaling, PaperSize,
};
use asap_core::pdf_engine::{export_document_to_pdf, PdfExportOptions, PdfMetadata};
use asap_core::settings::AppSettings;
use asap_core::storage::{format_file_size, StorageManager};
use asap_core::straighten::estimate_skew_angle;
use asap_core::theme::{ColorPalette, Rgb, ThemeMode, ACCENT_PRESETS};
use asap_core::worker::BackgroundWorker;
use asap_core::process_page_image;
use slint::{Color, ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

thread_local! {
    static TOAST_TIMER: slint::Timer = slint::Timer::default();
    static UI_STATE: RefCell<Option<Rc<RefCell<AppController>>>> = const { RefCell::new(None) };
}

/// Shows a sleek floating toast pill that auto-dismisses after 2.2s.
pub fn show_toast(ui: &MainWindow, message: impl Into<String>) {
    ui.set_status_message(message.into().into());
    ui.set_toast_visible(true);
    let weak = ui.as_weak();
    TOAST_TIMER.with(|timer| {
        timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(2200),
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_toast_visible(false);
                }
            },
        );
    });
}

/// Central application state held on the UI thread.
pub struct AppController {
    pub storage: StorageManager,
    pub settings: AppSettings,
    pub document: Document,
    pub active_page_idx: Option<usize>,
    pub crop_history: Option<CropHistory>,
    pub camera: CameraController,
    pub system_is_dark: bool,
    pub worker: BackgroundWorker,
    pub thumbnails: HashMap<String, Image>,
    pub selected_pages_batch: HashSet<String>,
    pub selected_pdfs_batch: HashSet<String>,
    /// When set, the next captured image replaces this page index instead of appending.
    pub retake_page_idx: Option<usize>,
    /// Export compression level: 0=None (full res Q100), 1=Low, 2=Medium, 3=High (smallest).
    pub export_compression: i32,
}

impl AppController {
    pub fn new(data_dir: PathBuf, system_is_dark: bool) -> Self {
        let storage = StorageManager::new(data_dir).expect("failed to initialize app storage");
        let settings = AppSettings::load_from_file(&storage.settings_path()).unwrap_or_default();
        Self {
            storage,
            settings,
            document: Document::new("ASAP_Scan"),
            active_page_idx: None,
            crop_history: None,
            camera: CameraController::new(),
            system_is_dark,
            worker: BackgroundWorker::new(),
            thumbnails: HashMap::new(),
            selected_pages_batch: HashSet::new(),
            selected_pdfs_batch: HashSet::new(),
            retake_page_idx: None,
            export_compression: 2,
        }
    }

    /// Computes an estimated total PDF size in the background for the selected compression level.
    pub fn refresh_export_estimate(&self, ui: &MainWindow) {
        if self.document.pages.is_empty() {
            ui.set_estimated_pdf_size("0 B".into());
            ui.set_estimating_pdf_size(false);
            return;
        }
        let doc = self.document.clone();
        let compression = self.export_compression;
        let weak = ui.as_weak();
        ui.set_estimating_pdf_size(true);
        ui.set_estimated_pdf_size("Calculating...".into());

        self.worker.submit(move || {
            let total_pages = doc.pages.len();
            // Sample up to 8 pages evenly so even 100+ page documents estimate rapidly.
            let sample_count = total_pages.min(8);
            let step = (total_pages as f32 / sample_count as f32).max(1.0);
            let mut sampled_bytes = 0u64;
            let mut actual_samples = 0u64;
            for s in 0..sample_count {
                let idx = ((s as f32 * step) as usize).min(total_pages - 1);
                if let Some(page) = doc.pages.get(idx) {
                    if let Ok(orig) = load_image(&page.original_path) {
                        if let Ok(proc_img) = process_page_image(&orig, &page.config) {
                            let (scaled, jpeg_q) = if compression == 0 {
                                (proc_img, 100u8)
                            } else {
                                let preset = compression_to_preset(compression);
                                (
                                    downscale_if_needed(&proc_img, preset.max_long_edge()),
                                    preset.jpeg_quality(),
                                )
                            };
                            if let Ok(bytes) = encode_jpeg_bytes(&scaled, jpeg_q) {
                                sampled_bytes += bytes.len() as u64;
                                actual_samples += 1;
                            }
                        }
                    }
                }
            }
            let est_label = if actual_samples > 0 {
                let avg = sampled_bytes / actual_samples;
                // Add ~2 KB PDF object overhead per page + 4 KB catalog overhead.
                let est_total = avg * (total_pages as u64) + (total_pages as u64) * 2048 + 4096;
                format!("~{}", format_file_size(est_total))
            } else {
                "Unavailable".to_string()
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_estimating_pdf_size(false);
                    ui.set_estimated_pdf_size(est_label.into());
                }
            });
        });
    }

    pub fn save_settings(&self) {
        if let Err(err) = self.settings.save_to_file(&self.storage.settings_path()) {
            log::error!("Failed to save settings: {err}");
        }
    }

    /// Imports an image file into the active document (or replaces `retake_page_idx` if retaking),
    /// updating background thumbnails and UI badges without interrupting continuous scanning.
    pub fn import_image_path(&mut self, ui: &MainWindow, path: PathBuf) {
        match load_image(&path) {
            Ok(img) => {
                if let Some(target_idx) = self.retake_page_idx.take() {
                    ui.set_retake_page_label("".into());
                    if let Some(page) = self.document.pages.get_mut(target_idx) {
                        page.original_path = path;
                        if self.settings.scanning.auto_crop {
                            let det = detect_document(&img);
                            page.config.crop_quad = det.quad;
                            ui.set_det_confidence(det.confidence);
                        } else {
                            page.config.crop_quad = CropQuad::full_frame();
                        }
                        let quad = page.config.crop_quad;
                        let page_id = page.id.clone();
                        let cfg = page.config.clone();
                        // Update thumbnail in background list immediately.
                        let small = downscale_if_needed(&img, 600);
                        if let Ok(processed) = process_page_image(&small, &cfg) {
                            let thumb = downscale_if_needed(&processed, 320).to_rgba8();
                            let mut thumb_buf =
                                SharedPixelBuffer::<Rgba8Pixel>::new(thumb.width(), thumb.height());
                            thumb_buf.make_mut_bytes().copy_from_slice(thumb.as_raw());
                            let thumb_img = Image::from_rgba8(thumb_buf);
                            self.thumbnails.insert(page_id, thumb_img.clone());
                            ui.set_last_captured_thumb(thumb_img);
                            ui.set_has_last_captured_thumb(true);
                        }
                        self.active_page_idx = Some(target_idx);
                        self.crop_history = Some(CropHistory::new(quad));
                        Self::sync_crop_quad_to_ui(ui, &quad);
                        self.refresh_preview(ui);
                        self.refresh_page_list(ui);
                        show_toast(ui, format!("Page {} retaken", target_idx + 1));
                        return;
                    }
                }

                let mut config = PageConfig {
                    quality: self.settings.scanning.default_quality,
                    filter: self.settings.scanning.default_filter,
                    paper_size: self.settings.pdf.default_paper_size,
                    orientation: self.settings.pdf.default_orientation,
                    ..Default::default()
                };
                if self.settings.scanning.auto_crop {
                    let det = detect_document(&img);
                    config.crop_quad = det.quad;
                    ui.set_det_confidence(det.confidence);
                }
                let page = DocumentPage::new(path, config);
                let crop_quad = page.config.crop_quad;
                let page_id = page.id.clone();
                let cfg = page.config.clone();

                // Generate cached thumbnail immediately so continuous scans populate Pages grid in background.
                let small = downscale_if_needed(&img, 540);
                if let Ok(processed) = process_page_image(&small, &cfg) {
                    let thumb = downscale_if_needed(&processed, 320).to_rgba8();
                    let mut thumb_buf =
                        SharedPixelBuffer::<Rgba8Pixel>::new(thumb.width(), thumb.height());
                    thumb_buf.make_mut_bytes().copy_from_slice(thumb.as_raw());
                    let thumb_img = Image::from_rgba8(thumb_buf);
                    self.thumbnails.insert(page_id, thumb_img.clone());
                    ui.set_last_captured_thumb(thumb_img);
                    ui.set_has_last_captured_thumb(true);
                }

                Self::sync_crop_quad_to_ui(ui, &crop_quad);
                self.document.add_page(page);
                let new_idx = self.document.page_count() - 1;
                self.active_page_idx = Some(new_idx);
                self.crop_history = Some(CropHistory::new(crop_quad));
                self.refresh_page_list(ui);
                if ui.get_active_screen() != 1 {
                    self.refresh_preview(ui);
                }
                show_toast(ui, format!("Page {} saved", new_idx + 1));
            }
            Err(err) => {
                show_toast(ui, format!("Import failed: {err}"));
            }
        }
    }

    pub fn sync_crop_quad_to_ui(ui: &MainWindow, quad: &CropQuad) {
        ui.set_crop_tl_x(quad.top_left.x);
        ui.set_crop_tl_y(quad.top_left.y);
        ui.set_crop_tr_x(quad.top_right.x);
        ui.set_crop_tr_y(quad.top_right.y);
        ui.set_crop_br_x(quad.bottom_right.x);
        ui.set_crop_br_y(quad.bottom_right.y);
        ui.set_crop_bl_x(quad.bottom_left.x);
        ui.set_crop_bl_y(quad.bottom_left.y);
    }

    pub fn refresh_preview(&mut self, ui: &MainWindow) {
        let Some(idx) = self.active_page_idx else {
            ui.set_has_preview(false);
            ui.set_has_editor_original(false);
            return;
        };
        let Some(page) = self.document.pages.get(idx).cloned() else {
            ui.set_has_preview(false);
            ui.set_has_editor_original(false);
            return;
        };
        let Ok(original) = load_image(&page.original_path) else {
            ui.set_has_preview(false);
            ui.set_has_editor_original(false);
            return;
        };
        // Downscale once for snappy editor previews & manual crop overlay.
        let small = downscale_if_needed(&original, 900);
        let orig_rgba = small.to_rgba8();
        let mut orig_buf =
            SharedPixelBuffer::<Rgba8Pixel>::new(orig_rgba.width(), orig_rgba.height());
        orig_buf.make_mut_bytes().copy_from_slice(orig_rgba.as_raw());
        ui.set_editor_original_image(Image::from_rgba8(orig_buf));
        ui.set_editor_original_aspect(orig_rgba.width() as f32 / orig_rgba.height().max(1) as f32);
        ui.set_has_editor_original(true);
        Self::sync_crop_quad_to_ui(ui, &page.config.crop_quad);

        if let Ok(processed) = process_page_image(&small, &page.config) {
            let rgba = processed.to_rgba8();
            let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(rgba.width(), rgba.height());
            buffer.make_mut_bytes().copy_from_slice(rgba.as_raw());
            ui.set_preview_image(Image::from_rgba8(buffer));
            ui.set_has_preview(true);

            // Cache compact thumbnail for the 2-column Pages preview grid.
            let thumb = downscale_if_needed(&processed, 320).to_rgba8();
            let mut thumb_buf =
                SharedPixelBuffer::<Rgba8Pixel>::new(thumb.width(), thumb.height());
            thumb_buf.make_mut_bytes().copy_from_slice(thumb.as_raw());
            self.thumbnails
                .insert(page.id.clone(), Image::from_rgba8(thumb_buf));

            // Update live paper-size, orientation, scaling & resolution preview!
            let has_frame = !matches!(page.config.paper_size, PaperSize::Original);
            ui.set_editor_has_paper_frame(has_frame);
            ui.set_editor_paper_scale(paper_visual_scale(page.config.paper_size));
            ui.set_editor_fill_mode(matches!(page.config.scaling, PageScaling::FillPage));
            if let Ok(layout) = page.config.resolve_layout(processed.width(), processed.height()) {
                let aspect = (layout.page_width_pt / layout.page_height_pt.max(1.0)).clamp(0.25, 4.0);
                ui.set_editor_paper_aspect(aspect);
            }
            let max_edge = page.config.effective_max_edge_px();
            let jpeg_q = page.config.effective_jpeg_quality();
            let dims_hint = paper_dims_label(page.config.paper_size, page.config.orientation, processed.width(), processed.height());
            ui.set_editor_layout_label(
                format!(
                    "{} • {} • {}px",
                    dims_hint,
                    scaling_label(page.config.scaling),
                    max_edge,
                )
                .into(),
            );
            ui.set_editor_resolution_px(max_edge as f32);
            ui.set_editor_jpeg_quality(jpeg_q as f32);

            // Fast estimated JPEG size for current resolution + quality setting
            let est_img = downscale_if_needed(&processed, max_edge);
            if let Ok(bytes) = encode_jpeg_bytes(&est_img, jpeg_q) {
                ui.set_editor_est_size(format_file_size(bytes.len() as u64).into());
            }

            let total_pages = self.document.page_count();
            ui.set_current_page_label(
                format!("Page {} / {}", idx + 1, total_pages).into(),
            );
            ui.set_selected_filter(filter_to_index(page.config.filter));
            ui.set_selected_paper(paper_to_index(page.config.paper_size));
            ui.set_selected_orientation(orientation_to_index(page.config.orientation));
            ui.set_selected_scaling(scaling_to_index(page.config.scaling));
            ui.set_brightness(page.config.adjustments.brightness);
            ui.set_contrast(page.config.adjustments.contrast);
            ui.set_sharpness(page.config.adjustments.sharpness);
            ui.set_threshold(page.config.adjustments.threshold);
            ui.set_fine_rotation(page.config.fine_rotation_deg);
        }
        if let Some(hist) = &self.crop_history {
            ui.set_can_undo_crop(hist.can_undo());
            ui.set_can_redo_crop(hist.can_redo());
        }
    }

    pub fn refresh_page_list(&self, ui: &MainWindow) {
        ui.set_page_count(self.document.page_count() as i32);
        ui.set_pages_selected_count(self.selected_pages_batch.len() as i32);
        if let Some(last) = self.document.pages.last() {
            if let Some(thumb) = self.thumbnails.get(&last.id) {
                ui.set_last_captured_thumb(thumb.clone());
                ui.set_has_last_captured_thumb(true);
            }
        } else {
            ui.set_has_last_captured_thumb(false);
        }
        let items: Vec<PageSummary> = self
            .document
            .pages
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let thumb = self.thumbnails.get(&p.id).cloned();
                let has_thumbnail = thumb.is_some();
                PageSummary {
                    id: p.id.clone().into(),
                    index: i as i32,
                    has_thumbnail,
                    thumbnail: thumb.unwrap_or_default(),
                    selected: self.active_page_idx == Some(i),
                    batch_checked: self.selected_pages_batch.contains(&p.id),
                }
            })
            .collect();

        // Pack into 2-column rows for a balanced grid view.
        let mut rows: Vec<PageRow> = Vec::with_capacity((items.len() + 1) / 2);
        let mut iter = items.into_iter();
        while let Some(left) = iter.next() {
            if let Some(right) = iter.next() {
                rows.push(PageRow {
                    left,
                    right,
                    has_right: true,
                });
            } else {
                rows.push(PageRow {
                    left: left.clone(),
                    right: left,
                    has_right: false,
                });
            }
        }
        ui.set_page_rows(ModelRc::new(VecModel::from(rows)));
    }

    pub fn refresh_saved_pdfs(&self, ui: &MainWindow) {
        let pdfs = self.storage.list_saved_pdfs().unwrap_or_default();
        ui.set_pdfs_selected_count(self.selected_pdfs_batch.len() as i32);
        let items: Vec<SavedPdfSummary> = pdfs
            .into_iter()
            .map(|path| {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "scan.pdf".to_string());
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let path_str = path.to_string_lossy().into_owned();
                let checked = self.selected_pdfs_batch.contains(&path_str);
                SavedPdfSummary {
                    name: name.into(),
                    size_label: format_file_size(size).into(),
                    path: path_str.into(),
                    checked,
                }
            })
            .collect();
        ui.set_saved_pdfs(ModelRc::new(VecModel::from(items)));
    }

    pub fn refresh_storage_summary(&self, ui: &MainWindow) {
        match self.storage.calculate_usage() {
            Ok(usage) => {
                ui.set_storage_summary(
                    format!(
                        "Total: {} (PDFs: {}, Originals: {}, Temp: {})",
                        format_file_size(usage.total_bytes()),
                        format_file_size(usage.pdfs_bytes),
                        format_file_size(usage.originals_bytes),
                        format_file_size(usage.temp_bytes),
                    )
                    .into(),
                );
            }
            Err(err) => ui.set_storage_summary(format!("Storage error: {err}").into()),
        }
    }
}

/// Pushes the active semantic Material 3 palette into the Slint global `Theme`.
pub fn apply_theme_to_ui(ui: &MainWindow, settings: &AppSettings, system_is_dark: bool) {
    let palette: &ColorPalette = settings.theme.active_palette(system_is_dark);
    let is_dark = settings.theme.is_dark(system_is_dark);
    let theme = ui.global::<Theme>();
    theme.set_primary(to_slint_color(palette.primary));
    theme.set_on_primary(to_slint_color(palette.on_primary));
    theme.set_primary_container(to_slint_color(palette.primary_container));
    theme.set_on_primary_container(to_slint_color(palette.on_primary_container));
    theme.set_secondary(to_slint_color(palette.secondary));
    theme.set_background(to_slint_color(palette.background));
    theme.set_on_background(to_slint_color(palette.on_background));
    theme.set_surface(to_slint_color(palette.surface));
    theme.set_on_surface(to_slint_color(palette.on_surface));
    theme.set_surface_variant(to_slint_color(palette.surface_variant));
    theme.set_card(to_slint_color(palette.card));
    theme.set_secondary_text(to_slint_color(palette.secondary_text));
    theme.set_icon(to_slint_color(palette.icon));
    theme.set_outline(to_slint_color(palette.outline));
    theme.set_error(to_slint_color(palette.error));
    theme.set_is_dark(is_dark);
    theme.set_accent_hex(settings.theme.accent_hex.clone().into());

    ui.set_theme_mode(match settings.theme.mode {
        ThemeMode::Light => 0,
        ThemeMode::Dark => 1,
        ThemeMode::System => 2,
    });
    ui.set_accent_hex_input(settings.theme.accent_hex.clone().into());
    ui.set_auto_crop(settings.scanning.auto_crop);
    ui.set_auto_capture(settings.scanning.auto_capture);
}

/// Wires all Slint callbacks to the `AppController`.
pub fn bind_ui_callbacks(
    ui: &MainWindow,
    state: Rc<RefCell<AppController>>,
    on_request_camera: impl Fn() + 'static,
    on_start_preview: impl Fn() + 'static,
    on_stop_preview: impl Fn() + 'static,
    on_switch_camera: impl Fn() + 'static,
    on_set_torch: impl Fn(bool) + 'static,
    on_capture_photo: impl Fn() + 'static,
    on_pick_gallery: impl Fn() + 'static,
    on_open_pdf: impl Fn(&str) + 'static,
    on_share_pdf: impl Fn(&str) + 'static,
) {
    UI_STATE.with(|cell| {
        *cell.borrow_mut() = Some(Rc::clone(&state));
    });

    // Populate 9 Material You accent presets
    let presets: Vec<AccentPresetItem> = ACCENT_PRESETS
        .iter()
        .filter_map(|p| {
            let rgb = Rgb::from_hex(p.hex).ok()?;
            Some(AccentPresetItem {
                name: p.name.into(),
                hex: p.hex.into(),
                col: to_slint_color(rgb),
            })
        })
        .collect();
    ui.set_accent_presets(ModelRc::new(VecModel::from(presets)));

    {
        let s = state.borrow();
        apply_theme_to_ui(ui, &s.settings, s.system_is_dark);
        s.refresh_saved_pdfs(ui);
        s.refresh_storage_summary(ui);
        ui.set_camera_status(s.camera.status_label().into());
    }

    // Camera preview start/stop when navigating to/from Scan screen
    {
        ui.on_set_camera_active(move |active| {
            if active {
                on_start_preview();
            } else {
                on_stop_preview();
            }
        });
    }

    // New Scan / Camera
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_new_scan_clicked(move || {
            on_request_camera();
            if let Some(ui) = weak.upgrade() {
                ui.set_camera_status(state.borrow().camera.status_label().into());
            }
        });
    }

    // Gallery Import
    {
        ui.on_import_gallery_clicked(move || {
            on_pick_gallery();
        });
    }

    // Flash / Camera Switch / Toggles
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_toggle_flash_clicked(move || {
            let flash = state.borrow_mut().camera.toggle_flash();
            on_set_torch(flash);
            if let Some(ui) = weak.upgrade() {
                ui.set_flash_on(flash);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_switch_camera_clicked(move || {
            let facing = state.borrow_mut().camera.switch_camera();
            on_switch_camera();
            if let Some(ui) = weak.upgrade() {
                ui.set_using_front_camera(facing == crate::camera::CameraFacing::Front);
                ui.set_flash_on(state.borrow().camera.flash_on());
            }
        });
    }
    {
        let state = Rc::clone(&state);
        ui.on_toggle_auto_crop(move |val| {
            let mut st = state.borrow_mut();
            st.settings.scanning.auto_crop = val;
            st.save_settings();
        });
    }
    {
        let state = Rc::clone(&state);
        ui.on_toggle_auto_capture(move |val| {
            let mut st = state.borrow_mut();
            st.settings.scanning.auto_capture = val;
            st.save_settings();
        });
    }

    // Capture via Android system camera intent (saves full-res JPEG to originals/)
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_capture_clicked(move || {
            let mut st = state.borrow_mut();
            match st.camera.begin_capture() {
                Ok(()) => {
                    st.camera.end_capture();
                    drop(st);
                    if let Some(ui) = weak.upgrade() {
                        ui.set_camera_status("Opening camera...".into());
                    }
                    on_capture_photo();
                }
                Err(err) => {
                    drop(st);
                    if let Some(ui) = weak.upgrade() {
                        show_toast(&ui, format!("{err}"));
                    }
                    on_capture_photo();
                }
            }
        });
    }

    // Editor: Filter / Quality / Paper / Orientation
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_select_filter(move |idx| {
            let mut st = state.borrow_mut();
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.filter = index_to_filter(idx);
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_select_scaling(move |idx| {
            let mut st = state.borrow_mut();
            let scaling = index_to_scaling(idx);
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.scaling = scaling;
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                show_toast(&ui, format!("Scaling: {}", scaling_label(scaling)));
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_resolution_changed(move |max_edge_px, jpeg_q| {
            let mut st = state.borrow_mut();
            let edge = (max_edge_px.round() as u32).clamp(640, 3600);
            let q = (jpeg_q.round() as u8).clamp(40, 100);
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.custom_max_edge_px = Some(edge);
                    page.config.custom_jpeg_quality = Some(q);
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                show_toast(&ui, format!("Resolution: {edge}px • Q{q}%"));
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_select_paper(move |idx| {
            let mut st = state.borrow_mut();
            let paper = index_to_paper(idx);
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.paper_size = paper;
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, format!("Paper: {}", paper.label()));
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_select_orientation(move |idx| {
            let mut st = state.borrow_mut();
            let ori = index_to_orientation(idx);
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.orientation = ori;
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                show_toast(&ui, format!("Orientation: {}", orientation_label(ori)));
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_rotate_90_clicked(move || {
            let mut st = state.borrow_mut();
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.quarter_turns = (page.config.quarter_turns + 1) % 4;
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, "Rotated 90°");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_auto_deskew_clicked(move || {
            let mut st = state.borrow_mut();
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    if let Ok(img) = load_image(&page.original_path) {
                        let angle = estimate_skew_angle(&img);
                        page.config.fine_rotation_deg = angle;
                    }
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, "Auto-alignment applied");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_reset_rotation_clicked(move || {
            let mut st = state.borrow_mut();
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.quarter_turns = 0;
                    page.config.fine_rotation_deg = 0.0;
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, "Rotation reset");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_reset_crop_clicked(move || {
            let mut st = state.borrow_mut();
            let full = CropQuad::full_frame();
            if let Some(hist) = &mut st.crop_history {
                hist.push(full);
            } else {
                st.crop_history = Some(CropHistory::new(full));
            }
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.crop_quad = full;
                }
            }
            if let Some(ui) = weak.upgrade() {
                AppController::sync_crop_quad_to_ui(&ui, &full);
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, "Crop reset to full frame");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_auto_detect_crop_clicked(move || {
            let mut st = state.borrow_mut();
            let detected = st.active_page_idx.and_then(|active| {
                st.document.pages.get(active).and_then(|page| {
                    load_image(&page.original_path).ok().map(|img| detect_document(&img))
                })
            });
            if let Some(det) = detected {
                if let Some(hist) = &mut st.crop_history {
                    hist.push(det.quad);
                } else {
                    st.crop_history = Some(CropHistory::new(det.quad));
                }
                if let Some(active) = st.active_page_idx {
                    if let Some(page) = st.document.pages.get_mut(active) {
                        page.config.crop_quad = det.quad;
                    }
                }
                if let Some(ui) = weak.upgrade() {
                    AppController::sync_crop_quad_to_ui(&ui, &det.quad);
                    show_toast(
                        &ui,
                        if det.is_fallback {
                            "No clear edges found — using full frame"
                        } else {
                            "Document edges detected"
                        },
                    );
                }
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_apply_crop_clicked(move |tlx, tly, trx, try_, brx, bry, blx, bly| {
            let mut st = state.borrow_mut();
            let quad = CropQuad {
                top_left: Point2D::new(tlx, tly),
                top_right: Point2D::new(trx, try_),
                bottom_right: Point2D::new(brx, bry),
                bottom_left: Point2D::new(blx, bly),
            }
            .clamped();
            if quad.is_valid() {
                if let Some(hist) = &mut st.crop_history {
                    hist.push(quad);
                } else {
                    st.crop_history = Some(CropHistory::new(quad));
                }
                if let Some(active) = st.active_page_idx {
                    if let Some(page) = st.document.pages.get_mut(active) {
                        page.config.crop_quad = quad;
                    }
                }
                if let Some(ui) = weak.upgrade() {
                    st.refresh_preview(&ui);
                    st.refresh_page_list(&ui);
                    show_toast(&ui, "Perspective crop applied");
                }
            } else if let Some(ui) = weak.upgrade() {
                show_toast(&ui, "Invalid crop corners — keep quad convex");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_adjustments_changed(move |bright, cont, sharp, thresh| {
            let mut st = state.borrow_mut();
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.adjustments = FilterAdjustments {
                        brightness: bright,
                        contrast: cont,
                        sharpness: sharp,
                        threshold: thresh,
                    }
                    .clamped();
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, "Adjustments updated");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_reset_adjustments_clicked(move || {
            let mut st = state.borrow_mut();
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.adjustments = FilterAdjustments::default();
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, "Adjustments reset");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_fine_rotate_step(move |delta| {
            let mut st = state.borrow_mut();
            if let Some(active) = st.active_page_idx {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.fine_rotation_deg =
                        (page.config.fine_rotation_deg + delta).clamp(-45.0, 45.0);
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_undo_crop_clicked(move || {
            let mut st = state.borrow_mut();
            let quad = st.crop_history.as_mut().and_then(|h| h.undo());
            if let (Some(quad), Some(active)) = (quad, st.active_page_idx) {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.crop_quad = quad;
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_redo_crop_clicked(move || {
            let mut st = state.borrow_mut();
            let quad = st.crop_history.as_mut().and_then(|h| h.redo());
            if let (Some(quad), Some(active)) = (quad, st.active_page_idx) {
                if let Some(page) = st.document.pages.get_mut(active) {
                    page.config.crop_quad = quad;
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_apply_layout_all_clicked(move || {
            let mut st = state.borrow_mut();
            if let Some(active) = st.active_page_idx {
                if let Some(cfg) = st.document.pages.get(active).map(|p| p.config.clone()) {
                    for p in &mut st.document.pages {
                        p.config.paper_size = cfg.paper_size;
                        p.config.orientation = cfg.orientation;
                        p.config.scaling = cfg.scaling;
                        p.config.quality = cfg.quality;
                        p.config.custom_max_edge_px = cfg.custom_max_edge_px;
                        p.config.custom_jpeg_quality = cfg.custom_jpeg_quality;
                    }
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, "Layout & resolution applied to all pages");
            }
        });
    }

    // Swipe / tap Previous & Next Page directly inside Editor
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_editor_prev_page(move || {
            let mut st = state.borrow_mut();
            let total = st.document.page_count();
            if total <= 1 {
                return;
            }
            let cur = st.active_page_idx.unwrap_or(0);
            let prev = if cur > 0 { cur - 1 } else { total - 1 };
            st.active_page_idx = Some(prev);
            if let Some(quad) = st.document.pages.get(prev).map(|p| p.config.crop_quad) {
                st.crop_history = Some(CropHistory::new(quad));
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, format!("Page {} / {total}", prev + 1));
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_editor_next_page(move || {
            let mut st = state.borrow_mut();
            let total = st.document.page_count();
            if total <= 1 {
                return;
            }
            let cur = st.active_page_idx.unwrap_or(0);
            let next = if cur + 1 < total { cur + 1 } else { 0 };
            st.active_page_idx = Some(next);
            if let Some(quad) = st.document.pages.get(next).map(|p| p.config.crop_quad) {
                st.crop_history = Some(CropHistory::new(quad));
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, format!("Page {} / {total}", next + 1));
            }
        });
    }
    // Page Manager callbacks
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_page_selected(move |idx| {
            let mut st = state.borrow_mut();
            let target = idx.max(0) as usize;
            st.active_page_idx = Some(target);
            if let Some(quad) = st.document.pages.get(target).map(|p| p.config.crop_quad) {
                st.crop_history = Some(CropHistory::new(quad));
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_page_retake(move |idx| {
            let mut st = state.borrow_mut();
            let target = idx.max(0) as usize;
            if target < st.document.page_count() {
                st.retake_page_idx = Some(target);
                if let Some(ui) = weak.upgrade() {
                    ui.set_retake_page_label(format!("Retaking Page {}", target + 1).into());
                    show_toast(&ui, format!("Capture replacement for Page {}", target + 1));
                }
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_cancel_retake(move || {
            state.borrow_mut().retake_page_idx = None;
            if let Some(ui) = weak.upgrade() {
                ui.set_retake_page_label("".into());
                show_toast(&ui, "Retake cancelled");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_page_delete(move |idx| {
            let mut st = state.borrow_mut();
            if let Some(id) = st.document.pages.get(idx as usize).map(|p| p.id.clone()) {
                let _ = st.document.delete_page(&id);
                st.thumbnails.remove(&id);
                st.active_page_idx = if st.document.pages.is_empty() {
                    None
                } else {
                    Some(0)
                };
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, "Page deleted");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_page_duplicate(move |idx| {
            let mut st = state.borrow_mut();
            if let Some(id) = st.document.pages.get(idx as usize).map(|p| p.id.clone()) {
                let thumb = st.thumbnails.get(&id).cloned();
                if let Ok(new_id) = st.document.duplicate_page(&id) {
                    if let Some(t) = thumb {
                        st.thumbnails.insert(new_id, t);
                    }
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_page_list(&ui);
                show_toast(&ui, "Page duplicated");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_page_move_up(move |idx| {
            let mut st = state.borrow_mut();
            let i = idx as usize;
            if i > 0 {
                st.document.reorder_page(i, i - 1);
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_page_list(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_page_move_down(move |idx| {
            let mut st = state.borrow_mut();
            let i = idx as usize;
            if i + 1 < st.document.page_count() {
                st.document.reorder_page(i, i + 1);
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_page_list(&ui);
            }
        });
    }
    // Batch Select & Delete Pages
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_pages_toggle_check(move |idx| {
            let mut st = state.borrow_mut();
            if let Some(id) = st.document.pages.get(idx as usize).map(|p| p.id.clone()) {
                if !st.selected_pages_batch.remove(&id) {
                    st.selected_pages_batch.insert(id);
                }
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_page_list(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_pages_select_all(move || {
            let mut st = state.borrow_mut();
            let all_ids: HashSet<String> = st.document.pages.iter().map(|p| p.id.clone()).collect();
            st.selected_pages_batch = all_ids;
            if let Some(ui) = weak.upgrade() {
                st.refresh_page_list(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_pages_clear_selection(move || {
            let mut st = state.borrow_mut();
            st.selected_pages_batch.clear();
            if let Some(ui) = weak.upgrade() {
                st.refresh_page_list(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_pages_delete_selected(move || {
            let mut st = state.borrow_mut();
            let to_delete: Vec<String> = st.selected_pages_batch.drain().collect();
            let count = to_delete.len();
            for id in &to_delete {
                let _ = st.document.delete_page(id);
                st.thumbnails.remove(id);
            }
            st.active_page_idx = if st.document.pages.is_empty() {
                None
            } else {
                Some(0)
            };
            if let Some(ui) = weak.upgrade() {
                st.refresh_preview(&ui);
                st.refresh_page_list(&ui);
                show_toast(&ui, format!("Deleted {count} page(s)"));
            }
        });
    }

    // Export compression level (0=None/Full Res, 1=Low, 2=Medium, 3=High) & live estimate trigger
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_set_export_compression(move |level| {
            let mut st = state.borrow_mut();
            st.export_compression = level.clamp(0, 3);
            if let Some(ui) = weak.upgrade() {
                ui.set_export_compression(st.export_compression);
                st.refresh_export_estimate(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_request_export_estimate(move || {
            let st = state.borrow();
            if let Some(ui) = weak.upgrade() {
                st.refresh_export_estimate(&ui);
            }
        });
    }

    // Export PDF (runs on background worker, cleans up captures & temp files on success!)
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_export_pdf_clicked(move |filename| {
            let (doc, out_path, title, storage, compression) = {
                let st = state.borrow();
                let name = filename.to_string();
                let path = st.storage.pdf_path(&name);
                (
                    st.document.clone(),
                    path,
                    name,
                    st.storage.clone(),
                    st.export_compression,
                )
            };
            let exported_originals: Vec<PathBuf> =
                doc.pages.iter().map(|p| p.original_path.clone()).collect();
            if let Some(ui) = weak.upgrade() {
                ui.set_is_busy(true);
                show_toast(&ui, "Generating PDF...");
            }
            let opts = PdfExportOptions {
                output_path: out_path,
                metadata: PdfMetadata {
                    title,
                    ..Default::default()
                },
                paper_size_override: None,
                orientation_override: None,
                scaling_override: None,
                quality_override: if compression == 0 {
                    None
                } else {
                    Some(compression_to_preset(compression))
                },
                no_compression: compression == 0,
            };
            let weak_done = weak.clone();
            state.borrow().worker.submit(move || {
                let res = export_document_to_pdf(&doc, &opts, |_done, _total| {});
                if res.is_ok() {
                    // Clean up captured source images and temporary files after PDF is safely written.
                    for orig in &exported_originals {
                        if orig.starts_with(storage.originals_dir()) {
                            let _ = std::fs::remove_file(orig);
                        }
                    }
                    let _ = storage.cleanup_temp();
                }
                let updated_pdfs = if res.is_ok() {
                    storage
                        .list_saved_pdfs()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|path| {
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "scan.pdf".to_string());
                            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                            (name, format_file_size(size), path.to_string_lossy().into_owned())
                        })
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let updated_usage = if res.is_ok() {
                    storage.calculate_usage().ok()
                } else {
                    None
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak_done.upgrade() {
                        ui.set_is_busy(false);
                        match res {
                            Ok(info) => {
                                // Clear captured pages & thumbnails in memory after export.
                                UI_STATE.with(|cell| {
                                    if let Some(state_rc) = cell.borrow().as_ref() {
                                        let mut st = state_rc.borrow_mut();
                                        st.document.pages.clear();
                                        st.thumbnails.clear();
                                        st.selected_pages_batch.clear();
                                        st.active_page_idx = None;
                                        st.crop_history = None;
                                        st.retake_page_idx = None;
                                        st.refresh_page_list(&ui);
                                    }
                                });
                                ui.set_has_preview(false);
                                ui.set_has_editor_original(false);
                                ui.set_has_last_captured_thumb(false);
                                ui.set_retake_page_label("".into());
                                ui.set_estimated_pdf_size("0 B".into());

                                let size_str = format_file_size(info.file_size_bytes);
                                ui.set_last_export_size(size_str.clone().into());
                                ui.set_last_export_path(
                                    info.output_path.to_string_lossy().into_owned().into(),
                                );
                                let items: Vec<SavedPdfSummary> = updated_pdfs
                                    .into_iter()
                                    .map(|(name, size_label, path)| SavedPdfSummary {
                                        name: name.into(),
                                        size_label: size_label.into(),
                                        path: path.into(),
                                        checked: false,
                                    })
                                    .collect();
                                ui.set_saved_pdfs(ModelRc::new(VecModel::from(items)));
                                if let Some(usage) = updated_usage {
                                    ui.set_storage_summary(
                                        format!(
                                            "Total: {} (PDFs: {}, Originals: {}, Temp: {})",
                                            format_file_size(usage.total_bytes()),
                                            format_file_size(usage.pdfs_bytes),
                                            format_file_size(usage.originals_bytes),
                                            format_file_size(usage.temp_bytes),
                                        )
                                        .into(),
                                    );
                                }
                                show_toast(&ui, format!("Saved PDF ({size_str}) • captures cleared"));
                            }
                            Err(err) => {
                                show_toast(&ui, format!("Export error: {err}"));
                            }
                        }
                    }
                });
            });
        });
    }

    {
        ui.on_open_pdf_clicked(move |path| on_open_pdf(path.as_str()));
    }
    {
        ui.on_share_pdf_clicked(move |path| on_share_pdf(path.as_str()));
    }
    // Delete, Rename & Batch Select Saved PDFs
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_delete_pdf_clicked(move |path| {
            let mut st = state.borrow_mut();
            let p = PathBuf::from(path.as_str());
            let deleted_ok = st.storage.delete_pdf(&p).is_ok();
            let msg = if deleted_ok {
                st.selected_pdfs_batch.remove(path.as_str());
                "PDF deleted".to_string()
            } else {
                "Delete failed".to_string()
            };
            if let Some(ui) = weak.upgrade() {
                // Clear Export screen's "PDF Ready" card if that file was deleted!
                if deleted_ok && ui.get_last_export_path().as_str() == path.as_str() {
                    ui.set_last_export_size("".into());
                    ui.set_last_export_path("".into());
                }
                st.refresh_saved_pdfs(&ui);
                st.refresh_storage_summary(&ui);
                show_toast(&ui, msg);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_rename_pdf_confirm(move |old_path, new_name| {
            let mut st = state.borrow_mut();
            let p = PathBuf::from(old_path.as_str());
            let rename_res = st.storage.rename_pdf(&p, new_name.as_str());
            let msg = match &rename_res {
                Ok(_) => "PDF renamed".to_string(),
                Err(err) => format!("Rename failed: {err}"),
            };
            if let Some(ui) = weak.upgrade() {
                if let Ok(new_path) = rename_res {
                    if ui.get_last_export_path().as_str() == old_path.as_str() {
                        ui.set_last_export_path(new_path.to_string_lossy().into_owned().into());
                    }
                }
                st.refresh_saved_pdfs(&ui);
                show_toast(&ui, msg);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_pdfs_toggle_check(move |path| {
            let mut st = state.borrow_mut();
            let key = path.to_string();
            if !st.selected_pdfs_batch.remove(&key) {
                st.selected_pdfs_batch.insert(key);
            }
            if let Some(ui) = weak.upgrade() {
                st.refresh_saved_pdfs(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_pdfs_select_all(move || {
            let mut st = state.borrow_mut();
            let all: HashSet<String> = st
                .storage
                .list_saved_pdfs()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            st.selected_pdfs_batch = all;
            if let Some(ui) = weak.upgrade() {
                st.refresh_saved_pdfs(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_pdfs_clear_selection(move || {
            let mut st = state.borrow_mut();
            st.selected_pdfs_batch.clear();
            if let Some(ui) = weak.upgrade() {
                st.refresh_saved_pdfs(&ui);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_pdfs_delete_selected(move || {
            let mut st = state.borrow_mut();
            let paths: Vec<String> = st.selected_pdfs_batch.drain().collect();
            let mut deleted_paths: Vec<String> = Vec::new();
            for path in paths {
                if st.storage.delete_pdf(&PathBuf::from(&path)).is_ok() {
                    deleted_paths.push(path);
                }
            }
            let deleted = deleted_paths.len();
            if let Some(ui) = weak.upgrade() {
                if deleted_paths
                    .iter()
                    .any(|p| p.as_str() == ui.get_last_export_path().as_str())
                {
                    ui.set_last_export_size("".into());
                    ui.set_last_export_path("".into());
                }
                st.refresh_saved_pdfs(&ui);
                st.refresh_storage_summary(&ui);
                show_toast(&ui, format!("Deleted {deleted} PDF(s)"));
            }
        });
    }

    // Theme & Accent colour callbacks
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_set_theme_mode(move |mode_idx| {
            let mut st = state.borrow_mut();
            let mode = match mode_idx {
                0 => ThemeMode::Light,
                1 => ThemeMode::Dark,
                _ => ThemeMode::System,
            };
            st.settings.set_theme_mode(mode);
            st.save_settings();
            if let Some(ui) = weak.upgrade() {
                apply_theme_to_ui(&ui, &st.settings, st.system_is_dark);
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_set_accent_hex(move |hex| {
            let mut st = state.borrow_mut();
            match st.settings.set_accent_hex(hex.as_str()) {
                Ok(()) => {
                    st.save_settings();
                    if let Some(ui) = weak.upgrade() {
                        apply_theme_to_ui(&ui, &st.settings, st.system_is_dark);
                        show_toast(&ui, "Accent colour updated");
                    }
                }
                Err(err) => {
                    if let Some(ui) = weak.upgrade() {
                        show_toast(&ui, format!("{err}"));
                    }
                }
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_reset_accent_clicked(move || {
            let mut st = state.borrow_mut();
            st.settings.theme.reset_accent();
            st.save_settings();
            if let Some(ui) = weak.upgrade() {
                apply_theme_to_ui(&ui, &st.settings, st.system_is_dark);
                show_toast(&ui, "Accent colour reset to default Blue");
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let weak = ui.as_weak();
        ui.on_cleanup_temp_clicked(move || {
            let st = state.borrow();
            let msg = match st.storage.cleanup_temp() {
                Ok(freed) => format!("Cleaned {} of temporary files", format_file_size(freed)),
                Err(err) => format!("Cleanup failed: {err}"),
            };
            if let Some(ui) = weak.upgrade() {
                st.refresh_storage_summary(&ui);
                show_toast(&ui, msg);
            }
        });
    }
}

fn to_slint_color(c: Rgb) -> Color {
    Color::from_rgb_u8(c.r, c.g, c.b)
}

fn filter_to_index(f: FilterKind) -> i32 {
    match f {
        FilterKind::OriginalColor => 0,
        FilterKind::AutoColor => 1,
        FilterKind::Grayscale => 2,
        FilterKind::BlackAndWhite => 3,
        FilterKind::Whiteboard => 4,
    }
}

fn index_to_filter(i: i32) -> FilterKind {
    match i {
        0 => FilterKind::OriginalColor,
        2 => FilterKind::Grayscale,
        3 => FilterKind::BlackAndWhite,
        4 => FilterKind::Whiteboard,
        _ => FilterKind::AutoColor,
    }
}

fn compression_to_preset(level: i32) -> QualityPreset {
    match level {
        1 => QualityPreset::High,   // Low compression -> best clarity (2480px / Q92)
        3 => QualityPreset::Low,    // High compression -> smallest PDF (1240px / Q60)
        _ => QualityPreset::Medium, // Medium compression -> balanced (1754px / Q78)
    }
}

fn paper_visual_scale(p: PaperSize) -> f32 {
    match p {
        PaperSize::Original => 1.0,
        PaperSize::A3 => 1.0,
        PaperSize::Legal => 0.94,
        PaperSize::A4 => 0.87,
        PaperSize::Letter => 0.84,
        PaperSize::A5 => 0.72,
        PaperSize::Custom { .. } => 0.88,
    }
}

fn paper_dims_label(p: PaperSize, o: PageOrientation, img_w: u32, img_h: u32) -> String {
    let land = match o {
        PageOrientation::Landscape => true,
        PageOrientation::Portrait => false,
        PageOrientation::Auto => img_w > img_h,
    };
    let mm = match p {
        PaperSize::Original => return format!("Original ({img_w}×{img_h} px)"),
        PaperSize::A3 => (297, 420),
        PaperSize::A4 => (210, 297),
        PaperSize::A5 => (148, 210),
        PaperSize::Letter => (216, 279),
        PaperSize::Legal => (216, 356),
        PaperSize::Custom { width_mm, height_mm } => (width_mm.round() as i32, height_mm.round() as i32),
    };
    let (w, h) = if land { (mm.1, mm.0) } else { (mm.0, mm.1) };
    format!("{} ({w}×{h} mm)", p.label())
}

fn scaling_to_index(s: PageScaling) -> i32 {
    match s {
        PageScaling::FitToPage | PageScaling::PreserveProportions => 0,
        PageScaling::FillPage => 1,
    }
}

fn index_to_scaling(i: i32) -> PageScaling {
    if i == 1 {
        PageScaling::FillPage
    } else {
        PageScaling::FitToPage
    }
}

fn scaling_label(s: PageScaling) -> &'static str {
    match s {
        PageScaling::FitToPage | PageScaling::PreserveProportions => "Fit",
        PageScaling::FillPage => "Fill",
    }
}

fn paper_to_index(p: PaperSize) -> i32 {
    match p {
        PaperSize::Original => 0,
        PaperSize::A3 => 1,
        PaperSize::A4 => 2,
        PaperSize::A5 => 3,
        PaperSize::Letter => 4,
        PaperSize::Legal => 5,
        PaperSize::Custom { .. } => 6,
    }
}

fn index_to_paper(i: i32) -> PaperSize {
    match i {
        0 => PaperSize::Original,
        1 => PaperSize::A3,
        3 => PaperSize::A5,
        4 => PaperSize::Letter,
        5 => PaperSize::Legal,
        _ => PaperSize::A4,
    }
}

fn orientation_to_index(o: PageOrientation) -> i32 {
    match o {
        PageOrientation::Portrait => 0,
        PageOrientation::Landscape => 1,
        PageOrientation::Auto => 2,
    }
}

fn index_to_orientation(i: i32) -> PageOrientation {
    match i {
        0 => PageOrientation::Portrait,
        1 => PageOrientation::Landscape,
        _ => PageOrientation::Auto,
    }
}

fn orientation_label(o: PageOrientation) -> &'static str {
    match o {
        PageOrientation::Portrait => "Portrait",
        PageOrientation::Landscape => "Landscape",
        PageOrientation::Auto => "Auto",
    }
}
