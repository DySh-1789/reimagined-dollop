mod caption_burnin;

use crossbeam_channel::{Receiver, Sender, unbounded};
use kadr_audio::{ClipDspState, render_timeline_audio_block_streaming_with_dsp};
use kadr_core::{
    ActiveVideoSource, BlendMode, CaptionAppearance, CaptionCue, CaptionStyle, ClipEffectsParams,
    ClipId, MediaId, Project, Rational, SequenceSettings, TICKS_PER_SECOND, Time, TransitionKind,
    VideoFrame, caption_active_word_index, caption_pop_scale, is_opaque_fullscreen_geometry,
};
use kadr_media::{
    ExportCodecConfig, MediaError, Mp4Encoder, PtsIndex, StreamingAudioDecoder, VideoDecoder,
    load_image_frame_capped,
};
use kadr_render::{
    Compositor, CompositorPrecision, GpuContext, LayerClipInput, RenderError, RenderLayer,
    RgbaReadback, Yuv420pPlanes, YuvReadback, rgba8_to_yuv420p_bt709,
};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use thiserror::Error;

const PROGRESS_THROTTLE_MS: u64 = 180;
const MAX_EXPORT_HW_DECODERS: usize = 4;
const WAV_STREAM_BLOCK_FRAMES: usize = 16384;
const EVICT_INTERVAL_FRAMES: u64 = 10;
static SILENCE_PCM_BYTES: [u8; WAV_STREAM_BLOCK_FRAMES * 4] = [0; WAV_STREAM_BLOCK_FRAMES * 4];

static EXPORT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII guard ensuring any in-flight GPU readback staging buffers are discarded even on early `?` exits.
struct YuvReadbackGuard<'a> {
    gpu: &'a GpuContext,
    inner: Option<YuvReadback>,
}

impl<'a> YuvReadbackGuard<'a> {
    fn new(gpu: &'a GpuContext, inner: Option<YuvReadback>) -> Self {
        Self { gpu, inner }
    }

    fn as_mut(&mut self) -> Option<&mut YuvReadback> {
        self.inner.as_mut()
    }

    fn is_none(&self) -> bool {
        self.inner.is_none()
    }
}

impl Drop for YuvReadbackGuard<'_> {
    fn drop(&mut self) {
        if let Some(rb) = self.inner.as_mut()
            && rb.pending_len() > 0
        {
            rb.discard_pending(self.gpu);
        }
    }
}

struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn temp_export_path(output: &std::path::Path) -> PathBuf {
    let seq = EXPORT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stem = output
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("export");
    let ext = output.extension().and_then(|e| e.to_str()).unwrap_or("mp4");
    let file_name = format!(".{stem}.{pid}.{seq}.part.{ext}");
    match output.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(file_name),
        _ => PathBuf::from(file_name),
    }
}

fn rename_with_retry(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..5 {
        match std::fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 4 => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(25 * (attempt as u64 + 1)));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

fn stage_temp_file_synced(
    dst: &std::path::Path,
    content: &[u8],
) -> std::io::Result<(PathBuf, TempFileGuard)> {
    let tmp = temp_export_path(dst);
    let guard = TempFileGuard::new(tmp.clone());
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(content)?;
        file.sync_all()?;
    }
    Ok((tmp, guard))
}

#[cfg(test)]
fn write_file_atomic(dst: &std::path::Path, content: &[u8]) -> std::io::Result<()> {
    let (tmp, mut guard) = stage_temp_file_synced(dst, content)?;
    rename_with_retry(&tmp, dst)?;
    guard.disarm();
    Ok(())
}

