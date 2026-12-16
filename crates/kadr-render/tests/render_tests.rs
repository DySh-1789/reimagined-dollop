use kadr_core::{
    ClipEffectsParams, ColorInfo, ColorRange, ColorSpace, PixelFormat, Plane, Time, Transform,
    TransitionKind, VideoFrame,
};
use kadr_render::*;

fn require_gpu() -> Option<GpuContext> {
    match GpuContext::new_headless() {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            if cfg!(target_os = "linux") {
                panic!("GPU/llvmpipe adapter required on Linux: {e}");
            }
            eprintln!("skipping render test without GPU adapter: {e}");
            None
        }
    }
}

fn make_solid_yuv420p(
    w: u32,
    h: u32,
    y_val: u8,
    u_val: u8,
    v_val: u8,
    color: ColorInfo,
) -> VideoFrame {
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Yuv420p,
        color,
        planes: vec![
            Plane {
                data: vec![y_val; (w * h) as usize],
                stride: w,
            },
            Plane {
                data: vec![u_val; (cw * ch) as usize],
                stride: cw,
            },
            Plane {
                data: vec![v_val; (cw * ch) as usize],
                stride: cw,
            },
        ],
    }
}

fn make_gradient_rgba8(w: u32, h: u32) -> VideoFrame {
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 255) / (w - 1).max(1)) as u8;
            let g = ((y * 255) / (h - 1).max(1)) as u8;
            let b = 128u8;
            data.extend_from_slice(&[r, g, b, 255]);
        }
    }
    VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data,
            stride: w * 4,
        }],
    }
}

#[test]
fn yuv_to_rgb_bt709_and_bt601_accuracy() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let mut comp = Compositor::new(ctx.clone(), 64, 64);

    // BT.709 limited pure red: Y=63, Cb=102, Cr=240 -> ~(255, 0, 0)
    let red_709_lim = make_solid_yuv420p(
        64,
        64,
        63,
        102,
        240,
        ColorInfo {
            space: ColorSpace::Bt709,
            range: ColorRange::Limited,
        },
    );
    comp.render_to_preview(
        64,
        64,
        &[RenderLayer::Single(LayerClipInput {
            frame: &red_709_lim,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );
    let px = readback_rgba8(&ctx, comp.preview_texture(), 64, 64).unwrap();
    let idx = (32 * 64 + 32) * 4;
    assert!(
        px[idx] >= 250 && px[idx + 1] <= 5 && px[idx + 2] <= 5,
        "bt709 lim red={:?}",
        &px[idx..idx + 4]
    );

    // BT.709 full mid-gray: Y=128, Cb=128, Cr=128 -> ~(128, 128, 128)
    let gray_709_full = make_solid_yuv420p(
        64,
        64,
        128,
        128,
        128,
        ColorInfo {
            space: ColorSpace::Bt709,
            range: ColorRange::Full,
        },
    );
    comp.render_to_preview(
        64,
        64,
        &[RenderLayer::Single(LayerClipInput {
            frame: &gray_709_full,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );
    let px = readback_rgba8(&ctx, comp.preview_texture(), 64, 64).unwrap();
    assert!(
        (px[idx] as i32 - 128).abs() <= 3
            && (px[idx + 1] as i32 - 128).abs() <= 3
            && (px[idx + 2] as i32 - 128).abs() <= 3,
        "bt709 full gray={:?}",
        &px[idx..idx + 4]
    );

    // BT.601 limited pure green: Y=145, Cb=54, Cr=34 -> ~(0, 255, 0)
    let green_601_lim = make_solid_yuv420p(
        64,
        64,
        145,
        54,
        34,
        ColorInfo {
            space: ColorSpace::Bt601,
            range: ColorRange::Limited,
        },
    );
    comp.render_to_preview(
        64,
        64,
        &[RenderLayer::Single(LayerClipInput {
            frame: &green_601_lim,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );
    let px = readback_rgba8(&ctx, comp.preview_texture(), 64, 64).unwrap();
    assert!(
        px[idx] <= 5 && px[idx + 1] >= 250 && px[idx + 2] <= 5,
        "bt601 lim green={:?}",
        &px[idx..idx + 4]
    );
}

#[test]
fn cross_dissolve_midpoint_blends_linear_light() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let mut comp = Compositor::new(ctx.clone(), 64, 64);

    let red = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: 64,
        height: 64,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [255u8, 0, 0, 255].repeat(64 * 64),
            stride: 64 * 4,
        }],
    };
    let blue = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: 64,
        height: 64,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [0u8, 0, 255, 255].repeat(64 * 64),
            stride: 64 * 4,
        }],
    };

    comp.render_to_preview(
        64,
        64,
        &[RenderLayer::Transition {
            left: LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            right: LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            progress: 0.5,
            kind: TransitionKind::CrossDissolve,
        }],
    );

    let px = readback_rgba8(&ctx, comp.preview_texture(), 64, 64).unwrap();
    let idx = (32 * 64 + 32) * 4;
    // Linear 0.5 -> sRGB ~188
    assert!(
        (px[idx] as i32 - 188).abs() <= 4
            && px[idx + 1] <= 3
            && (px[idx + 2] as i32 - 188).abs() <= 4,
        "dissolve 50% got {:?}",
        &px[idx..idx + 4]
    );
}

#[test]
fn odd_width_rgba8_and_yuv_readback_have_zero_stride_skew() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let w = 130u32; // 130*4 = 520 (not divisible by 256), uv_w = 65 (not divisible by 4 or 256)
    let h = 74u32;
    let mut comp = Compositor::new(ctx.clone(), w, h);
    let Some(mut yuv_rb) = YuvReadback::try_new(&ctx.device) else {
        return;
    };

    let frame = make_gradient_rgba8(w, h);
    comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &frame,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );

    let rgba = readback_rgba8(&ctx, comp.preview_texture(), w, h).unwrap();
    assert_eq!(rgba.len(), (w * h * 4) as usize);
    // Top-left (0,0) -> r~0, g~0, b~128
    assert!(rgba[0] <= 2 && rgba[1] <= 2 && (rgba[2] as i32 - 128).abs() <= 2);
    // Top-right (w-1, 0) -> r~255, g~0, b~128
    let tr = ((w - 1) * 4) as usize;
    assert!(rgba[tr] >= 253 && rgba[tr + 1] <= 2 && (rgba[tr + 2] as i32 - 128).abs() <= 2);
    // Bottom-right (w-1, h-1) -> r~255, g~255, b~128
    let br = (((h - 1) * w + (w - 1)) * 4) as usize;
    assert!(rgba[br] >= 253 && rgba[br + 1] >= 253 && (rgba[br + 2] as i32 - 128).abs() <= 2);

    // YUV420p compute readback for odd width=130, uv_w=65
    let planes = yuv_rb
        .convert_and_readback(&ctx, comp.linear_view(), w, h)
        .unwrap();
    assert_eq!(planes.y.len(), (w * h) as usize);
    assert_eq!(planes.u.len(), (w.div_ceil(2) * h.div_ceil(2)) as usize);
    assert_eq!(planes.v.len(), (w.div_ceil(2) * h.div_ceil(2)) as usize);
    // Check bottom-right Y is bright (near yellow/white-ish), top-left Y is dark (blue-ish)
    let y_tl = planes.y[0];
    let y_br = planes.y[(w * h - 1) as usize];
    assert!(y_tl < 60 && y_br > 195, "y_tl={y_tl}, y_br={y_br}");
}

