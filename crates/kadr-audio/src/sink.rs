use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;
use thiserror::Error;

/// Default ring buffer capacity in interleaved f32 samples (~0.5 s at 48 kHz stereo).
const RING_SAMPLES: usize = 48_000;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("no default audio output device available")]
    NoOutputDevice,
    #[error("cpal error: {0}")]
    Cpal(#[from] cpal::Error),
}

pub trait AudioSink: Send {
    fn sample_rate(&self) -> u32;
    fn played_samples(&self) -> u64;
    fn set_playing(&mut self, playing: bool);
    fn reset_clock(&mut self, sample_pos: u64);
    fn take_producer(&mut self) -> Option<Producer<f32>>;
    /// Advances software clock and drains queued samples (used by `NullSink`).
    fn advance(&mut self) {}
}

pub struct CpalSink {
    stream: cpal::Stream,
    sample_rate: u32,
    played_samples: Arc<AtomicU64>,
    playing: Arc<AtomicBool>,
    flush_requested: Arc<AtomicBool>,
    producer: Option<Producer<f32>>,
}

impl CpalSink {
    pub fn new(_preferred_sample_rate: u32) -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or(AudioError::NoOutputDevice)?;
        let default_cfg = device.default_output_config()?;
        let sample_rate = default_cfg.sample_rate();
        let channels = (default_cfg.channels() as usize).max(1);
        let sample_format = default_cfg.sample_format();
        let config = default_cfg.config();

        let ring_samples = ((sample_rate as usize).max(44_100)) & !1;
        let (producer, consumer): (Producer<f32>, Consumer<f32>) = RingBuffer::new(ring_samples);
        let played_samples = Arc::new(AtomicU64::new(0));
        let playing = Arc::new(AtomicBool::new(false));
        let flush_requested = Arc::new(AtomicBool::new(false));

        let stream = match sample_format {
            cpal::SampleFormat::F32 => build_stream_for_format::<f32>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&flush_requested),
            )?,
            cpal::SampleFormat::I16 => build_stream_for_format::<i16>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&flush_requested),
            )?,
            cpal::SampleFormat::U16 => build_stream_for_format::<u16>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&flush_requested),
            )?,
            cpal::SampleFormat::I32 => build_stream_for_format::<i32>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&flush_requested),
            )?,
            cpal::SampleFormat::F64 => build_stream_for_format::<f64>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&flush_requested),
            )?,
            _ => build_stream_for_format::<f32>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&flush_requested),
            )?,
        };
        stream.play()?;

        Ok(Self {
            stream,
            sample_rate,
            played_samples,
            playing,
            flush_requested,
            producer: Some(producer),
        })
    }
}

#[inline]
fn next_ring_sample(s1: &[f32], s2: &[f32], cursor: &mut usize) -> f32 {
    let i = *cursor;
    *cursor += 1;
    if i < s1.len() {
        s1[i]
    } else {
        s2[i - s1.len()]
    }
}

fn build_stream_for_format<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    mut consumer: Consumer<f32>,
    played_cb: Arc<AtomicU64>,
    playing_cb: Arc<AtomicBool>,
    flush_cb: Arc<AtomicBool>,
) -> Result<cpal::Stream, AudioError>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let stream = device.build_output_stream(
        *config,
        move |data: &mut [T], _| {
            if flush_cb.swap(false, Ordering::AcqRel) {
                let avail = consumer.slots();
                if avail > 0
                    && let Ok(chunk) = consumer.read_chunk(avail)
                {
                    chunk.commit_all();
                }
            }
            if !playing_cb.load(Ordering::Acquire) {
                data.fill(T::EQUILIBRIUM);
                return;
            }
            let out_frames = data.len() / channels;
            let avail_frames = (consumer.slots() / 2).min(out_frames);
            if avail_frames > 0
                && let Ok(chunk) = consumer.read_chunk(avail_frames * 2)
            {
                {
                    let (s1, s2) = chunk.as_slices();
                    let mut cursor = 0usize;
                    for f in 0..avail_frames {
                        let l = next_ring_sample(s1, s2, &mut cursor);
                        let r = next_ring_sample(s1, s2, &mut cursor);
                        let base = f * channels;
                        if channels == 1 {
                            data[base] = T::from_sample((l + r) * 0.5);
                        } else {
                            data[base] = T::from_sample(l);
                            data[base + 1] = T::from_sample(r);
                            for c in 2..channels {
                                data[base + c] = T::EQUILIBRIUM;
                            }
                        }
                    }
                }
                chunk.commit_all();
            }
            data[avail_frames * channels..].fill(T::EQUILIBRIUM);
            if avail_frames > 0 {
                played_cb.fetch_add(avail_frames as u64, Ordering::Release);
            }
        },
        |err| {
            tracing::warn!("cpal output stream error: {err}");
        },
        None,
    )?;
    Ok(stream)
}

impl AudioSink for CpalSink {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn played_samples(&self) -> u64 {
        self.played_samples.load(Ordering::Acquire)
    }

    fn set_playing(&mut self, playing: bool) {
        self.playing.store(playing, Ordering::Release);
        if playing {
            let _ = self.stream.play();
        }
    }

    fn reset_clock(&mut self, sample_pos: u64) {
        self.played_samples.store(sample_pos, Ordering::Release);
        self.flush_requested.store(true, Ordering::Release);
    }

    fn take_producer(&mut self) -> Option<Producer<f32>> {
        self.producer.take()
    }
}

/// Software fallback sink for headless environments, tests, and systems without an audio device.
pub struct NullSink {
    sample_rate: u32,
    base_samples: u64,
    playing: bool,
    started_at: Option<Instant>,
    producer: Option<Producer<f32>>,
    consumer: Consumer<f32>,
}

impl NullSink {
    pub fn new(sample_rate: u32) -> Self {
        let (producer, consumer) = RingBuffer::new(RING_SAMPLES);
        Self {
            sample_rate,
            base_samples: 0,
            playing: false,
            started_at: None,
            producer: Some(producer),
            consumer,
        }
    }

    fn current_samples(&self) -> u64 {
        match (self.playing, self.started_at) {
            (true, Some(t0)) => {
                let elapsed = t0.elapsed().as_secs_f64();
                self.base_samples + (elapsed * self.sample_rate as f64).round() as u64
            }
            _ => self.base_samples,
        }
    }

    fn drain_consumer(&mut self) {
        let avail = self.consumer.slots();
        if avail > 0
            && let Ok(chunk) = self.consumer.read_chunk(avail)
        {
            chunk.commit_all();
        }
    }
}

impl AudioSink for NullSink {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn played_samples(&self) -> u64 {
        self.current_samples()
    }

    fn set_playing(&mut self, playing: bool) {
        if self.playing == playing {
            return;
        }
        if playing {
            self.started_at = Some(Instant::now());
            self.playing = true;
        } else {
            self.base_samples = self.current_samples();
            self.started_at = None;
            self.playing = false;
        }
    }

    fn reset_clock(&mut self, sample_pos: u64) {
        self.base_samples = sample_pos;
        if self.playing {
            self.started_at = Some(Instant::now());
        }
        self.drain_consumer();
    }

    fn take_producer(&mut self) -> Option<Producer<f32>> {
        self.producer.take()
    }

    fn advance(&mut self) {
        self.drain_consumer();
    }
}