#[derive(Debug, Error)]
pub enum ExportError {
    #[error("media error: {0}")]
    Media(#[from] MediaError),
    #[error("render error: {0}")]
    Render(#[from] RenderError),
    #[error("export cancelled by user")]
    Cancelled,
    #[error("export worker thread panicked")]
    ThreadPanicked,
    #[error("missing media file '{name}' at {path}")]
    MissingMedia { name: String, path: String },
    #[error("invalid export settings: {0}")]
    InvalidSettings(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ExportPreset {
    Custom,
    YouTube1080p60,
    YouTube4K,
    VerticalShorts1080x1920,
    Square1080,
    Web720p,
    AudioOnlyWav,
}

impl ExportPreset {
    pub const ALL: &[ExportPreset] = &[
        Self::Custom,
        Self::YouTube1080p60,
        Self::YouTube4K,
        Self::VerticalShorts1080x1920,
        Self::Square1080,
        Self::Web720p,
        Self::AudioOnlyWav,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Custom => "Custom",
            Self::YouTube1080p60 => "YouTube 1080p 60fps (1920x1080)",
            Self::YouTube4K => "YouTube 4K UHD 30fps (3840x2160)",
            Self::VerticalShorts1080x1920 => "Vertical Shorts 9:16 (1080x1920)",
            Self::Square1080 => "Square 1:1 (1080x1080)",
            Self::Web720p => "Web 720p 30fps (1280x720)",
            Self::AudioOnlyWav => "Audio Only (16-bit Stereo WAV)",
        }
    }

    pub fn label(self) -> &'static str {
        self.name()
    }

    pub fn spec(self) -> Option<(u32, u32, Rational)> {
        match self {
            Self::Custom | Self::AudioOnlyWav => None,
            Self::YouTube1080p60 => Some((1920, 1080, Rational::fps(60, 1))),
            Self::YouTube4K => Some((3840, 2160, Rational::fps(30, 1))),
            Self::VerticalShorts1080x1920 => Some((1080, 1920, Rational::fps(30, 1))),
            Self::Square1080 => Some((1080, 1080, Rational::fps(30, 1))),
            Self::Web720p => Some((1280, 720, Rational::fps(30, 1))),
        }
    }

    pub fn apply(&self, settings: &mut ExportSettings) {
        settings.preset = *self;
        match self {
            Self::Custom => {
                settings.audio_only_wav = false;
            }
            Self::YouTube1080p60 => {
                settings.width = 1920;
                settings.height = 1080;
                settings.fps = Rational::fps(60, 1);
                settings.crf = 18;
                settings.audio_only_wav = false;
            }
            Self::YouTube4K => {
                settings.width = 3840;
                settings.height = 2160;
                settings.fps = Rational::fps(30, 1);
                settings.crf = 18;
                settings.audio_only_wav = false;
            }
            Self::VerticalShorts1080x1920 => {
                settings.width = 1080;
                settings.height = 1920;
                settings.fps = Rational::fps(30, 1);
                settings.crf = 19;
                settings.audio_only_wav = false;
            }
            Self::Square1080 => {
                settings.width = 1080;
                settings.height = 1080;
                settings.fps = Rational::fps(30, 1);
                settings.crf = 19;
                settings.audio_only_wav = false;
            }
            Self::Web720p => {
                settings.width = 1280;
                settings.height = 720;
                settings.fps = Rational::fps(30, 1);
                settings.crf = 23;
                settings.audio_only_wav = false;
            }
            Self::AudioOnlyWav => {
                settings.audio_only_wav = true;
            }
        }
    }

    pub fn matching(width: u32, height: u32, fps: Rational) -> Self {
        if fps.den <= 0 {
            return Self::Custom;
        }
        for &preset in Self::ALL {
            if let Some((pw, ph, pfps)) = preset.spec()
                && pw == width
                && ph == height
                && pfps.den > 0
                && (fps.num as i128) * (pfps.den as i128) == (pfps.num as i128) * (fps.den as i128)
            {
                return preset;
            }
        }
        Self::Custom
    }
}

#[derive(Clone, Debug)]
pub struct ExportSettings {
    pub output_path: PathBuf,
    pub preset: ExportPreset,
    pub width: u32,
    pub height: u32,
    pub fps: Rational,
    pub sample_rate: u32,
    pub crf: u8,
    pub bitrate_kbps: Option<u32>,
    pub video_preset: String,
    pub encoder_preference: Vec<String>,
    pub compact_vram: bool,
    /// Use platform hardware video decoding (D3D11VA/VAAPI/CUDA/VideoToolbox with CPU fallback)
    /// when decoding source clips during export.
    pub hw_decode: bool,
    /// Force the `RgbaReadback` + CPU `rgba8_to_yuv420p_bt709` path instead of GPU `YuvReadback`.
    /// Normally `false` (automatic fallback only when adapter lacks compute storage limits).
    pub force_cpu_yuv_readback: bool,
    /// When `true` and the timeline has captions, write an adjacent `<output>.srt` sidecar file.
    pub export_srt_sidecar: bool,
    /// When `true` and the timeline has captions, write an adjacent `<output>.ass` sidecar file.
    pub export_ass_sidecar: bool,
    /// When `true` and the timeline has visible captions, composite the active `CaptionStyle`
    /// directly onto exported video frames before encoding.
    pub burn_in_captions: bool,
    /// When `true`, export 16-bit stereo PCM WAV directly without video rendering/encoding.
    pub audio_only_wav: bool,
}

impl Default for ExportSettings {
    fn default() -> Self {
        let def = ExportCodecConfig::default();
        Self {
            output_path: PathBuf::new(),
            preset: ExportPreset::Custom,
            width: 1920,
            height: 1080,
            fps: Rational::fps(30, 1),
            sample_rate: 48_000,
            crf: def.crf,
            bitrate_kbps: def.bitrate_kbps,
            video_preset: def.preset,
            encoder_preference: def.encoder_preference,
            compact_vram: false,
            hw_decode: true,
            force_cpu_yuv_readback: false,
            export_srt_sidecar: false,
            export_ass_sidecar: false,
            burn_in_captions: false,
            audio_only_wav: false,
        }
    }
}

impl ExportSettings {
    pub fn from_project(project: &Project, output_path: PathBuf) -> Self {
        let def = ExportCodecConfig::default();
        let preset = ExportPreset::matching(
            project.settings.width,
            project.settings.height,
            project.settings.fps,
        );
        Self {
            output_path,
            preset,
            width: project.settings.width,
            height: project.settings.height,
            fps: project.settings.fps,
            sample_rate: project.settings.sample_rate,
            crf: def.crf,
            bitrate_kbps: def.bitrate_kbps,
            video_preset: def.preset,
            encoder_preference: def.encoder_preference,
            compact_vram: false,
            hw_decode: true,
            force_cpu_yuv_readback: false,
            export_srt_sidecar: false,
            export_ass_sidecar: false,
            burn_in_captions: false,
            audio_only_wav: false,
        }
    }

    pub fn apply_preset(&mut self, preset: ExportPreset) {
        preset.apply(self);
    }

    pub fn validate(&self) -> Result<(), ExportError> {
        if self.output_path.as_os_str().is_empty() {
            return Err(ExportError::InvalidSettings(
                "output path cannot be empty".into(),
            ));
        }
        if self.output_path.is_dir() {
            return Err(ExportError::InvalidSettings(format!(
                "output path '{}' is a directory",
                self.output_path.display()
            )));
        }
        if self.sample_rate == 0 || self.sample_rate > 384_000 {
            return Err(ExportError::InvalidSettings(format!(
                "sample_rate {} must be in 1..=384000",
                self.sample_rate
            )));
        }
        if self.audio_only_wav {
            return Ok(());
        }
        if self.width < 2 || !self.width.is_multiple_of(2) {
            return Err(ExportError::InvalidSettings(format!(
                "width {} must be an even integer >= 2",
                self.width
            )));
        }
        if self.height < 2 || !self.height.is_multiple_of(2) {
            return Err(ExportError::InvalidSettings(format!(
                "height {} must be an even integer >= 2",
                self.height
            )));
        }
        if self.fps.num <= 0 || self.fps.den <= 0 || self.fps.as_f64() < 1.0 {
            return Err(ExportError::InvalidSettings(format!(
                "fps {}/{} must be at least 1.0",
                self.fps.num, self.fps.den
            )));
        }
        let is_h264_or_hevc = self.encoder_preference.is_empty()
            || self.encoder_preference.iter().any(|e| {
                let l = e.to_ascii_lowercase();
                l.contains("264") || l.contains("265") || l.contains("hevc")
            });
        if is_h264_or_hevc && self.crf > 51 {
            return Err(ExportError::InvalidSettings(format!(
                "crf {} must be in 0..=51 for H.264/HEVC",
                self.crf
            )));
        }
        if let Some(kbps) = self.bitrate_kbps
            && kbps == 0
        {
            return Err(ExportError::InvalidSettings(
                "bitrate_kbps must be > 0 when specified".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ExportProgress {
    pub current_frame: u64,
    pub total_frames: u64,
    pub fraction: f32,
    pub eta_secs: f64,
    pub encoder_name: Option<String>,
    pub done: bool,
    pub error: Option<String>,
}

pub struct ExportHandle {
    pub progress_rx: Receiver<ExportProgress>,
    pub cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<Result<(), ExportError>>>,
    spawn_error: Option<String>,
}

impl ExportHandle {
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn join_ref(&mut self) -> Result<(), ExportError> {
        if let Some(msg) = self.spawn_error.take() {
            return Err(ExportError::Io(std::io::Error::other(msg)));
        }
        match self.join.take() {
            Some(j) => j.join().unwrap_or(Err(ExportError::ThreadPanicked)),
            None => Ok(()),
        }
    }

    pub fn join(mut self) -> Result<(), ExportError> {
        self.join_ref()
    }
}

impl Drop for ExportHandle {
    fn drop(&mut self) {
        self.request_cancel();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub fn spawn_export(project: Project, settings: ExportSettings) -> ExportHandle {
    spawn_export_with_repaint(project, settings, None)
}

pub fn spawn_export_with_repaint(
    project: Project,
    settings: ExportSettings,
    on_progress: Option<Arc<dyn Fn() + Send + Sync>>,
) -> ExportHandle {
    let (tx, rx) = unbounded();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel);
    let tx_err = tx.clone();
    let on_progress_err = on_progress.clone();

    match thread::Builder::new()
        .name("kadr-export".into())
        .spawn(move || {
            let mut last_progress: Option<ExportProgress> = None;
            let res = export_project_sync_inner(
                &project,
                &settings,
                &cancel_bg,
                Some(&tx),
                on_progress.as_deref(),
                Some(&mut last_progress),
            );
            if let Err(ref e) = res {
                let (current_frame, total_frames, fraction, encoder_name) = match last_progress {
                    Some(p) => (
                        p.current_frame,
                        p.total_frames.max(1),
                        p.fraction,
                        p.encoder_name,
                    ),
                    None => (0, 1, 0.0, None),
                };
                let _ = tx.send(ExportProgress {
                    current_frame,
                    total_frames,
                    fraction,
                    eta_secs: 0.0,
                    encoder_name,
                    done: true,
                    error: Some(e.to_string()),
                });
                if let Some(cb) = &on_progress {
                    cb();
                }
            }
            res
        }) {
        Ok(join) => ExportHandle {
            progress_rx: rx,
            cancel,
            join: Some(join),
            spawn_error: None,
        },
        Err(err) => {
            let msg = format!("failed to spawn export thread: {err}");
            let _ = tx_err.send(ExportProgress {
                current_frame: 0,
                total_frames: 1,
                fraction: 0.0,
                eta_secs: 0.0,
                encoder_name: None,
                done: true,
                error: Some(msg.clone()),
            });
            if let Some(cb) = &on_progress_err {
                cb();
            }
            ExportHandle {
                progress_rx: rx,
                cancel,
                join: None,
                spawn_error: Some(msg),
            }
        }
    }
}

pub fn export_project_sync(
    project: &Project,
    settings: &ExportSettings,
    cancel: &AtomicBool,
    progress_tx: Option<&Sender<ExportProgress>>,
) -> Result<(), ExportError> {
    export_project_sync_inner(project, settings, cancel, progress_tx, None, None)
}

struct EvaluatedClipParams {
    transform: kadr_core::Transform,
    opacity: f32,
    color_adjust: (f32, f32, f32),
    effects: ClipEffectsParams,
}

impl EvaluatedClipParams {
    fn eval(clip: &kadr_core::Clip, t: Time) -> Self {
        let local_t = t - clip.timeline_start;
        Self {
            transform: clip.eval_transform(local_t),
            opacity: clip.eval_opacity(local_t),
            color_adjust: clip.eval_color_adjust(local_t),
            effects: clip.effects_params(),
        }
    }

    fn is_opaque_occluder(
        &self,
        clip: &kadr_core::Clip,
        project: &Project,
        canvas_settings: &SequenceSettings,
    ) -> bool {
        !self.effects.chroma_key_enabled
            && !self.effects.has_crop()
            && self.effects.blend_mode == BlendMode::Normal
            && self.opacity >= 1.0 - 1e-4
            && self.transform == clip.transform
            && project
                .media
                .get(clip.source)
                .is_some_and(|asset| is_opaque_fullscreen_geometry(clip, asset, canvas_settings))
    }
}

enum DecodedLayerMeta {
    Single {
        clip_id: ClipId,
        media_id: MediaId,
        frame: Arc<VideoFrame>,
        transform: kadr_core::Transform,
        base_rot: i32,
        opacity: f32,
        color_adjust: (f32, f32, f32),
        effects: ClipEffectsParams,
    },
    Transition {
        left_clip_id: ClipId,
        left_media_id: MediaId,
        left_frame: Arc<VideoFrame>,
        left_transform: kadr_core::Transform,
        left_rot: i32,
        left_opacity: f32,
        left_color: (f32, f32, f32),
        left_effects: ClipEffectsParams,
        right_clip_id: ClipId,
        right_media_id: MediaId,
        right_frame: Arc<VideoFrame>,
        right_transform: kadr_core::Transform,
        right_rot: i32,
        right_opacity: f32,
        right_color: (f32, f32, f32),
        right_effects: ClipEffectsParams,
        progress: f32,
        kind: kadr_core::TransitionKind,
    },
}

fn samples_to_time_floor(samples: u64, sample_rate: u32) -> Time {
    let sr = u128::from(sample_rate.max(1));
    let ticks = (u128::from(samples) * u128::from(TICKS_PER_SECOND as u64)) / sr;
    Time(ticks.min(i64::MAX as u128) as i64)
}

fn samples_to_time_ceil(samples: u64, sample_rate: u32) -> Time {
    let sr = u128::from(sample_rate.max(1));
    let ticks = u128::from(samples)
        .saturating_mul(u128::from(TICKS_PER_SECOND as u64))
        .saturating_add(sr - 1)
        / sr;
    Time(ticks.min(i64::MAX as u128) as i64)
}

/// Returns `true` when the timeline consists of a single un-transformed, un-effected video clip
/// with no transitions or title overlays whose source stream matches the target export dimensions
/// and frame rate — establishing eligibility for future GOP smart-pass-through.
pub fn is_passthrough_eligible(project: &Project, settings: &ExportSettings) -> bool {
    let burn_in_active = settings.burn_in_captions
        && !project.timeline.captions_hidden
        && !project.timeline.captions.is_empty();
    if settings.audio_only_wav
        || settings.fps.num <= 0
        || settings.fps.den <= 0
        || !project.timeline.titles.is_empty()
        || burn_in_active
    {
        return false;
    }

    let mut found_clip: Option<&kadr_core::Clip> = None;
    for trk in project.timeline.visible_video_tracks() {
        if !trk.transitions.is_empty() {
            return false;
        }
        for clip in &trk.clips {
            if found_clip.is_some() {
                return false;
            }
            found_clip = Some(clip);
        }
    }
    let Some(clip) = found_clip else {
        return false;
    };

    let Some(asset) = project.media.get(clip.source) else {
        return false;
    };
    if asset.is_image {
        return false;
    }
    let Some(video) = &asset.video else {
        return false;
    };

    let dims_match = video.width == settings.width && video.height == settings.height;
    let fps_match = video.fps.num > 0
        && video.fps.den > 0
        && (video.fps.num as i128) * (settings.fps.den as i128)
            == (settings.fps.num as i128) * (video.fps.den as i128);
    let rotation_clean = video.rotation_deg.rem_euclid(360) == 0;
    let speed_unity = clip.speed.num > 0 && clip.speed.den > 0 && clip.speed.num == clip.speed.den;
    let t = clip.transform;
    let transform_identity = t.x.abs() <= 1e-6
        && t.y.abs() <= 1e-6
        && (t.scale_x - 1.0).abs() <= 1e-6
        && (t.scale_y - 1.0).abs() <= 1e-6
        && t.rotation_deg.abs() <= 1e-6;
    let opacity_full = (clip.opacity - 1.0).abs() <= 1e-6;
    let effects_default = clip.effects_params().is_default();
    let keyframes_empty = clip.keyframes.is_empty();

    dims_match
        && fps_match
        && rotation_clean
        && !video.is_vfr
        && speed_unity
        && transform_identity
        && opacity_full
        && effects_default
        && keyframes_empty
}

/// Fast nearest-neighbor YUV420p (BT.709 limited range) to RGBA8 preview downsampler.
///
/// Reuses `out_rgba` to avoid per-frame allocations once capacity is reserved.
/// Returns with `out_rgba` cleared if any dimension is zero, overflows, or any input
/// plane slice is shorter than required for `src_w x src_h` 4:2:0 storage.
#[allow(clippy::too_many_arguments)]
pub fn downsample_yuv420_to_rgba_preview(
    y: &[u8],
    u: &[u8],
    v: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    out_rgba: &mut Vec<u8>,
) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        out_rgba.clear();
        return;
    }

    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let uv_w = sw.div_ceil(2);
    let uv_h = sh.div_ceil(2);

    let (Some(y_needed), Some(uv_needed), Some(dst_pixels)) = (
        sw.checked_mul(sh),
        uv_w.checked_mul(uv_h),
        dw.checked_mul(dh),
    ) else {
        out_rgba.clear();
        return;
    };
    let Some(dst_bytes) = dst_pixels.checked_mul(4) else {
        out_rgba.clear();
        return;
    };
    if dst_bytes > isize::MAX as usize {
        out_rgba.clear();
        return;
    }

    if y.len() < y_needed || u.len() < uv_needed || v.len() < uv_needed {
        out_rgba.clear();
        return;
    }

    out_rgba.resize(dst_bytes, 0);

    let src_w_u64 = src_w as u64;
    let src_h_u64 = src_h as u64;
    let dst_w_u64 = dst_w as u64;
    let dst_h_u64 = dst_h as u64;

    for dy in 0..dh {
        let sy = (((dy as u64) * src_h_u64) / dst_h_u64) as usize;
        let y_row = sy * sw;
        let uv_row = (sy / 2) * uv_w;
        let out_row = dy * dw * 4;

        for dx in 0..dw {
            let sx = (((dx as u64) * src_w_u64) / dst_w_u64) as usize;
            let c = (y[y_row + sx] as i32) - 16;
            let uv_idx = uv_row + (sx / 2);
            let d = (u[uv_idx] as i32) - 128;
            let e = (v[uv_idx] as i32) - 128;

            // BT.709 limited-range YUV -> full-range RGB (8-bit fixed point).
            let r = ((298 * c + 459 * e + 128) >> 8).clamp(0, 255) as u8;
            let g = ((298 * c - 55 * d - 136 * e + 128) >> 8).clamp(0, 255) as u8;
            let b = ((298 * c + 541 * d + 128) >> 8).clamp(0, 255) as u8;

            let out_idx = out_row + dx * 4;
            out_rgba[out_idx] = r;
            out_rgba[out_idx + 1] = g;
            out_rgba[out_idx + 2] = b;
            out_rgba[out_idx + 3] = 255;
        }
    }
}

/// Crash-safe journal describing completed chunks for a resumable export.
///
/// Serialized in a simple line-based UTF-8 format to avoid adding a `serde`
/// dependency to `kadr-export`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportChunkManifest {
    pub version: u32,
    pub output_path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub total_frames: u64,
    pub chunk_frames: u64,
    pub completed_chunks: Vec<u64>,
}

impl ExportChunkManifest {
    pub const CURRENT_VERSION: u32 = 1;

    pub fn new(
        output_path: PathBuf,
        width: u32,
        height: u32,
        total_frames: u64,
        chunk_frames: u64,
    ) -> Self {
        Self {
            version: Self::CURRENT_VERSION,
            output_path,
            width,
            height,
            total_frames,
            chunk_frames,
            completed_chunks: Vec::new(),
        }
    }

    pub fn mark_chunk_completed(&mut self, chunk_idx: u64) {
        if let Err(pos) = self.completed_chunks.binary_search(&chunk_idx) {
            self.completed_chunks.insert(pos, chunk_idx);
        }
    }

    pub fn is_chunk_completed(&self, chunk_idx: u64) -> bool {
        self.completed_chunks.binary_search(&chunk_idx).is_ok()
    }

    pub fn to_manifest_string(&self) -> std::io::Result<String> {
        let out_str = self.output_path.to_str().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "manifest output_path must be valid UTF-8",
            )
        })?;
        if out_str.contains('\n') || out_str.contains('\r') {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "manifest output_path cannot contain newlines",
            ));
        }
        let mut s = format!(
            "kadr_export_manifest={}\noutput_path={}\nwidth={}\nheight={}\ntotal_frames={}\nchunk_frames={}\n",
            self.version, out_str, self.width, self.height, self.total_frames, self.chunk_frames
        );
        for &chunk in &self.completed_chunks {
            s.push_str(&format!("completed_chunk={chunk}\n"));
        }
        Ok(s)
    }

