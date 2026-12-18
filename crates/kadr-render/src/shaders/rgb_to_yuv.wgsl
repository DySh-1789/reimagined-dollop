struct RgbToYuvParams {
    width: u32,
    height: u32,
    y_u32_stride: u32,
    uv_u32_stride: u32,
    u_offset_u32: u32,
    v_offset_u32: u32,
    skip_srgb_encode: u32,
    _pad: u32,
}

@group(0) @binding(0) var<uniform> params: RgbToYuvParams;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> yuv_out: array<u32>;

fn linear_to_srgb_ch(x: f32) -> f32 {
    let c = clamp(select(0.0, x, x == x), 0.0, 1.0);
    let s1 = sqrt(c);
    let s2 = sqrt(s1);
    let s3 = sqrt(s2);
    return clamp(0.662002687 * s1 + 0.684122060 * s2 - 0.323583601 * s3 - 0.0225411470 * c, 0.0, 1.0);
}

fn load_srgb(x: u32, y: u32) -> vec3<f32> {
    let cx = min(x, params.width - 1u);
    let cy = min(y, params.height - 1u);
    let c = textureLoad(src_tex, vec2<i32>(i32(cx), i32(cy)), 0);
    if params.skip_srgb_encode != 0u {
        return clamp(c.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    return vec3<f32>(
        linear_to_srgb_ch(c.r),
        linear_to_srgb_ch(c.g),
        linear_to_srgb_ch(c.b),
    );
}

fn rgb_to_y_byte(rgb: vec3<f32>) -> u32 {
    let y01 = 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b;
    return u32(clamp(round(16.0 + 219.0 * y01), 16.0, 235.0));
}

fn avg_rgb_to_uv_bytes(rgb: vec3<f32>) -> vec2<u32> {
    let cb = -0.114572106 * rgb.r - 0.385427894 * rgb.g + 0.5 * rgb.b;
    let cr = 0.5 * rgb.r - 0.454152908 * rgb.g - 0.045847092 * rgb.b;
    let u_val = u32(clamp(round(128.0 + 224.0 * cb), 16.0, 240.0));
    let v_val = u32(clamp(round(128.0 + 224.0 * cr), 16.0, 240.0));
    return vec2<u32>(u_val, v_val);
}

// Each thread processes an 8x2 pixel tile, reading every source pixel exactly once:
// writes up to 2 u32 words of Y for row y0, up to 2 u32 words of Y for row y0+1,
// and 1 u32 word of U + 1 u32 word of V for chroma row cy = y0 / 2.
@compute @workgroup_size(8, 8, 1)
fn cs_yuv(@builtin(global_invocation_id) gid: vec3<u32>) {
    let base_x = gid.x * 8u;
    let y0 = gid.y * 2u;
    if base_x >= params.width || y0 >= params.height {
        return;
    }
    let y1 = y0 + 1u;
    let has_y1 = y1 < params.height;
    let uv_w = (params.width + 1u) / 2u;
    let uv_h = (params.height + 1u) / 2u;

    var y_r0_lo: u32 = 0u;
    var y_r0_hi: u32 = 0u;
    var y_r1_lo: u32 = 0u;
    var y_r1_hi: u32 = 0u;
    var u_pack: u32 = 0u;
    var v_pack: u32 = 0u;

    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let px = base_x + k * 2u;
        let c00 = load_srgb(px, y0);
        let c10 = load_srgb(px + 1u, y0);
        let c01 = load_srgb(px, y1);
        let c11 = load_srgb(px + 1u, y1);

        let ya0 = rgb_to_y_byte(c00);
        let yb0 = rgb_to_y_byte(c10);
        let ya1 = rgb_to_y_byte(c01);
        let yb1 = rgb_to_y_byte(c11);

        if k < 2u {
            let sh = k * 16u;
            y_r0_lo = y_r0_lo | (ya0 << sh) | (yb0 << (sh + 8u));
            y_r1_lo = y_r1_lo | (ya1 << sh) | (yb1 << (sh + 8u));
        } else {
            let sh = (k - 2u) * 16u;
            y_r0_hi = y_r0_hi | (ya0 << sh) | (yb0 << (sh + 8u));
            y_r1_hi = y_r1_hi | (ya1 << sh) | (yb1 << (sh + 8u));
        }

        let uv = avg_rgb_to_uv_bytes((c00 + c10 + c01 + c11) * 0.25);
        let csh = k * 8u;
        u_pack = u_pack | (uv.x << csh);
        v_pack = v_pack | (uv.y << csh);
    }

    let y_col0 = gid.x * 2u;
    let row0_base = y0 * params.y_u32_stride + y_col0;
    yuv_out[row0_base] = y_r0_lo;
    if base_x + 4u < params.width {
        yuv_out[row0_base + 1u] = y_r0_hi;
    }

    if has_y1 {
        let row1_base = y1 * params.y_u32_stride + y_col0;
        yuv_out[row1_base] = y_r1_lo;
        if base_x + 4u < params.width {
            yuv_out[row1_base + 1u] = y_r1_hi;
        }
    }

    if gid.y < uv_h && gid.x * 4u < uv_w {
        let uv_idx = gid.y * params.uv_u32_stride + gid.x;
        yuv_out[params.u_offset_u32 + uv_idx] = u_pack;
        yuv_out[params.v_offset_u32 + uv_idx] = v_pack;
    }
}

// Same 8x2 tile layout, bindings, uniforms, and BT.709 color math as cs_yuv,
// but writes semi-planar NV12 interleaved UV pairs packed as u32 (u | (v << 8))
// starting at params.u_offset_u32 with row stride params.uv_u32_stride.
@compute @workgroup_size(8, 8, 1)
fn cs_nv12(@builtin(global_invocation_id) gid: vec3<u32>) {
    let base_x = gid.x * 8u;
    let y0 = gid.y * 2u;
    if base_x >= params.width || y0 >= params.height {
        return;
    }
    let y1 = y0 + 1u;
    let has_y1 = y1 < params.height;
    let uv_w = (params.width + 1u) / 2u;
    let uv_h = (params.height + 1u) / 2u;

    var y_r0_lo: u32 = 0u;
    var y_r0_hi: u32 = 0u;
    var y_r1_lo: u32 = 0u;
    var y_r1_hi: u32 = 0u;
    var uv_lo: u32 = 0u;
    var uv_hi: u32 = 0u;

    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let px = base_x + k * 2u;
        let c00 = load_srgb(px, y0);
        let c10 = load_srgb(px + 1u, y0);
        let c01 = load_srgb(px, y1);
        let c11 = load_srgb(px + 1u, y1);

        let ya0 = rgb_to_y_byte(c00);
        let yb0 = rgb_to_y_byte(c10);
        let ya1 = rgb_to_y_byte(c01);
        let yb1 = rgb_to_y_byte(c11);
        let uv = avg_rgb_to_uv_bytes((c00 + c10 + c01 + c11) * 0.25);
        let uv_pair = uv.x | (uv.y << 8u);

        if k < 2u {
            let sh = k * 16u;
            y_r0_lo = y_r0_lo | (ya0 << sh) | (yb0 << (sh + 8u));
            y_r1_lo = y_r1_lo | (ya1 << sh) | (yb1 << (sh + 8u));
            uv_lo = uv_lo | (uv_pair << sh);
        } else {
            let sh = (k - 2u) * 16u;
            y_r0_hi = y_r0_hi | (ya0 << sh) | (yb0 << (sh + 8u));
            y_r1_hi = y_r1_hi | (ya1 << sh) | (yb1 << (sh + 8u));
            uv_hi = uv_hi | (uv_pair << sh);
        }
    }

    let y_col0 = gid.x * 2u;
    let row0_base = y0 * params.y_u32_stride + y_col0;
    yuv_out[row0_base] = y_r0_lo;
    if base_x + 4u < params.width {
        yuv_out[row0_base + 1u] = y_r0_hi;
    }

    if has_y1 {
        let row1_base = y1 * params.y_u32_stride + y_col0;
        yuv_out[row1_base] = y_r1_lo;
        if base_x + 4u < params.width {
            yuv_out[row1_base + 1u] = y_r1_hi;
        }
    }

    if gid.y < uv_h && gid.x * 4u < uv_w {
        let uv_base = params.u_offset_u32 + gid.y * params.uv_u32_stride + y_col0;
        yuv_out[uv_base] = uv_lo;
        if gid.x * 4u + 2u < uv_w {
            yuv_out[uv_base + 1u] = uv_hi;
        }
    }
}
