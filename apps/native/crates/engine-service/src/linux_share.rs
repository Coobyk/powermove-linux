//! Viewer frames shared with the compositor's GPU device through Vulkan
//! external memory. GPUI composites on its own wgpu device; when both
//! devices are the same physical GPU and driver, the engine writes each
//! presented frame into a device-local buffer whose memory GPUI imports by
//! an opaque fd, so the picture never leaves video memory.

use ash::vk;
use std::os::fd::{FromRawFd, OwnedFd};

/// Which physical GPU and driver a Vulkan device runs on. Opaque-fd memory
/// is only importable between devices with equal identities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceIdentity {
    pub device_uuid: [u8; 16],
    pub driver_uuid: [u8; 16],
}

const HANDLE: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
const USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::TRANSFER_SRC.as_raw() | vk::BufferUsageFlags::TRANSFER_DST.as_raw(),
);

/// The identity of a Vulkan wgpu device that can export or import opaque-fd
/// memory, or `None` (another backend, Vulkan 1.0, no external memory).
pub fn device_identity(device: &wgpu::Device) -> Option<DeviceIdentity> {
    // SAFETY: the raw handles are only used for queries while `hal` lives.
    let hal = unsafe { device.as_hal::<wgpu_hal::api::Vulkan>() }?;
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
    Some(DeviceIdentity {
        device_uuid: id.device_uuid,
        driver_uuid: id.driver_uuid,
    })
}

/// A device-local buffer the compositor's device can import.
pub struct SharedBuffer {
    pub buffer: wgpu::Buffer,
    /// The exported allocation's size, which the importer must allocate.
    pub allocation_size: u64,
    memory: vk::DeviceMemory,
    fd_fn: ash::khr::external_memory_fd::Device,
}

impl std::fmt::Debug for SharedBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedBuffer")
            .field("size", &self.buffer.size())
            .field("allocation_size", &self.allocation_size)
            .finish_non_exhaustive()
    }
}