    pub fn parse_manifest_str(text: &str) -> std::io::Result<Self> {
        let invalid = |msg: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, msg);
        let mut version: Option<u32> = None;
        let mut output_path: Option<PathBuf> = None;
        let mut width: Option<u32> = None;
        let mut height: Option<u32> = None;
        let mut total_frames: Option<u64> = None;
        let mut chunk_frames: Option<u64> = None;
        let mut completed_chunks: Vec<u64> = Vec::new();

        for raw_line in text.lines() {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else {
                return Err(invalid("malformed manifest line (missing '=')"));
            };
            match key {
                "kadr_export_manifest" => {
                    version = Some(
                        val.parse::<u32>()
                            .map_err(|_| invalid("invalid manifest version"))?,
                    );
                }
                "output_path" => {
                    if val.contains('\0') {
                        return Err(invalid("output_path contains NUL byte"));
                    }
                    let p = PathBuf::from(val);
                    if p.components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                    {
                        return Err(invalid("output_path must not contain '..' components"));
                    }
                    output_path = Some(p);
                }
                "width" => {
                    width = Some(
                        val.parse::<u32>()
                            .map_err(|_| invalid("invalid manifest width"))?,
                    );
                }
                "height" => {
                    height = Some(
                        val.parse::<u32>()
                            .map_err(|_| invalid("invalid manifest height"))?,
                    );
                }
                "total_frames" => {
                    total_frames = Some(
                        val.parse::<u64>()
                            .map_err(|_| invalid("invalid manifest total_frames"))?,
                    );
                }
                "chunk_frames" => {
                    chunk_frames = Some(
                        val.parse::<u64>()
                            .map_err(|_| invalid("invalid manifest chunk_frames"))?,
                    );
                }
                "completed_chunk" => {
                    let idx = val
                        .parse::<u64>()
                        .map_err(|_| invalid("invalid manifest completed_chunk"))?;
                    completed_chunks.push(idx);
                }
                _ => {}
            }
        }

        let version = version.ok_or_else(|| invalid("missing manifest header"))?;
        if version != Self::CURRENT_VERSION {
            return Err(invalid("unsupported manifest version"));
        }
        completed_chunks.sort_unstable();
        completed_chunks.dedup();

        let output_path = output_path.ok_or_else(|| invalid("missing manifest output_path"))?;
        if output_path.as_os_str().is_empty() {
            return Err(invalid("empty manifest output_path"));
        }
        let width = width.ok_or_else(|| invalid("missing manifest width"))?;
        let height = height.ok_or_else(|| invalid("missing manifest height"))?;
        let total_frames = total_frames.ok_or_else(|| invalid("missing manifest total_frames"))?;
        let chunk_frames = chunk_frames.ok_or_else(|| invalid("missing manifest chunk_frames"))?;
        if width == 0 || height == 0 || chunk_frames == 0 {
            return Err(invalid("manifest dimensions and chunk_frames must be > 0"));
        }
        Ok(Self {
            version,
            output_path,
            width,
            height,
            total_frames,
            chunk_frames,
            completed_chunks,
        })
    }

    pub fn save_manifest_atomic(&self, path: &std::path::Path) -> std::io::Result<()> {
        let encoded = self.to_manifest_string()?;
        let (tmp, mut guard) = stage_temp_file_synced(path, encoded.as_bytes())?;
        rename_with_retry(&tmp, path)?;
        guard.disarm();
        #[cfg(unix)]
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }

    pub fn load_manifest(path: &std::path::Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Self::parse_manifest_str(&text)
    }
}

fn has_audible_audio_in_window(
    timeline: &kadr_core::Timeline,
    block_t0: Time,
    block_t1: Time,
) -> bool {
    for trk in timeline.audible_audio_tracks() {
        let max_tr_pad = trk
            .transitions
            .iter()
            .map(|tr| tr.duration)
            .max()
            .unwrap_or(Time::ZERO);
        let search_t0 = Time(block_t0.0.saturating_sub(max_tr_pad.0));
        let search_t1 = Time(block_t1.0.saturating_add(max_tr_pad.0));
        if !trk.visible_clip_range(search_t0, search_t1).is_empty() {
            return true;
        }
    }
    false
}

fn validate_referenced_media(project: &Project, audio_only: bool) -> Result<(), ExportError> {
    let check_track = |trk: &kadr_core::Track| -> Result<(), ExportError> {
        for clip in &trk.clips {
            let Some(asset) = project.media.get(clip.source) else {
                return Err(ExportError::MissingMedia {
                    name: format!("{:?}", clip.source),
                    path: "<unregistered media asset>".into(),
                });
            };
            if !asset.path.is_file() {
                return Err(ExportError::MissingMedia {
                    name: asset.name.clone(),
                    path: asset.path.display().to_string(),
                });
            }
        }
        Ok(())
    };
    if !audio_only {
        for trk in project.timeline.visible_video_tracks() {
            check_track(trk)?;
        }
    }
    for trk in project.timeline.audible_audio_tracks() {
        check_track(trk)?;
    }
    Ok(())
}

/// Precomputed end times and max scales for clips/assets so decoders, PTS indexes, and images are
/// opened lazily and evicted immediately once their last timeline usage finishes.
struct ExportLifetimes {
    clip_eff_end: HashMap<ClipId, Time>,
    pts_last_end: HashMap<(MediaId, usize), Time>,
    image_last_end: HashMap<MediaId, Time>,
    image_max_scale: HashMap<MediaId, f32>,
    audio_clip_eff_end: HashMap<ClipId, Time>,
}

impl ExportLifetimes {
    fn compute(project: &Project) -> Self {
        let mut clip_eff_end: HashMap<ClipId, Time> = HashMap::new();
        let mut pts_last_end: HashMap<(MediaId, usize), Time> = HashMap::new();
        let mut image_last_end: HashMap<MediaId, Time> = HashMap::new();
        let mut image_max_scale: HashMap<MediaId, f32> = HashMap::new();
        let mut audio_clip_eff_end: HashMap<ClipId, Time> = HashMap::new();

        for trk in project.timeline.visible_video_tracks() {
            for clip in &trk.clips {
                let mut eff_end = clip.timeline_end();
                for tr in &trk.transitions {
                    if tr.left == clip.id {
                        let (_, tr_end) = tr.span_at_junction(clip.timeline_end());
                        eff_end = eff_end.max(tr_end);
                    }
                }
                clip_eff_end.insert(clip.id, eff_end);
                if let Some(asset) = project.media.get(clip.source) {
                    if asset.is_image {
                        image_last_end
                            .entry(asset.id)
                            .and_modify(|e| *e = (*e).max(eff_end))
                            .or_insert(eff_end);
                        let s = clip
                            .transform
                            .scale_x
                            .abs()
                            .max(clip.transform.scale_y.abs())
                            .clamp(1.0, 4.0);
                        image_max_scale
                            .entry(asset.id)
                            .and_modify(|m| *m = m.max(s))
                            .or_insert(s);
                    } else {
                        pts_last_end
                            .entry((clip.source, clip.stream.0))
                            .and_modify(|e| *e = (*e).max(eff_end))
                            .or_insert(eff_end);
                    }
                }
            }
        }
        for trk in project.timeline.audible_audio_tracks() {
            for clip in &trk.clips {
                let mut eff_end = clip.timeline_end();
                for tr in &trk.transitions {
                    if tr.left == clip.id {
                        let (_, tr_end) = tr.span_at_junction(clip.timeline_end());
                        eff_end = eff_end.max(tr_end);
                    }
                }
                audio_clip_eff_end.insert(clip.id, eff_end);
            }
        }

        Self {
            clip_eff_end,
            pts_last_end,
            image_last_end,
            image_max_scale,
            audio_clip_eff_end,
        }
    }
}

