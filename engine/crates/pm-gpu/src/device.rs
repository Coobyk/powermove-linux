//! The engine's wgpu device (plan section 8, "Device").
//!
//! One [`Gpu`] per engine process: a device on the high-performance adapter
//! (Metal on macOS, Vulkan on Linux) with the features the render graph
//! needs. `rgba32float`
//! filtering and blending (32-bit precision) are requested when the adapter
//! has them (S2: every reference machine reports both); without them
//! 32-bit precision is unavailable and [`Gpu::supports_precision`] says so.

use pm_protocol::color::Precision;
use pm_protocol::interop::AdapterIdentity;

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("no suitable GPU adapter: {0}")]
    Adapter(String),
    #[error("device request failed: {0}")]
    Device(String),
    #[error("the adapter lacks {0}")]
    Missing(&'static str),
}

/// A wgpu device and queue with what the engine learned about them.
pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: wgpu::AdapterInfo,
    /// The Metal `registryID`, used to match Chromium's GPU process. `None`
    /// off Metal.
    pub registry_id: Option<u64>,
    pub limits: wgpu::Limits,
}

/// Features the render graph needs on every device.
pub fn required_features() -> wgpu::Features {
    // R16/RG16/RGBA16 unorm planes from decoders (decode-in).
    wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
}

/// Features the render graph uses when present: `rgba32float` filtering
/// and blending (32-bit precision), passthrough shaders (Metal's safe
/// math mode for color-critical programs, `crate::msl`), and pass
/// timestamps (the job engine's GPU time per submission, contract 13).
pub fn optional_features() -> wgpu::Features {
    wgpu::Features::FLOAT32_FILTERABLE
        | wgpu::Features::FLOAT32_BLENDABLE
        | wgpu::Features::PASSTHROUGH_SHADERS
        | wgpu::Features::TIMESTAMP_QUERY
}

impl Gpu {
    /// A device on the platform's high-performance GPU adapter. Linux uses
    /// Vulkan, prefers hardware adapters that support the required features,
    /// and deliberately falls back to its software adapter (typically
    /// lavapipe/llvmpipe) with a diagnostic when no hardware Vulkan device is
    /// available.
    pub fn new(label: &str) -> Result<Gpu, DeviceError> {
        let instance = gpu_instance();
        #[cfg(target_os = "linux")]
        let adapter = select_linux_vulkan_adapter(&instance)?;
        #[cfg(not(target_os = "linux"))]
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            ..Default::default()
        }))
        .map_err(|e| DeviceError::Adapter(e.to_string()))?;
        Self::from_adapter(&adapter, label)
    }

    /// A device on a given adapter.
    pub fn from_adapter(adapter: &wgpu::Adapter, label: &str) -> Result<Gpu, DeviceError> {
        let available = adapter.features();
        if !available.contains(required_features()) {
            return Err(DeviceError::Missing("TEXTURE_FORMAT_16BIT_NORM"));
        }
        let ray_query = available.contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)
            && std::env::var_os("STUDIO_NO_RT").is_none();
        let features = required_features()
            | (available & optional_features())
            | if ray_query {
                wgpu::Features::EXPERIMENTAL_RAY_QUERY
            } else {
                wgpu::Features::empty()
            };
        let adapter_limits = adapter.limits();
        let mut limits = wgpu::Limits {
            max_texture_dimension_2d: adapter_limits.max_texture_dimension_2d.min(16384),
            // Studio's path tracer (pm-studio) binds 10 storage buffers per
            // stage and its scene buffers can be large.
            max_storage_buffers_per_shader_stage: adapter_limits
                .max_storage_buffers_per_shader_stage
                .min(12),
            max_storage_buffer_binding_size: adapter_limits.max_storage_buffer_binding_size,
            max_buffer_size: adapter_limits.max_buffer_size,
            max_storage_textures_per_shader_stage: adapter_limits
                .max_storage_textures_per_shader_stage
                .min(8),
            max_color_attachment_bytes_per_sample: adapter_limits
                .max_color_attachment_bytes_per_sample,
            ..wgpu::Limits::default()
        };
        if ray_query {
            limits.max_blas_primitive_count = adapter_limits.max_blas_primitive_count;
            limits.max_blas_geometry_count = adapter_limits.max_blas_geometry_count;
            limits.max_tlas_instance_count = adapter_limits.max_tlas_instance_count;
            limits.max_acceleration_structures_per_shader_stage = adapter_limits
                .max_acceleration_structures_per_shader_stage
                .max(1);
            limits.max_buffers_and_acceleration_structures_per_shader_stage =
                adapter_limits.max_buffers_and_acceleration_structures_per_shader_stage;
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some(label),
            required_features: features,
            experimental_features: if ray_query {
                unsafe { wgpu::ExperimentalFeatures::enabled() }
            } else {
                wgpu::ExperimentalFeatures::disabled()
            },
            required_limits: limits.clone(),
            ..Default::default()
        }))
        .map_err(|e| DeviceError::Device(e.to_string()))?;
        let registry_id = metal_registry_id(&device);
        Ok(Gpu {
            device,
            queue,
            info: adapter.get_info(),
            registry_id,
            limits,
        })
    }

    /// Whether intermediates can be stored at `precision`: `rgba32float`
    /// needs filtering (resampling layers) and blending (compositing).
    pub fn supports_precision(&self, precision: Precision) -> bool {
        match precision {
            Precision::Unorm8 | Precision::Float16 => true,
            Precision::Float32 => self
                .device
                .features()
                .contains(wgpu::Features::FLOAT32_FILTERABLE | wgpu::Features::FLOAT32_BLENDABLE),
        }
    }

    /// The adapter identity of contract 3.
    pub fn adapter_identity(&self) -> AdapterIdentity {
        if let Some(id) = self.registry_id {
            return AdapterIdentity::Metal {
                registry_id: id.to_string(),
                name: self.info.name.clone(),
            };
        }
        match (self.info.backend, self.info.device_type) {
            (wgpu::Backend::Vulkan, wgpu::DeviceType::Cpu) => AdapterIdentity::Software,
            (wgpu::Backend::Vulkan, _) => {
                // wgpu does not expose VkPhysicalDeviceIDProperties::deviceUUID.
                // The backend's stable vendor/device/PCI triple is the available
                // process-local hardware identity; format it as 32 hex digits in
                // the contract's text field rather than collapsing every Vulkan
                // GPU to Software. This is an adapter-matching key, not a VK UUID.
                let stable = format!(
                    "{:08x}{:08x}{:016x}",
                    self.info.vendor,
                    self.info.device,
                    self.info
                        .device_pci_bus_id
                        .bytes()
                        .fold(0u64, |a, b| a.wrapping_mul(257).wrapping_add(u64::from(b)))
                );
                AdapterIdentity::Vulkan {
                    uuid: stable,
                    name: self.info.name.clone(),
                }
            }
            _ => AdapterIdentity::Software,
        }
    }

    /// Whether this device is backed by a hardware GPU rather than a software
    /// rasterizer (such as Vulkan lavapipe/llvmpipe).
    pub fn is_hardware_accelerated(&self) -> bool {
        self.info.device_type != wgpu::DeviceType::Cpu
    }

    /// A concise human-readable description of the selected adapter.
    pub fn adapter_summary(&self) -> String {
        format_adapter_info(&self.info)
    }

    /// Waits until every submitted command buffer has completed.
    pub fn wait_idle(&self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }
}

