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
    crop: vec4<f32>,                 // .x = left, .y = right, .z = top, .w = bottom
    grade_misc: vec4<f32>,           // .x = hue_shift_rad, .y = blur_radius, .z = sharpen_amount, .w = reserved
    lift_flip: vec4<f32>,            // .xyz = lift, .w = flip_flags (bit0 = flip_h, bit1 = flip_v)
    gamma_pad: vec4<f32>,            // .xyz = gamma, .w = 0
    gain_pad: vec4<f32>,             // .xyz = gain, .w = 0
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

fn srgb_to_linear_ch(x: f32) -> f32 {
    let c = clamp(select(0.0, x, x == x), 0.0, 1.0);
    return c * (c * (c * 0.305306011 + 0.682171111) + 0.012522878);
}

fn rgb_to_cbcr(c: vec3<f32>) -> vec2<f32> {
    let cb = -0.1146 * c.r - 0.3854 * c.g + 0.5000 * c.b;
    let cr =  0.5000 * c.r - 0.4542 * c.g - 0.0458 * c.b;
    return vec2<f32>(cb, cr);
}

fn sample_luma_y(uv_in: vec2<f32>) -> f32 {
    let uv = clamp(uv_in, vec2<f32>(0.0), vec2<f32>(1.0));
    let y_raw = textureSampleLevel(tex_p0, samp, uv, 0.0).r;
    if params.color_range == 0u {
        // Limited / TV range: Y [16..235]
        return (y_raw - 16.0 / 255.0) * (255.0 / 219.0);
    }
    return y_raw;
}

fn sample_chroma_cbcr(uv_in: vec2<f32>) -> vec2<f32> {
    let uv = clamp(uv_in, vec2<f32>(0.0), vec2<f32>(1.0));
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
        cb_raw = textureSampleLevel(tex_p1, samp, chroma_uv, 0.0).r;
        cr_raw = textureSampleLevel(tex_p2, samp, chroma_uv, 0.0).r;
    } else {
        let uv_s = textureSampleLevel(tex_p1, samp, chroma_uv, 0.0).rg;
        cb_raw = uv_s.r;
        cr_raw = uv_s.g;
    }

    if params.color_range == 0u {
        // Limited / TV range: C [16..240]
        return vec2<f32>(
            (cb_raw - 128.0 / 255.0) * (255.0 / 224.0),
            (cr_raw - 128.0 / 255.0) * (255.0 / 224.0),
        );
    }
    return vec2<f32>(cb_raw - 128.0 / 255.0, cr_raw - 128.0 / 255.0);
}

