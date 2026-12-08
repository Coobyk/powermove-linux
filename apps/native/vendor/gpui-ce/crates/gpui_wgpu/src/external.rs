//! Video memory another Vulkan device exported, imported into the
//! compositor's device (opaque fds between devices of one physical GPU and
//! driver), so producers on other devices can hand frames over without a
//! CPU copy.

use crate::WgpuContextHandle;
use ash::vk;
use std::os::fd::{IntoRawFd, OwnedFd};
use wgpu::hal;

const HANDLE: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
const USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::TRANSFER_SRC.as_raw() | vk::BufferUsageFlags::TRANSFER_DST.as_raw(),
);

/// The compositor device's `(device UUID, driver UUID)` when it can import
/// opaque-fd memory: a producer exports only to a device with equal ids.
pub fn device_identity(context: &WgpuContextHandle) -> Option<([u8; 16], [u8; 16])> {
    device_identity_of(context.device())
}

/// [`device_identity`] of any wgpu device.
pub fn device_identity_of(device: &wgpu::Device) -> Option<([u8; 16], [u8; 16])> {
    // SAFETY: the raw handles are only used for queries while `hal` lives.
    let hal = unsafe { device.as_hal::<hal::api::Vulkan>() }?;
    if !hal
        .enabled_device_extensions()
        .contains(&ash::khr::external_memory_fd::NAME)
    {
        return None;
    }
    let instance = hal.shared_instance().raw_instance();
    let physical = hal.raw_physical_device();
    // SAFETY: a valid physical device of this instance.
    let api = unsafe { instance.get_physical_device_properties(physical) }.api_version;
    if api < vk::API_VERSION_1_1 {
        return None;
    }
    let mut id = vk::PhysicalDeviceIDProperties::default();
    let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
    // SAFETY: Vulkan 1.1 core query on a valid physical device.
    unsafe { instance.get_physical_device_properties2(physical, &mut props) };
    Some((id.device_uuid, id.driver_uuid))
}

/// Imports an exported buffer of `size` bytes (an allocation of
/// `allocation_size`) as a `COPY_SRC` buffer of the compositor's device.
/// The fd is consumed; the memory is freed when the buffer is dropped and
/// the GPU is done with it.
///
/// The exporter must have made a dedicated, device-local allocation for a
/// transfer-usage buffer of the same size on a device of the same identity.
pub fn import_buffer(
    context: &WgpuContextHandle,
    fd: OwnedFd,
    size: u64,
    allocation_size: u64,
) -> Result<wgpu::Buffer, String> {
    import_buffer_on(context.device(), fd, size, allocation_size)
}

/// [`import_buffer`] onto any wgpu device.
pub fn import_buffer_on(
    device: &wgpu::Device,
    fd: OwnedFd,
    size: u64,
    allocation_size: u64,
) -> Result<wgpu::Buffer, String> {
    let (buffer, memory) = {
        // SAFETY: wgpu takes ownership of every handle made here below.
        let hal = unsafe { device.as_hal::<hal::api::Vulkan>() }.ok_or("not a Vulkan device")?;
        if !hal
            .enabled_device_extensions()
            .contains(&ash::khr::external_memory_fd::NAME)
        {
            return Err("VK_KHR_external_memory_fd is not enabled".into());
        }
        let raw = hal.raw_device();
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(HANDLE);
        let create = vk::BufferCreateInfo::default()
            .size(size)
            .usage(USAGE)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .push_next(&mut external);
        // SAFETY: valid create info; destroyed on every error path.
        let buffer = unsafe { raw.create_buffer(&create, None) }.map_err(|e| e.to_string())?;
        // SAFETY: `buffer` is a live buffer of `raw`.
        let requirements = unsafe { raw.get_buffer_memory_requirements(buffer) };
        let types = unsafe { instance.get_physical_device_memory_properties(physical) };
        let index = (0..types.memory_type_count).find(|&i| {
            requirements.memory_type_bits & (1 << i) != 0
                && types.memory_types[i as usize]
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
        });
        let (Some(index), true) = (index, requirements.size <= allocation_size) else {
            unsafe { raw.destroy_buffer(buffer, None) };
            return Err("the exported memory does not fit the buffer".into());
        };
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(HANDLE)
            .fd(fd.into_raw_fd());
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
        let allocate = vk::MemoryAllocateInfo::default()
            .allocation_size(allocation_size)
            .memory_type_index(index)
            .push_next(&mut import)
            .push_next(&mut dedicated);
        // SAFETY: a successful import takes the fd; a failed one leaves it
        // with us, which then leaks one fd rather than risking a double close.
        let memory = match unsafe { raw.allocate_memory(&allocate, None) } {
            Ok(memory) => memory,
            Err(e) => {
                unsafe { raw.destroy_buffer(buffer, None) };
                return Err(format!("importing the frame memory failed: {e}"));
            }
        };
        // SAFETY: an unbound buffer and a dedicated allocation for it.
        if let Err(e) = unsafe { raw.bind_buffer_memory(buffer, memory, 0) } {
            unsafe {
                raw.destroy_buffer(buffer, None);
                raw.free_memory(memory, None);
            }
            return Err(e.to_string());
        }
        (buffer, memory)
    };
    // SAFETY: wgpu now owns the buffer and its whole bound allocation.
    let hal_buffer =
        unsafe { hal::vulkan::Buffer::from_raw_managed(buffer, memory, 0, allocation_size) };
    Ok(unsafe {
        device.create_buffer_from_hal::<hal::api::Vulkan>(
            hal_buffer,
            &wgpu::BufferDescriptor {
                label: Some("imported external frame"),
                size,
                usage: wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            },
        )
    })
}