#[test]
fn user_rotation_keeps_scale_and_base_rotation_uses_visual_axes() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let mut comp = Compositor::new(ctx.clone(), 100, 100);
    let green_rect = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: 100,
        height: 50,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [0u8, 255, 0, 255].repeat(100 * 50),
            stride: 100 * 4,
        }],
    };

    // 1. Portrait clip (100x50 raw + base_rotation=90 -> 50x100 visual) with scale_x=0.4:
    //    must narrow visual X (width 20), keeping full visual Y height (100).
    comp.render_to_preview(
        100,
        100,
        &[RenderLayer::Single(LayerClipInput {
            frame: &green_rect,
            transform: Transform {
                scale_x: 0.4,
                scale_y: 1.0,
                ..Default::default()
            },
            base_rotation_deg: 90,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );
    let px = readback_rgba8(&ctx, comp.preview_texture(), 100, 100).unwrap();
    let sample = |x: u32, y: u32| -> u8 { px[((y * 100 + x) * 4 + 1) as usize] };
    assert!(sample(50, 5) > 200, "expected full visual height at y=5");
    assert!(
        sample(65, 50) < 10,
        "expected narrowed visual width (black at x=65)"
    );

    // 2. Landscape rect 100x50 rotated 45 deg by user must NOT shrink its unrotated half-length (50px).
    //    At distance 48px from center (50, 50) along the +45 deg diagonal: (50+34, 50-34) or (50+34, 50+34).
    comp.render_to_preview(
        100,
        100,
        &[RenderLayer::Single(LayerClipInput {
            frame: &green_rect,
            transform: Transform {
                rotation_deg: 45.0,
                ..Default::default()
            },
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );
    let px_rot = readback_rgba8(&ctx, comp.preview_texture(), 100, 100).unwrap();
    let g_pos = px_rot[((84 * 100 + 84) * 4 + 1) as usize];
    let g_neg = px_rot[((16 * 100 + 84) * 4 + 1) as usize];
    assert!(
        g_pos > 200 || g_neg > 200,
        "expected 45deg rotated rect not to shrink at 48px diagonal (g_pos={g_pos}, g_neg={g_neg})"
    );
}

#[test]
fn pipelined_yuv_readback_matches_sync_readback() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (130u32, 74u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);
    let Some(mut yuv_sync) = YuvReadback::try_new(&ctx.device) else {
        return;
    };
    let Some(mut yuv_pipe) = YuvReadback::try_new(&ctx.device) else {
        return;
    };

    let frame = make_gradient_rgba8(w, h);
    comp.render_linear(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &frame,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );
    let expected = yuv_sync
        .convert_and_readback(&ctx, comp.linear_view(), w, h)
        .unwrap();

    let mut collected = Vec::new();
    for idx in 0..5_i64 {
        if yuv_pipe.pending_len() >= yuv_pipe.capacity()
            && let Some(item) = yuv_pipe.collect_oldest(&ctx).unwrap()
        {
            collected.push(item);
        }
        yuv_pipe
            .enqueue_convert(&ctx, comp.linear_view(), w, h, idx)
            .unwrap();
    }
    while let Some(item) = yuv_pipe.collect_oldest(&ctx).unwrap() {
        collected.push(item);
    }

    assert_eq!(collected.len(), 5);
    for (i, (done_idx, planes)) in collected.into_iter().enumerate() {
        assert_eq!(done_idx, i as i64);
        assert_eq!(planes.y, expected.y);
        assert_eq!(planes.u, expected.u);
        assert_eq!(planes.v, expected.v);
    }
}

#[test]
fn lazy_targets_and_reused_yuv_readback_buffers() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (64u32, 64u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);
    let Some(mut yuv_rb) = YuvReadback::try_new(&ctx.device) else {
        return;
    };
    let frame = make_gradient_rgba8(w, h);

    // Headless render_linear must NOT allocate preview or transition targets
    comp.render_linear(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &frame,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );
    assert!(!comp.has_preview_target());
    assert!(!comp.has_transition_targets());

    // Rendering a transition lazily allocates transition targets
    comp.render_linear(
        w,
        h,
        &[RenderLayer::Transition {
            left: LayerClipInput {
                frame: &frame,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            right: LayerClipInput {
                frame: &frame,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            progress: 0.5,
            kind: TransitionKind::CrossDissolve,
        }],
    );
    assert!(comp.has_transition_targets());
    assert!(!comp.has_preview_target());

    // After 120 non-transition frames, transition targets are automatically freed
    for _ in 0..120 {
        comp.render_linear(w, h, &[]);
    }
    assert!(!comp.has_transition_targets());

    // collect_oldest_into reuses caller plane Vec allocations across frames
    let mut reused = kadr_render::Yuv420pPlanes::default();
    yuv_rb
        .enqueue_convert(&ctx, comp.linear_view(), w, h, 0)
        .unwrap();
    assert_eq!(
        yuv_rb.collect_oldest_into(&ctx, &mut reused).unwrap(),
        Some(0)
    );
    let y_ptr = reused.y.as_ptr();
    yuv_rb
        .enqueue_convert(&ctx, comp.linear_view(), w, h, 1)
        .unwrap();
    assert_eq!(
        yuv_rb.collect_oldest_into(&ctx, &mut reused).unwrap(),
        Some(1)
    );
    assert_eq!(
        reused.y.as_ptr(),
        y_ptr,
        "expected Y buffer reuse without realloc"
    );
}

#[test]
fn compact_8unorm_compositor_mode_preserves_colors_and_switches_cleanly() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let mut comp =
        Compositor::new_with_precision(ctx.clone(), 64, 64, CompositorPrecision::Compact8Unorm);
    assert_eq!(comp.precision(), CompositorPrecision::Compact8Unorm);

    let red = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: 64,
        height: 64,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [255u8, 0, 0, 255].repeat(64 * 64),
            stride: 64 * 4,
        }],
    };
    let blue = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: 64,
        height: 64,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [0u8, 0, 255, 255].repeat(64 * 64),
            stride: 64 * 4,
        }],
    };

    comp.render_to_preview(
        64,
        64,
        &[RenderLayer::Transition {
            left: LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            right: LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            progress: 0.5,
            kind: TransitionKind::CrossDissolve,
        }],
    );

    let px = readback_rgba8(&ctx, comp.preview_texture(), 64, 64).unwrap();
    let idx = (32 * 64 + 32) * 4;
    assert!(
        (px[idx] as i32 - 188).abs() <= 6
            && px[idx + 1] <= 3
            && (px[idx + 2] as i32 - 188).abs() <= 6,
        "compact 8unorm dissolve 50% got {:?}",
        &px[idx..idx + 4]
    );

    if ctx.supports_rgba16float {
        comp.set_precision(CompositorPrecision::Linear16Float);
        assert_eq!(comp.precision(), CompositorPrecision::Linear16Float);
        comp.render_to_preview(64, 64, &[]);
    }
}

