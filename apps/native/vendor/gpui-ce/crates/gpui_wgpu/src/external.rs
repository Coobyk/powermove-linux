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
    // SAFETY: the raw handles are only used for queries while `hal` lives.
    let hal = unsafe { context.device().as_hal::<hal::api::Vulkan>() }?;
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
    let device = context.device();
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
