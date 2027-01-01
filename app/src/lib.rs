//! ASAP-PDF Android native entry point (`android_main`) and thin JNI bridge.

pub mod camera;
pub mod ui;

slint::include_modules!();

#[cfg(target_os = "android")]
mod android_entry {
    use super::ui::{apply_theme_to_ui, bind_ui_callbacks, AppController};
    use super::MainWindow;
    use jni::objects::{JClass, JObject, JString, JValue};
    use jni::{JNIEnv, JavaVM};
    use slint::android::AndroidApp;
    use slint::ComponentHandle;
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};

    struct JniBridge {
        vm_ptr: usize,
        activity_ptr: usize,
    }

    static JNI_BRIDGE: OnceLock<JniBridge> = OnceLock::new();
    static PENDING_EVENTS: OnceLock<Mutex<Vec<BridgeEvent>>> = OnceLock::new();
    static UI_WEAK: OnceLock<Mutex<Option<slint::Weak<MainWindow>>>> = OnceLock::new();
    static INITIAL_SYSTEM_DARK: AtomicBool = AtomicBool::new(false);

    enum BridgeEvent {
        ImageImported(PathBuf),
        CameraPermissionResult(bool),
        SystemThemeChanged(bool),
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

        let _ = UI_WEAK.set(Mutex::new(Some(main_window.as_weak())));
        let _ = PENDING_EVENTS.set(Mutex::new(Vec::new()));

        bind_ui_callbacks(
            &main_window,
            Rc::clone(&controller),
            || invoke_activity_void("requestCameraPermission"),
            || invoke_activity_void("capturePhoto"),
            || invoke_activity_void("openGalleryPicker"),
            |path| invoke_activity_string("openPdf", path),
            |path| invoke_activity_string("sharePdf", path),
        );

        // Poll any JNI events posted from MainActivity on the UI thread.
        let timer = slint::Timer::default();
        let ctrl_poll = Rc::clone(&controller);
        let weak_poll = main_window.as_weak();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(120),
            move || {
                let events: Vec<BridgeEvent> = PENDING_EVENTS
                    .get()
                    .and_then(|m| m.lock().ok())
                    .map(|mut v| std::mem::take(&mut *v))
                    .unwrap_or_default();

                if events.is_empty() {
                    return;
                }
                let Some(ui) = weak_poll.upgrade() else {
                    return;
                };
                let mut st = ctrl_poll.borrow_mut();
                for event in events {
                    match event {
                        BridgeEvent::ImageImported(path) => {
                            st.import_image_path(&ui, path);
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
                    }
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
        let activity =
            std::mem::ManuallyDrop::new(unsafe { JObject::from_raw(bridge.activity_ptr as jni::sys::jobject) });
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
}
