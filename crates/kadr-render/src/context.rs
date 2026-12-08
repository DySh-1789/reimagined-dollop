use crate::wgpu;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("no suitable wgpu adapter found")]
    NoAdapter,
    #[error("wgpu adapter request error: {0}")]
    AdapterRequest(#[from] wgpu::RequestAdapterError),
    #[error("wgpu device request error: {0}")]
    DeviceRequest(#[from] wgpu::RequestDeviceError),
    #[error("wgpu buffer map error: {0}")]
    BufferAsync(#[from] wgpu::BufferAsyncError),
    #[error("wgpu poll error: {0}")]
    Poll(#[from] wgpu::PollError),
    #[error("invalid render dimensions {0}x{1}")]
    InvalidDimensions(u32, u32),
}

#[derive(Clone)]
pub struct GpuContext {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

impl GpuContext {
    pub fn from_shared(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self { device, queue }
    }

    pub fn new_headless() -> Result<Self, RenderError> {
        let instance = wgpu::Instance::default();
        let adapter =
            match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
                ..Default::default()
            })) {
                Ok(a) => a,
                Err(_) => {
                    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                        power_preference: wgpu::PowerPreference::LowPower,
                        force_fallback_adapter: true,
                        compatible_surface: None,
                        ..Default::default()
                    }))?
                }
            };

        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
        Ok(Self { device, queue })
    }
}
