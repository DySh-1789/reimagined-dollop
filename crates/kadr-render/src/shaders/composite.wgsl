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
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
}

@group(0) @binding(0) var<uniform> params: LayerParams;
@group(0) @binding(1) var layer_tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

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

    let cos_r = cos(params.rotation_rad);
    let sin_r = sin(params.rotation_rad);
    let rot_w = params.source_size.x * abs(cos_r) + params.source_size.y * abs(sin_r);
    let rot_h = params.source_size.x * abs(sin_r) + params.source_size.y * abs(cos_r);
    let fit = min(params.canvas_size.x / max(rot_w, 1.0), params.canvas_size.y / max(rot_h, 1.0));

    let local_px = vec2<f32>(
        c.x * params.source_size.x * fit * params.scale.x,
        c.y * params.source_size.y * fit * params.scale.y,
    );
    let rotated = vec2<f32>(
        local_px.x * cos_r - local_px.y * sin_r,
        local_px.x * sin_r + local_px.y * cos_r,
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

fn linear_to_srgb_ch(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if x <= 0.0031308 {
        return x * 12.92;
    }
    return 1.055 * pow(x, 1.0 / 2.4) - 0.055;
}

fn srgb_to_linear_ch(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if x <= 0.04045 {
        return x / 12.92;
    }
    return pow((x + 0.055) / 1.055, 2.4);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let texel = textureSample(layer_tex, samp, in.uv);
    var rgb = texel.rgb;

    if params.brightness != 0.0 || params.contrast != 1.0 || params.saturation != 1.0 {
        var g = vec3<f32>(
            linear_to_srgb_ch(rgb.r),
            linear_to_srgb_ch(rgb.g),
            linear_to_srgb_ch(rgb.b),
        );
        g = clamp(g + vec3<f32>(params.brightness), vec3<f32>(0.0), vec3<f32>(1.0));
        g = clamp((g - vec3<f32>(0.5)) * params.contrast + vec3<f32>(0.5), vec3<f32>(0.0), vec3<f32>(1.0));
        let lum = dot(g, vec3<f32>(0.2126, 0.7152, 0.0722));
        g = clamp(mix(vec3<f32>(lum), g, params.saturation), vec3<f32>(0.0), vec3<f32>(1.0));
        rgb = vec3<f32>(
            srgb_to_linear_ch(g.r),
            srgb_to_linear_ch(g.g),
            srgb_to_linear_ch(g.b),
        );
    }

    let alpha = clamp(texel.a * params.opacity, 0.0, 1.0);
    return vec4<f32>(rgb * alpha, alpha);
}
