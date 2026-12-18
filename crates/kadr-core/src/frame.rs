use crate::media::ColorInfo;
use crate::time::Time;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_FRAME_ID: AtomicU64 = AtomicU64::new(1);

/// Returns a globally unique, non-zero monotonic identifier for a decoded `VideoFrame`.
#[inline]
pub fn next_frame_id() -> u64 {
    NEXT_FRAME_ID.fetch_add(1, Ordering::Relaxed)
}

/// Pixel layout of a decoded video or image frame passed from `kadr-media` to `kadr-render`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PixelFormat {
    /// Planar 4:2:0 Y, U, V (each 8-bit).
    Yuv420p,
    /// Semi-planar 4:2:0 Y (8-bit) + interleaved UV (8-bit each).
    Nv12,
    /// Packed RGBA8 (sRGB gamma encoded).
    Rgba8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plane {
    pub data: Vec<u8>,
    pub stride: u32,
}

#[derive(Clone, Debug)]
pub struct VideoFrame {
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    pub pts: Time,
    pub format: PixelFormat,
    pub color: ColorInfo,
    pub planes: Vec<Plane>,
}

impl VideoFrame {
    pub fn byte_len(&self) -> usize {
        self.planes
            .iter()
            .fold(0usize, |acc, p| acc.saturating_add(p.data.len()))
    }
}
