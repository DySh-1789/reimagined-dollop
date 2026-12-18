use crate::meter::AudioMeterState;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;
use thiserror::Error;

/// Default ring buffer capacity in interleaved f32 samples (~0.5 s at 48 kHz stereo).
#[allow(dead_code)]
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
    /// Lock-free real-time stereo VU / Peak audio meter updated directly by the sink.
    fn meter(&self) -> Arc<AudioMeterState>;
    /// Optional `(seek_gen, ack_gen)` pair: while `seek_gen != ack_gen`, the audio feeder
    /// must wait for the RT callback to finish draining stale samples before writing new audio.
    fn flush_gate(&self) -> Option<(Arc<AtomicU64>, Arc<AtomicU64>)> {
        None
    }
    /// Optional flag set when the underlying audio output stream fails or stalls so
    /// the audio feeder and sink clock stay consistent on flush-gate timeouts.
    fn stream_failed_flag(&self) -> Option<Arc<AtomicBool>> {
        None
    }
    /// Advances software clock and drains queued samples (used by `NullSink`).
    fn advance(&mut self) {}
}

const FLUSH_GATE_TIMEOUT_MS: u64 = 250;

pub struct CpalSink {
    stream: cpal::Stream,
    sample_rate: u32,
    played_samples: Arc<AtomicU64>,
    playing: Arc<AtomicBool>,
    seek_gen: Arc<AtomicU64>,
    ack_gen: Arc<AtomicU64>,
    pending_clock_pos: Arc<AtomicU64>,
    stream_failed: Arc<AtomicBool>,
    reset_at: Option<Instant>,
    fallback_clock_start: Option<(u64, Instant)>,
    meter: Arc<AudioMeterState>,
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
        let seek_gen = Arc::new(AtomicU64::new(0));
        let ack_gen = Arc::new(AtomicU64::new(0));
        let pending_clock_pos = Arc::new(AtomicU64::new(0));
        let stream_failed = Arc::new(AtomicBool::new(false));
        let meter = Arc::new(AudioMeterState::new());