#[test]
fn compact_8unorm_skips_preview_target_and_cpu_yuv_fallback_works() {
    let ctx = GpuContext::new_headless().expect("headless gpu");
    let mut comp =
        Compositor::new_with_precision(ctx.clone(), 64, 64, CompositorPrecision::Compact8Unorm);
    let red = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: 64,
        height: 64,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [255u8, 0, 0, 255].repeat(64 * 64),
            stride: 64 * 4,
        }],
    };
    let (tex, _) = comp.render_to_preview(
        64,
        64,
        &[RenderLayer::Single(LayerClipInput {
            frame: &red,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );
    let rgba = readback_rgba8(&ctx, tex, 64, 64).unwrap();
    // Compact8Unorm reuses canvas directly without allocating a separate preview texture.
    assert!(!comp.has_preview_target());
    let mut planes = Yuv420pPlanes::default();
    kadr_render::rgba8_to_yuv420p_bt709(&rgba, 64, 64, &mut planes);
    assert_eq!(planes.y.len(), 64 * 64);
    assert_eq!(planes.u.len(), 32 * 32);
    assert_eq!(planes.v.len(), 32 * 32);
    // Pure red in BT.709 limited range: Y ~ 63, U ~ 102, V ~ 240
    assert!((planes.y[32 * 64 + 32] as i32 - 63).abs() <= 4);
    assert!((planes.u[16 * 32 + 16] as i32 - 102).abs() <= 4);
    assert!((planes.v[16 * 32 + 16] as i32 - 240).abs() <= 4);
}

#[test]
fn frame_id_upload_cache_skips_reupload_and_single_submit_yuv_matches() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (130u32, 74u32);
    let mut comp =
        Compositor::new_with_precision(ctx.clone(), w, h, CompositorPrecision::Compact8Unorm);
    let Some(mut yuv_rb) = YuvReadback::try_new(&ctx.device) else {
        return;
    };
    let frame = make_gradient_rgba8(w, h);
    let layer = [RenderLayer::Single(LayerClipInput {
        frame: &frame,
        transform: Transform::default(),
        base_rotation_deg: 0,
        opacity: 1.0,
        color_adjust: (0.0, 1.0, 1.0),
        effects: ClipEffectsParams::default(),
    })];

    comp.render_and_enqueue_yuv(&mut yuv_rb, w, h, &layer, 0)
        .unwrap();
    assert_eq!(comp.uploader().upload_count(), 1);
    assert_eq!(comp.uploader().cache_hit_count(), 0);
    assert_eq!(comp.bind_group_creates(), 1);
    assert_eq!(comp.bind_group_cache_hits(), 0);
    let (_, gpu_yuv) = yuv_rb.collect_oldest(&ctx).unwrap().unwrap();

    // Second render of the exact same frame_id must hit both texture and BindGroup caches
    // (including YuvReadback's cached compute BindGroup).
    comp.render_and_enqueue_yuv(&mut yuv_rb, w, h, &layer, 1)
        .unwrap();
    assert_eq!(comp.uploader().upload_count(), 1);
    assert_eq!(comp.uploader().cache_hit_count(), 1);
    assert_eq!(comp.bind_group_creates(), 1);
    assert_eq!(comp.bind_group_cache_hits(), 1);
    assert_eq!(yuv_rb.bind_group_creates(), 1);
    let (_, gpu_yuv_2) = yuv_rb.collect_oldest(&ctx).unwrap().unwrap();
    assert_eq!(gpu_yuv.y, gpu_yuv_2.y);
    assert_eq!(gpu_yuv.u, gpu_yuv_2.u);
    assert_eq!(gpu_yuv.v, gpu_yuv_2.v);

    // Compare Compact8Unorm GPU YUV (skip_srgb_encode=true) against fixed-point CPU converter
    let rgba = readback_rgba8(&ctx, comp.preview_texture(), w, h).unwrap();
    let mut cpu_yuv = Yuv420pPlanes::default();
    rgba8_to_yuv420p_bt709(&rgba, w, h, &mut cpu_yuv);
    assert_eq!(gpu_yuv.y.len(), cpu_yuv.y.len());
    assert_eq!(gpu_yuv.u.len(), cpu_yuv.u.len());
    assert_eq!(gpu_yuv.v.len(), cpu_yuv.v.len());
    let max_y_diff = gpu_yuv
        .y
        .iter()
        .zip(&cpu_yuv.y)
        .map(|(&a, &b)| (a as i32 - b as i32).abs())
        .max()
        .unwrap_or(0);
    let max_u_diff = gpu_yuv
        .u
        .iter()
        .zip(&cpu_yuv.u)
        .map(|(&a, &b)| (a as i32 - b as i32).abs())
        .max()
        .unwrap_or(0);
    let max_v_diff = gpu_yuv
        .v
        .iter()
        .zip(&cpu_yuv.v)
        .map(|(&a, &b)| (a as i32 - b as i32).abs())
        .max()
        .unwrap_or(0);
    assert!(
        max_y_diff <= 2 && max_u_diff <= 2 && max_v_diff <= 2,
        "gpu vs cpu yuv diff too large: y={max_y_diff}, u={max_u_diff}, v={max_v_diff}"
    );
}

#[test]
fn v023_nv12_malformed_frames_precision_switch_and_bg_eviction() {
    let Some(ctx) = require_gpu() else {
        return;
    };

    // 1. PixelFormat::Nv12 upload & BT.709 color accuracy (pure red: Y=63, U=102, V=240).
    let (w, h) = (64u32, 64u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);
    let nv12_red = VideoFrame {
        frame_id: 9001,
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Nv12,
        color: ColorInfo {
            space: ColorSpace::Bt709,
            range: ColorRange::Limited,
        },
        planes: vec![
            Plane {
                data: vec![63u8; (w * h) as usize],
                stride: w,
            },
            Plane {
                data: [102u8, 240u8].repeat(((w / 2) * (h / 2)) as usize),
                stride: w,
            },
        ],
    };
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &nv12_red,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let idx = ((h / 2) * w + (w / 2)) as usize * 4;
    assert!(px[idx] > 240, "NV12 red R={}", px[idx]);
    assert!(px[idx + 1] < 18, "NV12 red G={}", px[idx + 1]);
    assert!(px[idx + 2] < 18, "NV12 red B={}", px[idx + 2]);

    // 2. Malformed frames (empty planes with non-zero frame_id rendered twice + truncated buffer)
    //    must NEVER panic in FrameUploader or wgpu::Queue::write_texture.
    let empty_planes_frame = VideoFrame {
        frame_id: 9002,
        width: 64,
        height: 64,
        pts: Time::ZERO,
        format: PixelFormat::Yuv420p,
        color: ColorInfo::default(),
        planes: vec![],
    };
    for _ in 0..2 {
        let _ = comp.render_to_preview(
            w,
            h,
            &[RenderLayer::Single(LayerClipInput {
                frame: &empty_planes_frame,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            })],
        );
    }
    let truncated_frame = VideoFrame {
        frame_id: 9003,
        width: 64,
        height: 64,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: vec![255u8; 10], // far smaller than 64*64*4
            stride: 64 * 4,
        }],
    };
    for _ in 0..2 {
        let _ = comp.render_to_preview(
            w,
            h,
            &[RenderLayer::Single(LayerClipInput {
                frame: &truncated_frame,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            })],
        );
    }

    // 3. Precision switch Compact8Unorm -> Linear16Float keeps preview lazy, AND calling
    //    preview_texture() before render_to_preview() guarantees Rgba8Unorm (not Rgba16Float).
    if ctx.supports_rgba16float {
        let mut comp2 =
            Compositor::new_with_precision(ctx.clone(), 64, 64, CompositorPrecision::Compact8Unorm);
        assert!(!comp2.has_preview_target());
        comp2.set_precision(CompositorPrecision::Linear16Float);
        assert!(
            !comp2.has_preview_target(),
            "set_precision(Linear16Float) must keep preview target lazy"
        );
        let ptex = comp2.preview_texture();
        assert_eq!(
            ptex.format(),
            kadr_render::wgpu::TextureFormat::Rgba8Unorm,
            "preview_texture() must return Rgba8Unorm even before first render_to_preview()"
        );
        assert!(comp2.has_preview_target());
        comp2.set_precision(CompositorPrecision::Compact8Unorm);
        if ctx.supports_view_formats {
            assert!(!comp2.has_preview_target());
        }
    }

    // 4. Stale BindGroup pruning after STALE_BUCKET_FRAMES with anonymous fid == 0 frames.
    let anon = VideoFrame {
        frame_id: 0,
        width: 64,
        height: 64,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [10u8, 20, 30, 255].repeat(64 * 64),
            stride: 64 * 4,
        }],
    };
    assert!(comp.bind_group_cache_len() >= 1);
    for _ in 0..8 {
        let _ = comp.render_to_preview(
            w,
            h,
            &[RenderLayer::Single(LayerClipInput {
                frame: &anon,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            })],
        );
    }
    assert_eq!(
        comp.bind_group_cache_len(),
        0,
        "evicted frame BindGroups must be pruned after anonymous fid==0 renders"
    );
}