fn format_adapter_info(info: &wgpu::AdapterInfo) -> String {
    if info.driver.is_empty() {
        format!("{} ({:?}, {:?})", info.name, info.device_type, info.backend)
    } else if info.driver_info.is_empty() {
        format!(
            "{} ({:?}, {:?}, driver: {})",
            info.name, info.device_type, info.backend, info.driver
        )
    } else {
        format!(
            "{} ({:?}, {:?}, driver: {} {})",
            info.name, info.device_type, info.backend, info.driver, info.driver_info
        )
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AdapterCandidate {
    device_type: wgpu::DeviceType,
    has_required_features: bool,
}

#[cfg(any(target_os = "linux", test))]
fn adapter_type_rank(device_type: wgpu::DeviceType) -> u8 {
    match device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    }
}

#[cfg(any(target_os = "linux", test))]
fn select_adapter_index(candidates: &[AdapterCandidate]) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.has_required_features)
        .min_by_key(|(idx, c)| (adapter_type_rank(c.device_type), *idx))
        .map(|(idx, _)| idx)
}

#[cfg(target_os = "linux")]
fn select_linux_vulkan_adapter(instance: &wgpu::Instance) -> Result<wgpu::Adapter, DeviceError> {
    let required = required_features();
    let mut adapters = pollster::block_on(instance.enumerate_adapters(backend()));
    let descriptions: Vec<String> = adapters
        .iter()
        .map(|a| {
            let info = a.get_info();
            let has_req = a.features().contains(required);
            if has_req {
                format_adapter_info(&info)
            } else {
                format!(
                    "{} [missing TEXTURE_FORMAT_16BIT_NORM]",
                    format_adapter_info(&info)
                )
            }
        })
        .collect();
    let candidates: Vec<AdapterCandidate> = adapters
        .iter()
        .map(|a| AdapterCandidate {
            device_type: a.get_info().device_type,
            has_required_features: a.features().contains(required),
        })
        .collect();

    if let Some(idx) = select_adapter_index(&candidates) {
        let adapter = adapters.swap_remove(idx);
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                let seen = if descriptions.is_empty() {
                    "none".to_string()
                } else {
                    descriptions.join("; ")
                };
                eprintln!(
                    "pm-gpu: no hardware Vulkan GPU with TEXTURE_FORMAT_16BIT_NORM available; \
                     falling back to software Vulkan adapter {} (enumerated Vulkan adapters: {})",
                    format_adapter_info(&info),
                    seen
                );
            });
        }
        return Ok(adapter);
    }

    let request = |force_fallback_adapter| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter,
            ..Default::default()
        }))
    };
    if let Ok(adapter) = request(false).or_else(|_| request(true)) {
        return Ok(adapter);
    }

    let detail = if descriptions.is_empty() {
        "no Vulkan adapters enumerated; verify Vulkan GPU drivers / ICDs are installed".to_string()
    } else {
        format!(
            "no Vulkan adapter supports TEXTURE_FORMAT_16BIT_NORM (enumerated: {})",
            descriptions.join("; ")
        )
    };
    Err(DeviceError::Adapter(detail))
}

