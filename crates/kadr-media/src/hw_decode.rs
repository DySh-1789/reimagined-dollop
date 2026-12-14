use ffmpeg_next::ffi;
use ffmpeg_next::{codec, format, frame};
use std::ptr;

/// Active video hardware decoding backend (or CPU software fallback).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum HwDecodeBackend {
    #[default]
    Cpu,
    D3d11va,
    Dxva2,
    Vaapi,
    VideoToolbox,
}

impl HwDecodeBackend {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::D3d11va => "D3D11VA",
            Self::Dxva2 => "DXVA2",
            Self::Vaapi => "VAAPI",
            Self::VideoToolbox => "VideoToolbox",
        }
    }

    pub const fn is_hardware(self) -> bool {
        !matches!(self, Self::Cpu)
    }

    pub fn to_ffmpeg_type(self) -> Option<ffi::AVHWDeviceType> {
        match self {
            Self::Cpu => None,
            Self::D3d11va => Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA),
            Self::Dxva2 => Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_DXVA2),
            Self::Vaapi => Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI),
            Self::VideoToolbox => Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX),
        }
    }

    /// Ordered hardware decode candidates for the current operating system.
    pub fn platform_candidates() -> &'static [Self] {
        #[cfg(target_os = "windows")]
        {
            &[Self::D3d11va, Self::Dxva2]
        }
        #[cfg(target_os = "linux")]
        {
            &[Self::Vaapi]
        }
        #[cfg(target_os = "macos")]
        {
            &[Self::VideoToolbox]
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        {
            &[]
        }
    }
}

/// Probes the first platform hardware decode device that FFmpeg can initialize on this machine.
/// Returns `HwDecodeBackend::Cpu` when no hardware decode device is available.
pub fn probe_preferred_hw_backend() -> HwDecodeBackend {
    crate::init();
    for &candidate in HwDecodeBackend::platform_candidates() {
        let Some(hw_type) = candidate.to_ffmpeg_type() else {
            continue;
        };
        let mut dev_ctx: *mut ffi::AVBufferRef = ptr::null_mut();
        let rc = unsafe {
            ffi::av_hwdevice_ctx_create(&mut dev_ctx, hw_type, ptr::null(), ptr::null_mut(), 0)
        };
        if rc >= 0 && !dev_ctx.is_null() {
            unsafe {
                ffi::av_buffer_unref(&mut dev_ctx);
            }
            return candidate;
        }
    }
    HwDecodeBackend::Cpu
}

/// Owns the boxed `AVPixelFormat` referenced by `AVCodecContext.opaque` during HW decoding.
///
/// **Drop order:** Must be dropped *after* the `codec::decoder::Video` that holds the
/// `AVCodecContext` referencing `opaque_pix_fmt`.
pub(crate) struct HwDecodeState {
    pub backend: HwDecodeBackend,
    pub hw_pix_fmt: ffi::AVPixelFormat,
    _opaque_pix_fmt: Box<ffi::AVPixelFormat>,
}

unsafe impl Send for HwDecodeState {}

unsafe extern "C" fn hw_get_format(
    ctx: *mut ffi::AVCodecContext,
    pix_fmts: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    if pix_fmts.is_null() {
        return ffi::AVPixelFormat::AV_PIX_FMT_NONE;
    }
    let desired = if !ctx.is_null() && !unsafe { (*ctx).opaque }.is_null() {
        unsafe { *((*ctx).opaque as *const ffi::AVPixelFormat) }
    } else {
        ffi::AVPixelFormat::AV_PIX_FMT_NONE
    };

    let mut first = ffi::AVPixelFormat::AV_PIX_FMT_NONE;
    let mut p = pix_fmts;
    loop {
        let fmt = unsafe { *p };
        if fmt == ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            break;
        }
        if first == ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            first = fmt;
        }
        if desired != ffi::AVPixelFormat::AV_PIX_FMT_NONE && fmt == desired {
            return fmt;
        }
        p = unsafe { p.add(1) };
    }
    // Transparent fallback to the first software format offered by the decoder.
    first
}

