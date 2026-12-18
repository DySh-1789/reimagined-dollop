use crate::probe::MediaError;
use kadr_core::{ColorInfo, ColorRange, ColorSpace, PixelFormat, Plane, Time, VideoFrame};
use std::path::Path;
use std::sync::Arc;

pub fn load_image_frame(path: &Path) -> Result<Arc<VideoFrame>, MediaError> {
    load_image_frame_capped(path, u32::MAX, u32::MAX)
}

/// Loads an image file into RGBA8, optionally downscaling (preserving aspect ratio) so neither
/// dimension exceeds `max_w` x `max_h` (e.g. a 24 MP photo on a 1080p project drops from 96 MB
/// to ~7 MB).
pub fn load_image_frame_capped(
    path: &Path,
    max_w: u32,
    max_h: u32,
) -> Result<Arc<VideoFrame>, MediaError> {
    let (header_w, header_h) = image::ImageReader::open(path)?
        .with_guessed_format()?
        .into_dimensions()?;
    if header_w == 0 || header_h == 0 {
        return Err(MediaError::InvalidDimensions(header_w, header_h));
    }
    let dyn_img = image::ImageReader::open(path)?
        .with_guessed_format()?
        .decode()?;
    let (orig_w, orig_h) = (dyn_img.width(), dyn_img.height());
    let img = if orig_w > max_w || orig_h > max_h {
        dyn_img
            .resize(
                max_w.max(1),
                max_h.max(1),
                image::imageops::FilterType::Triangle,
            )
            .to_rgba8()
    } else {
        dyn_img.to_rgba8()
    };
    let (w, h) = img.dimensions();
    let stride = w
        .checked_mul(4)
        .ok_or(MediaError::InvalidDimensions(w, h))?;
    let data = img.into_raw();
    Ok(Arc::new(VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo {
            space: ColorSpace::Bt709,
            range: ColorRange::Full,
        },
        planes: vec![Plane { data, stride }],
    }))
}
