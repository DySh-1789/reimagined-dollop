use ffmpeg_next::ffi;
use ffmpeg_next::{codec, frame};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Active video hardware decoding backend (or CPU software fallback).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum HwDecodeBackend {
    #[default]
    Cpu,
    D3d11va,
    Dxva2,
    Vaapi,
    Cuda,
    VideoToolbox,
}

impl HwDecodeBackend {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::D3d11va => "D3D11VA",
            Self::Dxva2 => "DXVA2",
            Self::Vaapi => "VAAPI",
            Self::Cuda => "CUDA",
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
            Self::Cuda => Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA),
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
            &[Self::Vaapi, Self::Cuda]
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

/// Process-wide shared `AVHWDeviceContext` handle. FFmpeg's `AVBufferRef` uses atomic reference
/// counting internally, so cloning references via `av_buffer_ref` under the cache mutex is safe
/// across decoder threads and prevents allocating redundant D3D11/VAAPI/CUDA contexts per clip.
struct SharedHwDevice(*mut ffi::AVBufferRef);

// SAFETY: Access to the cached `AVBufferRef` pointer is serialized by the global `Mutex`, and
// FFmpeg guarantees `av_buffer_ref` / `av_buffer_unref` are thread-safe atomic refcount ops.
unsafe impl Send for SharedHwDevice {}

impl Drop for SharedHwDevice {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::av_buffer_unref(&mut self.0);
            }
        }
    }
}

static HW_DEVICE_CACHE: OnceLock<Mutex<HashMap<HwDecodeBackend, SharedHwDevice>>> = OnceLock::new();
static HW_DEVICE_GEN: AtomicU64 = AtomicU64::new(0);

fn acquire_shared_hw_device(backend: HwDecodeBackend) -> Option<*mut ffi::AVBufferRef> {
    let hw_type = backend.to_ffmpeg_type()?;
    let cache = HW_DEVICE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    // Fast path: reuse cached device context under short mutex lock.
    {
        let map = cache.lock();
        if let Some(dev) = map.get(&backend) {
            let r = unsafe { ffi::av_buffer_ref(dev.0) };
            return if r.is_null() { None } else { Some(r) };
        }
    }

    // Slow path: initialize the driver device OUTSIDE the global mutex so concurrent decoder
    // opens are not blocked for 50–300 ms during D3D11/CUDA/VAAPI initialization.
    let gen_before = HW_DEVICE_GEN.load(Ordering::Acquire);
    let mut dev_ctx: *mut ffi::AVBufferRef = ptr::null_mut();
    let rc = unsafe {
        ffi::av_hwdevice_ctx_create(&mut dev_ctx, hw_type, ptr::null(), ptr::null_mut(), 0)
    };
    if rc < 0 || dev_ctx.is_null() {
        if !dev_ctx.is_null() {
            unsafe { ffi::av_buffer_unref(&mut dev_ctx) };
        }
        tracing::debug!(
            "hw decode device init unavailable for {} (rc={rc})",
            backend.label()
        );
        // Do not permanently cache `None`: transient driver resets or sleep/wake should recover.
        return None;
    }

    let mut map = cache.lock();
    if HW_DEVICE_GEN.load(Ordering::Acquire) != gen_before {
        // An invalidation happened while we were creating this device; discard it.
        unsafe {
            ffi::av_buffer_unref(&mut dev_ctx);
        }
        return None;
    }
    if let Some(existing) = map.get(&backend) {
        // Another thread populated the cache while we were initializing; keep theirs and free ours.
        let r = unsafe { ffi::av_buffer_ref(existing.0) };
        unsafe {
            ffi::av_buffer_unref(&mut dev_ctx);
        }
        return if r.is_null() { None } else { Some(r) };
    }

    let cloned = unsafe { ffi::av_buffer_ref(dev_ctx) };
    map.insert(backend, SharedHwDevice(dev_ctx));
    if cloned.is_null() { None } else { Some(cloned) }
}

/// Evicts a cached `AVHWDeviceContext` after a runtime GPU reset / TDR / transfer failure so
/// subsequent decoders re-initialize a healthy device instead of reusing a poisoned context.
pub(crate) fn invalidate_shared_hw_device(backend: HwDecodeBackend) {
    if let Some(cache) = HW_DEVICE_CACHE.get() {
        let removed = {
            let mut map = cache.lock();
            HW_DEVICE_GEN.fetch_add(1, Ordering::Release);
            map.remove(&backend)
        };
        if removed.is_some() {
            tracing::warn!(
                "invalidated cached HW decode device for {} after runtime failure",
                backend.label()
            );
        }
    } else {
        HW_DEVICE_GEN.fetch_add(1, Ordering::Release);
    }
}

/// Probes the first platform hardware decode device that FFmpeg can initialize on this machine.
/// Returns `HwDecodeBackend::Cpu` when no hardware decode device is available.
pub fn probe_preferred_hw_backend() -> HwDecodeBackend {
    crate::init();
    for &candidate in HwDecodeBackend::platform_candidates() {
        if let Some(mut dev_ref) = acquire_shared_hw_device(candidate) {
            unsafe {
                ffi::av_buffer_unref(&mut dev_ref);
            }
            return candidate;
        }
    }
    HwDecodeBackend::Cpu
}

