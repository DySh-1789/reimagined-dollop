@group(0) @binding(0) var tex_dst: texture_2d<f32>;
@group(0) @binding(1) var tex_src: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((idx << 1u) & 2u), f32(idx & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

fn overlay_ch(cb: f32, cs: f32) -> f32 {
    if cb <= 0.5 {
        return 2.0 * cb * cs;
    }
    return 1.0 - 2.0 * (1.0 - cb) * (1.0 - cs);
}

@fragment
fn fs_overlay(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(pos.xy);
    let dst = textureLoad(tex_dst, coord, 0);
    let src = textureLoad(tex_src, coord, 0);
    let ad = clamp(dst.a, 0.0, 1.0);
    let as_ = clamp(src.a, 0.0, 1.0);
    if as_ <= 0.0 {
        return dst;
    }
    let cd = select(vec3<f32>(0.0), clamp(dst.rgb / max(ad, 1e-6), vec3<f32>(0.0), vec3<f32>(1.0)), ad > 1e-6);
    let cs = clamp(src.rgb / max(as_, 1e-6), vec3<f32>(0.0), vec3<f32>(1.0));
    let blended = vec3<f32>(
        overlay_ch(cd.r, cs.r),
        overlay_ch(cd.g, cs.g),
        overlay_ch(cd.b, cs.b),
    );
    let out_rgb = (1.0 - ad) * src.rgb + (1.0 - as_) * dst.rgb + as_ * ad * blended;
    let out_a = clamp(as_ + ad - as_ * ad, 0.0, 1.0);
    return vec4<f32>(max(out_rgb, vec3<f32>(0.0)), out_a);
}

@fragment
fn fs_darken(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(pos.xy);
    let dst = textureLoad(tex_dst, coord, 0);
    let src = textureLoad(tex_src, coord, 0);
    let ad = clamp(dst.a, 0.0, 1.0);
    let as_ = clamp(src.a, 0.0, 1.0);
    if as_ <= 0.0 {
        return dst;
    }
    // W3C premultiplied Darken:
    // (1 - ad)*src + (1 - as)*dst + as*ad*min(dst/ad, src/as)
    // = (1 - ad)*src + (1 - as)*dst + min(as*dst, ad*src)
    let out_rgb = (1.0 - ad) * src.rgb + (1.0 - as_) * dst.rgb + min(as_ * dst.rgb, ad * src.rgb);
    let out_a = clamp(as_ + ad - as_ * ad, 0.0, 1.0);
    return vec4<f32>(max(out_rgb, vec3<f32>(0.0)), out_a);
}

@fragment
fn fs_lighten(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(pos.xy);
    let dst = textureLoad(tex_dst, coord, 0);
    let src = textureLoad(tex_src, coord, 0);
    let ad = clamp(dst.a, 0.0, 1.0);
    let as_ = clamp(src.a, 0.0, 1.0);
    if as_ <= 0.0 {
        return dst;
    }
    // W3C premultiplied Lighten:
    // (1 - ad)*src + (1 - as)*dst + max(as*dst, ad*src)
    let out_rgb = (1.0 - ad) * src.rgb + (1.0 - as_) * dst.rgb + max(as_ * dst.rgb, ad * src.rgb);
    let out_a = clamp(as_ + ad - as_ * ad, 0.0, 1.0);
    return vec4<f32>(max(out_rgb, vec3<f32>(0.0)), out_a);
}