#[test]
fn yuv420p_chroma_siting_aligns_left_with_even_luma_column() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (64u32, 16u32);
    let cw = w / 2;
    let ch = h / 2;
    let mut comp = Compositor::new(ctx.clone(), w, h);
    let mut rb = RgbaReadback::new();

    // Vertical color boundary at even luma column x = 32 (chroma column cx = 16):
    // Left half (x < 32): BT.709 limited pure red  (Y=63, Cb=102, Cr=240) -> ~(255, 0, 0)
    // Right half (x >= 32): BT.709 limited pure blue (Y=32, Cb=240, Cr=118) -> ~(0, 0, 255)
    let mut y_plane = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            y_plane[(y * w + x) as usize] = if x < w / 2 { 63 } else { 32 };
        }
    }
    let mut u_plane = vec![0u8; (cw * ch) as usize];
    let mut v_plane = vec![0u8; (cw * ch) as usize];
    for cy in 0..ch {
        for cx in 0..cw {
            let i = (cy * cw + cx) as usize;
            if cx < cw / 2 {
                u_plane[i] = 102;
                v_plane[i] = 240;
            } else {
                u_plane[i] = 240;
                v_plane[i] = 118;
            }
        }
    }

    let split_frame = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Yuv420p,
        color: ColorInfo {
            space: ColorSpace::Bt709,
            range: ColorRange::Limited,
        },
        planes: vec![
            Plane {
                data: y_plane,
                stride: w,
            },
            Plane {
                data: u_plane,
                stride: cw,
            },
            Plane {
                data: v_plane,
                stride: cw,
            },
        ],
    };

    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &split_frame,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        })],
    );
    let mut px = Vec::new();
    rb.readback_into(&ctx, tex, w, h, &mut px).unwrap();

    let row = h / 2;
    let pixel = |x: u32| -> &[u8] {
        let idx = ((row * w + x) * 4) as usize;
        &px[idx..idx + 4]
    };

    // Even luma column x = 30 (co-sited with chroma cx = 15) must remain pure red.
    let p30 = pixel(30);
    assert!(
        p30[0] >= 245 && p30[2] <= 10,
        "expected pure red at even column x=30, got {p30:?}"
    );

    // Odd luma column x = 31 lies midway between cx = 15 and cx = 16 -> interpolated chroma.
    let p31 = pixel(31);
    assert!(
        p31[0] >= 100 && p31[0] <= 220 && p31[2] >= 100 && p31[2] <= 220,
        "expected interpolated chroma at odd boundary column x=31, got {p31:?}"
    );

    // Even luma column x = 32 (co-sited with chroma cx = 16) must be pure blue with zero shift.
    let p32 = pixel(32);
    assert!(
        p32[2] >= 245 && p32[0] <= 10,
        "expected pure blue at even boundary column x=32 (no chroma shift), got {p32:?}"
    );
}

