//! Apple framework bindings (CoreFoundation, CoreMedia, CoreVideo,
//! VideoToolbox, ImageIO, CoreGraphics).

#[cfg(target_os = "macos")]
pub mod cf;

/// Portable type surface for cross-platform frame and decoder APIs. None of
/// these objects can be created off macOS; the pure fourcc helpers remain
/// available so backend-selection data structures keep one API shape.
#[cfg(not(target_os = "macos"))]
pub mod cf {
    #![allow(non_upper_case_globals, non_snake_case, clippy::missing_safety_doc)]

    use std::ffi::c_void;

    pub type CFTypeRef = *const c_void;
    pub type CFStringRef = *const c_void;
    pub type CFDictionaryRef = *const c_void;
    pub type CFAllocatorRef = *const c_void;
    pub type OSStatus = i32;
    pub type CVReturn = i32;
    pub type CVPixelBufferRef = *mut c_void;
    pub type CMFormatDescriptionRef = *mut c_void;
    pub type CMSampleBufferRef = *mut c_void;
    pub type CMBlockBufferRef = *mut c_void;
    pub type VTDecompressionSessionRef = *mut c_void;
    pub type CVMetalTextureCacheRef = *mut c_void;
    pub type CVMetalTextureRef = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct CMTime {
        pub value: i64,
        pub timescale: i32,
        pub flags: u32,
        pub epoch: i64,
    }

    impl CMTime {
        pub const FLAG_VALID: u32 = 1;
        pub fn new(value: i64, timescale: i32) -> Self {
            CMTime {
                value,
                timescale,
                flags: Self::FLAG_VALID,
                epoch: 0,
            }
        }
        pub fn invalid() -> Self {
            CMTime {
                value: 0,
                timescale: 0,
                flags: 0,
                epoch: 0,
            }
        }
        pub fn is_valid(&self) -> bool {
            self.flags & Self::FLAG_VALID != 0
        }
    }

    pub const kCVPixelBufferLock_ReadOnly: u64 = 1;

    /// One owned CoreFoundation reference. Off macOS this is only an opaque
    /// type: no construction or CoreFoundation operation is available.
    pub struct Cf(CFTypeRef);

    unsafe impl Send for Cf {}
    unsafe impl Sync for Cf {}

    impl Cf {
        pub unsafe fn from_create(_p: CFTypeRef) -> Option<Cf> {
            None
        }
        pub unsafe fn retain(_p: CFTypeRef) -> Option<Cf> {
            None
        }
        pub fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
        pub fn as_mut_ptr(&self) -> *mut c_void {
            self.0 as *mut c_void
        }
    }

    impl std::fmt::Debug for Cf {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Cf(unavailable)")
        }
    }

    impl Clone for Cf {
        fn clone(&self) -> Self {
            panic!("CoreFoundation objects are available on macOS only")
        }
    }

    impl Drop for Cf {
        fn drop(&mut self) {}
    }

    pub fn fourcc(v: u32) -> String {
        let b = v.to_be_bytes();
        if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
            String::from_utf8_lossy(&b).into_owned()
        } else {
            format!("0x{v:08x}")
        }
    }

    pub const fn fcc(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }
}
