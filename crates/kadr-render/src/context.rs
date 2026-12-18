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
    #[error("YUV readback staging pool is full; collect pending frames before enqueuing more")]
    StagingPoolExhausted,
}

#[derive(Clone)]
pub struct GpuContext {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub supports_rgba16float: bool,
    pub supports_view_formats: bool,
}

pub fn adapter_supports_rgba16float(adapter: &wgpu::Adapter) -> bool {
    let f = adapter.get_texture_format_features(wgpu::TextureFormat::Rgba16Float);
    f.allowed_usages
        .contains(wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING)
        && f.flags
            .contains(wgpu::TextureFormatFeatureFlags::FILTERABLE)
}

pub fn adapter_supports_view_formats(adapter: &wgpu::Adapter) -> bool {
    adapter
        .get_downlevel_capabilities()
        .flags
        .contains(wgpu::DownlevelFlags::VIEW_FORMATS)
}

impl GpuContext {
    pub fn from_shared(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        // Without an `Adapter`, `get_texture_format_features(Rgba16Float)` and
        // `get_downlevel_capabilities()` (`VIEW_FORMATS`) cannot be queried from `Device` alone.
        // Default conservatively to `false`; callers with an adapter should use
        // `from_shared_with_adapter`.
        let _ = device.features();
        Self {
            device,
            queue,
            supports_rgba16float: false,
            supports_view_formats: false,
        }
    }

    pub fn from_shared_with_adapter(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter: &wgpu::Adapter,
    ) -> Self {
        Self {
            device,
            queue,
            supports_rgba16float: adapter_supports_rgba16float(adapter),
            supports_view_formats: adapter_supports_view_formats(adapter),
        }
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

        let supports_rgba16float = adapter_supports_rgba16float(&adapter);
        let supports_view_formats = adapter_supports_view_formats(&adapter);
        let adapter_limits = adapter.limits();
        let adaptive_limits = wgpu::Limits::default().or_worse_values_from(&adapter_limits);
        let (device, queue) =
            match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("kadr_headless_device"),
                required_limits: adaptive_limits,
                ..Default::default()
            })) {
                Ok(pair) => pair,
                Err(_) => {
                    let dl =
                        wgpu::Limits::downlevel_defaults().or_worse_values_from(&adapter_limits);
                    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                        label: Some("kadr_headless_downlevel_device"),
                        required_limits: dl,
                        ..Default::default()
                    }))?
                }
            };
        Ok(Self {
            device,
            queue,
            supports_rgba16float,
            supports_view_formats,
        })
    }
}
