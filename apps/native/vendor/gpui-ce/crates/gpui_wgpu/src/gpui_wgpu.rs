#[cfg(target_os = "linux")]
pub mod external;
mod wgpu_atlas;
mod wgpu_context;
mod wgpu_renderer;

pub use wgpu;
pub use wgpu_atlas::*;
pub use wgpu_context::*;
#[cfg(not(target_family = "wasm"))]
pub use wgpu_renderer::{CpuFramePresenter, WgpuHeadlessRenderer};
pub use wgpu_renderer::{
    FontRasterizationSettings, GpuContext, SubpixelOrder, WgpuRenderer, WgpuSurfaceConfig,
};
