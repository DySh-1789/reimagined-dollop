use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct YuvUniform {
    pub format_kind: u32, // 0 = Yuv420p, 1 = Nv12, 2 = Rgba8
    pub color_space: u32, // 0 = Bt601, 1 = Bt709
    pub color_range: u32, // 0 = Limited, 1 = Full
    pub _pad: u32,
}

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
    pub _pad1: f32,
    pub _pad2: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct DissolveUniform {
    pub progress: f32,
    pub _pad0: f32,
    pub _pad1: f32,
    pub _pad2: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct RgbToYuvUniform {
    pub width: u32,
    pub height: u32,
    pub y_u32_stride: u32,
    pub uv_u32_stride: u32,
}

#[derive(Debug, Default)]
pub struct EffectRegistry {
    pub names: Vec<&'static str>,
}

impl EffectRegistry {
    pub fn with_builtins() -> Self {
        Self {
            names: vec!["ColorAdjust", "CrossDissolve"],
        }
    }
}