#[test]
fn vignette_darkens_corners_more_than_center() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (64u32, 64u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);
    let white = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [255u8, 255, 255, 255].repeat((w * h) as usize),
            stride: w * 4,
        }],
    };
    let effects = ClipEffectsParams {
        vignette: 0.85,
        ..Default::default()
    };
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &white,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects,
        })],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let center_idx = ((h / 2) * w + (w / 2)) as usize * 4;
    let corner_idx = 0usize; // top-left (0, 0)
    let center_luma = px[center_idx];
    let corner_luma = px[corner_idx];
    assert!(
        center_luma >= 245,
        "expected bright center with vignette, got {center_luma}"
    );
    assert!(
        corner_luma + 60 < center_luma,
        "expected corner ({corner_luma}) significantly darker than center ({center_luma})"
    );
}

#[test]
fn chroma_key_removes_green_background() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (64u32, 64u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);

    // Bottom layer: solid blue background
    let blue_bg = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [0u8, 0, 255, 255].repeat((w * h) as usize),
            stride: w * 4,
        }],
    };

    // Top layer: green background on left half, red subject on right half
    let mut fg_data = Vec::with_capacity((w * h * 4) as usize);
    for _y in 0..h {
        for x in 0..w {
            if x < w / 2 {
                fg_data.extend_from_slice(&[0u8, 255, 0, 255]);
            } else {
                fg_data.extend_from_slice(&[255u8, 0, 0, 255]);
            }
        }
    }
    let green_fg = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: fg_data,
            stride: w * 4,
        }],
    };

    let key_effects = ClipEffectsParams {
        chroma_key_enabled: true,
        chroma_key_rgb: [0.0, 1.0, 0.0],
        chroma_key_similarity: 0.3,
        chroma_key_smoothness: 0.08,
        ..Default::default()
    };

    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[
            RenderLayer::Single(LayerClipInput {
                frame: &blue_bg,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
            RenderLayer::Single(LayerClipInput {
                frame: &green_fg,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: key_effects,
            }),
        ],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();

    // Left half (x = 16, y = 32): green keyed out -> blue background visible
    let left_idx = ((h / 2) * w + (w / 4)) as usize * 4;
    let left = &px[left_idx..left_idx + 4];
    assert!(
        left[2] >= 240 && left[1] <= 15 && left[0] <= 15,
        "expected keyed green area to show blue background, got {left:?}"
    );

    // Right half (x = 48, y = 32): red subject preserved
    let right_idx = ((h / 2) * w + (3 * w / 4)) as usize * 4;
    let right = &px[right_idx..right_idx + 4];
    assert!(
        right[0] >= 240 && right[1] <= 15 && right[2] <= 15,
        "expected red subject to remain opaque, got {right:?}"
    );
}

#[test]
fn chroma_key_disabled_no_despill_and_blue_key_preserves_neutral() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (64u32, 64u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);

    // 1. Disabled chroma key with green key color must NOT despill pure green pixels.
    let green_solid = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [0u8, 255, 0, 255].repeat((w * h) as usize),
            stride: w * 4,
        }],
    };
    let disabled_key = ClipEffectsParams {
        chroma_key_enabled: false,
        chroma_key_rgb: [0.0, 1.0, 0.0],
        chroma_key_similarity: 0.4,
        chroma_key_smoothness: 0.1,
        ..Default::default()
    };
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &green_solid,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: disabled_key,
        })],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let mid = ((h / 2) * w + (w / 2)) as usize * 4;
    assert!(
        px[mid + 1] >= 250 && px[mid] <= 5 && px[mid + 2] <= 5,
        "disabled chroma key must not despill green, got {:?}",
        &px[mid..mid + 4]
    );

    // 2. Blue chroma key removes blue band while preserving neutral gray and red bands.
    let mut fg_data = Vec::with_capacity((w * h * 4) as usize);
    for _y in 0..h {
        for x in 0..w {
            if x < 20 {
                fg_data.extend_from_slice(&[0u8, 0, 255, 255]);
            } else if x < 44 {
                fg_data.extend_from_slice(&[128u8, 128, 128, 255]);
            } else {
                fg_data.extend_from_slice(&[255u8, 0, 0, 255]);
            }
        }
    }
    let blue_fg = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: fg_data,
            stride: w * 4,
        }],
    };
    let blue_key = ClipEffectsParams {
        chroma_key_enabled: true,
        chroma_key_rgb: [0.0, 0.0, 1.0],
        chroma_key_similarity: 0.3,
        chroma_key_smoothness: 0.08,
        ..Default::default()
    };
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[
            RenderLayer::Single(LayerClipInput {
                frame: &green_solid,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
            RenderLayer::Single(LayerClipInput {
                frame: &blue_fg,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: blue_key,
            }),
        ],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let row = (h / 2) * w;
    let p_blue = &px[((row + 10) as usize * 4)..((row + 10) as usize * 4 + 4)];
    assert!(
        p_blue[1] >= 240 && p_blue[0] <= 15 && p_blue[2] <= 15,
        "blue key should reveal green bg, got {p_blue:?}"
    );
    let p_gray = &px[((row + 32) as usize * 4)..((row + 32) as usize * 4 + 4)];
    assert!(
        (p_gray[0] as i32 - 128).abs() <= 4
            && (p_gray[1] as i32 - 128).abs() <= 4
            && (p_gray[2] as i32 - 128).abs() <= 4,
        "blue key must preserve neutral gray, got {p_gray:?}"
    );
    let p_red = &px[((row + 54) as usize * 4)..((row + 54) as usize * 4 + 4)];
    assert!(
        p_red[0] >= 240 && p_red[1] <= 15 && p_red[2] <= 15,
        "blue key must preserve red subject, got {p_red:?}"
    );

    // 3. White balance extreme warm shift clamps cleanly without NaN.
    let gray_solid = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [128u8, 128, 128, 255].repeat((w * h) as usize),
            stride: w * 4,
        }],
    };
    let wb = ClipEffectsParams {
        temperature: 1.0,
        tint: -1.0,
        ..Default::default()
    };
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &gray_solid,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: wb,
        })],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let p_wb = &px[mid..mid + 4];
    assert!(
        p_wb[0] > p_wb[1] && p_wb[0] > p_wb[2] && p_wb[0] >= 150 && p_wb[2] >= 75,
        "expected warm white balance shift on gray, got {p_wb:?}"
    );
}