fn ycbcr_to_rgb(y: f32, cbcr: vec2<f32>) -> vec3<f32> {
    let cb = cbcr.x;
    let cr = cbcr.y;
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
    return clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn sample_source_srgb(uv_in: vec2<f32>) -> vec4<f32> {
    let uv = clamp(uv_in, vec2<f32>(0.0), vec2<f32>(1.0));
    if params.format_kind == 2u {
        return textureSampleLevel(tex_p0, samp, uv, 0.0);
    }
    let y = sample_luma_y(uv);
    let cbcr = sample_chroma_cbcr(uv);
    return vec4<f32>(ycbcr_to_rgb(y, cbcr), 1.0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    // Screen-space UV footprint computed in uniform control flow before any discard/branch.
    let aa_w = max(fwidth(in.uv), vec2<f32>(1e-5));

    // 1. Analytical anti-aliased crop & quad bounds in display UV space (before Flip H/V
    //    so crop edges and Wipe transitions stay screen-aligned even on flipped clips;
    //    discard when fully outside preserves dst under Darken blend and skips texture fetches).
    let crop_invalid = params.crop.x + params.crop.y >= 1.0
        || params.crop.z + params.crop.w >= 1.0;
    let min_uv = vec2<f32>(params.crop.x, params.crop.z);
    let max_uv = vec2<f32>(1.0 - params.crop.y, 1.0 - params.crop.w);
    let sd_xy = min(in.uv - min_uv, max_uv - in.uv);
    let cov_xy = clamp(vec2<f32>(0.5) + sd_xy / aa_w, vec2<f32>(0.0), vec2<f32>(1.0));
    let edge_alpha = select(cov_xy.x * cov_xy.y, 0.0, crop_invalid);
    if edge_alpha <= 0.001 {
        discard;
    }

    // 2. Flip H/V before texture sampling
    var src_uv = in.uv;
    let flip_flags = u32(round(max(params.lift_flip.w, 0.0)));
    if (flip_flags & 1u) != 0u {
        src_uv.x = 1.0 - src_uv.x;
    }
    if (flip_flags & 2u) != 0u {
        src_uv.y = 1.0 - src_uv.y;
    }

    // Flip-aware crop bounds in source UV space so blur/sharpen taps stay inside visible crop.
    let uv_lo = clamp(
        vec2<f32>(
            select(min_uv.x, 1.0 - max_uv.x, (flip_flags & 1u) != 0u),
            select(min_uv.y, 1.0 - max_uv.y, (flip_flags & 2u) != 0u),
        ),
        vec2<f32>(0.0),
        vec2<f32>(1.0),
    );
    let uv_hi = clamp(
        vec2<f32>(
            select(max_uv.x, 1.0 - min_uv.x, (flip_flags & 1u) != 0u),
            select(max_uv.y, 1.0 - min_uv.y, (flip_flags & 2u) != 0u),
        ),
        uv_lo,
        vec2<f32>(1.0),
    );
    let c_uv = clamp(src_uv, uv_lo, uv_hi);

    // 3. Sample source (with optional 9-tap Gaussian blur; for YUV420p/NV12, sample chroma
    //    once at center and only luma tex_p0 for neighbor taps).
    let safe_src_size = max(params.source_size, vec2<f32>(1.0));
    let blur_radius = params.grade_misc.y;
    var gamma_rgba: vec4<f32>;
    var blur_avg_n = vec3<f32>(0.0);
    var center_cbcr = vec2<f32>(0.0);
    if blur_radius > 0.0001 {
        let blur_step = vec2<f32>(blur_radius * 2.0) / safe_src_size;
        if params.format_kind == 2u {
            let c00 = sample_source_srgb(c_uv) * 0.25;
            let c10 = sample_source_srgb(clamp(src_uv + vec2<f32>( blur_step.x, 0.0), uv_lo, uv_hi)) * 0.125;
            let cm0 = sample_source_srgb(clamp(src_uv + vec2<f32>(-blur_step.x, 0.0), uv_lo, uv_hi)) * 0.125;
            let c01 = sample_source_srgb(clamp(src_uv + vec2<f32>(0.0,  blur_step.y), uv_lo, uv_hi)) * 0.125;
            let c0m = sample_source_srgb(clamp(src_uv + vec2<f32>(0.0, -blur_step.y), uv_lo, uv_hi)) * 0.125;
            let c11 = sample_source_srgb(clamp(src_uv + vec2<f32>( blur_step.x,  blur_step.y), uv_lo, uv_hi)) * 0.0625;
            let cm1 = sample_source_srgb(clamp(src_uv + vec2<f32>(-blur_step.x,  blur_step.y), uv_lo, uv_hi)) * 0.0625;
            let c1m = sample_source_srgb(clamp(src_uv + vec2<f32>( blur_step.x, -blur_step.y), uv_lo, uv_hi)) * 0.0625;
            let cmm = sample_source_srgb(clamp(src_uv + vec2<f32>(-blur_step.x, -blur_step.y), uv_lo, uv_hi)) * 0.0625;
            gamma_rgba = c00 + c10 + cm0 + c01 + c0m + c11 + cm1 + c1m + cmm;
            blur_avg_n = (gamma_rgba.rgb - c00.rgb) * (4.0 / 3.0);
        } else {
            center_cbcr = sample_chroma_cbcr(c_uv);
            let c00 = ycbcr_to_rgb(sample_luma_y(c_uv), center_cbcr) * 0.25;
            let c10 = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>( blur_step.x, 0.0), uv_lo, uv_hi)), center_cbcr) * 0.125;
            let cm0 = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>(-blur_step.x, 0.0), uv_lo, uv_hi)), center_cbcr) * 0.125;
            let c01 = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>(0.0,  blur_step.y), uv_lo, uv_hi)), center_cbcr) * 0.125;
            let c0m = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>(0.0, -blur_step.y), uv_lo, uv_hi)), center_cbcr) * 0.125;
            let c11 = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>( blur_step.x,  blur_step.y), uv_lo, uv_hi)), center_cbcr) * 0.0625;
            let cm1 = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>(-blur_step.x,  blur_step.y), uv_lo, uv_hi)), center_cbcr) * 0.0625;
            let c1m = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>( blur_step.x, -blur_step.y), uv_lo, uv_hi)), center_cbcr) * 0.0625;
            let cmm = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>(-blur_step.x, -blur_step.y), uv_lo, uv_hi)), center_cbcr) * 0.0625;
            let rgb_sum = c00 + c10 + cm0 + c01 + c0m + c11 + cm1 + c1m + cmm;
            gamma_rgba = vec4<f32>(rgb_sum, 1.0);
            blur_avg_n = (rgb_sum - c00) * (4.0 / 3.0);
        }
    } else if params.format_kind == 2u {
        gamma_rgba = textureSampleLevel(tex_p0, samp, c_uv, 0.0);
    } else {
        center_cbcr = sample_chroma_cbcr(c_uv);
        gamma_rgba = vec4<f32>(ycbcr_to_rgb(sample_luma_y(c_uv), center_cbcr), 1.0);
    }

    var g = gamma_rgba.rgb;

    // 4. Sharpen (5-tap Unsharp Mask; when blur is active, reuse the matched blurred
    //    neighbor average so contrast matches the blurred center with zero inverse halo.
    //    For YUV420p/NV12, reuse center chroma and sample only luma tex_p0 for neighbors).
    let sharpen_amount = params.grade_misc.z;
    if sharpen_amount > 0.0001 {
        var avg_n = blur_avg_n;
        if blur_radius <= 0.0001 {
            let px = vec2<f32>(1.0) / safe_src_size;
            if params.format_kind == 2u {
                let n1 = sample_source_srgb(clamp(src_uv + vec2<f32>( px.x, 0.0), uv_lo, uv_hi)).rgb;
                let n2 = sample_source_srgb(clamp(src_uv + vec2<f32>(-px.x, 0.0), uv_lo, uv_hi)).rgb;
                let n3 = sample_source_srgb(clamp(src_uv + vec2<f32>(0.0,  px.y), uv_lo, uv_hi)).rgb;
                let n4 = sample_source_srgb(clamp(src_uv + vec2<f32>(0.0, -px.y), uv_lo, uv_hi)).rgb;
                avg_n = (n1 + n2 + n3 + n4) * 0.25;
            } else {
                let n1 = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>( px.x, 0.0), uv_lo, uv_hi)), center_cbcr);
                let n2 = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>(-px.x, 0.0), uv_lo, uv_hi)), center_cbcr);
                let n3 = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>(0.0,  px.y), uv_lo, uv_hi)), center_cbcr);
                let n4 = ycbcr_to_rgb(sample_luma_y(clamp(src_uv + vec2<f32>(0.0, -px.y), uv_lo, uv_hi)), center_cbcr);
                avg_n = (n1 + n2 + n3 + n4) * 0.25;
            }
        }
        g = clamp(g + sharpen_amount * (g - avg_n), vec3<f32>(0.0), vec3<f32>(1.0));
    }

    // 5. Brightness / Contrast / Saturation
    if abs(params.brightness) > 0.0001 || abs(params.contrast - 1.0) > 0.0001 || abs(params.saturation - 1.0) > 0.0001 {
        g = clamp(g + vec3<f32>(params.brightness), vec3<f32>(0.0), vec3<f32>(1.0));
        g = clamp((g - vec3<f32>(0.5)) * params.contrast + vec3<f32>(0.5), vec3<f32>(0.0), vec3<f32>(1.0));
        let lum = dot(g, vec3<f32>(0.2126, 0.7152, 0.0722));
        g = clamp(mix(vec3<f32>(lum), g, params.saturation), vec3<f32>(0.0), vec3<f32>(1.0));
    }

    // 6. White balance (temperature & tint)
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

    // 7. Hue shift (Rodrigues rotation around (1,1,1)/sqrt(3))
    let hue_rad = params.grade_misc.x;
    if abs(hue_rad) > 0.0001 {
        let k = vec3<f32>(0.57735027, 0.57735027, 0.57735027);
        let cos_a = cos(hue_rad);
        let sin_a = sin(hue_rad);
        let rotated = g * cos_a + cross(k, g) * sin_a + k * dot(k, g) * (1.0 - cos_a);
        g = clamp(rotated, vec3<f32>(0.0), vec3<f32>(1.0));
    }

    var alpha = clamp(gamma_rgba.a * params.opacity, 0.0, 1.0);

    // 8. Chroma key in CbCr space with soft despill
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

    // 9. 3-Way Color Wheels (Lift / Gamma / Gain) in linear light
    let lift = params.lift_flip.xyz;
    let gamma_v = params.gamma_pad.xyz;
    let gain = params.gain_pad.xyz;
    if any(abs(lift) > vec3<f32>(0.0001))
        || any(abs(gamma_v - vec3<f32>(1.0)) > vec3<f32>(0.0001))
        || any(abs(gain - vec3<f32>(1.0)) > vec3<f32>(0.0001))
    {
        let base_c = max(rgb * gain + lift, vec3<f32>(0.0));
        let inv_gamma = vec3<f32>(1.0) / clamp(gamma_v, vec3<f32>(0.2), vec3<f32>(3.0));
        let powered = pow(max(base_c, vec3<f32>(1e-7)), inv_gamma);
        rgb = clamp(select(powered, vec3<f32>(0.0), base_c <= vec3<f32>(0.0)), vec3<f32>(0.0), vec3<f32>(1.0));
    }

    // 10. Vignette in linear light
    if params.vignette > 0.0001 {
        let d = length((in.uv - vec2<f32>(0.5, 0.5)) * vec2<f32>(1.41421356, 1.41421356));
        let vig = 1.0 - clamp(params.vignette, 0.0, 1.0) * smoothstep(0.35, 1.05, d);
        rgb = rgb * clamp(vig, 0.0, 1.0);
    }

    var out_rgb = rgb * alpha;
    var out_a = alpha;
    out_rgb = out_rgb * edge_alpha;
    out_a = out_a * edge_alpha;
    if out_a <= 0.0 {
        discard;
    }

    return vec4<f32>(out_rgb, out_a);
}
