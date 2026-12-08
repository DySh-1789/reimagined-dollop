use crossbeam_channel::{Receiver, Sender, unbounded};
use kadr_audio::render_timeline_audio_block;
use kadr_core::{ActiveVideoSource, MediaId, Project, Rational, Time, VideoFrame};
use kadr_media::{
    ExportCodecConfig, MediaError, Mp4Encoder, VideoDecoder, decode_audio_full, load_image_frame,
};
use kadr_render::{Compositor, GpuContext, LayerClipInput, RenderError, RenderLayer, YuvReadback};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Instant;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ExportError {
    #[error("media error: {0}")]
    Media(#[from] MediaError),
    #[error("render error: {0}")]
    Render(#[from] RenderError),
    #[error("export cancelled by user")]
    Cancelled,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ExportPreset {
    P1080_30,
    P1080_60,
    Uhd4k30,
    Vertical1080x1920,
    Custom,
}

impl ExportPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::P1080_30 => "1080p 30fps (1920x1080)",
            Self::P1080_60 => "1080p 60fps (1920x1080)",
            Self::Uhd4k30 => "4K UHD 30fps (3840x2160)",
            Self::Vertical1080x1920 => "Vertical 9:16 30fps (1080x1920)",
            Self::Custom => "Custom",
        }
    }

    pub fn spec(self) -> Option<(u32, u32, Rational)> {
        match self {
            Self::P1080_30 => Some((1920, 1080, Rational::fps(30, 1))),
            Self::P1080_60 => Some((1920, 1080, Rational::fps(60, 1))),
            Self::Uhd4k30 => Some((3840, 2160, Rational::fps(30, 1))),
            Self::Vertical1080x1920 => Some((1080, 1920, Rational::fps(30, 1))),
            Self::Custom => None,
        }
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
}

impl ExportSettings {
    pub fn from_project(project: &Project, output_path: PathBuf) -> Self {
        let def = ExportCodecConfig::default();
        Self {
            output_path,
            preset: ExportPreset::Custom,
            width: project.settings.width,
            height: project.settings.height,
            fps: project.settings.fps,
            sample_rate: project.settings.sample_rate,
            crf: def.crf,
            bitrate_kbps: def.bitrate_kbps,
            video_preset: def.preset,
            encoder_preference: def.encoder_preference,
        }
    }

    pub fn apply_preset(&mut self, preset: ExportPreset) {
        self.preset = preset;
        if let Some((w, h, fps)) = preset.spec() {
            self.width = w;
            self.height = h;
            self.fps = fps;
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExportProgress {
    pub current_frame: u64,
    pub total_frames: u64,
    pub fraction: f32,
    pub eta_secs: f64,
    pub done: bool,
    pub error: Option<String>,
}

pub struct ExportHandle {
    pub progress_rx: Receiver<ExportProgress>,
    pub cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<Result<(), ExportError>>>,
}

impl ExportHandle {
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn join(mut self) -> Result<(), ExportError> {
        match self.join.take() {
            Some(j) => j.join().unwrap_or(Err(ExportError::Cancelled)),
            None => Ok(()),
        }
    }
}

pub fn spawn_export(project: Project, settings: ExportSettings) -> ExportHandle {
    let (tx, rx) = unbounded();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel);

    let join = thread::Builder::new()
        .name("kadr-export".into())
        .spawn(move || {
            let res = export_project_sync(&project, &settings, &cancel_bg, Some(&tx));
            if let Err(ref e) = res {
                let _ = tx.send(ExportProgress {
                    current_frame: 0,
                    total_frames: 1,
                    fraction: 0.0,
                    eta_secs: 0.0,
                    done: true,
                    error: Some(e.to_string()),
                });
            }
            res
        })
        .expect("spawn export thread");

    ExportHandle {
        progress_rx: rx,
        cancel,
        join: Some(join),
    }
}

pub fn export_project_sync(
    project: &Project,
    settings: &ExportSettings,
    cancel: &AtomicBool,
    progress_tx: Option<&Sender<ExportProgress>>,
) -> Result<(), ExportError> {
    if let Some(parent) = settings.output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let dur = project.timeline.duration();
    let total_frames = dur.to_frame_round(settings.fps).max(1) as u64;

    let gpu = GpuContext::new_headless()?;
    let mut compositor = Compositor::new(gpu.clone(), settings.width, settings.height);
    let mut yuv_rb = YuvReadback::new(&gpu.device);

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
    let mut encoder = Mp4Encoder::create(&settings.output_path, &codec_cfg)?;
    tracing::info!(
        "starting export {}x{}@{} using {}",
        settings.width,
        settings.height,
        settings.fps.as_f64(),
        encoder.encoder_name()
    );

    // Prepare video decoders, images, and audio PCM buffers for all assets in the project.
    let mut decoders: HashMap<(MediaId, usize), VideoDecoder> = HashMap::new();
    let mut images: HashMap<MediaId, Arc<VideoFrame>> = HashMap::new();
    let mut audio_pcm: HashMap<MediaId, Vec<f32>> = HashMap::new();

    for asset in project.media.assets.values() {
        if asset.is_image {
            images.insert(asset.id, load_image_frame(&asset.path)?);
        } else if let Some(v) = &asset.video {
            let dec = VideoDecoder::open(&asset.path, v.stream_index.0)?;
            decoders.insert((asset.id, v.stream_index.0), dec);
        }
        if let Some(a) = &asset.audio {
            let pcm = decode_audio_full(&asset.path, a.stream_index.0, settings.sample_rate)?;
            audio_pcm.insert(asset.id, pcm);
        }
    }

    let t_start = Instant::now();
    let mut audio_samples_emitted: u64 = 0;
    let mut audio_buf: Vec<f32> = Vec::new();
    let fps_f64 = settings.fps.as_f64();

    for frame_idx in 0..total_frames {
        if cancel.load(Ordering::Acquire) {
            return Err(ExportError::Cancelled);
        }

        let t = Time::from_frames(frame_idx as i64, settings.fps);
        let active_layers = project.timeline.active_video_layers_at(t);

        // Decode needed source frames before borrowing them into RenderLayer.
        enum DecodedLayerMeta {
            Single {
                frame: Arc<VideoFrame>,
                transform: kadr_core::Transform,
                base_rot: i32,
                opacity: f32,
                color_adjust: (f32, f32, f32),
            },
            Transition {
                left_frame: Arc<VideoFrame>,
                left_transform: kadr_core::Transform,
                left_rot: i32,
                left_opacity: f32,
                left_color: (f32, f32, f32),
                right_frame: Arc<VideoFrame>,
                right_transform: kadr_core::Transform,
                right_rot: i32,
                right_opacity: f32,
                right_color: (f32, f32, f32),
                progress: f32,
                kind: kadr_core::TransitionKind,
            },
        }

        let mut fetch_frame =
            |clip: &kadr_core::Clip, src_t: Time| -> Option<(Arc<VideoFrame>, i32)> {
                let asset = project.media.get(clip.source)?;
                let base_rot = asset.video.as_ref().map(|v| v.rotation_deg).unwrap_or(0);
                let vf = if asset.is_image {
                    images.get(&clip.source)?.clone()
                } else {
                    decoders
                        .get_mut(&(clip.source, clip.stream.0))?
                        .decode_at(src_t)
                        .ok()?
                };
                Some((vf, base_rot))
            };

        let mut owned_layers = Vec::with_capacity(active_layers.len());
        for layer in active_layers {
            match layer.source {
                ActiveVideoSource::Single { clip, source_time } => {
                    if let Some((frame, base_rot)) = fetch_frame(clip, source_time) {
                        owned_layers.push(DecodedLayerMeta::Single {
                            frame,
                            transform: clip.transform,
                            base_rot,
                            opacity: clip.opacity,
                            color_adjust: clip.color_adjust(),
                        });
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
                    if let (Some((lf, lr)), Some((rf, rr))) = (
                        fetch_frame(left_clip, left_source_time),
                        fetch_frame(right_clip, right_source_time),
                    ) {
                        owned_layers.push(DecodedLayerMeta::Transition {
                            left_frame: lf,
                            left_transform: left_clip.transform,
                            left_rot: lr,
                            left_opacity: left_clip.opacity,
                            left_color: left_clip.color_adjust(),
                            right_frame: rf,
                            right_transform: right_clip.transform,
                            right_rot: rr,
                            right_opacity: right_clip.opacity,
                            right_color: right_clip.color_adjust(),
                            progress,
                            kind,
                        });
                    }
                }
            }
        }

        let render_layers: Vec<RenderLayer<'_>> = owned_layers
            .iter()
            .map(|m| match m {
                DecodedLayerMeta::Single {
                    frame,
                    transform,
                    base_rot,
                    opacity,
                    color_adjust,
                } => RenderLayer::Single(LayerClipInput {
                    frame,
                    transform: *transform,
                    base_rotation_deg: *base_rot,
                    opacity: *opacity,
                    color_adjust: *color_adjust,
                }),
                DecodedLayerMeta::Transition {
                    left_frame,
                    left_transform,
                    left_rot,
                    left_opacity,
                    left_color,
                    right_frame,
                    right_transform,
                    right_rot,
                    right_opacity,
                    right_color,
                    progress,
                    kind,
                } => RenderLayer::Transition {
                    left: LayerClipInput {
                        frame: left_frame,
                        transform: *left_transform,
                        base_rotation_deg: *left_rot,
                        opacity: *left_opacity,
                        color_adjust: *left_color,
                    },
                    right: LayerClipInput {
                        frame: right_frame,
                        transform: *right_transform,
                        base_rotation_deg: *right_rot,
                        opacity: *right_opacity,
                        color_adjust: *right_color,
                    },
                    progress: *progress,
                    kind: *kind,
                },
            })
            .collect();

        compositor.render_linear(settings.width, settings.height, &render_layers);
        let planes = yuv_rb.convert_and_readback(
            &gpu,
            compositor.linear_view(),
            settings.width,
            settings.height,
        )?;
        encoder.write_video_yuv420(&planes.y, &planes.u, &planes.v, frame_idx as i64)?;

        // Sample-accurate audio chunk matching cumulative frame time
        let target_samples =
            (((frame_idx + 1) as f64 / fps_f64) * settings.sample_rate as f64).round() as u64;
        let frame_audio_count = target_samples.saturating_sub(audio_samples_emitted) as usize;
        if frame_audio_count > 0 {
            audio_buf.resize(frame_audio_count * 2, 0.0);
            render_timeline_audio_block(
                &project.timeline,
                settings.sample_rate,
                audio_samples_emitted,
                frame_audio_count,
                |id| audio_pcm.get(&id).map(Vec::as_slice),
                &mut audio_buf,
            );
            encoder.write_audio_interleaved(&audio_buf[..frame_audio_count * 2])?;
            audio_samples_emitted = target_samples;
        }

        if let Some(tx) = progress_tx {
            let done_n = frame_idx + 1;
            let frac = done_n as f32 / total_frames as f32;
            let elapsed = t_start.elapsed().as_secs_f64();
            let eta = if done_n > 0 {
                elapsed * ((total_frames - done_n) as f64 / done_n as f64)
            } else {
                0.0
            };
            let _ = tx.send(ExportProgress {
                current_frame: done_n,
                total_frames,
                fraction: frac,
                eta_secs: eta,
                done: false,
                error: None,
            });
        }
    }

    encoder.finish()?;

    if let Some(tx) = progress_tx {
        let _ = tx.send(ExportProgress {
            current_frame: total_frames,
            total_frames,
            fraction: 1.0,
            eta_secs: 0.0,
            done: true,
            error: None,
        });
    }
    Ok(())
}