#[test]
fn v060_crop_and_flip_hv_gpu() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (64u32, 64u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);

    // 4-quadrant frame: TL=Red, TR=Green, BL=Blue, BR=White
    let mut quad_data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let px: [u8; 4] = match (x < w / 2, y < h / 2) {
                (true, true) => [255, 0, 0, 255],
                (false, true) => [0, 255, 0, 255],
                (true, false) => [0, 0, 255, 255],
                (false, false) => [255, 255, 255, 255],
            };
            quad_data.extend_from_slice(&px);
        }
    }
    let quad = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: quad_data,
            stride: w * 4,
        }],
    };
    let blue_bg = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [0u8, 0, 255, 255].repeat((w * h) as usize),
            stride: w * 4,
        }],
    };
    let red_fg = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [255u8, 0, 0, 255].repeat((w * h) as usize),
            stride: w * 4,
        }],
    };

    // 1. Crop left 50% of red_fg over blue_bg -> left side blue, right side red.
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[
            RenderLayer::Single(LayerClipInput {
                frame: &blue_bg,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
            RenderLayer::Single(LayerClipInput {
                frame: &red_fg,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams {
                    crop_left: 0.5,
                    ..Default::default()
                },
            }),
        ],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let sample = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };
    let left_p = sample(&px, 16, 32);
    let right_p = sample(&px, 48, 32);
    assert!(
        left_p[2] >= 245 && left_p[0] <= 10,
        "crop_left=0.5 should reveal blue bg on left, got {left_p:?}"
    );
    assert!(
        right_p[0] >= 245 && right_p[2] <= 10,
        "crop_left=0.5 should keep red fg on right, got {right_p:?}"
    );

    // 2. Flip H + Flip V on 4-quadrant frame: TL becomes BR (White), BR becomes TL (Red).
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &quad,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams {
                flip_h: true,
                flip_v: true,
                ..Default::default()
            },
        })],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let tl = sample(&px, 16, 16);
    let br = sample(&px, 48, 48);
    assert!(
        tl[0] >= 245 && tl[1] >= 245 && tl[2] >= 245,
        "flip_h+flip_v TL should be white, got {tl:?}"
    );
    assert!(
        br[0] >= 245 && br[1] <= 10 && br[2] <= 10,
        "flip_h+flip_v BR should be red, got {br:?}"
    );
}

#[test]
fn v060_hue_shift_blur_sharpen_and_color_wheels_gpu() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (64u32, 64u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);

    // 1. Hue shift +120 deg rotates pure red -> pure green.
    let red = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [255u8, 0, 0, 255].repeat((w * h) as usize),
            stride: w * 4,
        }],
    };
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &red,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams {
                hue_shift_deg: 120.0,
                ..Default::default()
            },
        })],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let mid = ((h / 2) * w + (w / 2)) as usize * 4;
    assert!(
        px[mid + 1] >= 240 && px[mid] <= 15 && px[mid + 2] <= 15,
        "hue_shift +120deg on red expected green, got {:?}",
        &px[mid..mid + 4]
    );

    // 2. Blur softens a sharp vertical black/white edge; Sharpen boosts contrast near a soft edge.
    let mut edge_data = Vec::with_capacity((w * h * 4) as usize);
    for _y in 0..h {
        for x in 0..w {
            let v = if x < w / 2 { 0u8 } else { 255u8 };
            edge_data.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let edge = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: edge_data,
            stride: w * 4,
        }],
    };
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &edge,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams {
                blur_radius: 0.5,
                ..Default::default()
            },
        })],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    // At x = 30 (just left of the x=32 step), blur must bleed white into the black side.
    let blur_luma = px[((h / 2) * w + 30) as usize * 4];
    assert!(
        blur_luma > 25 && blur_luma < 230,
        "expected blurred edge transition at x=30, got luma={blur_luma}"
    );

    // Soft step (100 -> 156 across x=32) with sharpen should push x=32 brighter than 156.
    let mut soft_data = Vec::with_capacity((w * h * 4) as usize);
    for _y in 0..h {
        for x in 0..w {
            let v = if x < w / 2 { 100u8 } else { 156u8 };
            soft_data.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let soft_edge = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: soft_data,
            stride: w * 4,
        }],
    };
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &soft_edge,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams {
                sharpen_amount: 1.5,
                ..Default::default()
            },
        })],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let sharp_right = px[((h / 2) * w + 32) as usize * 4];
    let sharp_left = px[((h / 2) * w + 31) as usize * 4];
    assert!(
        sharp_right > 165 && sharp_left < 90,
        "expected sharpen to increase edge contrast, got left={sharp_left}, right={sharp_right}"
    );

    // 3. 3-Way Color Wheels (Lift / Gamma / Gain) in linear light.
    let gray = VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: [128u8, 128, 128, 255].repeat((w * h) as usize),
            stride: w * 4,
        }],
    };
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Single(LayerClipInput {
            frame: &gray,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams {
                lift: [0.15, 0.0, -0.5], // negative blue tests NaN-safe clamp to 0 before pow()
                gamma: [1.5, 1.0, 0.8],
                gain: [1.4, 1.0, 0.5],
                ..Default::default()
            },
        })],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let c = &px[mid..mid + 4];
    assert!(
        c[0] > 180 && (c[1] as i32 - 128).abs() <= 4 && c[2] <= 5,
        "expected color wheels to boost R, preserve G, clamp B to 0 without NaN, got {c:?}"
    );
}

