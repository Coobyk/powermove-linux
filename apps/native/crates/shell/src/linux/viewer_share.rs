//! The Linux viewer's video-memory path: frames the engine exports on its
//! own Vulkan device are imported into GPUI's device and copied, GPU to GPU,
//! into the texture the viewer aperture samples. No pixel crosses the CPU.

use std::os::fd::OwnedFd;
use std::sync::Arc;

/// One exported viewer frame: premultiplied BGRA8 rows in a buffer of the
/// producer's device. Dropping it lets the producer write the buffer again;
/// it is dropped only once the compositor's GPU has finished copying it.
pub trait SharedViewerFrame: Send + Sync + 'static {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    fn row_bytes(&self) -> u32;
    /// The same id for every frame in one buffer: imported once.
    fn buffer_id(&self) -> u64;
    fn size(&self) -> u64;
    fn allocation_size(&self) -> u64;
    fn export_fd(&self) -> Result<OwnedFd, String>;
}

/// The device a compositor window imports onto, once known.
pub type DeviceIdentity = ([u8; 16], [u8; 16]);

/// Buffers imported at once: the producer's ring is smaller, so an id
/// leaving this cache is one the producer has already let go of.
const IMPORTS: usize = 8;

#[derive(Default)]
pub(crate) struct ViewerGpu {
    imports: Vec<(u64, gpui_wgpu::wgpu::Buffer)>,
    texture: Option<Arc<gpui::NativeTexture>>,
    raw: Option<gpui_wgpu::wgpu::Texture>,
}

impl ViewerGpu {
    /// The GPUI device's identity, or `None` when it cannot import.
    pub(crate) fn identity(window: &gpui::Window) -> Option<DeviceIdentity> {
        let context = gpui_wgpu::WgpuContextHandle::from_window(window)?;
        gpui_wgpu::external::device_identity(&context)
    }

    pub(crate) fn texture(&self) -> Option<Arc<gpui::NativeTexture>> {
        self.texture.clone()
    }

    pub(crate) fn clear(&mut self) {
        self.texture = None;
        self.raw = None;
    }

    /// Copies `frame` into the viewer texture on GPUI's queue; returns the
    /// GPU bytes copied. The frame is released when that copy completes.
    pub(crate) fn upload(
        &mut self,
        window: &gpui::Window,
        frame: Box<dyn SharedViewerFrame>,
    ) -> Result<u64, String> {
        use gpui_wgpu::wgpu;
        let context = gpui_wgpu::WgpuContextHandle::from_window(window)
            .ok_or("the window has no wgpu context")?;
        if context.device_lost() {
            return Err("the compositor device was lost".into());
        }
        let (width, height) = (frame.width(), frame.height());
        let rows = u64::from(frame.row_bytes()) * u64::from(height);
        if width == 0 || height == 0 || frame.row_bytes() < width * 4 || rows > frame.size() {
            return Err("the shared frame's layout does not fit its buffer".into());
        }
        let id = frame.buffer_id();
        let buffer = match self.imports.iter().position(|(i, _)| *i == id) {
            Some(at) => {
                let entry = self.imports.remove(at);
                self.imports.push(entry);
                &self.imports.last().unwrap().1
            }
            None => {
                let fd = frame.export_fd()?;
                let buffer = gpui_wgpu::external::import_buffer(
                    &context,
                    fd,
                    frame.size(),
                    frame.allocation_size(),
                )?;
                if self.imports.len() >= IMPORTS {
                    self.imports.remove(0);
                }
                self.imports.push((id, buffer));
                &self.imports.last().unwrap().1
            }
        };
        let device = context.device();
        if self
            .raw
            .as_ref()
            .is_none_or(|t| (t.width(), t.height()) != (width, height))
        {
            let raw = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("viewer shared frame"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let native = gpui::NativeTexture::new(
                Arc::new(raw.clone()),
                gpui::size(
                    gpui::DevicePixels(width as i32),
                    gpui::DevicePixels(height as i32),
                ),
            )
            .map_err(str::to_string)?;
            self.raw = Some(raw);
            self.texture = Some(native);
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("viewer shared frame copy"),
        });
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(frame.row_bytes()),
                    rows_per_image: Some(height),
                },
            },
            self.raw.as_ref().unwrap().as_image_copy(),
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let queue = context.queue();
        queue.submit(Some(encoder.finish()));
        queue.on_submitted_work_done(move || drop(frame));
        Ok(u64::from(width) * 4 * u64::from(height))
    }
}
