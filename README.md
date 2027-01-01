# ASAP-PDF

**ASAP-PDF** is an offline-first, Rust-first native Android document scanner inspired by Material You / Material Design 3.

- **Platform:** Android 10+ (`minSdk 29`, `targetSdk 35`, `arm64-v8a`)
- **Primary Target:** Google Pixel 8
- **Language:** Rust (Edition 2024) + thin Kotlin/JNI Android OS bridge
- **UI Framework:** Slint (Material Design 3 semantic colour roles)
- **Privacy:** 100% offline — **no `INTERNET` permission**, no cloud, no telemetry, no subscription.

## Architecture

```
ASAP-PDF/
├── Cargo.toml                  # Rust workspace (edition 2024)
├── crates/asap-core/           # Pure-Rust core engine (host-testable + Android ARM64)
│   └── src/
│       ├── error.rs            # Typed error handling (AsapError)
│       ├── theme.rs            # Material You 3 tonal palette engine + 9 presets + HEX validation
│       ├── settings.rs         # Persistent JSON configuration (serde/serde_json)
│       ├── storage.rs          # Local originals, thumbnails, temp cleanup, saved PDFs
│       ├── image_processing.rs # Quality presets (Low/Medium/High), resizing, JPEG encode
│       ├── document_detection.rs # Sobel/Canny edges, quad corner detection & fallback
│       ├── crop.rs             # Perspective homography warp, clamping, Undo/Redo history
│       ├── straighten.rs       # 90° & fine rotation, auto-deskew angle estimation
│       ├── filters.rs          # Original, Auto Color, Grayscale, B&W, Whiteboard + adjustments
│       ├── page_manager.rs     # Original/A3/A4/A5/Letter/Legal/Custom, 100+ page Document model
│       ├── pdf_engine.rs       # Multi-page PDF export (lopdf, DCTDecode JPEG, metadata)
│       └── worker.rs           # Lightweight background worker thread
├── app/                        # Android cdylib crate + Slint Material You UI
│   ├── ui/
│   │   ├── theme.slint         # Centralized semantic colour roles global
│   │   ├── components.slint    # Reusable M3 cards, buttons, chips, switches, nav bar
│   │   └── app.slint           # Home, Camera, Editor, Page Manager, Export, Settings screens
│   └── src/
│       ├── camera.rs           # Camera2 NDK lifecycle controller state machine
│       ├── ui.rs               # Slint UI controller binding core engine <-> UI
│       └── lib.rs              # android_main entry point & JNI bridge
├── android/                    # Minimal Gradle wrapper project for APK packaging
└── docs/superpowers/specs/     # Architecture & design specification
```

## Key Features

- **Document Detection & Cropping:** Pure-Rust adaptive Canny edge detection and 4-corner quadrilateral estimation with safe full-frame fallback, bilinear projective homography perspective correction, bounds clamping, and Undo/Redo history.
- **Straightening & Rotation:** 90° step rotation, fine rotation with canvas expansion (prevents clipping), and projection-variance auto-deskew.
- **5 Non-Destructive Filters:** Original Color, Auto Color, Grayscale, Black & White (adaptive local thresholding), and Whiteboard, with Brightness, Contrast, Sharpness, and Threshold adjustments.
- **Quality Presets:** Low (1240px / Q60), Medium (1754px / Q78), High (2480px / Q92) — never upscales smaller images and preserves originals untouched for reprocessing.
- **Page Configuration & Multi-Page Management:** Original, A3, A4, A5, Letter, Legal, Custom dimensions; Portrait, Landscape, Auto orientation; Fit/Fill/Preserve scaling; supports 100+ pages with reorder, duplicate, delete, multi-select, and apply-layout-to-all.
- **Pure-Rust PDF Engine:** `lopdf` generator embedding JPEG XObjects (`DCTDecode`) with exact physical PDF dimensions (`MediaBox` in pt), metadata, clipping, zero blank pages, background export, and file-size reporting.
- **Material You Theme Engine:** Light, Dark, and System Default modes; 9 preset accent colours + custom HEX input with live preview and reset to default Blue (`#2563EB`); WCAG contrast-aware foreground colours; persisted locally as JSON.

## Building & Testing

### Prerequisites
- Rust toolchain (Edition 2024) with Android ARM64 target:
  ```bash
  rustup target add aarch64-linux-android
  cargo install cargo-ndk --locked
  ```
- Android SDK (API 35) + Android NDK `27.2.12479018`
- OpenJDK 17+ & Gradle 8.8+

### Run Core Automated Tests (Host)
```bash
cargo test -p asap-core
```

### Build Native ARM64 Shared Library
```bash
cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs build -p asap-pdf-app --release
```

### Build Debug & Release APKs
```bash
cd android
gradle assembleDebug assembleRelease
```

APKs are written to:
- `android/app/build/outputs/apk/debug/app-debug.apk`
- `android/app/build/outputs/apk/release/app-release.apk`

## License
MIT License — see [LICENSE](LICENSE).