#[test]
fn v060_blend_modes_and_transitions_gpu() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (64u32, 64u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);

    let make_solid = |rgba: [u8; 4]| VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: rgba.repeat((w * h) as usize),
            stride: w * 4,
        }],
    };
    let red = make_solid([255, 0, 0, 255]);
    let blue = make_solid([0, 0, 255, 255]);
    let gray = make_solid([188, 188, 188, 255]); // ~0.5 linear

    // 1. BlendMode::Add: red + blue = magenta (255, 0, 255)
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[
            RenderLayer::Single(LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
            RenderLayer::Single(LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams {
                    blend_mode: kadr_core::BlendMode::Add,
                    ..Default::default()
                },
            }),
        ],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let mid = ((h / 2) * w + (w / 2)) as usize * 4;
    assert!(
        px[mid] >= 245 && px[mid + 1] <= 5 && px[mid + 2] >= 245,
        "BlendMode::Add red+blue expected magenta, got {:?}",
        &px[mid..mid + 4]
    );

    // 2. BlendMode::Multiply: red * gray(~0.5 linear) -> dimmed red (~188, 0, 0)
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[
            RenderLayer::Single(LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
            RenderLayer::Single(LayerClipInput {
                frame: &gray,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams {
                    blend_mode: kadr_core::BlendMode::Multiply,
                    ..Default::default()
                },
            }),
        ],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    assert!(
        (px[mid] as i32 - 188).abs() <= 8 && px[mid + 1] <= 5 && px[mid + 2] <= 5,
        "BlendMode::Multiply red*gray expected (~188, 0, 0), got {:?}",
        &px[mid..mid + 4]
    );

    // Smoke-test all remaining blend modes (Screen, Overlay, Darken, Lighten) for zero panics.
    for mode in [
        kadr_core::BlendMode::Screen,
        kadr_core::BlendMode::Overlay,
        kadr_core::BlendMode::Darken,
        kadr_core::BlendMode::Lighten,
    ] {
        let _ = comp.render_to_preview(
            w,
            h,
            &[
                RenderLayer::Single(LayerClipInput {
                    frame: &red,
                    transform: Transform::default(),
                    base_rotation_deg: 0,
                    opacity: 1.0,
                    color_adjust: (0.0, 1.0, 1.0),
                    effects: ClipEffectsParams::default(),
                }),
                RenderLayer::Single(LayerClipInput {
                    frame: &blue,
                    transform: Transform::default(),
                    base_rotation_deg: 0,
                    opacity: 1.0,
                    color_adjust: (0.0, 1.0, 1.0),
                    effects: ClipEffectsParams {
                        blend_mode: mode,
                        ..Default::default()
                    },
                }),
            ],
        );
    }

    // 3. TransitionKind::WipeLeft at p=0.5: left half shows right clip (blue), right half shows left clip (red).
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Transition {
            left: LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            right: LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            progress: 0.5,
            kind: TransitionKind::WipeLeft,
        }],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let left_idx = ((h / 2) * w + 16) as usize * 4;
    let right_idx = ((h / 2) * w + 48) as usize * 4;
    assert!(
        px[left_idx + 2] >= 245 && px[left_idx] <= 10,
        "WipeLeft p=0.5 left side should be blue (right clip), got {:?}",
        &px[left_idx..left_idx + 4]
    );
    assert!(
        px[right_idx] >= 245 && px[right_idx + 2] <= 10,
        "WipeLeft p=0.5 right side should be red (left clip), got {:?}",
        &px[right_idx..right_idx + 4]
    );

    // 4. DipToBlack & DipToWhite midpoints + remaining transitions smoke test.
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Transition {
            left: LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            right: LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            progress: 0.5,
            kind: TransitionKind::DipToBlack,
        }],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    assert!(
        px[mid] <= 5 && px[mid + 1] <= 5 && px[mid + 2] <= 5,
        "DipToBlack p=0.5 expected black, got {:?}",
        &px[mid..mid + 4]
    );

    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[RenderLayer::Transition {
            left: LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            right: LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            },
            progress: 0.5,
            kind: TransitionKind::DipToWhite,
        }],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    assert!(
        px[mid] >= 250 && px[mid + 1] >= 250 && px[mid + 2] >= 250,
        "DipToWhite p=0.5 expected white, got {:?}",
        &px[mid..mid + 4]
    );

    for kind in [
        TransitionKind::WipeRight,
        TransitionKind::WipeUp,
        TransitionKind::WipeDown,
        TransitionKind::ZoomIn,
    ] {
        let _ = comp.render_to_preview(
            w,
            h,
            &[RenderLayer::Transition {
                left: LayerClipInput {
                    frame: &red,
                    transform: Transform::default(),
                    base_rotation_deg: 0,
                    opacity: 1.0,
                    color_adjust: (0.0, 1.0, 1.0),
                    effects: ClipEffectsParams::default(),
                },
                right: LayerClipInput {
                    frame: &blue,
                    transform: Transform::default(),
                    base_rotation_deg: 0,
                    opacity: 1.0,
                    color_adjust: (0.0, 1.0, 1.0),
                    effects: ClipEffectsParams::default(),
                },
                progress: 0.5,
                kind,
            }],
        );
    }
}

