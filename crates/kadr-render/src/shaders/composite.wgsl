struct LayerParams {
    canvas_size: vec2<f32>,
    source_size: vec2<f32>,
    offset: vec2<f32>,
    scale: vec2<f32>,
    rotation_rad: f32,
    opacity: f32,
    brightness: f32,
    contrast: f32,
    saturation: f32,
    base_rotation_rad: f32,
    format_kind: u32, // 0 = Yuv420p, 1 = Nv12, 2 = Rgba8
    color_space: u32, // 0 = Bt601, 1 = Bt709
    color_range: u32, // 0 = Limited, 1 = Full
    vignette: f32,
    temperature: f32,
    tint: f32,
    chroma_key_rgb_sim: vec4<f32>,   // .xyz = key RGB, .w = similarity
    chroma_key_smooth_en: vec4<f32>, // .x = smoothness, .y = enabled (0/1), .zw = 0
}

@group(0) @binding(0) var<uniform> params: LayerParams;
@group(0) @binding(1) var tex_p0: texture_2d<f32>;
@group(0) @binding(2) var tex_p1: texture_2d<f32>;
@group(0) @binding(3) var tex_p2: texture_2d<f32>;
@group(0) @binding(4) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    // Two triangles covering [-0.5, +0.5]^2
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-0.5, -0.5),
        vec2<f32>( 0.5, -0.5),
        vec2<f32>( 0.5,  0.5),
        vec2<f32>(-0.5, -0.5),
        vec2<f32>( 0.5,  0.5),
        vec2<f32>(-0.5,  0.5),
    );
    var uvs = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 0.0),
    );
    let c = corners[vid];
    let uv = uvs[vid];

    // 1. Fit using base orientation only (portrait/landscape display matrix)
    let cos_b = cos(params.base_rotation_rad);
    let sin_b = sin(params.base_rotation_rad);
    let base_w = params.source_size.x * abs(cos_b) + params.source_size.y * abs(sin_b);
    let base_h = params.source_size.x * abs(sin_b) + params.source_size.y * abs(cos_b);
    let fit = min(params.canvas_size.x / max(base_w, 1.0), params.canvas_size.y / max(base_h, 1.0));

    // 2. Rotate raw source dimensions to display orientation, then apply fit and user scale
    let raw_px = c * params.source_size;
    let oriented_px = vec2<f32>(
        raw_px.x * cos_b - raw_px.y * sin_b,
        raw_px.x * sin_b + raw_px.y * cos_b,
    );
    let scaled_px = vec2<f32>(
        oriented_px.x * fit * params.scale.x,
        oriented_px.y * fit * params.scale.y,
    );

    // 3. Apply user rotation without shrinking scale
    let cos_u = cos(params.rotation_rad);
    let sin_u = sin(params.rotation_rad);
    let rotated = vec2<f32>(
        scaled_px.x * cos_u - scaled_px.y * sin_u,
        scaled_px.x * sin_u + scaled_px.y * cos_u,
    );

    let ndc = vec2<f32>(
        rotated.x / (params.canvas_size.x * 0.5) + params.offset.x,
        rotated.y / (params.canvas_size.y * 0.5) + params.offset.y,
    );

    var out: VsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = uv;
    return out;
}

fn srgb_to_linear_ch(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if x <= 0.04045 {
        return x / 12.92;
    }
    return pow((x + 0.055) / 1.055, 2.4);
}

fn rgb_to_cbcr(c: vec3<f32>) -> vec2<f32> {
    let cb = -0.1146 * c.r - 0.3854 * c.g + 0.5000 * c.b;
    let cr =  0.5000 * c.r - 0.4542 * c.g - 0.0458 * c.b;
    return vec2<f32>(cb, cr);
}

