# ASAP-PDF Architecture & Design

**App Name:** ASAP-PDF (codename: RustScan PDF)  
**Platform:** Android 10+ (`minSdk 29`, `targetSdk 35`, `arm64-v8a`, Pixel 8 primary target)  
**Language:** Rust (Edition 2024) with thin Kotlin/JNI Android OS bridge  
**UI Framework:** Slint (Material Design 3 / Material You)  
**Offline-First:** Zero internet permissions, zero cloud dependencies, zero subscriptions.

## Architectural Approaches Considered

1. **Pure-Rust Image Processing (`image` + `imageproc` + `ndarray`) — Selected**
   - Implements edge detection (Sobel/Canny), contour/quadrilateral detection, perspective homography warp, auto-deskew, 5 document filters, brightness/contrast/sharpness/threshold adjustments, and JPEG quality presets entirely in pure Rust.
   - Fast Android ARM64 cross-compilation, smaller APK footprint, zero C++ ABI issues, and full unit-testability on host x86_64.
2. **OpenCV Rust Bindings (`opencv` crate) — Rejected**
   - Requires bundling or cross-compiling the native OpenCV C++ Android SDK, adding tens of MB to the APK and brittle NDK build coupling.

## Project Structure (Cargo Workspace)

```
ASAP-PDF/
├── Cargo.toml                  # Workspace manifest (edition 2024)
├── crates/
│   └── asap-core/              # Pure-Rust core engine (host-testable + Android ARM64)
│       ├── Cargo.toml
│       └── src/
│           ├── lib.rs
│           ├── error.rs        # Typed error enum (AsapError)
│           ├── theme.rs        # Material You 3 tonal palette engine + 9 presets + HEX validation
│           ├── settings.rs     # Persistent JSON configuration (serde/serde_json)
│           ├── storage.rs      # Local file/page/temp/PDF management & cleanup
│           ├── image_processing.rs # Quality presets (Low/Medium/High), resize, JPEG encode
│           ├── document_detection.rs # Sobel/Canny edges, quad corner detection, fallback
│           ├── crop.rs         # Perspective homography warp, bounds clamping, Undo/Redo stack
│           ├── straighten.rs   # Auto-deskew angle estimation, rotation (90° & fine degrees)
│           ├── filters.rs      # Original, AutoColor, Grayscale, BlackAndWhite, Whiteboard + adjustments
│           ├── page_manager.rs # Paper sizes (Original/A3/A4/A5/Letter/Legal/Custom), orientation, scaling, 100+ page doc model, thumbnails
│           ├── pdf_engine.rs   # Multi-page PDF generation (printpdf/lopdf), metadata, compression, file size
│           └── worker.rs       # Background worker thread pool for non-blocking processing & PDF export
├── app/                        # Android cdylib crate + Slint Material You UI
│   ├── Cargo.toml
│   ├── build.rs                # slint-build compilation
│   ├── ui/
│   │   ├── theme.slint         # Centralized semantic Material 3 colour roles global
│   │   ├── components.slint    # Rounded cards, buttons, FAB, nav bar, sliders, switches, dialogs
│   │   └── app.slint           # Home, Camera, Editor, Page Manager, Export, Settings screens
│   └── src/
│       ├── lib.rs              # android_main entry point + JNI bridges
│       ├── camera.rs           # Android Camera2 NDK abstraction + lifecycle state machine
│       └── ui.rs               # Slint UI controller binding core engine <-> Slint properties/callbacks
└── android/                    # Minimal Gradle wrapper project for APK packaging & OS intents
    ├── settings.gradle.kts
    ├── build.gradle.kts
    ├── gradle.properties
    └── app/
        ├── build.gradle.kts
        └── src/main/
            ├── AndroidManifest.xml
            ├── res/xml/file_paths.xml
            ├── res/values/strings.xml
            ├── res/values/styles.xml
            └── java/com/asappdf/scanner/MainActivity.kt # Thin OS bridge: permissions, gallery picker, FileProvider share/open, dark mode
```

## Key Design Decisions (Selected by Agent)

1. **Workspace Separation (`asap-core` vs `app`)**: Keeping all scanner, detection, filter, crop, page, theme, settings, storage, and PDF logic in `asap-core` allows thorough `cargo test` execution on the host Linux x86_64 VM without Android UI dependencies, while compiling cleanly into `libasap_pdf_app.so` for `aarch64-linux-android`.
2. **Thin Kotlin OS Bridge (`MainActivity.kt`)**: Only handles Android APIs with no NDK equivalent: runtime `CAMERA` permission request, gallery image picker (`ACTION_GET_CONTENT` / Photo Picker), `FileProvider` PDF share/open intents, and system night-mode reporting. All business logic remains in Rust.
3. **Material You Centralized Theme Engine**: `asap-core/src/theme.rs` generates full light and dark Material 3 tonal palettes (`primary`, `on_primary`, `primary_container`, `on_primary_container`, `secondary`, `background`, `on_background`, `surface`, `on_surface`, `surface_variant`, `outline`, `error`) from any valid accent HEX color with WCAG contrast-aware foreground selection. Default accent: `#2563EB`. Default mode: `System`.
4. **Non-destructive Editing**: Original captured images are stored untouched on disk under `originals/<page_id>.jpg`. All edits (crop quad, rotation, filter, adjustments, quality preset, paper size, orientation, scaling) are stored as page metadata so users can switch filters, change quality, undo/redo crop, or re-export without degrading source pixels.
5. **Memory Efficiency for 100+ Pages**: Thumbnails are downscaled (max 240px) and cached lazily. Full-resolution images are only decoded when processing a single page or streaming pages into PDF export.