/// Attempts to attach a platform `AVHWDeviceContext` to `ctx` for the given codec.
/// Returns `Some(HwDecodeState)` on success, or `None` to fall back cleanly to CPU decoding.
pub(crate) fn try_attach_hw_device(
    ctx: &mut codec::context::Context,
    codec_id: codec::Id,
) -> Option<HwDecodeState> {
    let decoder_codec = codec::decoder::find(codec_id)?;
    let codec_ptr = unsafe { decoder_codec.as_ptr() };
    if codec_ptr.is_null() {
        return None;
    }

    for &candidate in HwDecodeBackend::platform_candidates() {
        let Some(hw_type) = candidate.to_ffmpeg_type() else {
            continue;
        };
        let Some(hw_pix_fmt) = find_hw_pix_fmt(codec_ptr, hw_type) else {
            continue;
        };

        let mut dev_ctx: *mut ffi::AVBufferRef = ptr::null_mut();
        let rc = unsafe {
            ffi::av_hwdevice_ctx_create(&mut dev_ctx, hw_type, ptr::null(), ptr::null_mut(), 0)
        };
        if rc < 0 || dev_ctx.is_null() {
            tracing::debug!(
                "hw decode init failed for {} (rc={rc}), trying next candidate",
                candidate.label()
            );
            continue;
        }

        let mut boxed_fmt = Box::new(hw_pix_fmt);
        let fmt_ptr: *mut ffi::AVPixelFormat = &mut *boxed_fmt;
        unsafe {
            let avctx = ctx.as_mut_ptr();
            (*avctx).hw_device_ctx = ffi::av_buffer_ref(dev_ctx);
            ffi::av_buffer_unref(&mut dev_ctx);
            if (*avctx).hw_device_ctx.is_null() {
                continue;
            }
            (*avctx).opaque = fmt_ptr.cast();
            (*avctx).get_format = Some(hw_get_format);
        }

        tracing::info!(
            "attached hardware decoder backend {} for codec {:?}",
            candidate.label(),
            codec_id
        );
        return Some(HwDecodeState {
            backend: candidate,
            hw_pix_fmt,
            _opaque_pix_fmt: boxed_fmt,
        });
    }

    None
}

fn find_hw_pix_fmt(
    codec_ptr: *const ffi::AVCodec,
    hw_type: ffi::AVHWDeviceType,
) -> Option<ffi::AVPixelFormat> {
    let mut i = 0;
    loop {
        let cfg = unsafe { ffi::avcodec_get_hw_config(codec_ptr, i) };
        if cfg.is_null() {
            return None;
        }
        let methods = unsafe { (*cfg).methods };
        let dev_type = unsafe { (*cfg).device_type };
        let pix_fmt = unsafe { (*cfg).pix_fmt };
        if (methods & (ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32)) != 0
            && dev_type == hw_type
            && pix_fmt != ffi::AVPixelFormat::AV_PIX_FMT_NONE
        {
            return Some(pix_fmt);
        }
        i += 1;
    }
}

/// Transfers a hardware-decoded `src` frame into CPU memory (`sw_frame`) when `src`'s pixel
/// format matches `hw_pix_fmt`. Returns `Ok(true)` if transferred (use `sw_frame`),
/// `Ok(false)` if `src` is already a CPU frame, or `Err(rc)` if transfer failed.
pub(crate) fn transfer_if_hw_frame(
    src: &frame::Video,
    sw_frame: &mut frame::Video,
    hw_pix_fmt: ffi::AVPixelFormat,
) -> Result<bool, i32> {
    let src_fmt: ffi::AVPixelFormat = unsafe { std::mem::transmute((*src.as_ptr()).format) };
    if src_fmt != hw_pix_fmt {
        return Ok(false);
    }

    unsafe {
        let sw_ptr = sw_frame.as_mut_ptr();
        let src_ptr = src.as_ptr();
        ffi::av_frame_unref(sw_ptr);
        let rc = ffi::av_hwframe_transfer_data(sw_ptr, src_ptr, 0);
        if rc < 0 {
            return Err(rc);
        }
        // Preserve color metadata & timestamps from the HW surface frame.
        (*sw_ptr).pts = (*src_ptr).pts;
        (*sw_ptr).best_effort_timestamp = (*src_ptr).best_effort_timestamp;
        (*sw_ptr).colorspace = (*src_ptr).colorspace;
        (*sw_ptr).color_range = (*src_ptr).color_range;
        (*sw_ptr).color_primaries = (*src_ptr).color_primaries;
        (*sw_ptr).color_trc = (*src_ptr).color_trc;
    }
    let _ = format::Pixel::NV12;
    Ok(true)
}