impl SharedBuffer {
    /// An exportable `COPY_DST | COPY_SRC` buffer of `size` bytes, its
    /// memory owned (and freed with the buffer) by wgpu.
    pub fn new(device: &wgpu::Device, size: u64) -> Result<Self, String> {
        let (raw_buffer, memory, allocation_size, fd_fn) = {
            // SAFETY: the raw device outlives every handle made here: wgpu
            // takes ownership of them below.
            let hal = unsafe { device.as_hal::<wgpu_hal::api::Vulkan>() }
                .ok_or("not a Vulkan device")?;
            if !hal
                .enabled_device_extensions()
                .contains(&ash::khr::external_memory_fd::NAME)
            {
                return Err("VK_KHR_external_memory_fd is not enabled".into());
            }
            let raw = hal.raw_device();
            let instance = hal.shared_instance().raw_instance();
            let physical = hal.raw_physical_device();
            let info = vk::PhysicalDeviceExternalBufferInfo::default()
                .usage(USAGE)
                .handle_type(HANDLE);
            let mut external = vk::ExternalBufferProperties::default();
            // SAFETY: Vulkan 1.1 core query on a valid physical device.
            unsafe {
                instance.get_physical_device_external_buffer_properties(
                    physical,
                    &info,
                    &mut external,
                )
            };
            if !external
                .external_memory_properties
                .external_memory_features
                .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
            {
                return Err("opaque-fd buffers are not exportable".into());
            }
            let mut external_info = vk::ExternalMemoryBufferCreateInfo::default().handle_types(HANDLE);
            let create = vk::BufferCreateInfo::default()
                .size(size)
                .usage(USAGE)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .push_next(&mut external_info);
            // SAFETY: valid create info; destroyed on every error path.
            let buffer = unsafe { raw.create_buffer(&create, None) }.map_err(|e| e.to_string())?;
            // SAFETY: `buffer` is a live buffer of `raw`.
            let requirements = unsafe { raw.get_buffer_memory_requirements(buffer) };
            let types = unsafe { instance.get_physical_device_memory_properties(physical) };
            let Some(index) = memory_type(&types, requirements.memory_type_bits) else {
                unsafe { raw.destroy_buffer(buffer, None) };
                return Err("no device-local memory type for the buffer".into());
            };
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(HANDLE);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
            let allocate = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(index)
                .push_next(&mut export)
                .push_next(&mut dedicated);
            // SAFETY: valid allocate info for `buffer`.
            let memory = match unsafe { raw.allocate_memory(&allocate, None) } {
                Ok(memory) => memory,
                Err(e) => {
                    unsafe { raw.destroy_buffer(buffer, None) };
                    return Err(e.to_string());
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
            let fd_fn = ash::khr::external_memory_fd::Device::new(instance, raw);
            (buffer, memory, requirements.size, fd_fn)
        };
        // SAFETY: wgpu now owns the buffer and its whole bound allocation,
        // destroying both once the GPU no longer uses them.
        let hal_buffer = unsafe {
            wgpu_hal::vulkan::Buffer::from_raw_managed(raw_buffer, memory, 0, allocation_size)
        };
        let buffer = unsafe {
            device.create_buffer_from_hal::<wgpu_hal::api::Vulkan>(
                hal_buffer,
                &wgpu::BufferDescriptor {
                    label: Some("viewer shared frame"),
                    size,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                },
            )
        };
        Ok(Self {
            buffer,
            allocation_size,
            memory,
            fd_fn,
        })
    }

    /// A new fd referencing the buffer's memory, owned by the caller (or by
    /// the importing device once imported).
    pub fn export_fd(&self) -> Result<OwnedFd, String> {
        let info = vk::MemoryGetFdInfoKHR::default()
            .memory(self.memory)
            .handle_type(HANDLE);
        // SAFETY: the memory lives as long as `self.buffer`.
        let fd = unsafe { self.fd_fn.get_memory_fd(&info) }.map_err(|e| e.to_string())?;
        // SAFETY: vkGetMemoryFdKHR returns a new fd the caller owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn memory_type(types: &vk::PhysicalDeviceMemoryProperties, bits: u32) -> Option<u32> {
    (0..types.memory_type_count).find(|&i| {
        bits & (1 << i) != 0
            && types.memory_types[i as usize]
                .property_flags
                .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
    })
}

/// Imports an exported frame's memory into another Vulkan wgpu device, for
/// tests: the compositor has its own importer on its wgpu version.
#[cfg(test)]
pub(crate) fn import_for_test(
    device: &wgpu::Device,
    fd: OwnedFd,
    size: u64,
    allocation_size: u64,
) -> Result<wgpu::Buffer, String> {
    use std::os::fd::IntoRawFd;
    let (buffer, memory) = {
        let hal = unsafe { device.as_hal::<wgpu_hal::api::Vulkan>() }.ok_or("not Vulkan")?;
        let raw = hal.raw_device();
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        let mut external_info = vk::ExternalMemoryBufferCreateInfo::default().handle_types(HANDLE);
        let create = vk::BufferCreateInfo::default()
            .size(size)
            .usage(USAGE)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .push_next(&mut external_info);
        let buffer = unsafe { raw.create_buffer(&create, None) }.map_err(|e| e.to_string())?;
        let requirements = unsafe { raw.get_buffer_memory_requirements(buffer) };
        let types = unsafe { instance.get_physical_device_memory_properties(physical) };
        let index = memory_type(&types, requirements.memory_type_bits).ok_or("no memory type")?;
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(HANDLE)
            .fd(fd.into_raw_fd());
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
        let allocate = vk::MemoryAllocateInfo::default()
            .allocation_size(allocation_size)
            .memory_type_index(index)
            .push_next(&mut import)
            .push_next(&mut dedicated);
        let memory = unsafe { raw.allocate_memory(&allocate, None) }.map_err(|e| e.to_string())?;
        unsafe { raw.bind_buffer_memory(buffer, memory, 0) }.map_err(|e| e.to_string())?;
        (buffer, memory)
    };
    let hal_buffer =
        unsafe { wgpu_hal::vulkan::Buffer::from_raw_managed(buffer, memory, 0, allocation_size) };
    Ok(unsafe {
        device.create_buffer_from_hal::<wgpu_hal::api::Vulkan>(
            hal_buffer,
            &wgpu::BufferDescriptor {
                label: Some("imported viewer frame"),
                size,
                usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            },
        )
    })
}
