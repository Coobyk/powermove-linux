//! Viewer frame surfaces. macOS exports them as IOSurfaces for native layer
//! compositing; Linux uses ordinary Vulkan textures and CPU readback, which
//! is also what headless rendering needs.
use pm_protocol::common::Size;
use pm_protocol::interop::{SurfaceFormat, SurfaceRequest};

pub struct ExportedSurface {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub size: Size,
    pub format: SurfaceFormat,
    #[cfg(target_os = "macos")]
    inner: pm_gpu::bridge_out::surface::ExportedSurface,
    #[cfg(not(target_os = "macos"))]
    device: wgpu::Device,
    #[cfg(not(target_os = "macos"))]
    queue: wgpu::Queue,
}

impl std::fmt::Debug for ExportedSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportedSurface")
            .field("size", &self.size)
            .field("format", &self.format)
            .finish()
    }
}

impl ExportedSurface {
    #[cfg(target_os = "macos")]
    pub fn create(
        device: &wgpu::Device,
        _queue: &wgpu::Queue,
        request: &SurfaceRequest,
    ) -> Result<Self, pm_gpu::bridge_out::BridgeOutError> {
        let inner = pm_gpu::bridge_out::surface::ExportedSurface::create(device, request)?;
        Ok(Self {
            texture: inner.texture.clone(),
            view: inner.view.clone(),
            size: inner.size,
            format: inner.format,
            inner,
        })
    }

    #[cfg(not(target_os = "macos"))]
    pub fn create(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        request: &SurfaceRequest,
    ) -> Result<Self, anyhow::Error> {
        let Size { width, height } = request.size;
        anyhow::ensure!(
            width > 0 && height > 0 && width <= 16384 && height <= 16384,
            "surface size {:?} is outside 1..16384",
            request.size
        );
        let format = match request.format {
            SurfaceFormat::Bgra8Unorm => wgpu::TextureFormat::Bgra8Unorm,
            SurfaceFormat::Rgba16Float => wgpu::TextureFormat::Rgba16Float,
            other => anyhow::bail!("{other:?} is not a viewer surface format"),
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("viewer pool surface"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Ok(Self {
            texture,
            view,
            size: request.size,
            format: request.format,
            device: device.clone(),
            queue: queue.clone(),
        })
    }

    pub fn bytes_per_row(&self) -> usize {
        #[cfg(target_os = "macos")]
        {
            self.inner.iosurface.bytes_per_row() as usize
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.size.width as usize * self.format.bytes_per_pixel() as usize
        }
    }

    /// CPU bytes after all already-submitted GPU work has finished. macOS
    /// reads the shared IOSurface; other platforms copy the texture back.
    pub fn read(&self) -> Vec<u8> {
        #[cfg(target_os = "macos")]
        {
            self.inner.iosurface.read()
        }
        #[cfg(not(target_os = "macos"))]
        {
            pm_gpu::readback::read_raw(&self.device, &self.queue, &self.texture).unwrap_or_else(
                |err| {
                    eprintln!("pm-engine-service: exported surface readback failed: {err}");
                    Vec::new()
                },
            )
        }
    }
}
