//! ASAP-PDF Android native entry point (`android_main`) and thin JNI bridge.

pub mod camera;
pub mod ui;

slint::include_modules!();

#[cfg(target_os = "android")]
mod android_entry {
    use super::ui::{apply_theme_to_ui, bind_ui_callbacks, AppController};
    use super::MainWindow;
    use asap_core::document_detection::detect_document;
    use asap_core::image_processing::downscale_if_needed;
    use image::{DynamicImage, RgbaImage};
    use jni::objects::{JByteArray, JClass, JObject, JString, JValue};
    use jni::{JNIEnv, JavaVM};
    use slint::android::AndroidApp;
    use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    struct JniBridge {
        vm_ptr: usize,
        activity_ptr: usize,
    }

    struct CameraFrame {
        rgba: Vec<u8>,
        width: u32,
        height: u32,
    }

    struct DetectionUpdate {
        tl: (f32, f32),
        tr: (f32, f32),
        br: (f32, f32),
        bl: (f32, f32),
        confidence: f32,
        is_fallback: bool,
    }

    static JNI_BRIDGE: OnceLock<JniBridge> = OnceLock::new();
    static PENDING_EVENTS: OnceLock<Mutex<Vec<BridgeEvent>>> = OnceLock::new();
    static LATEST_FRAME: OnceLock<Mutex<Option<CameraFrame>>> = OnceLock::new();
    static LATEST_DETECTION: OnceLock<Mutex<Option<DetectionUpdate>>> = OnceLock::new();
    static DETECT_BUSY: AtomicBool = AtomicBool::new(false);
    static INITIAL_SYSTEM_DARK: AtomicBool = AtomicBool::new(false);
    static INITIAL_INSETS: OnceLock<Mutex<(f32, f32)>> = OnceLock::new();

    enum BridgeEvent {
        ImageImported(PathBuf),
        CameraPermissionResult(bool),
        SystemThemeChanged(bool),
        SystemInsetsChanged(f32, f32),
    }

    #[unsafe(no_mangle)]
    pub fn android_main(app: AndroidApp) {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("ASAP-PDF"),
        );

        let vm_ptr = app.vm_as_ptr() as usize;
        let activity_ptr = app.activity_as_ptr() as usize;
        let _ = JNI_BRIDGE.set(JniBridge {
            vm_ptr,
            activity_ptr,
        });

        let data_dir = app
            .internal_data_path()
            .unwrap_or_else(|| PathBuf::from("/data/user/0/com.asappdf.scanner/files"));

        slint::android::init(app).expect("failed to initialize Slint Android backend");

        let main_window = MainWindow::new().expect("failed to create MainWindow");
        let initial_dark = INITIAL_SYSTEM_DARK.load(Ordering::Relaxed);
        let controller = Rc::new(RefCell::new(AppController::new(data_dir, initial_dark)));

        let _ = PENDING_EVENTS.set(Mutex::new(Vec::new()));
        let _ = LATEST_FRAME.set(Mutex::new(None));
        let _ = LATEST_DETECTION.set(Mutex::new(None));

        if let Some(m) = INITIAL_INSETS.get() {
            if let Ok(guard) = m.lock() {
                main_window.set_top_inset(guard.0);
                main_window.set_bottom_inset(guard.1);
            }
        }

        bind_ui_callbacks(
            &main_window,
            Rc::clone(&controller),
            || invoke_activity_void("requestCameraPermission"),
            || invoke_activity_void("startCameraPreview"),
            || invoke_activity_void("stopCameraPreview"),
            || invoke_activity_void("switchCamera"),
            |enabled| invoke_activity_bool("setTorchEnabled", enabled),
            || invoke_activity_void("capturePhoto"),
            || invoke_activity_void("openGalleryPicker"),
            |path| invoke_activity_string("openPdf", path),
            |path| invoke_activity_string("sharePdf", path),
        );

