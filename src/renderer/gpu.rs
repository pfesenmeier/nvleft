use std::sync::Arc;

use anyhow::{Context, Result};
use winit::window::Window;

pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    pub surface_config: wgpu::SurfaceConfiguration,
    pub dual_source: bool,
}

pub enum Frame {
    Ready(wgpu::SurfaceTexture),
    Skip,
}

impl Gpu {
    pub fn new(
        window: Arc<Window>,
        present_mode: Option<wgpu::PresentMode>,
        transparent: bool,
        readable: bool,
    ) -> Result<Self> {
        let candidates: &[wgpu::Backends] = if cfg!(windows) && transparent {
            &[wgpu::Backends::DX12]
        } else if cfg!(windows) {
            &[wgpu::Backends::VULKAN, wgpu::Backends::DX12]
        } else {
            &[wgpu::Backends::PRIMARY]
        };
        let size = window.inner_size();
        let (surface, adapter) = candidates
            .iter()
            .find_map(|&backends| {
                let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
                desc.backends = backends;
                if transparent {
                    desc.backend_options.dx12.presentation_system =
                        wgpu::Dx12SwapchainKind::DxgiFromVisual;
                }
                let instance = wgpu::Instance::new(desc.with_env());
                let surface = instance.create_surface(window.clone()).ok()?;
                let adapter =
                    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                        power_preference: wgpu::PowerPreference::None,
                        force_fallback_adapter: false,
                        compatible_surface: Some(&surface),
                        ..Default::default()
                    }))
                    .ok()?;
                Some((surface, adapter))
            })
            .context("no compatible GPU adapter")?;
        let info = adapter.get_info();
        log::info!(
            "GPU: {} ({:?}, driver {})",
            info.name,
            info.backend,
            info.driver_info
        );

        let dual_source = adapter
            .features()
            .contains(wgpu::Features::DUAL_SOURCE_BLENDING);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("nvright"),
            required_features: if dual_source {
                wgpu::Features::DUAL_SOURCE_BLENDING
            } else {
                wgpu::Features::empty()
            },
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        }))
        .context("creating the device")?;

        let caps = surface.get_capabilities(&adapter);
        log::debug!(
            "surface formats: {:?}, present modes: {:?}",
            caps.formats,
            caps.present_modes
        );
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let present_mode = match present_mode {
            Some(mode) if caps.present_modes.contains(&mode) => mode,
            None if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) => {
                wgpu::PresentMode::Mailbox
            }
            None => wgpu::PresentMode::Fifo,
            Some(mode) => {
                log::warn!("present mode {mode:?} not supported, using Fifo");
                wgpu::PresentMode::Fifo
            }
        };
        let alpha_mode = if transparent
            && caps
                .alpha_modes
                .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            caps.alpha_modes[0]
        };

        let surface_config = wgpu::SurfaceConfiguration {
            usage: if readable {
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC
            } else {
                wgpu::TextureUsages::RENDER_ATTACHMENT
            },
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: 1,
            alpha_mode,
            view_formats: vec![],
            ..surface
                .get_default_config(&adapter, 1, 1)
                .context("unsupported surface")?
        };
        surface.configure(&device, &surface_config);
        log::info!(
            "surface: {format:?}, {present_mode:?}, {alpha_mode:?}, {}x{}",
            size.width,
            size.height
        );

        Ok(Self {
            device,
            queue,
            surface,
            surface_config,
            dual_source,
        })
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface.configure(&self.device, &self.surface_config);
    }

    pub fn acquire(&mut self) -> Result<Frame> {
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex) => Ok(Frame::Ready(tex)),
            wgpu::CurrentSurfaceTexture::Suboptimal(tex) => Ok(Frame::Ready(tex)),
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                Ok(Frame::Skip)
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.surface_config);
                Ok(Frame::Skip)
            }
            other => anyhow::bail!("surface acquisition error: {other:?}"),
        }
    }
}
