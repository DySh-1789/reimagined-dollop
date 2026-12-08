struct RgbToYuvParams {
    width: u32,
    height: u32,
    y_u32_stride: u32,
    uv_u32_stride: u32,
}

@group(0) @binding(0) var<uniform> params: RgbToYuvParams;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> y_out: array<u32>;
@group(0) @binding(3) var<storage, read_write> u_out: array<u32>;
@group(0) @binding(4) var<storage, read_write> v_out: array<u32>;

fn linear_to_srgb_ch(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if x <= 0.0031308 {
        return x * 12.92;
    }
    return 1.055 * pow(x, 1.0 / 2.4) - 0.055;
}

fn load_srgb(x: u32, y: u32) -> vec3<f32> {
    let cx = min(x, params.width - 1u);
    let cy = min(y, params.height - 1u);
    let c = textureLoad(src_tex, vec2<i32>(i32(cx), i32(cy)), 0);
    return vec3<f32>(
        linear_to_srgb_ch(c.r),
        linear_to_srgb_ch(c.g),
        linear_to_srgb_ch(c.b),
    );
}

fn y_byte_at(x: u32, y: u32) -> u32 {
    let rgb = load_srgb(x, y);
    let y01 = 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b;
    let val = clamp(round(16.0 + 219.0 * y01), 16.0, 235.0);
    return u32(val);
}

fn uv_bytes_at(cx: u32, cy: u32) -> vec2<u32> {
    let x0 = cx * 2u;
    let y0 = cy * 2u;
    let rgb = (
        load_srgb(x0, y0)
        + load_srgb(x0 + 1u, y0)
        + load_srgb(x0, y0 + 1u)
        + load_srgb(x0 + 1u, y0 + 1u)
    ) * 0.25;
    let cb = -0.114572106 * rgb.r - 0.385427894 * rgb.g + 0.5 * rgb.b;
    let cr = 0.5 * rgb.r - 0.454152908 * rgb.g - 0.045847092 * rgb.b;
    let u_val = u32(clamp(round(128.0 + 224.0 * cb), 16.0, 240.0));
    let v_val = u32(clamp(round(128.0 + 224.0 * cr), 16.0, 240.0));
    return vec2<u32>(u_val, v_val);
}

@compute @workgroup_size(8, 8, 1)
fn cs_y(@builtin(global_invocation_id) gid: vec3<u32>) {
    let base_x = gid.x * 4u;
    let y = gid.y;
    if base_x >= params.width || y >= params.height {
        return;
    }
    let b0 = y_byte_at(base_x + 0u, y);
    let b1 = y_byte_at(base_x + 1u, y);
    let b2 = y_byte_at(base_x + 2u, y);
    let b3 = y_byte_at(base_x + 3u, y);
    y_out[y * params.y_u32_stride + gid.x] = b0 | (b1 << 8u) | (b2 << 16u) | (b3 << 24u);
}

@compute @workgroup_size(8, 8, 1)
fn cs_uv(@builtin(global_invocation_id) gid: vec3<u32>) {
    let uv_w = (params.width + 1u) / 2u;
    let uv_h = (params.height + 1u) / 2u;
    let base_cx = gid.x * 4u;
    let cy = gid.y;
    if base_cx >= uv_w || cy >= uv_h {
        return;
    }
    let p0 = uv_bytes_at(base_cx + 0u, cy);
    let p1 = uv_bytes_at(base_cx + 1u, cy);
    let p2 = uv_bytes_at(base_cx + 2u, cy);
    let p3 = uv_bytes_at(base_cx + 3u, cy);
    let idx = cy * params.uv_u32_stride + gid.x;
    u_out[idx] = p0.x | (p1.x << 8u) | (p2.x << 16u) | (p3.x << 24u);
    v_out[idx] = p0.y | (p1.y << 8u) | (p2.y << 16u) | (p3.y << 24u);
}