        let stream = match sample_format {
            cpal::SampleFormat::F32 => build_stream_for_format::<f32>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&seek_gen),
                Arc::clone(&ack_gen),
                Arc::clone(&pending_clock_pos),
                Arc::clone(&stream_failed),
                Arc::clone(&meter),
            )?,
            cpal::SampleFormat::I16 => build_stream_for_format::<i16>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&seek_gen),
                Arc::clone(&ack_gen),
                Arc::clone(&pending_clock_pos),
                Arc::clone(&stream_failed),
                Arc::clone(&meter),
            )?,
            cpal::SampleFormat::U16 => build_stream_for_format::<u16>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&seek_gen),
                Arc::clone(&ack_gen),
                Arc::clone(&pending_clock_pos),
                Arc::clone(&stream_failed),
                Arc::clone(&meter),
            )?,
            cpal::SampleFormat::I32 => build_stream_for_format::<i32>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&seek_gen),
                Arc::clone(&ack_gen),
                Arc::clone(&pending_clock_pos),
                Arc::clone(&stream_failed),
                Arc::clone(&meter),
            )?,
            cpal::SampleFormat::F64 => build_stream_for_format::<f64>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&seek_gen),
                Arc::clone(&ack_gen),
                Arc::clone(&pending_clock_pos),
                Arc::clone(&stream_failed),
                Arc::clone(&meter),
            )?,
            _ => build_stream_for_format::<f32>(
                &device,
                &config,
                channels,
                consumer,
                Arc::clone(&played_samples),
                Arc::clone(&playing),
                Arc::clone(&seek_gen),
                Arc::clone(&ack_gen),
                Arc::clone(&pending_clock_pos),
                Arc::clone(&stream_failed),
                Arc::clone(&meter),
            )?,
        };
        stream.play()?;

        Ok(Self {
            stream,
            sample_rate,
            played_samples,
            playing,
            seek_gen,
            ack_gen,
            pending_clock_pos,
            stream_failed,
            reset_at: None,
            fallback_clock_start: None,
            meter,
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

#[allow(clippy::too_many_arguments)]
fn build_stream_for_format<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    mut consumer: Consumer<f32>,
    played_cb: Arc<AtomicU64>,
    playing_cb: Arc<AtomicBool>,
    seek_gen_cb: Arc<AtomicU64>,
    ack_gen_cb: Arc<AtomicU64>,
    pending_clock_cb: Arc<AtomicU64>,
    stream_failed_cb: Arc<AtomicBool>,
    meter_cb: Arc<AudioMeterState>,
) -> Result<cpal::Stream, AudioError>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let mut local_ack = 0u64;
    let sample_rate_f = config.sample_rate.max(1) as f32;
    let err_seek_gen = Arc::clone(&seek_gen_cb);
    let err_ack_gen = Arc::clone(&ack_gen_cb);
    let err_failed = Arc::clone(&stream_failed_cb);
    let stream = device.build_output_stream(
        *config,
        move |data: &mut [T], _| {
            if stream_failed_cb.load(Ordering::Relaxed) {
                stream_failed_cb.store(false, Ordering::Release);
            }
            let out_frames = data.len() / channels;
            let block_dt = out_frames.max(1) as f32 / sample_rate_f;
            let target_gen = seek_gen_cb.load(Ordering::Acquire);
            if target_gen > local_ack {
                let acked = ack_gen_cb.load(Ordering::Acquire);
                let avail = consumer.slots();
                if avail > 0
                    && let Ok(chunk) = consumer.read_chunk(avail)
                {
                    chunk.commit_all();
                }
                let pending = pending_clock_cb.load(Ordering::Acquire);
                if target_gen > acked {
                    played_cb.store(pending, Ordering::Release);
                } else {
                    played_cb.fetch_max(pending, Ordering::AcqRel);
                }
                local_ack = target_gen;
                ack_gen_cb.fetch_max(target_gen, Ordering::AcqRel);
            }
            if !playing_cb.load(Ordering::Acquire) {
                data.fill(T::EQUILIBRIUM);
                meter_cb.decay_silence_dt(block_dt);
                return;
            }
            if seek_gen_cb.load(Ordering::Acquire) != local_ack {
                data.fill(T::EQUILIBRIUM);
                meter_cb.decay_silence_dt(block_dt);
                return;
            }
            let avail_frames = (consumer.slots() / 2).min(out_frames);
            let mut pk_l = 0.0_f32;
            let mut pk_r = 0.0_f32;
            let mut sum_sq_l = 0.0_f32;
            let mut sum_sq_r = 0.0_f32;
            if avail_frames > 0
                && let Ok(chunk) = consumer.read_chunk(avail_frames * 2)
            {
                {
                    let (s1, s2) = chunk.as_slices();
                    let mut cursor = 0usize;
                    for f in 0..avail_frames {
                        let raw_l = next_ring_sample(s1, s2, &mut cursor);
                        let raw_r = next_ring_sample(s1, s2, &mut cursor);
                        // Measure pre-clamp levels for true 0 dBFS clip detection matching NullSink.
                        let fin_l = if raw_l.is_finite() { raw_l } else { 0.0 };
                        let fin_r = if raw_r.is_finite() { raw_r } else { 0.0 };
                        let al = fin_l.abs();
                        let ar = fin_r.abs();
                        if al > pk_l {
                            pk_l = al;
                        }
                        if ar > pk_r {
                            pk_r = ar;
                        }
                        sum_sq_l += al * al;
                        sum_sq_r += ar * ar;
                        let l = fin_l.clamp(-1.0, 1.0);
                        let r = fin_r.clamp(-1.0, 1.0);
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
                let inv_n = 1.0 / avail_frames as f32;
                let dt = avail_frames as f32 / sample_rate_f;
                meter_cb.record_block_dt(
                    pk_l,
                    pk_r,
                    (sum_sq_l * inv_n).sqrt(),
                    (sum_sq_r * inv_n).sqrt(),
                    dt,
                );
            } else {
                meter_cb.decay_silence_dt(block_dt);
            }
            if avail_frames > 0 && seek_gen_cb.load(Ordering::Acquire) == local_ack {
                played_cb.fetch_add(avail_frames as u64, Ordering::Release);
            }
        },
        move |_err| {
            err_failed.store(true, Ordering::Release);
            // Release any pending flush barrier immediately if the output device fails/disconnects.
            let sg = err_seek_gen.load(Ordering::Acquire);
            err_ack_gen.fetch_max(sg, Ordering::AcqRel);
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
        let sg = self.seek_gen.load(Ordering::Acquire);
        if self.ack_gen.load(Ordering::Acquire) != sg {
            let timed_out = self
                .reset_at
                .is_some_and(|t| t.elapsed().as_millis() >= FLUSH_GATE_TIMEOUT_MS as u128);
            if self.stream_failed.load(Ordering::Acquire) || timed_out {
                if timed_out {
                    self.stream_failed.store(true, Ordering::Release);
                }
                self.ack_gen.fetch_max(sg, Ordering::AcqRel);
            } else {
                return self.pending_clock_pos.load(Ordering::Acquire);
            }
        }
        if self.stream_failed.load(Ordering::Acquire)
            && self.playing.load(Ordering::Acquire)
            && let Some((base, started)) = self.fallback_clock_start
        {
            let fallback =
                base + (started.elapsed().as_secs_f64() * self.sample_rate as f64).round() as u64;
            return self
                .played_samples
                .fetch_max(fallback, Ordering::AcqRel)
                .max(fallback);
        }
        self.played_samples.load(Ordering::Acquire)
    }

    fn set_playing(&mut self, playing: bool) {
        if playing {
            let base =
                if self.ack_gen.load(Ordering::Acquire) != self.seek_gen.load(Ordering::Acquire) {
                    self.pending_clock_pos.load(Ordering::Acquire)
                } else {
                    self.played_samples.load(Ordering::Acquire)
                };
            self.fallback_clock_start = Some((base, Instant::now()));
        } else {
            if self.stream_failed.load(Ordering::Acquire) {
                let cur = self.played_samples();
                self.played_samples.store(cur, Ordering::Release);
            }
            self.fallback_clock_start = None;
        }
        self.playing.store(playing, Ordering::Release);
        if playing {
            let _ = self.stream.play();
        }
    }

    fn reset_clock(&mut self, sample_pos: u64) {
        self.pending_clock_pos.store(sample_pos, Ordering::Release);
        self.played_samples.store(sample_pos, Ordering::Release);
        self.reset_at = Some(Instant::now());
        if self.playing.load(Ordering::Acquire) {
            self.fallback_clock_start = Some((sample_pos, Instant::now()));
        } else {
            self.fallback_clock_start = None;
        }
        self.seek_gen.fetch_add(1, Ordering::AcqRel);
    }

    fn take_producer(&mut self) -> Option<Producer<f32>> {
        self.producer.take()
    }

    fn meter(&self) -> Arc<AudioMeterState> {
        Arc::clone(&self.meter)
    }

    fn flush_gate(&self) -> Option<(Arc<AtomicU64>, Arc<AtomicU64>)> {
        Some((Arc::clone(&self.seek_gen), Arc::clone(&self.ack_gen)))
    }

    fn stream_failed_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(Arc::clone(&self.stream_failed))
    }

    fn advance(&mut self) {
        if !self.stream_failed.load(Ordering::Acquire)
            && self.playing.load(Ordering::Acquire)
            && self.ack_gen.load(Ordering::Acquire) == self.seek_gen.load(Ordering::Acquire)
        {
            self.fallback_clock_start =
                Some((self.played_samples.load(Ordering::Acquire), Instant::now()));
        }
    }
}

/// Software fallback sink for headless environments, tests, and systems without an audio device.
pub struct NullSink {
    sample_rate: u32,
    base_samples: u64,
    playing: bool,
    started_at: Option<Instant>,
    meter: Arc<AudioMeterState>,
    producer: Option<Producer<f32>>,
    consumer: Consumer<f32>,
}

impl NullSink {
    pub fn new(sample_rate: u32) -> Self {
        let (producer, consumer) = RingBuffer::new(8_192);
        Self {
            sample_rate,
            base_samples: 0,
            playing: false,
            started_at: None,
            meter: Arc::new(AudioMeterState::new()),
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

    fn drain_consumer(&mut self, update_meter: bool) {
        let avail = self.consumer.slots() & !1;
        if avail > 0
            && let Ok(chunk) = self.consumer.read_chunk(avail)
        {
            if update_meter && self.playing {
                let (s1, s2) = chunk.as_slices();
                let frames = (s1.len() + s2.len()) / 2;
                let mut cursor = 0usize;
                let mut pk_l = 0.0_f32;
                let mut pk_r = 0.0_f32;
                let mut sum_sq_l = 0.0_f32;
                let mut sum_sq_r = 0.0_f32;
                for _ in 0..frames {
                    let l = next_ring_sample(s1, s2, &mut cursor).abs();
                    let r = next_ring_sample(s1, s2, &mut cursor).abs();
                    if l.is_finite() {
                        pk_l = pk_l.max(l);
                        sum_sq_l += l * l;
                    }
                    if r.is_finite() {
                        pk_r = pk_r.max(r);
                        sum_sq_r += r * r;
                    }
                }
                if frames > 0 {
                    let inv_n = 1.0 / frames as f32;
                    let dt = frames as f32 / self.sample_rate.max(1) as f32;
                    self.meter.record_block_dt(
                        pk_l,
                        pk_r,
                        (sum_sq_l * inv_n).sqrt(),
                        (sum_sq_r * inv_n).sqrt(),
                        dt,
                    );
                }
            }
            chunk.commit_all();
        } else if update_meter {
            self.meter.decay_silence();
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
            self.meter.decay_silence();
        }
    }

    fn reset_clock(&mut self, sample_pos: u64) {
        self.base_samples = sample_pos;
        if self.playing {
            self.started_at = Some(Instant::now());
        }
        self.drain_consumer(false);
    }

    fn take_producer(&mut self) -> Option<Producer<f32>> {
        self.producer.take()
    }

    fn meter(&self) -> Arc<AudioMeterState> {
        Arc::clone(&self.meter)
    }

    fn advance(&mut self) {
        self.drain_consumer(true);
    }
}