        // Poll JNI events, live camera frames, and document boundary detections.
        let timer = slint::Timer::default();
        let ctrl_poll = Rc::clone(&controller);
        let weak_poll = main_window.as_weak();
        let mut last_detect_submit = Instant::now() - Duration::from_secs(1);
        let mut smoothed: Option<[(f32, f32); 4]> = None;
        let mut stable_since: Option<Instant> = None;
        let mut last_auto_capture = Instant::now() - Duration::from_secs(10);

        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(33),
            move || {
                let Some(ui) = weak_poll.upgrade() else {
                    return;
                };

                // 1) Process discrete OS bridge events
                let events: Vec<BridgeEvent> = PENDING_EVENTS
                    .get()
                    .and_then(|m| m.lock().ok())
                    .map(|mut v| std::mem::take(&mut *v))
                    .unwrap_or_default();

                if !events.is_empty() {
                    let mut st = ctrl_poll.borrow_mut();
                    for event in events {
                        match event {
                            BridgeEvent::ImageImported(path) => {
                                let was_retake = st.retake_page_idx.is_some();
                                let on_scan_screen = ui.get_active_screen() == 1;
                                st.import_image_path(&ui, path);
                                if was_retake {
                                    // Retake finished: go back to Pages so user sees updated page.
                                    ui.set_active_screen(3);
                                    invoke_activity_void("stopCameraPreview");
                                } else if on_scan_screen {
                                    // Continuous scanning: stay on live camera and keep scanning!
                                    ui.set_capture_flash_seq(ui.get_capture_flash_seq() + 1);
                                } else {
                                    // Gallery import from Home/Editor: jump to Editor.
                                    ui.set_active_screen(2);
                                    invoke_activity_void("stopCameraPreview");
                                }
                            }
                            BridgeEvent::CameraPermissionResult(granted) => {
                                if granted {
                                    st.camera.on_permission_granted();
                                } else {
                                    st.camera.on_permission_denied();
                                }
                                ui.set_camera_status(st.camera.status_label().into());
                            }
                            BridgeEvent::SystemThemeChanged(is_dark) => {
                                st.system_is_dark = is_dark;
                                apply_theme_to_ui(&ui, &st.settings, is_dark);
                            }
                            BridgeEvent::SystemInsetsChanged(top_dp, bottom_dp) => {
                                ui.set_top_inset(top_dp);
                                ui.set_bottom_inset(bottom_dp);
                            }
                        }
                    }
                }

                // 2) Update live camera preview frame if on Scan screen
                if ui.get_active_screen() == 1 {
                    let frame_opt = LATEST_FRAME
                        .get()
                        .and_then(|m| m.lock().ok())
                        .and_then(|mut g| g.take());

                    if let Some(frame) = frame_opt {
                        let expected = (frame.width as usize) * (frame.height as usize) * 4;
                        if frame.rgba.len() == expected && frame.width > 0 && frame.height > 0 {
                            // Kick off document detection in background at ~5 Hz
                            let (auto_crop, now) = (ui.get_auto_crop(), Instant::now());
                            if auto_crop
                                && now.duration_since(last_detect_submit) >= Duration::from_millis(200)
                                && DETECT_BUSY
                                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                                    .is_ok()
                            {
                                last_detect_submit = now;
                                let rgba_clone = frame.rgba.clone();
                                let fw = frame.width;
                                let fh = frame.height;
                                ctrl_poll.borrow().worker.submit(move || {
                                    if let Some(img_buf) = RgbaImage::from_raw(fw, fh, rgba_clone) {
                                        let dyn_img = DynamicImage::ImageRgba8(img_buf);
                                        let small = downscale_if_needed(&dyn_img, 360);
                                        let det = detect_document(&small);
                                        let update = DetectionUpdate {
                                            tl: (det.quad.top_left.x, det.quad.top_left.y),
                                            tr: (det.quad.top_right.x, det.quad.top_right.y),
                                            br: (det.quad.bottom_right.x, det.quad.bottom_right.y),
                                            bl: (det.quad.bottom_left.x, det.quad.bottom_left.y),
                                            confidence: det.confidence,
                                            is_fallback: det.is_fallback,
                                        };
                                        if let Some(slot) = LATEST_DETECTION.get() {
                                            if let Ok(mut guard) = slot.lock() {
                                                *guard = Some(update);
                                            }
                                        }
                                    }
                                    DETECT_BUSY.store(false, Ordering::Release);
                                });
                            }

                            let mut buffer =
                                SharedPixelBuffer::<Rgba8Pixel>::new(frame.width, frame.height);
                            buffer.make_mut_bytes().copy_from_slice(&frame.rgba);
                            ui.set_camera_preview_image(Image::from_rgba8(buffer));
                            ui.set_camera_aspect(frame.width as f32 / frame.height as f32);
                            ui.set_has_camera_preview(true);
                            ui.set_camera_status("Live preview active".into());
                        }
                    }

                    // 3) Apply latest document boundary detection with EMA smoothing
                    if let Some(det) = LATEST_DETECTION
                        .get()
                        .and_then(|m| m.lock().ok())
                        .and_then(|mut g| g.take())
                    {
                        if !ui.get_auto_crop() || det.is_fallback || det.confidence < 0.15 {
                            ui.set_det_confidence(0.0);
                            smoothed = None;
                            stable_since = None;
                        } else {
                            let raw = [det.tl, det.tr, det.br, det.bl];
                            let alpha = 0.35f32;
                            let next = match smoothed {
                                Some(prev) => [
                                    (prev[0].0 + (raw[0].0 - prev[0].0) * alpha, prev[0].1 + (raw[0].1 - prev[0].1) * alpha),
                                    (prev[1].0 + (raw[1].0 - prev[1].0) * alpha, prev[1].1 + (raw[1].1 - prev[1].1) * alpha),
                                    (prev[2].0 + (raw[2].0 - prev[2].0) * alpha, prev[2].1 + (raw[2].1 - prev[2].1) * alpha),
                                    (prev[3].0 + (raw[3].0 - prev[3].0) * alpha, prev[3].1 + (raw[3].1 - prev[3].1) * alpha),
                                ],
                                None => raw,
                            };
                            smoothed = Some(next);
                            ui.set_tl_x(next[0].0);
                            ui.set_tl_y(next[0].1);
                            ui.set_tr_x(next[1].0);
                            ui.set_tr_y(next[1].1);
                            ui.set_br_x(next[2].0);
                            ui.set_br_y(next[2].1);
                            ui.set_bl_x(next[3].0);
                            ui.set_bl_y(next[3].1);
                            ui.set_det_confidence(det.confidence);

                            if ui.get_auto_capture() && det.confidence >= 0.72 {
                                let now = Instant::now();
                                let start = *stable_since.get_or_insert(now);
                                if now.duration_since(start) >= Duration::from_millis(1500)
                                    && now.duration_since(last_auto_capture) >= Duration::from_secs(3)
                                {
                                    last_auto_capture = now;
                                    stable_since = None;
                                    invoke_activity_void("capturePhoto");
                                }
                            } else {
                                stable_since = None;
                            }
                        }
                    }
                } else {
                    smoothed = None;
                    stable_since = None;
                }
            },
        );

        main_window.run().expect("Slint event loop failed");
    }

    fn with_activity_env<F>(f: F)
    where
        F: FnOnce(&mut JNIEnv, &JObject),
    {
        let Some(bridge) = JNI_BRIDGE.get() else {
            log::warn!("JNI bridge not initialized");
            return;
        };
        if bridge.vm_ptr == 0 || bridge.activity_ptr == 0 {
            log::warn!("JNI bridge pointers are null");
            return;
        }
        let vm = match unsafe { JavaVM::from_raw(bridge.vm_ptr as *mut jni::sys::JavaVM) } {
            Ok(vm) => vm,
            Err(err) => {
                log::error!("Failed to get JavaVM from raw pointer: {err}");
                return;
            }
        };
        let mut env = match vm.attach_current_thread() {
            Ok(env) => env,
            Err(err) => {
                log::error!("Failed to attach thread to JVM: {err}");
                return;
            }
        };
        let activity = std::mem::ManuallyDrop::new(unsafe {
            JObject::from_raw(bridge.activity_ptr as jni::sys::jobject)
        });
        f(&mut env, &activity);
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
    }

    fn invoke_activity_void(method: &str) {
        log::info!("OS bridge invoke: {method}");
        with_activity_env(|env, activity| {
            if let Err(err) = env.call_method(activity, method, "()V", &[]) {
                log::error!("JNI call {method}() failed: {err}");
            }
        });
    }

    fn invoke_activity_bool(method: &str, arg: bool) {
        log::info!("OS bridge invoke: {method}({arg})");
        with_activity_env(|env, activity| {
            let jval = JValue::from(arg);
            if let Err(err) = env.call_method(activity, method, "(Z)V", &[jval]) {
                log::error!("JNI call {method}(boolean) failed: {err}");
            }
        });
    }

    fn invoke_activity_string(method: &str, arg: &str) {
        log::info!("OS bridge invoke: {method}({arg})");
        with_activity_env(|env, activity| {
            let jarg = match env.new_string(arg) {
                Ok(s) => s,
                Err(err) => {
                    log::error!("Failed to create JString for {method}: {err}");
                    return;
                }
            };
            let jval = JValue::from(&jarg);
            if let Err(err) = env.call_method(activity, method, "(Ljava/lang/String;)V", &[jval]) {
                log::error!("JNI call {method}(String) failed: {err}");
            }
        });
    }

    fn push_event(ev: BridgeEvent) {
        if let Some(queue) = PENDING_EVENTS.get() {
            if let Ok(mut guard) = queue.lock() {
                guard.push(ev);
            }
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_asappdf_scanner_MainActivity_nativeOnImageImported(
        mut env: JNIEnv,
        _class: JClass,
        path: JString,
    ) {
        if let Ok(rust_path) = env.get_string(&path) {
            push_event(BridgeEvent::ImageImported(PathBuf::from(String::from(rust_path))));
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_asappdf_scanner_MainActivity_nativeOnCameraPermission(
        _env: JNIEnv,
        _class: JClass,
        granted: jni::sys::jboolean,
    ) {
        push_event(BridgeEvent::CameraPermissionResult(granted != 0));
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_asappdf_scanner_MainActivity_nativeOnSystemThemeChanged(
        _env: JNIEnv,
        _class: JClass,
        is_dark: jni::sys::jboolean,
    ) {
        let dark = is_dark != 0;
        INITIAL_SYSTEM_DARK.store(dark, Ordering::Relaxed);
        push_event(BridgeEvent::SystemThemeChanged(dark));
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_asappdf_scanner_MainActivity_nativeOnSystemInsets(
        _env: JNIEnv,
        _class: JClass,
        top_dp: jni::sys::jfloat,
        bottom_dp: jni::sys::jfloat,
    ) {
        let slot = INITIAL_INSETS.get_or_init(|| Mutex::new((0.0, 0.0)));
        if let Ok(mut guard) = slot.lock() {
            *guard = (top_dp, bottom_dp);
        }
        push_event(BridgeEvent::SystemInsetsChanged(top_dp, bottom_dp));
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_asappdf_scanner_MainActivity_nativeOnCameraFrame(
        env: JNIEnv,
        _class: JClass,
        rgba: JByteArray,
        width: jni::sys::jint,
        height: jni::sys::jint,
    ) {
        if width <= 0 || height <= 0 {
            return;
        }
        let expected = (width as usize) * (height as usize) * 4;
        let len = match env.get_array_length(&rgba) {
            Ok(l) => l as usize,
            Err(_) => return,
        };
        if len < expected {
            return;
        }
        let mut bytes = vec![0u8; expected];
        let i8_slice =
            unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr() as *mut i8, expected) };
        if env.get_byte_array_region(&rgba, 0, i8_slice).is_err() {
            return;
        }
        if let Some(slot) = LATEST_FRAME.get() {
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(CameraFrame {
                    rgba: bytes,
                    width: width as u32,
                    height: height as u32,
                });
            }
        }
    }
}