#[test]
fn v061_crop_flip_order_darken_discard_and_transition_boundaries_gpu() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (64u32, 64u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);

    let make_solid = |rgba: [u8; 4]| VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: rgba.repeat((w * h) as usize),
            stride: w * 4,
        }],
    };
    let red = make_solid([255, 0, 0, 255]);
    let blue = make_solid([0, 0, 255, 255]);
    let sample = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };

    // 1. Crop left 50% + flip_h: crop must stay on screen-left half, revealing blue bg on left.
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[
            RenderLayer::Single(LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
            RenderLayer::Single(LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams {
                    crop_left: 0.5,
                    flip_h: true,
                    ..Default::default()
                },
            }),
        ],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let left_p = sample(&px, 16, 32);
    let right_p = sample(&px, 48, 32);
    assert!(
        left_p[2] >= 245 && left_p[0] <= 10,
        "crop_left=0.5 + flip_h must still reveal blue bg on screen-left, got {left_p:?}"
    );
    assert!(
        right_p[0] >= 245 && right_p[2] <= 10,
        "crop_left=0.5 + flip_h must keep red fg on screen-right, got {right_p:?}"
    );

    // 2. Overlapping crop (crop_left + crop_right >= 1.0) + BlendMode::Darken must discard cleanly
    //    and preserve the lower blue layer (never turning it black).
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[
            RenderLayer::Single(LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
            RenderLayer::Single(LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams {
                    crop_left: 0.6,
                    crop_right: 0.6,
                    blend_mode: kadr_core::BlendMode::Darken,
                    ..Default::default()
                },
            }),
        ],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    let mid_p = sample(&px, 32, 32);
    assert!(
        mid_p[2] >= 245 && mid_p[0] <= 10,
        "overlapping crop with Darken must discard cleanly and preserve blue bg, got {mid_p:?}"
    );

    // 3. All 8 TransitionKinds at progress = 0.0, 0.5, 1.0 (plus WipeLeft on flipped right clip).
    for kind in TransitionKind::ALL {
        for progress in [0.0_f32, 0.5, 1.0] {
            let (tex, _) = comp.render_to_preview(
                w,
                h,
                &[RenderLayer::Transition {
                    left: LayerClipInput {
                        frame: &red,
                        transform: Transform::default(),
                        base_rotation_deg: 0,
                        opacity: 1.0,
                        color_adjust: (0.0, 1.0, 1.0),
                        effects: ClipEffectsParams::default(),
                    },
                    right: LayerClipInput {
                        frame: &blue,
                        transform: Transform::default(),
                        base_rotation_deg: 0,
                        opacity: 1.0,
                        color_adjust: (0.0, 1.0, 1.0),
                        effects: ClipEffectsParams {
                            flip_h: kind == TransitionKind::WipeLeft,
                            ..Default::default()
                        },
                    },
                    progress,
                    kind,
                }],
            );
            let px = readback_rgba8(&ctx, tex, w, h).unwrap();
            let c = sample(&px, 32, 32);
            if progress == 0.0 {
                assert!(
                    c[0] >= 240 && c[2] <= 15,
                    "{kind:?} at p=0.0 expected pure red left clip, got {c:?}"
                );
            } else if progress == 1.0 {
                assert!(
                    c[2] >= 240 && c[0] <= 15,
                    "{kind:?} at p=1.0 expected pure blue right clip, got {c:?}"
                );
            } else if kind == TransitionKind::WipeLeft {
                let lp = sample(&px, 16, 32);
                let rp = sample(&px, 48, 32);
                assert!(
                    lp[2] >= 240 && rp[0] >= 240,
                    "WipeLeft on flip_h right clip at p=0.5 must wipe left->right, got left={lp:?} right={rp:?}"
                );
            }
        }
    }
}

#[test]
fn v070_dual_pipeline_fast_path_routing_and_alpha_blending() {
    let Some(ctx) = require_gpu() else {
        return;
    };
    let (w, h) = (64u32, 64u32);
    let mut comp = Compositor::new(ctx.clone(), w, h);

    let make_solid = |rgba: [u8; 4]| VideoFrame {
        frame_id: kadr_core::next_frame_id(),
        width: w,
        height: h,
        pts: Time::ZERO,
        format: PixelFormat::Rgba8,
        color: ColorInfo::default(),
        planes: vec![Plane {
            data: rgba.repeat((w * h) as usize),
            stride: w * 4,
        }],
    };
    let blue = make_solid([0, 0, 255, 255]);
    let red = make_solid([255, 0, 0, 255]);

    // Two neutral layers (blue bg + 50% opacity red fg) must both route to fast_pipeline.
    let (tex, _) = comp.render_to_preview(
        w,
        h,
        &[
            RenderLayer::Single(LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
            RenderLayer::Single(LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 0.5,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
        ],
    );
    let px = readback_rgba8(&ctx, tex, w, h).unwrap();
    assert_eq!(comp.fast_path_draws(), 2);
    assert_eq!(comp.full_path_draws(), 0);
    let mid = ((h / 2) * w + (w / 2)) as usize * 4;
    // Linear 0.5 red + 0.5 blue -> sRGB ~(188, 0, 188)
    assert!(
        (px[mid] as i32 - 188).abs() <= 4
            && px[mid + 1] <= 3
            && (px[mid + 2] as i32 - 188).abs() <= 4,
        "fast-path 50% alpha blend got {:?}",
        &px[mid..mid + 4]
    );

    // Effect layer + transition must route to the full pipeline.
    let _ = comp.render_to_preview(
        w,
        h,
        &[
            RenderLayer::Single(LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.05, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
            RenderLayer::Transition {
                left: LayerClipInput {
                    frame: &red,
                    transform: Transform::default(),
                    base_rotation_deg: 0,
                    opacity: 1.0,
                    color_adjust: (0.0, 1.0, 1.0),
                    effects: ClipEffectsParams::default(),
                },
                right: LayerClipInput {
                    frame: &blue,
                    transform: Transform::default(),
                    base_rotation_deg: 0,
                    opacity: 1.0,
                    color_adjust: (0.0, 1.0, 1.0),
                    effects: ClipEffectsParams::default(),
                },
                progress: 0.5,
                kind: TransitionKind::CrossDissolve,
            },
        ],
    );
    assert_eq!(comp.fast_path_draws(), 2);
    assert_eq!(comp.full_path_draws(), 2);

    // Switching precision must rebuild fast_pipeline cleanly without validation errors.
    comp.set_precision(CompositorPrecision::Compact8Unorm);
    let (tex_c, _) = comp.render_to_preview(
        w,
        h,
        &[
            RenderLayer::Single(LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
            RenderLayer::Single(LayerClipInput {
                frame: &red,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 0.5,
                color_adjust: (0.0, 1.0, 1.0),
                effects: ClipEffectsParams::default(),
            }),
        ],
    );
    let px_c = readback_rgba8(&ctx, tex_c, w, h).unwrap();
    assert_eq!(comp.fast_path_draws(), 4);
    assert!(
        (px_c[mid] as i32 - 188).abs() <= 6
            && px_c[mid + 1] <= 3
            && (px_c[mid + 2] as i32 - 188).abs() <= 6,
        "compact fast-path 50% alpha blend got {:?}",
        &px_c[mid..mid + 4]
    );
}
