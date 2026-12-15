use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct LayerUniform {
    pub canvas_size: [f32; 2],
    pub source_size: [f32; 2],
    pub offset: [f32; 2],
    pub scale: [f32; 2],
    pub rotation_rad: f32,
    pub opacity: f32,
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub base_rotation_rad: f32,
    pub format_kind: u32, // 0 = Yuv420p, 1 = Nv12, 2 = Rgba8
    pub color_space: u32, // 0 = Bt601, 1 = Bt709
    pub color_range: u32, // 0 = Limited, 1 = Full
    pub vignette: f32,
    pub temperature: f32,
    pub tint: f32,
    /// `.xyz` = key color RGB in sRGB [0..1], `.w` = similarity threshold
    pub chroma_key_rgb_sim: [f32; 4],
    /// `.x` = smoothness, `.y` = enabled (1.0 or 0.0), `.zw` = 0.0
    pub chroma_key_smooth_en: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<LayerUniform>() == 112);
    assert!(std::mem::offset_of!(LayerUniform, vignette) == 68);
    assert!(std::mem::offset_of!(LayerUniform, temperature) == 72);
    assert!(std::mem::offset_of!(LayerUniform, tint) == 76);
    assert!(std::mem::offset_of!(LayerUniform, chroma_key_rgb_sim) == 80);
    assert!(std::mem::offset_of!(LayerUniform, chroma_key_smooth_en) == 96);
};

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct RgbToYuvUniform {
    pub width: u32,
    pub height: u32,
    pub y_u32_stride: u32,
    pub uv_u32_stride: u32,
    pub u_offset_u32: u32,
    pub v_offset_u32: u32,
    pub skip_srgb_encode: u32,
    pub _pad: u32,
}

#[derive(Debug, Default)]
pub struct EffectRegistry {
    pub names: Vec<&'static str>,
}

impl EffectRegistry {
    pub fn with_builtins() -> Self {
        Self {
            names: vec![
                "ColorAdjust",
                "WhiteBalance",
                "Vignette",
                "ChromaKey",
                "CrossDissolve",
            ],
        }
    }
}