fn sample_gamma_rgba(uv: vec2<f32>) -> vec4<f32> {
    if params.format_kind == 2u {
        return textureSample(tex_p0, samp, uv);
    }

    let y_raw = textureSample(tex_p0, samp, uv).r;
    // MPEG-2 / H.264 4:2:0 chroma is sited horizontally left-aligned with the even luma column
    // (u = (2k + 0.5) / W), while chroma texel k is centered at (k + 0.5) / (W / 2) = (2k + 1) / W,
    // so sampling chroma requires shifting +0.5 luma texels (+0.5 / source_size.x).
    let chroma_uv = vec2<f32>(
        clamp(uv.x + 0.5 / max(params.source_size.x, 2.0), 0.0, 1.0),
        uv.y,
    );
    var cb_raw: f32;
    var cr_raw: f32;
    if params.format_kind == 0u {
        cb_raw = textureSample(tex_p1, samp, chroma_uv).r;
        cr_raw = textureSample(tex_p2, samp, chroma_uv).r;
    } else {
        let uv_s = textureSample(tex_p1, samp, chroma_uv).rg;
        cb_raw = uv_s.r;
        cr_raw = uv_s.g;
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

    return vec4<f32>(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let gamma_rgba = sample_gamma_rgba(in.uv);
    var g = gamma_rgba.rgb;

    if abs(params.brightness) > 0.0001 || abs(params.contrast - 1.0) > 0.0001 || abs(params.saturation - 1.0) > 0.0001 {
        g = clamp(g + vec3<f32>(params.brightness), vec3<f32>(0.0), vec3<f32>(1.0));
        g = clamp((g - vec3<f32>(0.5)) * params.contrast + vec3<f32>(0.5), vec3<f32>(0.0), vec3<f32>(1.0));
        let lum = dot(g, vec3<f32>(0.2126, 0.7152, 0.0722));
        g = clamp(mix(vec3<f32>(lum), g, params.saturation), vec3<f32>(0.0), vec3<f32>(1.0));
    }

    // White balance (temperature & tint)
    if abs(params.temperature) > 0.0001 || abs(params.tint) > 0.0001 {
        g = clamp(
            vec3<f32>(
                g.r + params.temperature * 0.15,
                g.g + params.tint * 0.12,
                g.b - params.temperature * 0.15,
            ),
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
    }

    var alpha = clamp(gamma_rgba.a * params.opacity, 0.0, 1.0);

    // Chroma key in CbCr space with soft despill
    if params.chroma_key_smooth_en.y > 0.5 {
        let key_rgb = clamp(params.chroma_key_rgb_sim.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
        let sim = clamp(params.chroma_key_rgb_sim.w, 0.0, 1.0);
        let smooth_w = max(params.chroma_key_smooth_en.x, 0.001);
        let dist = distance(rgb_to_cbcr(g), rgb_to_cbcr(key_rgb));
        let mask = smoothstep(sim, sim + smooth_w, dist);
        alpha = alpha * mask;

        let spill_weight = 1.0 - smoothstep(sim, sim + smooth_w * 2.0, dist);
        let key_chroma = max(key_rgb.r, max(key_rgb.g, key_rgb.b)) - min(key_rgb.r, min(key_rgb.g, key_rgb.b));
        if spill_weight > 0.0001 && key_chroma > 0.05 {
            if key_rgb.g >= key_rgb.r && key_rgb.g >= key_rgb.b {
                let limit = max(g.r, g.b);
                g.g = mix(g.g, min(g.g, limit), spill_weight * 0.8);
            } else if key_rgb.b >= key_rgb.r && key_rgb.b >= key_rgb.g {
                let limit = max(g.r, g.g);
                g.b = mix(g.b, min(g.b, limit), spill_weight * 0.8);
            } else {
                let limit = max(g.g, g.b);
                g.r = mix(g.r, min(g.r, limit), spill_weight * 0.8);
            }
            g = clamp(g, vec3<f32>(0.0), vec3<f32>(1.0));
        }
    }

    var rgb = vec3<f32>(
        srgb_to_linear_ch(g.r),
        srgb_to_linear_ch(g.g),
        srgb_to_linear_ch(g.b),
    );

    // Vignette in linear light
    if params.vignette > 0.0001 {
        let d = length((in.uv - vec2<f32>(0.5, 0.5)) * vec2<f32>(1.41421356, 1.41421356));
        let vig = 1.0 - clamp(params.vignette, 0.0, 1.0) * smoothstep(0.35, 1.05, d);
        rgb = rgb * clamp(vig, 0.0, 1.0);
    }

    return vec4<f32>(rgb * alpha, alpha);
}
