# Kadr

Cross-platform desktop non-linear video editor written in Rust (`egui`/`eframe` + `wgpu` + `ffmpeg-next` + `cpal`).

> [!NOTE]
> Currently at **v0.9.0** (Phase 0–1 MVP + low-spec performance, proxy, and hardware-decode milestones). See the [Roadmap](#roadmap) below for upcoming editing, audio, AI, keyframe, and release milestones.

## Features (v0.9.0)

- **Multi-track timeline:** Unlimited video (`V1`, `V2`, …) and audio (`A1`, `A2`, …) tracks with Mute, Solo, Lock, zoom (`Ctrl+Wheel`), snapping, markers, thumbnail strips, stereo audio waveforms, and a live stereo VU meter.
- **Linked A/V editing:** Importing video with audio links the clips with a shared `LinkId`; moving, trimming, splitting (`S` / `Ctrl+K`), and deleting operate on the pair together (hold `Alt` to edit independently, or unlink in the Inspector).
- **Transitions:** Drag-and-drop Cross Dissolve onto clip junctions with handle validation and linear-light GPU blending.
- **GPU compositor (`wgpu`):** Uploads decoded `YUV420p` / `NV12` / `RGBA8` frames directly to GPU, converts BT.601/BT.709 (limited/full range) in WGSL shaders, applies transforms, rotation metadata (`DisplayMatrix`), opacity, and color adjustments in `Linear16Float` or `Compact8Unorm`, and encodes via compute RGB→YUV420p readback (`YuvReadback::try_new`) with automatic CPU fallback when compute storage buffers are unavailable.
- **Playback, scrubbing & hardware decode:** Exact rational time (`705_600_000` ticks/s), demuxer `PtsIndex` for CFR & VFR, backward GOP-buffered scrubbing, hardware video decoding (`D3D11VA`, `DXVA2`, `VAAPI`, `CUDA`, `VideoToolbox`) with automatic CPU fallback, audio-clock A/V sync (`cpal`, with automatic `NullSink` fallback when no audio device is present), and J/K/L shuttle controls.
- **Low-spec performance & proxies:** Configurable `MemoryBudgetPreset` (`Low`, `Balanced`, `High`) tuning frame cache, worker, and buffer limits, plus background proxy generation (`720p` / `1080p`) for responsive scrubbing on constrained hardware.
- **Export:** MP4 (H.264 + AAC) with presets (1080p30, 1080p60, 4K30, Vertical 9:16, Custom), selectable encoder chain (`libx264`, NVENC, VAAPI, QSV, VideoToolbox, `libopenh264`), progress, ETA, and cancellation.
- **Project format & localization:** Human-readable versioned RON (`.kadr`) storing relative asset paths, periodic 60s + exit autosaves, and EN/RU UI localization.

## Prerequisites

### Ubuntu / Debian
```bash
sudo apt-get install -y \
  pkg-config clang libclang-dev ffmpeg \
  libavcodec-dev libavformat-dev libavutil-dev \
  libswscale-dev libswresample-dev libavfilter-dev libavdevice-dev \
  libasound2-dev libxkbcommon-dev libwayland-dev libx11-dev \
  libxcursor-dev libxrandr-dev libxi-dev libgtk-3-dev
```

### macOS
```bash
brew install ffmpeg pkg-config
```

### Windows
Install LLVM (`libclang`) and download a shared FFmpeg 9.1 build (e.g. BtbN [`ffmpeg-n9.1-latest-win64-lgpl-shared-9.1.zip`](https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-n9.1-latest-win64-lgpl-shared-9.1.zip)), then set `FFMPEG_DIR` and add `%FFMPEG_DIR%\bin` to `PATH`. Prebuilt Windows `.exe` bundles (`kadr-windows-x64.zip` with `kadr.exe`, FFmpeg DLLs, and bundled Telegram TinyASR models in `models/tinyasr/`) are also available on [GitHub Releases](https://github.com/DySh-1789/reimagined-dollop/releases).

## Build, Run & Test

```bash
# Run the editor GUI
cargo run -p kadr-app --release

# Open an existing project
cargo run -p kadr-app --release -- --open path/to/project.kadr

# Generate deterministic FFmpeg test fixtures (required for media/playback/export tests)
cargo xtask fixtures

# Lint & test workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Core crates (`kadr-core`, `kadr-render`, `kadr-audio`) have zero FFmpeg dependency and can be tested standalone:
```bash
cargo test -p kadr-core -p kadr-render -p kadr-audio
```

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Space` | Play / Pause |
| `J` / `K` / `L` | Shuttle reverse / Pause / Forward (1x, 2x, 4x) |
| `←` / `→` | Step 1 frame backward / forward |
| `S` or `Ctrl+K` | Split clip at playhead |
| `Delete` / `Backspace` | Remove selected clip or transition |
| `Alt + Drag` | Move or trim unlinked |
| `Ctrl + Wheel` | Zoom timeline |
| `Ctrl+Z` / `Ctrl+Shift+Z` | Undo / Redo |
| `Ctrl+I` | Import media |
| `Ctrl+S` / `Ctrl+O` | Save / Open project |
| `Ctrl+E` | Export MP4 |

## Workspace Architecture

| Crate | Responsibility |
|---|---|
| `kadr-core` | Time/Rational math, `Project`, `Timeline`, `Marker`, `Command`/`History`, `MemoryBudgetPreset` (`Low`/`Balanced`/`High`), RON I/O (no FFmpeg, no GPU; zero panicking `.unwrap()`/`.expect()` in `src/`) |
| `kadr-audio` | Allocation-free real-time stereo mixer, `CpalSink` / `NullSink`, waveform peak cache |
| `kadr-render` | `wgpu` (via `egui-wgpu`) compositor (`Linear16Float`/`Compact8Unorm`), WGSL shaders, 256-byte aligned staging readback with safe `YuvReadback::try_new` + CPU fallback (zero panicking `.unwrap()`/`.expect()` in `src/`) |
| `kadr-media` | `ffmpeg-next` probe, `PtsIndex`, `FrameCache`, `GopBuffer` decoder, `HwDecodeBackend` (`D3D11VA`/`DXVA2`/`VAAPI`/`CUDA`/`VideoToolbox`), background proxy generator (`720p`/`1080p`), `Mp4Encoder`, thumbnails (zero panicking `.unwrap()`/`.expect()` in production `src/`) |
| `kadr-playback` | `PlaybackEngine`, audio clock A/V sync, audio feeder thread, decoder prefetch, dynamic `MemoryBudget` application |
| `kadr-export` | Offline GPU render + readback + audio mix + MP4 export pipeline |
| `kadr-app` | Modular `eframe` desktop GUI (`panels/` — `timeline/`, `preview`, `inspector`, `media_pool`, `vu_meter`; `dialogs/` — `export`, `ai`, `tinyasr_engine`; `media_workers`, `i18n`, `shortcuts`, `workspace`) |
| `xtask` | Deterministic test fixture generator (`cargo xtask fixtures`) |

## Roadmap

- **Phase 0–1 (Done):** Workspace skeleton, CI, core model, GPU compositor, FFmpeg decode/encode, playback, MVP desktop UI.
- **v0.3.0 Reliability & Low-Spec (Done):** Modular `kadr-app` panel/timeline architecture, zero panicking `.unwrap()`/`.expect()` in `kadr-core`/`kadr-render`/`kadr-media` production code, `MemoryBudgetPreset` (`Low`/`Balanced`/`High`), background proxy generation (`720p`/`1080p`), hardware video decoding (`D3D11VA`/`DXVA2`/`VAAPI`/`CUDA`/`VideoToolbox` + CPU fallback), markers, VU meter, EN/RU localization.
- **Phase 2 (In Progress):** Ripple/roll/slip/slide edits, magnetic timeline, wipe/slide/zoom transitions, speed ramps.
- **Phase 3:** Track/master mixer UI, audio fades, volume keyframes, EBU R128 loudness normalization.
- **Phase 4:** AI tools (built-in Telegram `tinyasr` offline auto-captions with SRT/VTT/burn-in and bundled EN/RU/UK + TinyLID models; `ort` background removal with temporal mask smoothing).
- **Phase 5:** Bezier keyframes, rich text/titles (`cosmic-text`/`glyphon`), blend modes, chroma key, masks, PiP, LUTs, HDR→SDR tone mapping.
- **Phase 6:** Premiere preset bindings, crash recovery, installers (`cargo-dist`), benchmarks.
- **Future:** Standalone **Kadr Photo** app reusing `kadr-render`, and Web/WASM backend via WebCodecs.

## License

Licensed under the [BSD-3-Clause License](LICENSE). Bundled Telegram TinyASR code and models are licensed under [Apache-2.0](vendor/tinyasr/LICENSE). Note that distributing binaries linked against a GPL FFmpeg build (`libx264`) carries GPL obligations; for BSD-3 binary distribution, link an LGPL FFmpeg build and encode H.264 via hardware encoders (`h264_nvenc`, `h264_vaapi`, `h264_qsv`, `h264_videotoolbox`, `h264_mf`) or `libopenh264`.