/// Lazily opened clip-keyed decoders & images (supports same-file transitions without ping-pong
/// and keeps peak RAM constant regardless of timeline length or media pool size).
struct ExportMediaPool {
    max_texture_dim: u32,
    images: HashMap<MediaId, Arc<VideoFrame>>,
    pts_indexes: HashMap<(MediaId, usize), Arc<PtsIndex>>,
    decoders: HashMap<ClipId, (VideoDecoder, bool)>,
    audio_decoders: HashMap<ClipId, StreamingAudioDecoder>,
    audio_dsp_states: HashMap<ClipId, ClipDspState>,
}

impl ExportMediaPool {
    fn new(max_texture_dim: u32) -> Self {
        Self {
            max_texture_dim,
            images: HashMap::new(),
            pts_indexes: HashMap::new(),
            decoders: HashMap::new(),
            audio_decoders: HashMap::new(),
            audio_dsp_states: HashMap::new(),
        }
    }

    fn fetch_video_frame(
        &mut self,
        project: &Project,
        settings: &ExportSettings,
        lifetimes: &ExportLifetimes,
        clip: &kadr_core::Clip,
        src_t: Time,
        cancel: &AtomicBool,
    ) -> Result<Option<(Arc<VideoFrame>, i32)>, ExportError> {
        if cancel.load(Ordering::Acquire) {
            return Err(ExportError::Cancelled);
        }
        let Some(asset) = project.media.get(clip.source) else {
            return Ok(None);
        };
        let base_rot = asset.video.as_ref().map(|v| v.rotation_deg).unwrap_or(0);
        if asset.is_image {
            let vf = match self.images.entry(clip.source) {
                std::collections::hash_map::Entry::Occupied(e) => Arc::clone(e.get()),
                std::collections::hash_map::Entry::Vacant(v) => {
                    let scale = lifetimes
                        .image_max_scale
                        .get(&clip.source)
                        .copied()
                        .unwrap_or(1.0);
                    let cap_w = (((settings.width as f32) * scale).ceil().max(64.0) as u32)
                        .min(self.max_texture_dim);
                    let cap_h = (((settings.height as f32) * scale).ceil().max(64.0) as u32)
                        .min(self.max_texture_dim);
                    Arc::clone(v.insert(load_image_frame_capped(&asset.path, cap_w, cap_h)?))
                }
            };
            return Ok(Some((vf, base_rot)));
        }
        let active_hw_count = self.decoders.values().filter(|(_, hw)| *hw).count();
        let dec = match self.decoders.entry(clip.id) {
            std::collections::hash_map::Entry::Occupied(e) => &mut e.into_mut().0,
            std::collections::hash_map::Entry::Vacant(v) => {
                let key = (clip.source, clip.stream.0);
                let idx = match self.pts_indexes.entry(key) {
                    std::collections::hash_map::Entry::Occupied(e) => Arc::clone(e.get()),
                    std::collections::hash_map::Entry::Vacant(pv) => {
                        let built =
                            PtsIndex::build_or_load_cancellable(&asset.path, clip.stream.0, cancel)
                                .map_err(|e| match e {
                                    MediaError::Cancelled => ExportError::Cancelled,
                                    other => ExportError::Media(other),
                                })?;
                        Arc::clone(pv.insert(Arc::new(built)))
                    }
                };
                // Export only steps forward sequentially: cap GOP buffer to 2 frames and honor
                // `settings.hw_decode` (platform HW backend with automatic CPU fallback), capped
                // at `MAX_EXPORT_HW_DECODERS` concurrent HW sessions to avoid exhausting NVDEC/VRAM.
                let use_hw = settings.hw_decode && active_hw_count < MAX_EXPORT_HW_DECODERS;
                let opened = VideoDecoder::open_with_options(
                    &asset.path,
                    clip.stream.0,
                    idx,
                    2,
                    32 * 1024 * 1024,
                    1,
                    use_hw,
                )?;
                let hw_active = opened.active_backend().is_hardware();
                &mut v.insert((opened, hw_active)).0
            }
        };
        match dec.decode_at(src_t) {
            Ok(vf) => Ok(Some((vf, base_rot))),
            Err(MediaError::FrameNotFound) => Ok(None),
            Err(MediaError::Cancelled) => Err(ExportError::Cancelled),
            Err(e) => Err(ExportError::Media(e)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_frame_layers(
        &mut self,
        project: &Project,
        settings: &ExportSettings,
        canvas_settings: &SequenceSettings,
        lifetimes: &ExportLifetimes,
        t: Time,
        cancel: &AtomicBool,
        owned_layers: &mut Vec<DecodedLayerMeta>,
    ) -> Result<(), ExportError> {
        let active_layers = project.timeline.active_video_layers_at(t);
        // Top-to-bottom occlusion culling: skip decoding and compositing lower tracks hidden
        // behind an opaque fullscreen upper clip or dissolve, then reverse back to bottom-to-top.
        owned_layers.clear();
        for layer in active_layers.into_iter().rev() {
            match layer.source {
                ActiveVideoSource::Single { clip, source_time } => {
                    let params = EvaluatedClipParams::eval(clip, t);
                    if params.opacity <= 0.0 {
                        continue;
                    }
                    if let Some((frame, base_rot)) = self.fetch_video_frame(
                        project,
                        settings,
                        lifetimes,
                        clip,
                        source_time,
                        cancel,
                    )? {
                        let occludes = params.is_opaque_occluder(clip, project, canvas_settings);
                        owned_layers.push(DecodedLayerMeta::Single {
                            clip_id: clip.id,
                            media_id: clip.source,
                            frame,
                            transform: params.transform,
                            base_rot,
                            opacity: params.opacity,
                            color_adjust: params.color_adjust,
                            effects: params.effects,
                        });
                        if occludes {
                            break;
                        }
                    }
                }
                ActiveVideoSource::Transition {
                    left_clip,
                    left_source_time,
                    right_clip,
                    right_source_time,
                    progress,
                    kind,
                } => {
                    let left = self.fetch_video_frame(
                        project,
                        settings,
                        lifetimes,
                        left_clip,
                        left_source_time,
                        cancel,
                    )?;
                    let right = self.fetch_video_frame(
                        project,
                        settings,
                        lifetimes,
                        right_clip,
                        right_source_time,
                        cancel,
                    )?;
                    match (left, right) {
                        (Some((lf, lr)), Some((rf, rr))) => {
                            let lp = EvaluatedClipParams::eval(left_clip, t);
                            let rp = EvaluatedClipParams::eval(right_clip, t);
                            let occludes = kind == TransitionKind::CrossDissolve
                                && lp.is_opaque_occluder(left_clip, project, canvas_settings)
                                && rp.is_opaque_occluder(right_clip, project, canvas_settings);
                            owned_layers.push(DecodedLayerMeta::Transition {
                                left_clip_id: left_clip.id,
                                left_media_id: left_clip.source,
                                left_frame: lf,
                                left_transform: lp.transform,
                                left_rot: lr,
                                left_opacity: lp.opacity,
                                left_color: lp.color_adjust,
                                left_effects: lp.effects,
                                right_clip_id: right_clip.id,
                                right_media_id: right_clip.source,
                                right_frame: rf,
                                right_transform: rp.transform,
                                right_rot: rr,
                                right_opacity: rp.opacity,
                                right_color: rp.color_adjust,
                                right_effects: rp.effects,
                                progress,
                                kind,
                            });
                            if occludes {
                                break;
                            }
                        }
                        (Some((lf, lr)), None) => {
                            let lp = EvaluatedClipParams::eval(left_clip, t);
                            let occludes =
                                lp.is_opaque_occluder(left_clip, project, canvas_settings);
                            owned_layers.push(DecodedLayerMeta::Single {
                                clip_id: left_clip.id,
                                media_id: left_clip.source,
                                frame: lf,
                                transform: lp.transform,
                                base_rot: lr,
                                opacity: lp.opacity,
                                color_adjust: lp.color_adjust,
                                effects: lp.effects,
                            });
                            if occludes {
                                break;
                            }
                        }
                        (None, Some((rf, rr))) => {
                            let rp = EvaluatedClipParams::eval(right_clip, t);
                            let occludes =
                                rp.is_opaque_occluder(right_clip, project, canvas_settings);
                            owned_layers.push(DecodedLayerMeta::Single {
                                clip_id: right_clip.id,
                                media_id: right_clip.source,
                                frame: rf,
                                transform: rp.transform,
                                base_rot: rr,
                                opacity: rp.opacity,
                                color_adjust: rp.color_adjust,
                                effects: rp.effects,
                            });
                            if occludes {
                                break;
                            }
                        }
                        (None, None) => {}
                    }
                }
            }
        }
        owned_layers.reverse();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn mix_audio_block(
        &mut self,
        project: &Project,
        sample_rate: u32,
        start_sample: u64,
        frame_count: usize,
        clip_scratch: &mut Vec<f32>,
        out_buf: &mut [f32],
        cancel: &AtomicBool,
    ) -> Result<(), ExportError> {
        if cancel.load(Ordering::Acquire) {
            return Err(ExportError::Cancelled);
        }
        let mut audio_err: Option<ExportError> = None;
        render_timeline_audio_block_streaming_with_dsp(
            &project.timeline,
            sample_rate,
            start_sample,
            frame_count,
            clip_scratch,
            |clip_id, media_id, s_min, win_frames, dst| {
                if audio_err.is_some() {
                    return false;
                }
                if cancel.load(Ordering::Acquire) {
                    audio_err = Some(ExportError::Cancelled);
                    return false;
                }
                let Some(asset) = project.media.get(media_id) else {
                    return false;
                };
                let Some(a) = &asset.audio else {
                    return false;
                };
                let dec = match self.audio_decoders.entry(clip_id) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(v) => {
                        match StreamingAudioDecoder::open(
                            &asset.path,
                            a.stream_index.0,
                            sample_rate,
                        ) {
                            Ok(d) => v.insert(d),
                            Err(e) => {
                                audio_err = Some(ExportError::Media(e));
                                return false;
                            }
                        }
                    }
                };
                dec.read_frames(s_min, win_frames, dst);
                true
            },
            Some(&mut self.audio_dsp_states),
            out_buf,
        );
        if let Some(err) = audio_err {
            return Err(err);
        }
        Ok(())
    }

    fn evict_finished_video(&mut self, lifetimes: &ExportLifetimes, t: Time) {
        self.decoders
            .retain(|id, _| lifetimes.clip_eff_end.get(id).is_some_and(|&end| end > t));
        self.images
            .retain(|id, _| lifetimes.image_last_end.get(id).is_some_and(|&end| end > t));
        self.pts_indexes
            .retain(|key, _| lifetimes.pts_last_end.get(key).is_some_and(|&end| end > t));
    }

    fn evict_finished_audio(&mut self, lifetimes: &ExportLifetimes, block_t1: Time) {
        self.audio_decoders.retain(|id, _| {
            lifetimes
                .audio_clip_eff_end
                .get(id)
                .is_some_and(|&end| end > block_t1)
        });
        self.audio_dsp_states.retain(|id, _| {
            lifetimes
                .audio_clip_eff_end
                .get(id)
                .is_some_and(|&end| end > block_t1)
        });
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct FrameFingerprint(u64);

#[inline]
fn hash_f32<H: Hasher>(v: f32, state: &mut H) {
    v.to_bits().hash(state);
}

fn hash_transform<H: Hasher>(t: &kadr_core::Transform, state: &mut H) {
    hash_f32(t.x, state);
    hash_f32(t.y, state);
    hash_f32(t.scale_x, state);
    hash_f32(t.scale_y, state);
    hash_f32(t.rotation_deg, state);
}

fn hash_effects<H: Hasher>(fx: &ClipEffectsParams, state: &mut H) {
    hash_f32(fx.vignette, state);
    hash_f32(fx.temperature, state);
    hash_f32(fx.tint, state);
    fx.chroma_key_enabled.hash(state);
    for c in fx.chroma_key_rgb {
        hash_f32(c, state);
    }
    hash_f32(fx.chroma_key_similarity, state);
    hash_f32(fx.chroma_key_smoothness, state);
    hash_f32(fx.crop_left, state);
    hash_f32(fx.crop_right, state);
    hash_f32(fx.crop_top, state);
    hash_f32(fx.crop_bottom, state);
    fx.flip_h.hash(state);
    fx.flip_v.hash(state);
    hash_f32(fx.hue_shift_deg, state);
    hash_f32(fx.blur_radius, state);
    hash_f32(fx.sharpen_amount, state);
    for c in fx.lift {
        hash_f32(c, state);
    }
    for c in fx.gamma {
        hash_f32(c, state);
    }
    for c in fx.gain {
        hash_f32(c, state);
    }
    fx.blend_mode.hash(state);
}

fn effective_caption_appearance(project: &Project) -> CaptionAppearance {
    let mut app = project.timeline.caption_appearance.sanitized();
    if project.timeline.caption_style != app.style {
        app.style = project.timeline.caption_style;
    }
    app
}

fn compute_frame_fingerprint(
    owned_layers: &[DecodedLayerMeta],
    caption_overlay: Option<(&CaptionCue, &CaptionAppearance, Time)>,
) -> (FrameFingerprint, u64) {
    let mut hasher = DefaultHasher::new();
    let mut clip_set_hasher = DefaultHasher::new();
    owned_layers.len().hash(&mut hasher);
    owned_layers.len().hash(&mut clip_set_hasher);

    for layer in owned_layers {
        match layer {
            DecodedLayerMeta::Single {
                clip_id,
                media_id,
                frame,
                transform,
                base_rot,
                opacity,
                color_adjust,
                effects,
            } => {
                0u8.hash(&mut hasher);
                clip_id.hash(&mut hasher);
                media_id.hash(&mut hasher);
                frame.width.hash(&mut hasher);
                frame.height.hash(&mut hasher);
                frame.pts.0.hash(&mut hasher);
                clip_id.hash(&mut clip_set_hasher);
                media_id.hash(&mut clip_set_hasher);
                frame.pts.0.hash(&mut clip_set_hasher);
                hash_transform(transform, &mut hasher);
                base_rot.hash(&mut hasher);
                hash_f32(*opacity, &mut hasher);
                hash_f32(color_adjust.0, &mut hasher);
                hash_f32(color_adjust.1, &mut hasher);
                hash_f32(color_adjust.2, &mut hasher);
                hash_effects(effects, &mut hasher);
            }
            DecodedLayerMeta::Transition {
                left_clip_id,
                left_media_id,
                left_frame,
                left_transform,
                left_rot,
                left_opacity,
                left_color,
                left_effects,
                right_clip_id,
                right_media_id,
                right_frame,
                right_transform,
                right_rot,
                right_opacity,
                right_color,
                right_effects,
                progress,
                kind,
            } => {
                1u8.hash(&mut hasher);
                left_clip_id.hash(&mut hasher);
                left_media_id.hash(&mut hasher);
                left_frame.width.hash(&mut hasher);
                left_frame.height.hash(&mut hasher);
                left_frame.pts.0.hash(&mut hasher);
                right_clip_id.hash(&mut hasher);
                right_media_id.hash(&mut hasher);
                right_frame.width.hash(&mut hasher);
                right_frame.height.hash(&mut hasher);
                right_frame.pts.0.hash(&mut hasher);
                left_clip_id.hash(&mut clip_set_hasher);
                left_media_id.hash(&mut clip_set_hasher);
                left_frame.pts.0.hash(&mut clip_set_hasher);
                right_clip_id.hash(&mut clip_set_hasher);
                right_media_id.hash(&mut clip_set_hasher);
                right_frame.pts.0.hash(&mut clip_set_hasher);
                hash_transform(left_transform, &mut hasher);
                hash_transform(right_transform, &mut hasher);
                left_rot.hash(&mut hasher);
                right_rot.hash(&mut hasher);
                hash_f32(*left_opacity, &mut hasher);
                hash_f32(*right_opacity, &mut hasher);
                hash_f32(left_color.0, &mut hasher);
                hash_f32(left_color.1, &mut hasher);
                hash_f32(left_color.2, &mut hasher);
                hash_f32(right_color.0, &mut hasher);
                hash_f32(right_color.1, &mut hasher);
                hash_f32(right_color.2, &mut hasher);
                hash_effects(left_effects, &mut hasher);
                hash_effects(right_effects, &mut hasher);
                hash_f32(*progress, &mut hasher);
                kind.hash(&mut hasher);
            }
        }
    }

    if let Some((cue, appearance, t)) = caption_overlay {
        1u8.hash(&mut hasher);
        cue.id.hash(&mut hasher);
        cue.text.hash(&mut hasher);
        std::mem::discriminant(&appearance.style).hash(&mut hasher);
        hash_f32(appearance.y_pos_norm, &mut hasher);
        hash_f32(appearance.font_scale, &mut hasher);
        hash_f32(appearance.bg_opacity, &mut hasher);
        appearance.accent_color.hash(&mut hasher);
        match appearance.style {
            CaptionStyle::Classic => {}
            CaptionStyle::ShortsPop => {
                let pop_q = (caption_pop_scale(cue, t) * 1000.0).round() as i32;
                pop_q.hash(&mut hasher);
            }
            CaptionStyle::KaraokeHighlight => {
                caption_active_word_index(cue, t).hash(&mut hasher);
                let pop_q = (caption_pop_scale(cue, t) * 1000.0).round() as i32;
                pop_q.hash(&mut hasher);
            }
            CaptionStyle::BoldBox => {
                caption_active_word_index(cue, t).hash(&mut hasher);
            }
        }
    } else {
        0u8.hash(&mut hasher);
    }

    (FrameFingerprint(hasher.finish()), clip_set_hasher.finish())
}

fn fill_render_layers<'a>(owned_layers: &'a [DecodedLayerMeta], out: &mut Vec<RenderLayer<'a>>) {
    out.clear();
    out.extend(owned_layers.iter().map(|m| match m {
        DecodedLayerMeta::Single {
            clip_id: _,
            media_id: _,
            frame,
            transform,
            base_rot,
            opacity,
            color_adjust,
            effects,
        } => RenderLayer::Single(LayerClipInput {
            frame,
            transform: *transform,
            base_rotation_deg: *base_rot,
            opacity: *opacity,
            color_adjust: *color_adjust,
            effects: *effects,
        }),
        DecodedLayerMeta::Transition {
            left_clip_id: _,
            left_media_id: _,
            left_frame,
            left_transform,
            left_rot,
            left_opacity,
            left_color,
            left_effects,
            right_clip_id: _,
            right_media_id: _,
            right_frame,
            right_transform,
            right_rot,
            right_opacity,
            right_color,
            right_effects,
            progress,
            kind,
        } => RenderLayer::Transition {
            left: LayerClipInput {
                frame: left_frame,
                transform: *left_transform,
                base_rotation_deg: *left_rot,
                opacity: *left_opacity,
                color_adjust: *left_color,
                effects: *left_effects,
            },
            right: LayerClipInput {
                frame: right_frame,
                transform: *right_transform,
                base_rotation_deg: *right_rot,
                opacity: *right_opacity,
                color_adjust: *right_color,
                effects: *right_effects,
            },
            progress: *progress,
            kind: *kind,
        },
    }));
}

struct FrameEmitter<'a> {
    project: &'a Project,
    settings: &'a ExportSettings,
    lifetimes: &'a ExportLifetimes,
    cancel: &'a AtomicBool,
    total_frames: u64,
    opened_encoder: String,
    progress_tx: Option<&'a Sender<ExportProgress>>,
    on_progress: Option<&'a (dyn Fn() + Send + Sync)>,
    last_progress: Option<&'a mut Option<ExportProgress>>,
    t_start: Instant,
    last_progress_sent: Instant,
    last_progress_pct: u8,
    audio_samples_emitted: u64,
    audio_buf: Vec<f32>,
    audio_clip_scratch: Vec<f32>,
}

impl<'a> FrameEmitter<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        project: &'a Project,
        settings: &'a ExportSettings,
        lifetimes: &'a ExportLifetimes,
        cancel: &'a AtomicBool,
        total_frames: u64,
        opened_encoder: String,
        progress_tx: Option<&'a Sender<ExportProgress>>,
        on_progress: Option<&'a (dyn Fn() + Send + Sync)>,
        last_progress: Option<&'a mut Option<ExportProgress>>,
    ) -> Self {
        Self {
            project,
            settings,
            lifetimes,
            cancel,
            total_frames,
            opened_encoder,
            progress_tx,
            on_progress,
            last_progress,
            t_start: Instant::now(),
            last_progress_sent: Instant::now()
                .checked_sub(Duration::from_millis(PROGRESS_THROTTLE_MS))
                .unwrap_or_else(Instant::now),
            last_progress_pct: u8::MAX,
            audio_samples_emitted: 0,
            audio_buf: Vec::new(),
            audio_clip_scratch: Vec::new(),
        }
    }

    fn send_progress(&mut self, current_frame: u64, fraction: f32, eta_secs: f64, done: bool) {
        let prog = ExportProgress {
            current_frame,
            total_frames: self.total_frames,
            fraction,
            eta_secs,
            encoder_name: Some(self.opened_encoder.clone()),
            done,
            error: None,
        };
        if let Some(last) = self.last_progress.as_deref_mut() {
            *last = Some(prog.clone());
        }
        if let Some(tx) = self.progress_tx {
            let _ = tx.send(prog);
            if let Some(cb) = self.on_progress {
                cb();
            }
        }
    }

    fn emit_frame(
        &mut self,
        done_idx: i64,
        planes: &Yuv420pPlanes,
        encoder: &mut Mp4Encoder,
        media_pool: &mut ExportMediaPool,
    ) -> Result<(), ExportError> {
        encoder.write_video_yuv420(&planes.y, &planes.u, &planes.v, done_idx)?;

        let fps_num = self.settings.fps.num as u128;
        let fps_den = self.settings.fps.den as u128;
        let target_samples =
            (((done_idx as u128 + 1) * (self.settings.sample_rate as u128) * fps_den + fps_num / 2)
                / fps_num) as u64;
        let frame_audio_count = target_samples.saturating_sub(self.audio_samples_emitted) as usize;
        if frame_audio_count > 0 {
            let needed = frame_audio_count * 2;
            self.audio_buf.resize(needed, 0.0);
            let block_t0 =
                samples_to_time_floor(self.audio_samples_emitted, self.settings.sample_rate);
            let block_t1 = samples_to_time_ceil(target_samples, self.settings.sample_rate);

            if has_audible_audio_in_window(&self.project.timeline, block_t0, block_t1) {
                media_pool.mix_audio_block(
                    self.project,
                    self.settings.sample_rate,
                    self.audio_samples_emitted,
                    frame_audio_count,
                    &mut self.audio_clip_scratch,
                    &mut self.audio_buf[..needed],
                    self.cancel,
                )?;
            } else {
                self.audio_buf[..needed].fill(0.0);
            }
            encoder.write_audio_interleaved(&self.audio_buf[..needed])?;
            if self.audio_clip_scratch.capacity() > 65_536 {
                self.audio_clip_scratch.clear();
                self.audio_clip_scratch.shrink_to(16_384);
            }
            self.audio_samples_emitted = target_samples;
            if (done_idx as u64).is_multiple_of(EVICT_INTERVAL_FRAMES) {
                media_pool.evict_finished_audio(self.lifetimes, block_t1);
            }
        }

        if self.progress_tx.is_some() {
            let done_n = done_idx as u64 + 1;
            let frac = done_n as f32 / self.total_frames as f32;
            let pct = (frac * 100.0) as u8;
            let now = Instant::now();
            if done_n == 1
                || done_n >= self.total_frames
                || pct != self.last_progress_pct
                || now.duration_since(self.last_progress_sent)
                    >= Duration::from_millis(PROGRESS_THROTTLE_MS)
            {
                self.last_progress_sent = now;
                self.last_progress_pct = pct;
                let elapsed = self.t_start.elapsed().as_secs_f64();
                let eta = if done_n > 0 {
                    elapsed * (self.total_frames.saturating_sub(done_n) as f64 / done_n as f64)
                } else {
                    0.0
                };
                self.send_progress(done_n, frac, eta, false);
            }
        }
        Ok(())
    }
}

struct StagedCaptionSidecars {
    entries: Vec<(&'static str, PathBuf, PathBuf, TempFileGuard)>,
}

impl StagedCaptionSidecars {
    fn commit(self) -> Result<(), ExportError> {
        let mut committed: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
        for (kind, dst, tmp, mut guard) in self.entries {
            let backup = if dst.exists() {
                let bak = temp_export_path(&dst);
                if let Err(e) = rename_with_retry(&dst, &bak) {
                    tracing::error!(
                        "failed to stage backup of existing {kind} sidecar {}: {e}",
                        dst.display()
                    );
                    rollback_sidecars(committed);
                    return Err(ExportError::Io(e));
                }
                Some(bak)
            } else {
                None
            };

            if let Err(e) = rename_with_retry(&tmp, &dst) {
                tracing::error!("failed to commit {kind} sidecar to {}: {e}", dst.display());
                if let Some(bak) = backup
                    && let Err(re) = rename_with_retry(&bak, &dst)
                {
                    tracing::error!(
                        "failed to restore backup {} for {kind} sidecar {}: {re}",
                        bak.display(),
                        dst.display()
                    );
                }
                rollback_sidecars(committed);
                return Err(ExportError::Io(e));
            }
            guard.disarm();
            committed.push((dst, backup));
        }

        for (_, backup) in committed {
            if let Some(bak) = backup
                && let Err(e) = std::fs::remove_file(&bak)
            {
                tracing::warn!("failed to remove sidecar backup {}: {e}", bak.display());
            }
        }
        Ok(())
    }
}

fn rollback_sidecars(committed: Vec<(PathBuf, Option<PathBuf>)>) {
    for (dst, backup) in committed.into_iter().rev() {
        match backup {
            Some(bak) => {
                if let Err(e) = std::fs::remove_file(&dst) {
                    tracing::warn!(
                        "failed to remove committed sidecar {} during rollback: {e}",
                        dst.display()
                    );
                }
                if let Err(e) = rename_with_retry(&bak, &dst) {
                    tracing::error!(
                        "failed to restore sidecar backup {} to {}: {e}",
                        bak.display(),
                        dst.display()
                    );
                }
            }
            None => {
                if let Err(e) = std::fs::remove_file(&dst) {
                    tracing::warn!(
                        "failed to remove sidecar {} during rollback: {e}",
                        dst.display()
                    );
                }
            }
        }
    }
}

fn stage_caption_sidecars(
    project: &Project,
    settings: &ExportSettings,
) -> Result<StagedCaptionSidecars, ExportError> {
    let mut entries = Vec::new();
    if project.timeline.captions.is_empty() {
        return Ok(StagedCaptionSidecars { entries });
    }
    if settings.export_srt_sidecar {
        let srt_text = kadr_core::format_srt(&project.timeline.captions);
        if !srt_text.trim().is_empty() {
            let srt_path = settings.output_path.with_extension("srt");
            match stage_temp_file_synced(&srt_path, srt_text.as_bytes()) {
                Ok((tmp, guard)) => entries.push(("SRT", srt_path, tmp, guard)),
                Err(e) => {
                    tracing::error!(
                        "failed to stage SRT sidecar for {}: {e}",
                        srt_path.display()
                    );
                    return Err(ExportError::Io(e));
                }
            }
        }
    }
    if settings.export_ass_sidecar {
        let appearance = effective_caption_appearance(project);
        let ass_text = kadr_core::format_ass_with_appearance(
            &project.timeline.captions,
            settings.width,
            settings.height,
            &appearance,
        );
        if ass_text.lines().any(|line| line.starts_with("Dialogue:")) {
            let ass_path = settings.output_path.with_extension("ass");
            match stage_temp_file_synced(&ass_path, ass_text.as_bytes()) {
                Ok((tmp, guard)) => entries.push(("ASS", ass_path, tmp, guard)),
                Err(e) => {
                    tracing::error!(
                        "failed to stage ASS sidecar for {}: {e}",
                        ass_path.display()
                    );
                    return Err(ExportError::Io(e));
                }
            }
        }
    }
    Ok(StagedCaptionSidecars { entries })
}

fn commit_output_and_sidecars(
    temp_path: &std::path::Path,
    output_path: &std::path::Path,
    temp_guard: &mut TempFileGuard,
    staged_sidecars: StagedCaptionSidecars,
) -> Result<(), ExportError> {
    let mut backup_path: Option<PathBuf> = None;
    if output_path.exists() {
        let seq = EXPORT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut bak_name = output_path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        bak_name.push(format!(".kadr-bak-{}-{seq}", std::process::id()));
        let bak = output_path.with_file_name(bak_name);
        match rename_with_retry(output_path, &bak) {
            Ok(()) => backup_path = Some(bak),
            Err(e) => tracing::warn!(
                "failed to back up existing output {} to {}: {e}",
                output_path.display(),
                bak.display()
            ),
        }
    }

    if let Err(e) = rename_with_retry(temp_path, output_path) {
        if let Some(bak) = backup_path.as_deref()
            && let Err(re) = rename_with_retry(bak, output_path)
        {
            tracing::error!(
                "failed to restore output backup {} to {}: {re}",
                bak.display(),
                output_path.display()
            );
        }
        return Err(ExportError::Io(e));
    }
    temp_guard.disarm();

    if let Err(e) = staged_sidecars.commit() {
        if let Err(rm_err) = std::fs::remove_file(output_path) {
            tracing::warn!(
                "failed to remove output {} during sidecar rollback: {rm_err}",
                output_path.display()
            );
        }
        if let Some(bak) = backup_path.as_deref()
            && let Err(re) = rename_with_retry(bak, output_path)
        {
            tracing::error!(
                "failed to restore output backup {} to {}: {re}",
                bak.display(),
                output_path.display()
            );
        }
        return Err(e);
    }

    if let Some(bak) = backup_path
        && let Err(e) = std::fs::remove_file(&bak)
    {
        tracing::warn!("failed to remove output backup {}: {e}", bak.display());
    }
    Ok(())
}

fn build_wav_header(sample_rate: u32, data_bytes: u32) -> Result<[u8; 44], ExportError> {
    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let block_align: u16 = channels * (bits_per_sample / 8);
    let byte_rate: u32 = sample_rate.checked_mul(block_align as u32).ok_or_else(|| {
        ExportError::InvalidSettings("sample_rate overflows WAV byte_rate".into())
    })?;
    let riff_size: u32 = 36u32.checked_add(data_bytes).ok_or_else(|| {
        ExportError::InvalidSettings("WAV output exceeds 4 GB RIFF container limit".into())
    })?;

    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&riff_size.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    hdr[22..24].copy_from_slice(&channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&block_align.to_le_bytes());
    hdr[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    Ok(hdr)
}

fn export_audio_only_wav(
    project: &Project,
    settings: &ExportSettings,
    cancel: &AtomicBool,
    progress_tx: Option<&Sender<ExportProgress>>,
    on_progress: Option<&(dyn Fn() + Send + Sync)>,
    mut last_progress: Option<&mut Option<ExportProgress>>,
) -> Result<(), ExportError> {
    let sr = settings.sample_rate;
    let sr_f64 = sr as f64;
    let dur = project.timeline.duration();
    let total_samples = ((dur.as_secs_f64() * sr_f64).ceil() as u64).max(1);
    let data_bytes_u64 = total_samples.checked_mul(4).ok_or_else(|| {
        ExportError::InvalidSettings("WAV output exceeds 4 GB RIFF container limit".into())
    })?;
    let data_bytes = u32::try_from(data_bytes_u64).map_err(|_| {
        ExportError::InvalidSettings("WAV output exceeds 4 GB RIFF container limit".into())
    })?;
    let header = build_wav_header(sr, data_bytes)?;

    let lifetimes = ExportLifetimes::compute(project);
    let mut media_pool = ExportMediaPool::new(1);

    let temp_path = temp_export_path(&settings.output_path);
    let mut temp_guard = TempFileGuard::new(temp_path.clone());
    if cancel.load(Ordering::Acquire) {
        return Err(ExportError::Cancelled);
    }

    let mut send_progress = |cur: u64, frac: f32, eta: f64, done: bool| {
        let prog = ExportProgress {
            current_frame: cur,
            total_frames: total_samples,
            fraction: frac,
            eta_secs: eta,
            encoder_name: Some("pcm_s16le (WAV)".into()),
            done,
            error: None,
        };
        if let Some(last) = last_progress.as_deref_mut() {
            *last = Some(prog.clone());
        }
        if let Some(tx) = progress_tx {
            let _ = tx.send(prog);
            if let Some(cb) = on_progress {
                cb();
            }
        }
    };

    tracing::info!(
        "starting audio-only WAV export {} Hz stereo ({} sample frames)",
        sr,
        total_samples
    );
    send_progress(0, 0.0, 0.0, false);

    {
        let file = std::fs::File::create(&temp_path)?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        writer.write_all(&header)?;

        let mut audio_buf = vec![0.0_f32; WAV_STREAM_BLOCK_FRAMES * 2];
        let mut clip_scratch: Vec<f32> = Vec::new();
        let mut pcm_bytes = Vec::with_capacity(WAV_STREAM_BLOCK_FRAMES * 4);
        let t_start = Instant::now();
        let mut last_progress = t_start
            .checked_sub(Duration::from_millis(PROGRESS_THROTTLE_MS))
            .unwrap_or(t_start);
        let mut last_progress_pct: u8 = u8::MAX;

        let mut pos: u64 = 0;
        let mut block_idx: u64 = 0;
        while pos < total_samples {
            if cancel.load(Ordering::Acquire) {
                return Err(ExportError::Cancelled);
            }
            let block_frames = (total_samples - pos).min(WAV_STREAM_BLOCK_FRAMES as u64) as usize;
            let needed = block_frames * 2;
            let block_t0 = samples_to_time_floor(pos, sr);
            let block_t1 = samples_to_time_ceil(pos + block_frames as u64, sr);

            if has_audible_audio_in_window(&project.timeline, block_t0, block_t1) {
                media_pool.mix_audio_block(
                    project,
                    sr,
                    pos,
                    block_frames,
                    &mut clip_scratch,
                    &mut audio_buf[..needed],
                    cancel,
                )?;
                if clip_scratch.capacity() > 65_536 {
                    clip_scratch.clear();
                    clip_scratch.shrink_to(16_384);
                }
                pcm_bytes.resize(needed * 2, 0);
                for (&sample, chunk) in audio_buf[..needed]
                    .iter()
                    .zip(pcm_bytes.as_chunks_mut::<2>().0.iter_mut())
                {
                    let clamped = if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    let s16 = (clamped * 32767.0) as i16;
                    chunk.copy_from_slice(&s16.to_le_bytes());
                }
                writer.write_all(&pcm_bytes)?;
            } else {
                writer.write_all(&SILENCE_PCM_BYTES[..needed * 2])?;
            }

            pos += block_frames as u64;
            if block_idx.is_multiple_of(EVICT_INTERVAL_FRAMES) {
                media_pool.evict_finished_audio(&lifetimes, block_t1);
            }
            block_idx += 1;

            if progress_tx.is_some() {
                let frac = pos as f32 / total_samples as f32;
                let pct = (frac * 100.0) as u8;
                let now = Instant::now();
                if pos >= total_samples
                    || pct != last_progress_pct
                    || now.duration_since(last_progress)
                        >= Duration::from_millis(PROGRESS_THROTTLE_MS)
                {
                    last_progress = now;
                    last_progress_pct = pct;
                    let elapsed = t_start.elapsed().as_secs_f64();
                    let eta = if pos > 0 {
                        elapsed * ((total_samples - pos) as f64 / pos as f64)
                    } else {
                        0.0
                    };
                    send_progress(pos, frac, eta, false);
                }
            }
        }

        writer.flush()?;
        writer.get_ref().sync_all()?;
    }

    if cancel.load(Ordering::Acquire) {
        return Err(ExportError::Cancelled);
    }
    let staged_sidecars = stage_caption_sidecars(project, settings)?;
    commit_output_and_sidecars(
        &temp_path,
        &settings.output_path,
        &mut temp_guard,
        staged_sidecars,
    )?;
    send_progress(total_samples, 1.0, 0.0, true);
    Ok(())
}

fn export_project_sync_inner(
    project: &Project,
    settings: &ExportSettings,
    cancel: &AtomicBool,
    progress_tx: Option<&Sender<ExportProgress>>,
    on_progress: Option<&(dyn Fn() + Send + Sync)>,
    last_progress: Option<&mut Option<ExportProgress>>,
) -> Result<(), ExportError> {
    settings.validate()?;
    if cancel.load(Ordering::Acquire) {
        return Err(ExportError::Cancelled);
    }
    validate_referenced_media(project, settings.audio_only_wav)?;

    if let Some(parent) = settings.output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    if settings.audio_only_wav {
        return export_audio_only_wav(
            project,
            settings,
            cancel,
            progress_tx,
            on_progress,
            last_progress,
        );
    }

    let dur = project.timeline.duration();
    let total_frames = dur.to_frame_ceil(settings.fps).max(1) as u64;

    let gpu = GpuContext::new_headless()?;
    let max_dim = gpu.device.limits().max_texture_dimension_2d;
    if settings.width > max_dim || settings.height > max_dim {
        return Err(ExportError::InvalidSettings(format!(
            "export dimensions {}x{} exceed GPU max texture dimension {}",
            settings.width, settings.height, max_dim
        )));
    }
    let precision = if settings.compact_vram {
        CompositorPrecision::Compact8Unorm
    } else {
        CompositorPrecision::Linear16Float
    };
    let mut compositor =
        Compositor::new_with_precision(gpu.clone(), settings.width, settings.height, precision);
    let burn_in_active = settings.burn_in_captions
        && !project.timeline.captions_hidden
        && !project.timeline.captions.is_empty();
    let mut caption_rasterizer = burn_in_active.then(caption_burnin::CaptionRasterizer::new);
    let mut yuv_rb = YuvReadbackGuard::new(
        &gpu,
        if settings.force_cpu_yuv_readback || burn_in_active {
            None
        } else {
            YuvReadback::try_new(&gpu.device)
        },
    );
    let mut rgba_rb = RgbaReadback::new();
    let mut rgba_buf: Vec<u8> = Vec::new();
    if yuv_rb.is_none() && !settings.force_cpu_yuv_readback && !burn_in_active {
        tracing::warn!(
            "GPU adapter lacks compute storage buffer limits for YuvReadback; falling back to RGBA8 readback + CPU YUV420P conversion"
        );
    }

    let codec_cfg = ExportCodecConfig {
        width: settings.width,
        height: settings.height,
        fps: settings.fps,
        sample_rate: settings.sample_rate,
        crf: settings.crf,
        bitrate_kbps: settings.bitrate_kbps,
        preset: settings.video_preset.clone(),
        encoder_preference: settings.encoder_preference.clone(),
    };
    // Stage into a unique temporary file in the target directory so cancelling or failing never
    // leaves a corrupted output or overwrites an existing file. Declared before `encoder` so
    // LIFO drop order closes the encoder file handle before `TempFileGuard` removes it.
    let temp_path = temp_export_path(&settings.output_path);
    let mut temp_guard = TempFileGuard::new(temp_path.clone());
    if cancel.load(Ordering::Acquire) {
        return Err(ExportError::Cancelled);
    }
    let mut encoder = Mp4Encoder::create(&temp_path, &codec_cfg)?;
    let opened_encoder = encoder.encoder_name().to_string();
    tracing::info!(
        "starting export {}x{}@{} using {} (hw_decode={}, burn_in_captions={})",
        settings.width,
        settings.height,
        settings.fps.as_f64(),
        opened_encoder,
        settings.hw_decode,
        burn_in_active,
    );

    let lifetimes = ExportLifetimes::compute(project);
    let export_canvas_settings = SequenceSettings {
        width: settings.width,
        height: settings.height,
        fps: settings.fps,
        sample_rate: settings.sample_rate,
    };
    let mut media_pool = ExportMediaPool::new(max_dim);
    let mut emitter = FrameEmitter::new(
        project,
        settings,
        &lifetimes,
        cancel,
        total_frames,
        opened_encoder,
        progress_tx,
        on_progress,
        last_progress,
    );
    emitter.send_progress(0, 0.0, 0.0, false);

    let eff_caption_appearance = effective_caption_appearance(project);
    let mut yuv_planes = Yuv420pPlanes::default();
    let mut owned_layers: Vec<DecodedLayerMeta> = Vec::with_capacity(8);
    let mut render_layers_storage: Vec<RenderLayer<'static>> = Vec::with_capacity(8);
    let mut last_submitted_fp: Option<FrameFingerprint> = None;
    let mut last_yuv_planes_valid = false;
    let mut last_clip_set_sig: Option<u64> = None;

    for frame_idx in 0..total_frames {
        if cancel.load(Ordering::Acquire) {
            drop(encoder);
            return Err(ExportError::Cancelled);
        }

        if let Some(rb) = yuv_rb.as_mut()
            && rb.pending_len() >= rb.capacity()
            && let Some(done_idx) = rb.collect_oldest_into(&gpu, &mut yuv_planes)?
        {
            emitter.emit_frame(done_idx, &yuv_planes, &mut encoder, &mut media_pool)?;
        }

        let t = Time::from_frames(frame_idx as i64, settings.fps);
        media_pool.collect_frame_layers(
            project,
            settings,
            &export_canvas_settings,
            &lifetimes,
            t,
            cancel,
            &mut owned_layers,
        )?;
        let active_caption = if burn_in_active {
            project.timeline.caption_at(t)
        } else {
            None
        };
        let caption_overlay = active_caption.map(|c| (c, &eff_caption_appearance, t));
        let (fp, clip_set_sig) = compute_frame_fingerprint(&owned_layers, caption_overlay);

        let mut reused_cached = false;
        if last_submitted_fp == Some(fp) {
            if let Some(rb) = yuv_rb.as_mut() {
                while rb.pending_len() > 0 {
                    if cancel.load(Ordering::Acquire) {
                        drop(encoder);
                        return Err(ExportError::Cancelled);
                    }
                    if let Some(done_idx) = rb.collect_oldest_into(&gpu, &mut yuv_planes)? {
                        emitter.emit_frame(done_idx, &yuv_planes, &mut encoder, &mut media_pool)?;
                        last_yuv_planes_valid = true;
                    }
                }
            }
            if last_yuv_planes_valid {
                emitter.emit_frame(frame_idx as i64, &yuv_planes, &mut encoder, &mut media_pool)?;
                reused_cached = true;
            }
        }

        if !reused_cached {
            let v_static = std::mem::take(&mut render_layers_storage);
            // SAFETY: `v_static` is empty (len == 0), so no references of any lifetime exist inside it.
            let mut render_layers: Vec<RenderLayer<'_>> = unsafe { std::mem::transmute(v_static) };
            fill_render_layers(&owned_layers, &mut render_layers);

            if let Some(rb) = yuv_rb.as_mut() {
                compositor.render_and_enqueue_yuv(
                    rb,
                    settings.width,
                    settings.height,
                    &render_layers,
                    frame_idx as i64,
                )?;
                last_submitted_fp = Some(fp);
                last_yuv_planes_valid = false;
            } else {
                let (tex, _) =
                    compositor.render_to_preview(settings.width, settings.height, &render_layers);
                rgba_rb.readback_into(&gpu, tex, settings.width, settings.height, &mut rgba_buf)?;
                if let (Some(rasterizer), Some(cue)) = (caption_rasterizer.as_mut(), active_caption)
                {
                    rasterizer.draw_caption_on_rgba(
                        &mut rgba_buf,
                        settings.width,
                        settings.height,
                        cue,
                        &eff_caption_appearance,
                        t,
                    );
                }
                rgba8_to_yuv420p_bt709(&rgba_buf, settings.width, settings.height, &mut yuv_planes);
                emitter.emit_frame(frame_idx as i64, &yuv_planes, &mut encoder, &mut media_pool)?;
                last_submitted_fp = Some(fp);
                last_yuv_planes_valid = true;
            }

            render_layers.clear();
            // SAFETY: `render_layers` is empty (len == 0), so no references to `owned_layers` remain.
            render_layers_storage = unsafe {
                std::mem::transmute::<
                    Vec<kadr_render::RenderLayer<'_>>,
                    Vec<kadr_render::RenderLayer<'_>>,
                >(render_layers)
            };
        }

        if frame_idx.is_multiple_of(EVICT_INTERVAL_FRAMES)
            || last_clip_set_sig != Some(clip_set_sig)
        {
            media_pool.evict_finished_video(&lifetimes, t);
            last_clip_set_sig = Some(clip_set_sig);
        }
    }

    if let Some(rb) = yuv_rb.as_mut() {
        while rb.pending_len() > 0 {
            if cancel.load(Ordering::Acquire) {
                drop(encoder);
                return Err(ExportError::Cancelled);
            }
            if let Some(done_idx) = rb.collect_oldest_into(&gpu, &mut yuv_planes)? {
                emitter.emit_frame(done_idx, &yuv_planes, &mut encoder, &mut media_pool)?;
            }
        }
    }

    if cancel.load(Ordering::Acquire) {
        drop(encoder);
        return Err(ExportError::Cancelled);
    }

    encoder.finish()?;
    if cancel.load(Ordering::Acquire) {
        return Err(ExportError::Cancelled);
    }
    let staged_sidecars = stage_caption_sidecars(project, settings)?;
    commit_output_and_sidecars(
        &temp_path,
        &settings.output_path,
        &mut temp_guard,
        staged_sidecars,
    )?;
    emitter.send_progress(total_frames, 1.0, 0.0, true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_file_atomic_replaces_cleanly_without_leftover_part_files() {
        let dir = std::env::temp_dir().join(format!(
            "kadr_srt_atomic_{}_{}",
            std::process::id(),
            EXPORT_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let srt_path = dir.join("clip.srt");

        write_file_atomic(&srt_path, b"1\n00:00:00,000 --> 00:00:01,000\nFirst\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&srt_path).unwrap(),
            "1\n00:00:00,000 --> 00:00:01,000\nFirst\n"
        );

        write_file_atomic(&srt_path, b"1\n00:00:00,000 --> 00:00:02,000\nSecond\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&srt_path).unwrap(),
            "1\n00:00:00,000 --> 00:00:02,000\nSecond\n"
        );

        let leftover_parts: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".part."))
            .collect();
        assert!(
            leftover_parts.is_empty(),
            "leftover temp files: {leftover_parts:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_file_atomic_returns_error_when_parent_missing() {
        let missing_path = std::env::temp_dir()
            .join(format!(
                "kadr_missing_dir_{}_{}",
                std::process::id(),
                EXPORT_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
            ))
            .join("out.srt");
        let err = write_file_atomic(&missing_path, b"test").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn export_presets_apply_expected_dimensions_fps_and_wav_flag() {
        let mut settings = ExportSettings::default();
        assert!(!settings.export_ass_sidecar);
        assert!(!settings.audio_only_wav);
        assert_eq!(ExportPreset::ALL.len(), 7);

        ExportPreset::YouTube1080p60.apply(&mut settings);
        assert_eq!((settings.width, settings.height), (1920, 1080));
        assert_eq!(settings.fps, Rational::fps(60, 1));
        assert!(!settings.audio_only_wav);

        ExportPreset::YouTube4K.apply(&mut settings);
        assert_eq!((settings.width, settings.height), (3840, 2160));
        assert_eq!(settings.fps, Rational::fps(30, 1));

        ExportPreset::VerticalShorts1080x1920.apply(&mut settings);
        assert_eq!((settings.width, settings.height), (1080, 1920));

        ExportPreset::Square1080.apply(&mut settings);
        assert_eq!((settings.width, settings.height), (1080, 1080));

        ExportPreset::Web720p.apply(&mut settings);
        assert_eq!((settings.width, settings.height), (1280, 720));

        ExportPreset::AudioOnlyWav.apply(&mut settings);
        assert!(settings.audio_only_wav);
        assert!(!ExportPreset::AudioOnlyWav.name().is_empty());

        ExportPreset::Custom.apply(&mut settings);
        assert!(
            !settings.audio_only_wav,
            "switching back to ExportPreset::Custom must clear audio_only_wav"
        );
    }

    #[test]
    fn build_wav_header_and_empty_timeline_wav_edge_cases() {
        let hdr = build_wav_header(48_000, 192_000).unwrap();
        assert_eq!(&hdr[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]),
            36 + 192_000
        );
        assert_eq!(&hdr[8..12], b"WAVE");
        assert_eq!(
            u32::from_le_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]),
            48_000
        );
        assert_eq!(
            u32::from_le_bytes([hdr[28], hdr[29], hdr[30], hdr[31]]),
            192_000
        );
        assert_eq!(u16::from_le_bytes([hdr[32], hdr[33]]), 4);
        assert_eq!(u16::from_le_bytes([hdr[34], hdr[35]]), 16);
        assert_eq!(&hdr[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes([hdr[40], hdr[41], hdr[42], hdr[43]]),
            192_000
        );

        let dir = std::env::temp_dir().join(format!(
            "kadr_empty_wav_{}_{}",
            std::process::id(),
            EXPORT_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wav_path = dir.join("empty.wav");

        let proj = Project::new("empty_wav");
        let mut settings = ExportSettings::from_project(&proj, wav_path.clone());
        ExportPreset::AudioOnlyWav.apply(&mut settings);
        settings.export_srt_sidecar = true;
        settings.export_ass_sidecar = true;

        let cancel = AtomicBool::new(false);
        export_project_sync(&proj, &settings, &cancel, None).unwrap();

        let bytes = std::fs::read(&wav_path).unwrap();
        assert_eq!(
            bytes.len(),
            48,
            "empty timeline must produce 44B header + 4B (1 frame) silence"
        );
        assert_eq!(
            u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            40
        );
        assert_eq!(
            u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
            4
        );
        assert!(!wav_path.with_extension("srt").exists());
        assert!(!wav_path.with_extension("ass").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn downsample_yuv420_to_rgba_preview_guards_and_converts() {
        let mut out = vec![42u8; 16];
        downsample_yuv420_to_rgba_preview(&[], &[], &[], 0, 4, 2, 2, &mut out);
        assert!(out.is_empty());

        let y = vec![235u8; 4 * 4];
        let u = vec![128u8; 2 * 2];
        let v = vec![128u8; 2 * 2];
        downsample_yuv420_to_rgba_preview(&y, &u, &v, 4, 4, 2, 2, &mut out);
        assert_eq!(out.len(), 2 * 2 * 4);
        assert_eq!(&out[0..4], &[255, 255, 255, 255]);

        // Short plane slice must clear without panicking.
        downsample_yuv420_to_rgba_preview(&y[..3], &u, &v, 4, 4, 2, 2, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn export_chunk_manifest_roundtrip_atomic() {
        let dir = std::env::temp_dir().join(format!(
            "kadr_manifest_{}_{}",
            std::process::id(),
            EXPORT_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let manifest_path = dir.join("export.manifest");

        let mut manifest = ExportChunkManifest::new(dir.join("out.mp4"), 1920, 1080, 300, 60);
        manifest.mark_chunk_completed(2);
        manifest.mark_chunk_completed(0);
        manifest.mark_chunk_completed(2);
        manifest.save_manifest_atomic(&manifest_path).unwrap();

        let loaded = ExportChunkManifest::load_manifest(&manifest_path).unwrap();
        assert_eq!(loaded, manifest);
        assert!(loaded.is_chunk_completed(0));
        assert!(!loaded.is_chunk_completed(1));
        assert!(loaded.is_chunk_completed(2));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn caption_burnin_rasterizes_all_styles_and_advances_active_word() {
        let mut rasterizer = caption_burnin::CaptionRasterizer::new();
        let cue = CaptionCue::with_words(
            Time::from_secs_f64(0.0),
            Time::from_secs_f64(2.0),
            "Привет мир!\nSecond line",
            vec![
                kadr_core::CaptionWord {
                    text: "Привет".into(),
                    start: Time::from_secs_f64(0.0),
                    end: Time::from_secs_f64(0.8),
                },
                kadr_core::CaptionWord {
                    text: "мир!".into(),
                    start: Time::from_secs_f64(0.8),
                    end: Time::from_secs_f64(1.4),
                },
                kadr_core::CaptionWord {
                    text: "Second".into(),
                    start: Time::from_secs_f64(1.4),
                    end: Time::from_secs_f64(1.7),
                },
                kadr_core::CaptionWord {
                    text: "line".into(),
                    start: Time::from_secs_f64(1.7),
                    end: Time::from_secs_f64(2.0),
                },
            ],
        );

        let (w, h) = (640u32, 360u32);
        for &style in CaptionStyle::ALL {
            let appearance = CaptionAppearance {
                style,
                ..CaptionAppearance::default()
            };
            let mut frame_t0 = vec![0u8; (w * h * 4) as usize];
            rasterizer.draw_caption_on_rgba(
                &mut frame_t0,
                w,
                h,
                &cue,
                &appearance,
                Time::from_secs_f64(0.1),
            );
            assert!(
                frame_t0.iter().any(|&b| b != 0),
                "style {style:?} must paint visible pixels"
            );

            if matches!(
                style,
                CaptionStyle::KaraokeHighlight | CaptionStyle::BoldBox
            ) {
                let mut frame_t1 = vec![0u8; (w * h * 4) as usize];
                rasterizer.draw_caption_on_rgba(
                    &mut frame_t1,
                    w,
                    h,
                    &cue,
                    &appearance,
                    Time::from_secs_f64(1.0),
                );
                assert_ne!(
                    frame_t0, frame_t1,
                    "style {style:?} should highlight different words at t=0.1s vs t=1.0s"
                );
            }
        }
    }

    #[test]
    fn styled_ass_sidecar_uses_project_caption_style() {
        let dir = std::env::temp_dir().join(format!(
            "kadr_styled_ass_{}_{}",
            std::process::id(),
            EXPORT_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let out_wav = dir.join("out.wav");

        let mut proj = Project::new("styled_ass");
        proj.timeline.caption_style = CaptionStyle::KaraokeHighlight;
        proj.timeline.captions.push(CaptionCue::new(
            Time::ZERO,
            Time::from_secs_f64(2.0),
            "Hello karaoke",
        ));

        let mut settings = ExportSettings::from_project(&proj, out_wav.clone());
        ExportPreset::AudioOnlyWav.apply(&mut settings);
        settings.export_ass_sidecar = true;
        settings.export_srt_sidecar = true;

        let cancel = AtomicBool::new(false);
        export_project_sync(&proj, &settings, &cancel, None).unwrap();

        let ass = std::fs::read_to_string(out_wav.with_extension("ass")).unwrap();
        assert!(ass.contains("\\kf"), "expected karaoke ASS tags in: {ass}");
        assert!(out_wav.with_extension("srt").is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