/// Where an exported frame's rows sit in its buffer.
#[derive(Clone, Copy, Debug)]
pub struct ExternalFrame {
    /// The same for every frame in one exported buffer: imported once.
    pub buffer_id: u64,
    pub size: u64,
    pub allocation_size: u64,
    pub row_bytes: u32,
    pub width: u32,
    pub height: u32,
}

/// Imported buffers at once: producers' rings are smaller, so an id leaving
/// this cache is one its producer has already let go of.
const IMPORTS: usize = 8;

/// Exported frames copied, GPU to GPU, into one texture of the compositor's
/// device: each buffer is imported once, and the texture is reused while the
/// frame size holds.
#[derive(Default)]
pub struct ExternalFrames {
    imports: Vec<(u64, wgpu::Buffer)>,
    texture: Option<wgpu::Texture>,
}

impl ExternalFrames {
    pub fn texture(&self) -> Option<&wgpu::Texture> {
        self.texture.as_ref()
    }

    pub fn clear(&mut self) {
        self.texture = None;
    }

    /// Copies `frame` (`export` yields its memory when not yet imported)
    /// into the texture, returning whether the texture was replaced.
    /// `release` runs once the GPU has finished reading the buffer, which
    /// is when its producer may write it again.
    pub fn copy(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: ExternalFrame,
        export: impl FnOnce() -> Result<OwnedFd, String>,
        release: impl FnOnce() + Send + 'static,
    ) -> Result<bool, String> {
        let ExternalFrame { width, height, row_bytes, .. } = frame;
        if width == 0
            || height == 0
            || u64::from(row_bytes) < u64::from(width) * 4
            || u64::from(row_bytes) * u64::from(height) > frame.size
            || frame.size > frame.allocation_size
        {
            return Err("the shared frame's layout does not fit its buffer".into());
        }
        let at = match self.imports.iter().position(|(id, _)| *id == frame.buffer_id) {
            Some(at) => at,
            None => {
                let buffer = import_buffer_on(device, export()?, frame.size, frame.allocation_size)?;
                if self.imports.len() >= IMPORTS {
                    self.imports.remove(0);
                }
                self.imports.push((frame.buffer_id, buffer));
                self.imports.len() - 1
            }
        };
        let entry = self.imports.remove(at);
        self.imports.push(entry);
        let buffer = &self.imports.last().unwrap().1;
        let replaced = self
            .texture
            .as_ref()
            .is_none_or(|t| (t.width(), t.height()) != (width, height));
        if replaced {
            self.texture = Some(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("external frame"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            }));
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("external frame copy"),
        });
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(height),
                },
            },
            self.texture.as_ref().unwrap().as_image_copy(),
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        queue.submit(Some(encoder.finish()));
        queue.on_submitted_work_done(release);
        Ok(replaced)
    }
}
