use crate::probe::MediaError;
use kadr_core::{ColorInfo, ColorRange, ColorSpace, PixelFormat, Plane, Time, VideoFrame};
use std::path::Path;
use std::sync::Arc;

pub fn load_image_frame(path: &Path) -> Result<Arc<VideoFrame>, MediaError> {
    let img = image::open(path)?.to_rgba8();
    let (w, h) = img.dimensions();
    let data = img.into_raw();
    Ok(Arc::new(VideoFrame {
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo {
            space: ColorSpace::Bt709,
            range: ColorRange::Full,
        },
        planes: vec![Plane {
            data,
            stride: w * 4,
        }],
    }))
}