/// The backend the engine uses on this platform.
pub const fn backend() -> wgpu::Backends {
    #[cfg(target_os = "macos")]
    {
        wgpu::Backends::METAL
    }
    #[cfg(target_os = "linux")]
    {
        wgpu::Backends::VULKAN
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        wgpu::Backends::PRIMARY
    }
}

/// An instance restricted to the engine's backend on this platform.
pub fn gpu_instance() -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backend();
    wgpu::Instance::new(desc)
}

/// The cross-platform default engine device.
pub fn default_device(label: &str) -> Result<Gpu, DeviceError> {
    Gpu::new(label)
}

/// The cross-platform device helper in the `(device, queue, adapter info)`
/// shape presentation code uses.
pub fn gpu_device(
    label: &str,
) -> Result<(wgpu::Device, wgpu::Queue, wgpu::AdapterInfo), DeviceError> {
    let gpu = Gpu::new(label)?;
    Ok((gpu.device, gpu.queue, gpu.info))
}

#[cfg(target_os = "macos")]
fn metal_registry_id(device: &wgpu::Device) -> Option<u64> {
    use objc2_metal::MTLDevice;
    // SAFETY: the raw device is only read for its registry id.
    unsafe {
        device
            .as_hal::<wgpu_hal::api::Metal>()
            .map(|hal| hal.raw_device().registryID())
    }
}

#[cfg(not(target_os = "macos"))]
fn metal_registry_id(_device: &wgpu::Device) -> Option<u64> {
    None
}

/// The bytes the Metal device has allocated for this process's buffers,
/// textures and heaps (`MTLDevice.currentAllocatedSize`): the driver
/// memory that `footprint` charges as owned graphics. Imported IOSurfaces
/// count where they are allocated. `None` off Metal.
#[cfg(target_os = "macos")]
pub fn allocated_bytes(device: &wgpu::Device) -> Option<u64> {
    use objc2_metal::MTLDevice;
    // SAFETY: a read-only property of the raw device.
    unsafe {
        device
            .as_hal::<wgpu_hal::api::Metal>()
            .map(|hal| hal.raw_device().currentAllocatedSize() as u64)
    }
}

#[cfg(not(target_os = "macos"))]
pub fn allocated_bytes(_device: &wgpu::Device) -> Option<u64> {
    None
}

/// Public Metal device counters. `current_allocated_bytes` is the driver's
/// allocation total for this device, not the process's resident footprint.
/// The other values describe the adapter and are not usage counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetalDeviceAllocation {
    pub current_allocated_bytes: u64,
    pub recommended_max_working_set_bytes: Option<u64>,
    pub unified_memory: Option<bool>,
    pub max_transfer_bytes_per_second: Option<u64>,
}

#[cfg(target_os = "macos")]
pub fn metal_device_allocation(device: &wgpu::Device) -> Option<MetalDeviceAllocation> {
    use objc2::runtime::NSObjectProtocol;
    use objc2_metal::MTLDevice;

    // SAFETY: the HAL device is only queried through public, read-only Metal
    // selectors. Optional selectors are checked for older macOS releases.
    unsafe {
        device.as_hal::<wgpu_hal::api::Metal>().map(|hal| {
            let metal = hal.raw_device();
            MetalDeviceAllocation {
                current_allocated_bytes: metal.currentAllocatedSize() as u64,
                recommended_max_working_set_bytes: metal
                    .respondsToSelector(objc2::sel!(recommendedMaxWorkingSetSize))
                    .then(|| metal.recommendedMaxWorkingSetSize()),
                unified_memory: metal
                    .respondsToSelector(objc2::sel!(hasUnifiedMemory))
                    .then(|| metal.hasUnifiedMemory()),
                max_transfer_bytes_per_second: metal
                    .respondsToSelector(objc2::sel!(maxTransferRate))
                    .then(|| metal.maxTransferRate()),
            }
        })
    }
}

