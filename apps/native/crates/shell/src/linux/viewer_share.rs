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

#[derive(Default)]
pub(crate) struct ViewerGpu {
    frames: gpui_wgpu::external::ExternalFrames,
    texture: Option<Arc<gpui::NativeTexture>>,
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
        self.frames.clear();
    }

    /// Copies `frame` into the viewer texture on GPUI's queue; returns the
    /// GPU bytes copied. The frame is released when that copy completes.
    pub(crate) fn upload(
        &mut self,
        window: &gpui::Window,
        frame: Box<dyn SharedViewerFrame>,
    ) -> Result<u64, String> {
        let context = gpui_wgpu::WgpuContextHandle::from_window(window)
            .ok_or("the window has no wgpu context")?;
        if context.device_lost() {
            return Err("the compositor device was lost".into());
        }
        let frame: Arc<dyn SharedViewerFrame> = Arc::from(frame);
        let layout = gpui_wgpu::external::ExternalFrame {
            buffer_id: frame.buffer_id(),
            size: frame.size(),
            allocation_size: frame.allocation_size(),
            row_bytes: frame.row_bytes(),
            width: frame.width(),
            height: frame.height(),
        };
        let held = frame.clone();
        let replaced = self.frames.copy(
            context.device(),
            context.queue(),
            layout,
            || frame.export_fd(),
            move || drop(held),
        )?;
        if replaced || self.texture.is_none() {
            let raw = self
                .frames
                .texture()
                .expect("copied into a texture")
                .clone();
            self.texture = Some(
                gpui::NativeTexture::new(
                    Arc::new(raw),
                    gpui::size(
                        gpui::DevicePixels(layout.width as i32),
                        gpui::DevicePixels(layout.height as i32),
                    ),
                )
                .map_err(str::to_string)?,
            );
        }
        Ok(u64::from(layout.width) * 4 * u64::from(layout.height))
    }
}