/// Holds active hardware decoding metadata for a [`VideoDecoder`](crate::VideoDecoder).
pub(crate) struct HwDecodeState {
    pub backend: HwDecodeBackend,
    pub hw_pix_fmt: ffi::AVPixelFormat,
}

unsafe extern "C" fn hw_get_format(
    ctx: *mut ffi::AVCodecContext,
    pix_fmts: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    if pix_fmts.is_null() {
        return ffi::AVPixelFormat::AV_PIX_FMT_NONE;
    }
    let desired_raw: Option<std::ffi::c_int> = if !ctx.is_null() {
        let addr = unsafe { (*ctx).opaque }.addr();
        if addr > 0 {
            Some((addr as isize - 1) as std::ffi::c_int)
        } else {
            None
        }
    } else {
        None
    };

    if let Some(desired) = desired_raw {
        let mut p = pix_fmts;
        loop {
            let fmt = unsafe { *p };
            if fmt == ffi::AVPixelFormat::AV_PIX_FMT_NONE {
                break;
            }
            if fmt as std::ffi::c_int == desired {
                return fmt;
            }
            p = unsafe { p.add(1) };
        }
    }

    // Desired HW format unavailable — use FFmpeg's default software format selector so we never
    // accidentally pick an unrelated HWACCEL format from the head of `pix_fmts`.
    if !ctx.is_null() {
        let fallback = unsafe { ffi::avcodec_default_get_format(ctx, pix_fmts) };
        if fallback != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            return fallback;
        }
    }

    // Secondary safeguard: pick the first non-HWACCEL pixel format in `pix_fmts`.
    let mut p = pix_fmts;
    loop {
        let fmt = unsafe { *p };
        if fmt == ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            break;
        }
        let desc = unsafe { ffi::av_pix_fmt_desc_get(fmt) };
        if !desc.is_null()
            && (unsafe { (*desc).flags } & (ffi::AV_PIX_FMT_FLAG_HWACCEL as u64)) == 0
        {
            return fmt;
        }
        p = unsafe { p.add(1) };
    }
    ffi::AVPixelFormat::AV_PIX_FMT_NONE
}

/// Attempts to attach a shared platform `AVHWDeviceContext` to `ctx` for the given codec.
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

        let Some(dev_ref) = acquire_shared_hw_device(candidate) else {
            continue;
        };

        // Encode `hw_pix_fmt` directly into `opaque` as a provenance-free integer (+1 so 0/null
        // means unset), avoiding heap allocation or Stacked Borrows aliasing when structs move.
        let encoded_fmt = ((hw_pix_fmt as std::ffi::c_int as isize) + 1) as usize;
        unsafe {
            let avctx = ctx.as_mut_ptr();
            if !(*avctx).hw_device_ctx.is_null() {
                ffi::av_buffer_unref(&mut (*avctx).hw_device_ctx);
            }
            (*avctx).hw_device_ctx = dev_ref;
            (*avctx).opaque = std::ptr::without_provenance_mut(encoded_fmt);
            (*avctx).get_format = Some(hw_get_format);
        }

        tracing::info!(
            "attached shared hardware decoder backend {} for codec {:?}",
            candidate.label(),
            codec_id
        );
        return Some(HwDecodeState {
            backend: candidate,
            hw_pix_fmt,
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
    // Compare raw c_int directly without transmuting an arbitrary integer into a Rust enum.
    let src_fmt_raw: std::ffi::c_int = unsafe { (*src.as_ptr()).format };
    if src_fmt_raw != hw_pix_fmt as std::ffi::c_int {
        return Ok(false);
    }

    unsafe {
        let sw_ptr = sw_frame.as_mut_ptr();
        let src_ptr = src.as_ptr();
        let can_reuse = !(*sw_ptr).buf[0].is_null()
            && (*sw_ptr).width == (*src_ptr).width
            && (*sw_ptr).height == (*src_ptr).height
            && (*sw_ptr).format != ffi::AVPixelFormat::AV_PIX_FMT_NONE as std::ffi::c_int
            && ffi::av_frame_is_writable(sw_ptr) != 0;
        if !can_reuse {
            ffi::av_frame_unref(sw_ptr);
        }
        let mut rc = ffi::av_hwframe_transfer_data(sw_ptr, src_ptr, 0);
        if rc < 0 && can_reuse {
            // Re-try with a fresh allocation in case the stream's underlying SW pixel format changed.
            ffi::av_frame_unref(sw_ptr);
            rc = ffi::av_hwframe_transfer_data(sw_ptr, src_ptr, 0);
        }
        if rc < 0 {
            return Err(rc);
        }
        while (*sw_ptr).nb_side_data > 0 && !(*sw_ptr).side_data.is_null() {
            let sd_ptr = *(*sw_ptr).side_data;
            if sd_ptr.is_null() {
                break;
            }
            ffi::av_frame_remove_side_data(sw_ptr, (*sd_ptr).type_);
        }
        let copy_rc = ffi::av_frame_copy_props(sw_ptr, src_ptr);
        if copy_rc < 0 {
            ffi::av_frame_unref(sw_ptr);
            return Err(copy_rc);
        }
    }
    Ok(true)
}