#[cfg(not(target_os = "macos"))]
pub fn metal_device_allocation(_device: &wgpu::Device) -> Option<MetalDeviceAllocation> {
    None
}

/// The size of one surveyed Metal texture. Heap-backed resource sizes may
/// overlap a heap's allocation; never sum them with device or IOSurface bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetalTextureAllocation {
    pub allocated_bytes: u64,
    pub heap_backed: bool,
}

#[cfg(target_os = "macos")]
pub fn metal_texture_allocation(texture: &wgpu::Texture) -> Option<MetalTextureAllocation> {
    use objc2_metal::MTLResource;

    // SAFETY: this live wgpu texture is only inspected through public,
    // read-only properties of its Metal resource.
    unsafe {
        texture
            .as_hal::<wgpu_hal::api::Metal>()
            .map(|hal| MetalTextureAllocation {
                allocated_bytes: hal.raw_handle().allocatedSize() as u64,
                heap_backed: hal.raw_handle().heap().is_some(),
            })
    }
}

#[cfg(not(target_os = "macos"))]
pub fn metal_texture_allocation(_texture: &wgpu::Texture) -> Option<MetalTextureAllocation> {
    None
}

#[cfg(test)]
mod adapter_selection_tests {
    use super::*;

    #[test]
    fn adapter_ranking_prefers_hardware_with_required_features_over_cpu() {
        let candidates = [
            AdapterCandidate {
                device_type: wgpu::DeviceType::Cpu,
                has_required_features: true,
            },
            AdapterCandidate {
                device_type: wgpu::DeviceType::IntegratedGpu,
                has_required_features: true,
            },
            AdapterCandidate {
                device_type: wgpu::DeviceType::DiscreteGpu,
                has_required_features: true,
            },
        ];
        assert_eq!(select_adapter_index(&candidates), Some(2));
    }

    #[test]
    fn adapter_ranking_skips_hardware_missing_required_features() {
        let candidates = [
            AdapterCandidate {
                device_type: wgpu::DeviceType::DiscreteGpu,
                has_required_features: false,
            },
            AdapterCandidate {
                device_type: wgpu::DeviceType::IntegratedGpu,
                has_required_features: true,
            },
            AdapterCandidate {
                device_type: wgpu::DeviceType::Cpu,
                has_required_features: true,
            },
        ];
        assert_eq!(select_adapter_index(&candidates), Some(1));
    }

    #[test]
    fn adapter_ranking_falls_back_to_cpu_when_no_hardware_is_capable() {
        let candidates = [
            AdapterCandidate {
                device_type: wgpu::DeviceType::DiscreteGpu,
                has_required_features: false,
            },
            AdapterCandidate {
                device_type: wgpu::DeviceType::Cpu,
                has_required_features: true,
            },
        ];
        assert_eq!(select_adapter_index(&candidates), Some(1));
    }

    #[test]
    fn adapter_ranking_returns_none_when_nothing_has_required_features() {
        let candidates = [
            AdapterCandidate {
                device_type: wgpu::DeviceType::DiscreteGpu,
                has_required_features: false,
            },
            AdapterCandidate {
                device_type: wgpu::DeviceType::Cpu,
                has_required_features: false,
            },
        ];
        assert_eq!(select_adapter_index(&candidates), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_vulkan_device_creation_reports_adapter_info() {
        let gpu = Gpu::new("linux vulkan device test").unwrap();
        assert_eq!(gpu.info.backend, wgpu::Backend::Vulkan);
        assert!(gpu.device.features().contains(required_features()));
        assert!(!gpu.adapter_summary().is_empty());
        match gpu.adapter_identity() {
            AdapterIdentity::Software => assert!(!gpu.is_hardware_accelerated()),
            AdapterIdentity::Vulkan { uuid, name } => {
                assert!(gpu.is_hardware_accelerated());
                assert_eq!(uuid.len(), 32);
                assert!(!name.is_empty());
            }
            other => panic!("unexpected Linux adapter identity: {other:?}"),
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn metal_inventory_reads_live_device_and_texture_resources() {
        let gpu = Gpu::new("metal inventory test").unwrap();
        let device = metal_device_allocation(&gpu.device).unwrap();
        assert_eq!(
            device.current_allocated_bytes,
            allocated_bytes(&gpu.device).unwrap()
        );
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("metal inventory texture"),
            size: wgpu::Extent3d {
                width: 17,
                height: 19,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let resource = metal_texture_allocation(&texture).unwrap();
        assert!(resource.allocated_bytes >= 17 * 19 * 4);
    }
}
