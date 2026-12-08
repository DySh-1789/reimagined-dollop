struct YuvParams {
    format_kind: u32, // 0 = Yuv420p, 1 = Nv12, 2 = Rgba8
    color_space: u32, // 0 = Bt601, 1 = Bt709
    color_range: u32, // 0 = Limited, 1 = Full
    _pad: u32,
}

@group(0) @binding(0) var<uniform> params: YuvParams;
@group(0) @binding(1) var tex_p0: texture_2d<f32>;
@group(0) @binding(2) var tex_p1: texture_2d<f32>;
@group(0) @binding(3) var tex_p2: texture_2d<f32>;
@group(0) @binding(4) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    let p = vec2<f32>(f32((idx << 1u) & 2u), f32(idx & 2u));
    var out: VsOut;
    out.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    out.uv = vec2<f32>(p.x, 1.0 - p.y);
    return out;
}

fn srgb_to_linear_ch(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if x <= 0.04045 {
        return x / 12.92;
    }
    return pow((x + 0.055) / 1.055, 2.4);
}

fn srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        srgb_to_linear_ch(rgb.r),
        srgb_to_linear_ch(rgb.g),
        srgb_to_linear_ch(rgb.b),
    );
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if params.format_kind == 2u {
        let rgba = textureSample(tex_p0, samp, in.uv);
        return vec4<f32>(srgb_to_linear(rgba.rgb), rgba.a);
    }

    let y_raw = textureSample(tex_p0, samp, in.uv).r;
    var cb_raw: f32;
    var cr_raw: f32;
    if params.format_kind == 0u {
        cb_raw = textureSample(tex_p1, samp, in.uv).r;
        cr_raw = textureSample(tex_p2, samp, in.uv).r;
    } else {
        let uv = textureSample(tex_p1, samp, in.uv).rg;
        cb_raw = uv.r;
        cr_raw = uv.g;
    }

    var y: f32;
    var cb: f32;
    var cr: f32;
    if params.color_range == 0u {
        // Limited / TV range: Y [16..235], C [16..240]
        y = (y_raw - 16.0 / 255.0) * (255.0 / 219.0);
        cb = (cb_raw - 128.0 / 255.0) * (255.0 / 224.0);
        cr = (cr_raw - 128.0 / 255.0) * (255.0 / 224.0);
    } else {
        y = y_raw;
        cb = cb_raw - 128.0 / 255.0;
        cr = cr_raw - 128.0 / 255.0;
    }

    var r: f32;
    var g: f32;
    var b: f32;
    if params.color_space == 0u {
        // BT.601
        r = y + 1.402 * cr;
        g = y - 0.344136286 * cb - 0.714136286 * cr;
        b = y + 1.772 * cb;
    } else {
        // BT.709
        r = y + 1.5748 * cr;
        g = y - 0.187324273 * cb - 0.468124273 * cr;
        b = y + 1.8556 * cb;
    }

    let rgb_gamma = clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(srgb_to_linear(rgb_gamma), 1.0);
}
