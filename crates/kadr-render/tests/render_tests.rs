use kadr_core::{
    ColorInfo, ColorRange, ColorSpace, PixelFormat, Plane, Time, Transform, TransitionKind,
    VideoFrame,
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
            },
            right: LayerClipInput {
                frame: &blue,
                transform: Transform::default(),
                base_rotation_deg: 0,
                opacity: 1.0,
                color_adjust: (0.0, 1.0, 1.0),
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
    let mut yuv_rb = YuvReadback::new(&ctx.device);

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
