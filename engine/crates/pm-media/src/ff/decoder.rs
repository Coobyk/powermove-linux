//! FFmpeg software decoding straight into pool memory.
//!
//! A custom `get_buffer2` gives decoders with direct rendering (`DR1`) their
//! output planes inside pool slots, so the GPU importer can wrap them without
//! a copy. Every plane gets its own `AVBufferRef` (section 26 amendment 6):
//! FFmpeg's HEVC alpha path replaces one plane's buffer reference of a picture
//! it is still decoding (`replace_alpha_plane` in `hevc/refs.c`), and with a
//! single reference for all planes that freed the whole slot under a live
//! decode (S6 finding 2).
//!
//! Decoders that ignore `get_buffer2` (wrappers around libraries with their
//! own allocators) and pixel formats the importer cannot sample are copied
//! into a pool frame once; such frames report `copied`.

use super::{Input, Packet, check, cstr};
use crate::error::{MediaError, Result};
use crate::frame::{
    DecodedFrame, Layout, PixelFormat, Pixels, PlaneDesc, PlaneFormat, PoolFrame, PoolPlane,
};
use crate::pool::{FramePool, PAGE, ROW_ALIGN, SlotRef, ceil_rshift};
use crate::sys::ffmpeg as ff;
use pm_protocol::color::{Range, SampleAlignment};
use std::ffi::{CString, c_int, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Planar layout of a pixel format the importer samples directly: every
/// component on its own plane, LSB-aligned, little-endian, one depth.
#[derive(Clone, Debug)]
pub struct PlanarLayout {
    pub rgb: bool,
    pub depth: u8,
    pub alpha: bool,
    pub log2_chroma_w: u8,
    pub log2_chroma_h: u8,
    pub planes: Vec<PlanePlacement>,
    pub total: usize,
}

#[derive(Clone, Debug)]
pub struct PlanePlacement {
    pub offset: usize,
    pub stride: usize,
    /// Visible size in samples.
    pub width: usize,
    pub height: usize,
    pub bytes_per_sample: usize,
    pub log2_w: u8,
    pub log2_h: u8,
}

impl PlanarLayout {
    /// The layout for `fmt`, or None when the importer cannot sample it as is.
    pub fn for_format(fmt: ff::AVPixelFormat, width: i32, height: i32) -> Option<PlanarLayout> {
        unsafe {
            let d = ff::av_pix_fmt_desc_get(fmt);
            if d.is_null() {
                return None;
            }
            let d = &*d;
            let flags = d.flags as u32;
            if flags
                & (ff::AV_PIX_FMT_FLAG_HWACCEL
                    | ff::AV_PIX_FMT_FLAG_PAL
                    | ff::AV_PIX_FMT_FLAG_BITSTREAM
                    | ff::AV_PIX_FMT_FLAG_FLOAT)
                != 0
            {
                return None;
            }
            let n = d.nb_components as usize;
            if n < 3 || flags & ff::AV_PIX_FMT_FLAG_PLANAR == 0 {
                return None;
            }
            let depth = d.comp[0].depth;
            if depth > 16 || (depth > 8 && flags & ff::AV_PIX_FMT_FLAG_BE != 0) {
                return None;
            }
            let rgb = flags & ff::AV_PIX_FMT_FLAG_RGB != 0;
            let mut planes = Vec::with_capacity(n);
            for i in 0..n {
                // Y′CbCr(A): component i on plane i. RGB: planes hold G, B, R,
                // then A (gbrp order), and the descriptor lists R, G, B, A.
                let comp = if rgb { [1, 2, 0, 3][i] } else { i };
                let c = d.comp[comp];
                if c.plane as usize != i || c.offset != 0 || c.shift != 0 || c.depth != depth {
                    return None;
                }
                let chroma = !rgb && (i == 1 || i == 2);
                let (lw, lh) = if chroma {
                    (d.log2_chroma_w, d.log2_chroma_h)
                } else {
                    (0, 0)
                };
                planes.push(PlanePlacement {
                    offset: 0,
                    stride: 0,
                    width: ceil_rshift(width as usize, lw),
                    height: ceil_rshift(height as usize, lh),
                    bytes_per_sample: c.step as usize,
                    log2_w: lw,
                    log2_h: lh,
                });
            }
            let mut l = PlanarLayout {
                rgb,
                depth: depth as u8,
                alpha: flags & ff::AV_PIX_FMT_FLAG_ALPHA != 0,
                log2_chroma_w: if rgb { 0 } else { d.log2_chroma_w },
                log2_chroma_h: if rgb { 0 } else { d.log2_chroma_h },
                planes,
                total: 0,
            };
            l.pad_to(width as usize, height as usize, &[0; 8]);
            Some(l)
        }
    }

    /// Places planes for a coded size of `w` × `h` with FFmpeg's per-plane
    /// linesize alignment; every offset and stride stays Metal-aligned.
    pub fn pad_to(&mut self, w: usize, h: usize, linesize_align: &[i32; 8]) {
        let mut off = 0;
        for (i, p) in self.planes.iter_mut().enumerate() {
            let a =
                (ROW_ALIGN.max(linesize_align[i].max(1) as usize)).div_ceil(ROW_ALIGN) * ROW_ALIGN;
            p.stride = (ceil_rshift(w, p.log2_w) * p.bytes_per_sample).div_ceil(a) * a;
            p.offset = off;
            off += p.stride * ceil_rshift(h, p.log2_h);
            off = off.div_ceil(ROW_ALIGN) * ROW_ALIGN;
        }
        // Tail padding for decoders that over-read the last row.
        self.total = (off + ROW_ALIGN * 4).div_ceil(PAGE) * PAGE;
    }

    pub fn pixel_format(
        &self,
        width: usize,
        height: usize,
        range: Range,
        label: String,
    ) -> PixelFormat {
        let pf = if self.depth > 8 {
            PlaneFormat::R16
        } else {
            PlaneFormat::R8
        };
        PixelFormat {
            layout: if self.rgb {
                Layout::PlanarRgb
            } else {
                Layout::Planar
            },
            bits: self.depth,
            alignment: SampleAlignment::Lsb,
            range: if self.rgb { Range::Full } else { range },
            log2_chroma_w: self.log2_chroma_w,
            log2_chroma_h: self.log2_chroma_h,
            alpha_bits: if self.alpha { self.depth } else { 0 },
            planes: self
                .planes
                .iter()
                .map(|p| PlaneDesc {
                    format: pf,
                    width: p.width,
                    height: p.height,
                })
                .collect(),
            width,
            height,
            label,
            rgba_premultiplied: false,
        }
    }
}

struct Opaque {
    pool: FramePool,
    /// The hardware surface format to accept from the decoder, or
    /// `AV_PIX_FMT_NONE` for software decoding.
    hw_format: ff::AVPixelFormat,
}

/// Where the time of decoders given a hardware device goes, summed over the
/// process, in microseconds. Software decoders do not touch it.
#[derive(Default)]
pub struct HwStats {
    /// Decoders opened with a device, and the time opening them took.
    pub opens: AtomicU64,
    pub open_us: AtomicU64,
    /// From the first packet of a decoder to its first frame: the
    /// hardware decoder is created inside this.
    pub first_frame_us: AtomicU64,
    /// Inside FFmpeg's send-packet and receive-frame calls.
    pub decode_us: AtomicU64,
    /// Copying surfaces from the GPU, and the frames copied.
    pub download_us: AtomicU64,
    pub frames: AtomicU64,
    /// Wrapping or converting the downloaded frames.
    pub adopt_us: AtomicU64,
    /// Seeks within a session.
    pub flushes: AtomicU64,
}

impl HwStats {
    /// The counters, in declaration order.
    pub fn snapshot(&self) -> [u64; 8] {
        [
            &self.opens,
            &self.open_us,
            &self.first_frame_us,
            &self.decode_us,
            &self.download_us,
            &self.frames,
            &self.adopt_us,
            &self.flushes,
        ]
        .map(|c| c.load(Ordering::Relaxed))
    }
}

pub static HW_STATS: HwStats = HwStats {
    opens: AtomicU64::new(0),
    open_us: AtomicU64::new(0),
    first_frame_us: AtomicU64::new(0),
    decode_us: AtomicU64::new(0),
    download_us: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    adopt_us: AtomicU64::new(0),
    flushes: AtomicU64::new(0),
};

fn add_us(to: &AtomicU64, since: Instant) {
    to.fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// Hardware decoding on Linux through FFmpeg's hwaccels (VAAPI, NVDEC).
/// Off unless `PM_MEDIA_HWDEC` asks for it (`auto`, `vaapi` or `cuda`):
/// software decoding is the reference every platform shares, and a GPU
/// decode is copied back to system memory, so it pays only for heavy
/// streams. A stream or machine the GPU cannot decode falls back to the
/// software decoder in the same session (FFmpeg asks `get_format` again
/// without the hardware format).
#[cfg(target_os = "linux")]
mod hw {
    use super::ff;
    use std::collections::HashMap;
    use std::ffi::{c_int, c_void};
    use std::ptr;
    use std::sync::{Mutex, OnceLock};

    fn requested() -> &'static [ff::AVHWDeviceType] {
        static ASKED: OnceLock<Vec<ff::AVHWDeviceType>> = OnceLock::new();
        ASKED.get_or_init(|| {
            match std::env::var("PM_MEDIA_HWDEC")
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "auto" | "1" => vec![ff::AV_HWDEVICE_TYPE_CUDA, ff::AV_HWDEVICE_TYPE_VAAPI],
                "cuda" | "nvdec" => vec![ff::AV_HWDEVICE_TYPE_CUDA],
                "vaapi" => vec![ff::AV_HWDEVICE_TYPE_VAAPI],
                _ => vec![],
            }
        })
    }

    /// One device per type for the process, or the fact that it cannot be
    /// opened here. Stored as an address: the reference is never freed.
    fn device(kind: ff::AVHWDeviceType) -> Option<*mut ff::AVBufferRef> {
        static DEVICES: OnceLock<Mutex<HashMap<u32, usize>>> = OnceLock::new();
        let mut devices = DEVICES.get_or_init(Default::default).lock().unwrap();
        let at = *devices.entry(kind).or_insert_with(|| unsafe {
            let mut dev: *mut ff::AVBufferRef = ptr::null_mut();
            let r = ff::av_hwdevice_ctx_create(&mut dev, kind, ptr::null(), ptr::null_mut(), 0);
            if r < 0 { 0 } else { dev as usize }
        });
        (at != 0).then_some(at as *mut ff::AVBufferRef)
    }

    /// Gives `ctx` a hardware device `codec` decodes on, and returns the
    /// surface format its frames then arrive in and the device type's name.
    pub unsafe fn attach(
        ctx: *mut ff::AVCodecContext,
        codec: *const ff::AVCodec,
    ) -> (ff::AVPixelFormat, Option<String>) {
        unsafe {
            for &kind in requested() {
                let mut i = 0;
                loop {
                    let config = ff::avcodec_get_hw_config(codec, i);
                    if config.is_null() {
                        break;
                    }
                    i += 1;
                    if (*config).device_type != kind
                        || (*config).methods as u32 & ff::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX
                            == 0
                    {
                        continue;
                    }
                    let Some(dev) = device(kind) else { break };
                    let held = ff::av_buffer_ref(dev);
                    if held.is_null() {
                        break;
                    }
                    (*ctx).hw_device_ctx = held;
                    let name = super::cstr(ff::av_hwdevice_get_type_name(kind));
                    return ((*config).pix_fmt, name);
                }
            }
            (ff::AV_PIX_FMT_NONE, None)
        }
    }

    /// The CUDA driver calls that page-lock host memory, from the library
    /// FFmpeg already loaded.
    struct Cu {
        push: unsafe extern "C" fn(*mut c_void) -> c_int,
        pop: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
        register: unsafe extern "C" fn(*mut c_void, usize, u32) -> c_int,
        unregister: unsafe extern "C" fn(*mut c_void) -> c_int,
    }

    fn cu() -> Option<&'static Cu> {
        static CU: OnceLock<Option<Cu>> = OnceLock::new();
        CU.get_or_init(|| unsafe {
            if std::env::var("PM_MEDIA_HWDEC_PIN").as_deref() == Ok("0") {
                return None;
            }
            let lib = libc::dlopen(c"libcuda.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let sym = |name: &std::ffi::CStr| {
                let p = libc::dlsym(lib, name.as_ptr());
                (!p.is_null()).then_some(p)
            };
            Some(Cu {
                push: std::mem::transmute::<*mut c_void, _>(sym(c"cuCtxPushCurrent_v2")?),
                pop: std::mem::transmute::<*mut c_void, _>(sym(c"cuCtxPopCurrent_v2")?),
                register: std::mem::transmute::<*mut c_void, _>(sym(c"cuMemHostRegister_v2")?),
                unregister: std::mem::transmute::<*mut c_void, _>(sym(c"cuMemHostUnregister")?),
            })
        })
        .as_ref()
    }

    /// Host memory for one frame, page-locked for the CUDA context `ctx`
    /// when that is not null.
    struct Storage {
        ctx: *mut c_void,
    }

    unsafe extern "C" fn free_storage(opaque: *mut c_void, data: *mut u8) {
        unsafe {
            let storage = Box::from_raw(opaque as *mut Storage);
            if !storage.ctx.is_null()
                && let Some(cu) = cu()
                && (cu.push)(storage.ctx) == 0
            {
                (cu.unregister)(data as *mut c_void);
                let mut popped = ptr::null_mut();
                (cu.pop)(&mut popped);
            }
            libc::free(data as *mut c_void);
        }
    }

    /// The system-memory frame GPU surfaces are copied into. FFmpeg would
    /// allocate (and the kernel fault in) a fresh frame for every copy; this
    /// one is reused while nothing else holds it, and CUDA copies into it by
    /// DMA because it is page-locked.
    pub struct Download {
        storage: *mut ff::AVBufferRef,
        key: (i32, i32, ff::AVPixelFormat),
        linesize: [c_int; 4],
    }

    impl Default for Download {
        fn default() -> Self {
            Download {
                storage: ptr::null_mut(),
                key: (0, 0, ff::AV_PIX_FMT_NONE),
                linesize: [0; 4],
            }
        }
    }

    impl Drop for Download {
        fn drop(&mut self) {
            unsafe { ff::av_buffer_unref(&mut self.storage) };
        }
    }

    impl Download {
        unsafe fn alloc(&mut self, frames: *const ff::AVHWFramesContext) -> c_int {
            unsafe {
                ff::av_buffer_unref(&mut self.storage);
                let (w, h, fmt) = ((*frames).width, (*frames).height, (*frames).sw_format);
                let mut lines = [0 as c_int; 4];
                let r = ff::av_image_fill_linesizes(lines.as_mut_ptr(), fmt, w);
                if r < 0 {
                    return r;
                }
                for l in &mut lines {
                    *l = (*l + 63) & !63;
                }
                let wide = lines.map(|l| l as isize);
                let mut sizes = [0usize; 4];
                let r = ff::av_image_fill_plane_sizes(sizes.as_mut_ptr(), fmt, h, wide.as_ptr());
                if r < 0 {
                    return r;
                }
                let page = 4096;
                let size = sizes.iter().sum::<usize>().div_ceil(page) * page;
                let mut data = ptr::null_mut();
                if libc::posix_memalign(&mut data, page, size) != 0 {
                    return ff::averror(libc::ENOMEM);
                }
                let device = (*frames).device_ctx;
                let mut ctx = ptr::null_mut();
                if (*device).type_ == ff::AV_HWDEVICE_TYPE_CUDA
                    && let Some(cu) = cu()
                {
                    let cuda = *((*device).hwctx as *const *mut c_void);
                    if (cu.push)(cuda) == 0 {
                        // CU_MEMHOSTREGISTER_PORTABLE
                        if (cu.register)(data, size, 1) == 0 {
                            ctx = cuda;
                        }
                        let mut popped = ptr::null_mut();
                        (cu.pop)(&mut popped);
                    }
                }
                let opaque = Box::into_raw(Box::new(Storage { ctx })) as *mut c_void;
                self.storage =
                    ff::av_buffer_create(data as *mut u8, size, Some(free_storage), opaque, 0);
                if self.storage.is_null() {
                    free_storage(opaque, data as *mut u8);
                    return ff::averror(libc::ENOMEM);
                }
                self.key = (w, h, fmt);
                self.linesize = lines;
                0
            }
        }

        /// Replaces the GPU surface in `frame` with a copy in system memory.
        pub unsafe fn transfer(&mut self, frame: *mut ff::AVFrame) -> c_int {
            unsafe {
                let held = (*frame).hw_frames_ctx;
                if held.is_null() {
                    return ff::averror(libc::EINVAL);
                }
                let frames = (*held).data as *const ff::AVHWFramesContext;
                let key = ((*frames).width, (*frames).height, (*frames).sw_format);
                if self.storage.is_null()
                    || self.key != key
                    || ff::av_buffer_is_writable(self.storage) == 0
                {
                    let r = self.alloc(frames);
                    if r < 0 {
                        return r;
                    }
                }
                let mut sw = ff::av_frame_alloc();
                if sw.is_null() {
                    return ff::averror(libc::ENOMEM);
                }
                (*sw).format = key.2;
                (*sw).width = key.0;
                (*sw).height = key.1;
                (*sw).buf[0] = ff::av_buffer_ref(self.storage);
                let mut r = if (*sw).buf[0].is_null() {
                    ff::averror(libc::ENOMEM)
                } else {
                    for (i, &l) in self.linesize.iter().enumerate() {
                        (*sw).linesize[i] = l;
                    }
                    ff::av_image_fill_pointers(
                        (*sw).data.as_mut_ptr(),
                        key.2,
                        key.1,
                        (*self.storage).data,
                        self.linesize.as_ptr(),
                    )
                };
                if r >= 0 {
                    r = ff::av_hwframe_transfer_data(sw, frame, 0);
                }
                if r >= 0 {
                    r = ff::av_frame_copy_props(sw, frame);
                }
                if r >= 0 {
                    (*sw).width = (*frame).width;
                    (*sw).height = (*frame).height;
                    ff::av_frame_unref(frame);
                    ff::av_frame_move_ref(frame, sw);
                }
                ff::av_frame_free(&mut sw);
                r.min(0)
            }
        }
    }
}

unsafe extern "C" fn get_buffer2(
    ctx: *mut ff::AVCodecContext,
    frame: *mut ff::AVFrame,
    flags: c_int,
) -> c_int {
    unsafe {
        let op = &*((*ctx).opaque as *const Opaque);
        let Some(mut layout) =
            PlanarLayout::for_format((*frame).format, (*frame).width, (*frame).height)
        else {
            return ff::avcodec_default_get_buffer2(ctx, frame, flags);
        };
        // Decoders may write past the visible size (macroblock and edge padding).
        let (mut w, mut h) = ((*frame).width, (*frame).height);
        let mut align = [0 as c_int; 8];
        ff::avcodec_align_dimensions2(ctx, &mut w, &mut h, align.as_mut_ptr());
        layout.pad_to(w as usize, h as usize + 2, &align);
        let Ok(slot) = op.pool.acquire(layout.total) else {
            return ff::averror(libc::ENOMEM);
        };
        let base = slot.ptr();
        let n = layout.planes.len();
        for p in 0..n {
            let start = layout.planes[p].offset;
            let end = if p + 1 < n {
                layout.planes[p + 1].offset
            } else {
                layout.total
            };
            let token = Box::into_raw(Box::new(slot.clone()));
            let buf = ff::av_buffer_create(
                base.add(start),
                end - start,
                Some(release),
                token as *mut c_void,
                0,
            );
            if buf.is_null() {
                drop(Box::from_raw(token));
                for q in 0..p {
                    ff::av_buffer_unref(&mut (*frame).buf[q]);
                }
                return ff::averror(libc::ENOMEM);
            }
            (*frame).buf[p] = buf;
            (*frame).data[p] = base.add(start);
            (*frame).linesize[p] = layout.planes[p].stride as c_int;
        }
        (*frame).extended_data = (*frame).data.as_mut_ptr();
        0
    }
}

unsafe extern "C" fn release(opaque: *mut c_void, _data: *mut u8) {
    unsafe { drop(Box::from_raw(opaque as *mut SlotRef)) }
}

/// Picks the hardware surface format this decoder was given a device for,
/// when the decoder offers it; otherwise the first software format.
unsafe extern "C" fn get_format(
    ctx: *mut ff::AVCodecContext,
    fmt: *const ff::AVPixelFormat,
) -> ff::AVPixelFormat {
    unsafe {
        let mut wanted = (*((*ctx).opaque as *const Opaque)).hw_format;
        // A stream with alpha (HEVC's alpha layer) decodes in software: the
        // hardware decoders produce its base layer only.
        let mut p = fmt;
        while wanted != ff::AV_PIX_FMT_NONE && *p != ff::AV_PIX_FMT_NONE {
            let d = ff::av_pix_fmt_desc_get(*p);
            if !d.is_null()
                && (*d).flags as u32 & ff::AV_PIX_FMT_FLAG_HWACCEL == 0
                && (*d).flags as u32 & ff::AV_PIX_FMT_FLAG_ALPHA != 0
            {
                wanted = ff::AV_PIX_FMT_NONE;
            }
            p = p.add(1);
        }
        let mut p = fmt;
        while wanted != ff::AV_PIX_FMT_NONE && *p != ff::AV_PIX_FMT_NONE {
            if *p == wanted {
                return wanted;
            }
            p = p.add(1);
        }
        let mut p = fmt;
        while *p != ff::AV_PIX_FMT_NONE {
            let d = ff::av_pix_fmt_desc_get(*p);
            if !d.is_null() && (*d).flags as u32 & ff::AV_PIX_FMT_FLAG_HWACCEL == 0 {
                return *p;
            }
            p = p.add(1);
        }
        ff::AV_PIX_FMT_NONE
    }
}

/// Owns one decoded AVFrame while its planes are in use.
struct FfFrame(*mut ff::AVFrame);

unsafe impl Send for FfFrame {}
unsafe impl Sync for FfFrame {}

impl Drop for FfFrame {
    fn drop(&mut self) {
        unsafe { ff::av_frame_free(&mut self.0) }
    }
}

/// FFmpeg decoders that advertise DR1 but copy from the library's own frame
/// into the `get_buffer2` frame (FFmpeg's VP8 libvpx wrapper calls
/// `ff_get_buffer` then `av_image_copy2`; libvpx's VP8 decoder has no
/// external frame buffers).
const INTERNAL_COPY: [&str; 1] = ["libvpx"];

/// Interlacing reported on decoded frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FieldFlags {
    pub interlaced: bool,
    pub top_field_first: bool,
}

pub struct FfDecoder {
    ctx: *mut ff::AVCodecContext,
    pool: FramePool,
    pkt: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    name: String,
    dr1: bool,
    internal_copy: bool,
    draining: bool,
    /// Frames copied into the pool (decoders without direct rendering, or
    /// formats converted for the importer).
    pub copies: usize,
    /// Frames FFmpeg flagged corrupt (dropped, never returned).
    pub corrupt: usize,
    /// Frames a hardware decoder produced (copied back from the GPU).
    pub hardware_frames: usize,
    hw_format: ff::AVPixelFormat,
    hw_device: Option<String>,
    /// System-memory frame GPU surfaces are copied into, reused while its
    /// buffer is not shared.
    #[cfg(target_os = "linux")]
    download: hw::Download,
    /// When a decoder with a device got its first packet; cleared by its
    /// first frame.
    first_packet: Option<Instant>,
    awaiting_first: bool,
    /// Interlacing of the last decoded frame.
    pub last_fields: FieldFlags,
}

unsafe impl Send for FfDecoder {}

impl FfDecoder {
    /// Opens a decoder for stream `stream` of `input`: FFmpeg's native
    /// decoder for the codec, or `name` (for example `libdav1d`).
    pub fn new(
        input: &Input,
        stream: usize,
        name: Option<&str>,
        pool: FramePool,
        threads: i32,
    ) -> Result<Self> {
        Self::new_for_purpose(
            input,
            stream,
            name,
            pool,
            threads,
            crate::vt::DecodePurpose::Export,
        )
    }

    /// Interactive VP9 uses slice threading. Frame threading queues later
    /// pictures and pins additional reference buffers; a small viewer lease
    /// repeatedly loses that state and seeks again. Export keeps its threads.
    pub fn new_for_purpose(
        input: &Input,
        stream: usize,
        name: Option<&str>,
        pool: FramePool,
        threads: i32,
        purpose: crate::vt::DecodePurpose,
    ) -> Result<Self> {
        unsafe {
            let par = input.par(stream);
            let codec = match name {
                Some(n) => {
                    let c = CString::new(n).map_err(|_| MediaError::invalid("decoder name"))?;
                    ff::avcodec_find_decoder_by_name(c.as_ptr())
                }
                None => ff::avcodec_find_decoder((*par).codec_id),
            };
            if codec.is_null() {
                return Err(MediaError::unsupported(format!(
                    "no FFmpeg decoder {} for {}",
                    name.unwrap_or("(native)"),
                    input.codec_name(stream)
                )));
            }
            let mut ctx = ff::avcodec_alloc_context3(codec);
            if ctx.is_null() {
                return Err(MediaError::OutOfMemory(0));
            }
            if let Err(e) = check(
                ff::avcodec_parameters_to_context(ctx, par),
                "codec parameters",
            ) {
                ff::avcodec_free_context(&mut ctx);
                return Err(e);
            }
            (*ctx).pkt_timebase = (*input.st(stream)).time_base;
            (*ctx).thread_count = threads;
            if purpose == crate::vt::DecodePurpose::Display
                && (*par).codec_id == ff::AV_CODEC_ID_VP9
                && crate::decode::diag::knob("PM_ABL_VP9_FRAME_THREADS") != Some(1)
            {
                (*ctx).thread_type = ff::FF_THREAD_SLICE as i32;
            }
            let opening = Instant::now();
            #[cfg(target_os = "linux")]
            let (hw_format, hw_device) = hw::attach(ctx, codec);
            #[cfg(not(target_os = "linux"))]
            let (hw_format, hw_device) = (ff::AV_PIX_FMT_NONE, None::<String>);
            let op = Box::into_raw(Box::new(Opaque {
                pool: pool.clone(),
                hw_format,
            }));
            (*ctx).opaque = op as *mut c_void;
            (*ctx).get_format = Some(get_format);
            (*ctx).get_buffer2 = Some(get_buffer2);
            if let Err(e) = check(
                ff::avcodec_open2(ctx, codec, ptr::null_mut()),
                "open decoder",
            ) {
                ff::avcodec_free_context(&mut ctx);
                drop(Box::from_raw(op));
                return Err(e);
            }
            if hw_format != ff::AV_PIX_FMT_NONE {
                HW_STATS.opens.fetch_add(1, Ordering::Relaxed);
                add_us(&HW_STATS.open_us, opening);
            }
            let name = cstr((*codec).name).unwrap_or_default();
            let internal_copy = INTERNAL_COPY.contains(&name.as_str());
            let dr1 = (*codec).capabilities & ff::AV_CODEC_CAP_DR1 as c_int != 0 && !internal_copy;
            Ok(FfDecoder {
                ctx,
                pool,
                pkt: ff::av_packet_alloc(),
                frame: ff::av_frame_alloc(),
                name,
                dr1,
                internal_copy,
                draining: false,
                copies: 0,
                corrupt: 0,
                hardware_frames: 0,
                hw_format,
                hw_device,
                #[cfg(target_os = "linux")]
                download: hw::Download::default(),
                first_packet: None,
                awaiting_first: hw_format != ff::AV_PIX_FMT_NONE,
                last_fields: FieldFlags::default(),
            })
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The hardware device type this decoder was given (`cuda`, `vaapi`),
    /// whether or not the stream then decoded on it: see
    /// [`FfDecoder::hardware`].
    pub fn hardware_device(&self) -> Option<&str> {
        self.hw_device.as_deref()
    }

    /// Whether frames have come from the hardware decoder. A decoder given a
    /// device that fell back to software for its stream says `false`.
    pub fn hardware(&self) -> bool {
        self.hardware_frames > 0
    }

    /// The decoder writes its output into pool frames itself.
    pub fn direct(&self) -> bool {
        self.dr1
    }

    /// Sends one packet (`None` drains) and appends every frame now available.
    pub fn send(&mut self, p: Option<&Packet>, out: &mut Vec<DecodedFrame>) -> Result<()> {
        let timed = self.hw_format != ff::AV_PIX_FMT_NONE;
        if self.awaiting_first && self.first_packet.is_none() {
            self.first_packet = Some(Instant::now());
        }
        unsafe {
            match p {
                Some(p) => {
                    if self.draining {
                        self.flush();
                    }
                    ff::av_packet_unref(self.pkt);
                    check(
                        ff::av_new_packet(self.pkt, p.data.len() as c_int),
                        "allocate packet",
                    )?;
                    ptr::copy_nonoverlapping(p.data.as_ptr(), (*self.pkt).data, p.data.len());
                    (*self.pkt).pts = p.pts;
                    (*self.pkt).dts = p.dts.unwrap_or(ff::AV_NOPTS_VALUE);
                    (*self.pkt).duration = p.duration;
                    if p.key {
                        (*self.pkt).flags |= ff::AV_PKT_FLAG_KEY as c_int;
                    }
                    if let Some(a) = &p.additional {
                        let sd = ff::av_packet_new_side_data(
                            self.pkt,
                            ff::AV_PKT_DATA_MATROSKA_BLOCKADDITIONAL,
                            8 + a.len(),
                        );
                        if sd.is_null() {
                            return Err(MediaError::OutOfMemory(a.len()));
                        }
                        ptr::copy_nonoverlapping(1u64.to_be_bytes().as_ptr(), sd, 8);
                        ptr::copy_nonoverlapping(a.as_ptr(), sd.add(8), a.len());
                    }
                    let t = Instant::now();
                    let r = ff::avcodec_send_packet(self.ctx, self.pkt);
                    if timed {
                        add_us(&HW_STATS.decode_us, t);
                    }
                    // Damaged packets are reported per frame; a decoder that
                    // rejects one keeps going with the next.
                    if r < 0 && r != ff::AVERROR_INVALIDDATA {
                        check(r, "send packet")?;
                    }
                }
                None => {
                    if !self.draining {
                        let r = ff::avcodec_send_packet(self.ctx, ptr::null());
                        if r != ff::AVERROR_EOF {
                            check(r, "drain")?;
                        }
                        self.draining = true;
                    }
                }
            }
            loop {
                let t = Instant::now();
                let r = ff::avcodec_receive_frame(self.ctx, self.frame);
                if timed {
                    add_us(&HW_STATS.decode_us, t);
                }
                if r == ff::averror(libc::EAGAIN) || r == ff::AVERROR_EOF {
                    break;
                }
                if r == ff::AVERROR_INVALIDDATA {
                    self.corrupt += 1;
                    continue;
                }
                check(r, "receive frame")?;
                if let Some(t) = self.first_packet.take() {
                    add_us(&HW_STATS.first_frame_us, t);
                    self.awaiting_first = false;
                }
                if self.hw_format != ff::AV_PIX_FMT_NONE && (*self.frame).format == self.hw_format {
                    // A GPU surface: copy it to system memory once.
                    let t = Instant::now();
                    #[cfg(target_os = "linux")]
                    let r = self.download.transfer(self.frame);
                    #[cfg(not(target_os = "linux"))]
                    let r: c_int = ff::averror(libc::ENOSYS);
                    add_us(&HW_STATS.download_us, t);
                    HW_STATS.frames.fetch_add(1, Ordering::Relaxed);
                    if r < 0 {
                        ff::av_frame_unref(self.frame);
                        check(r, "download hardware frame")?;
                    }
                    self.hardware_frames += 1;
                }
                let flags = (*self.frame).flags as u32;
                if flags & ff::AV_FRAME_FLAG_CORRUPT != 0 || (*self.frame).decode_error_flags != 0 {
                    if std::env::var_os("PM_MEDIA_TRACE").is_some() {
                        eprintln!(
                            "{}: corrupt frame pts {} (flags {flags:#x}, decode_error_flags {:#x})",
                            self.name,
                            (*self.frame).pts,
                            (*self.frame).decode_error_flags
                        );
                    }
                    self.corrupt += 1;
                    ff::av_frame_unref(self.frame);
                    continue;
                }
                self.last_fields = FieldFlags {
                    interlaced: flags & ff::AV_FRAME_FLAG_INTERLACED != 0,
                    top_field_first: flags & ff::AV_FRAME_FLAG_TOP_FIELD_FIRST != 0,
                };
                let pts = if (*self.frame).pts != ff::AV_NOPTS_VALUE {
                    (*self.frame).pts
                } else {
                    (*self.frame).best_effort_timestamp
                };
                let f = ff::av_frame_alloc();
                ff::av_frame_move_ref(f, self.frame);
                let t = Instant::now();
                let adopted = self.adopt(pts, f)?;
                if timed {
                    add_us(&HW_STATS.adopt_us, t);
                }
                out.push(adopted);
            }
        }
        Ok(())
    }

    /// Wraps a decoded frame. Frames already in pool slots are used as they
    /// are; others are copied into a pool frame once.
    fn adopt(&mut self, pts: i64, f: *mut ff::AVFrame) -> Result<DecodedFrame> {
        let owner = FfFrame(f);
        unsafe {
            let fmt = (*f).format;
            let (w, h) = ((*f).width as usize, (*f).height as usize);
            let label = cstr(ff::av_get_pix_fmt_name(fmt)).unwrap_or_default();
            let full = (*f).color_range == ff::AVCOL_RANGE_JPEG || label.starts_with("yuvj");
            let range = if full { Range::Full } else { Range::Limited };
            if let Some(layout) = PlanarLayout::for_format(fmt, (*f).width, (*f).height) {
                let slots: Option<Vec<SlotRef>> = (0..layout.planes.len())
                    .map(|p| self.pool.find_containing((*f).data[p]))
                    .collect();
                if let Some(slots) = slots {
                    // Rendered into our slots by the decoder (or copied there by
                    // a wrapper that advertises DR1 but copies internally).
                    if self.internal_copy {
                        self.copies += 1;
                    }
                    let planes = slots
                        .into_iter()
                        .enumerate()
                        .map(|(p, slot)| PoolPlane {
                            offset: (*f).data[p].offset_from(slot.ptr()) as usize,
                            stride: (*f).linesize[p] as usize,
                            decoder_ptr: (*f).data[p] as usize,
                            slot,
                        })
                        .collect();
                    return Ok(DecodedFrame {
                        pts,
                        format: Arc::new(layout.pixel_format(w, h, range, label)),
                        pixels: Pixels::Pool(Arc::new(PoolFrame {
                            planes,
                            owner: Some(Box::new(owner)),
                            copied: self.internal_copy,
                        })),
                        color: None,
                    });
                }
                // The decoder used its own memory: one copy of the planes.
                let mut l = layout.clone();
                l.pad_to(w, h, &[0; 8]);
                let slot = self.pool.acquire(l.total)?;
                for (p, pl) in l.planes.iter().enumerate() {
                    let row = pl.width * pl.bytes_per_sample;
                    for y in 0..pl.height {
                        ptr::copy_nonoverlapping(
                            (*f).data[p].offset(y as isize * (*f).linesize[p] as isize),
                            slot.ptr().add(pl.offset + y * pl.stride),
                            row,
                        );
                    }
                }
                self.copies += 1;
                let planes = l
                    .planes
                    .iter()
                    .map(|pl| PoolPlane {
                        slot: slot.clone(),
                        offset: pl.offset,
                        stride: pl.stride,
                        decoder_ptr: slot.ptr() as usize + pl.offset,
                    })
                    .collect();
                return Ok(DecodedFrame {
                    pts,
                    format: Arc::new(l.pixel_format(w, h, range, label)),
                    pixels: Pixels::Pool(Arc::new(PoolFrame {
                        planes,
                        owner: None,
                        copied: true,
                    })),
                    color: None,
                });
            }
            let converted = convert_to_planar(&self.pool, f, range, label)?;
            self.copies += 1;
            Ok(DecodedFrame { pts, ..converted })
        }
    }

    /// Drops all decoder state so decoding can restart at any random-access
    /// point (a seek within one session).
    pub fn flush(&mut self) {
        unsafe { ff::avcodec_flush_buffers(self.ctx) };
        if self.hw_format != ff::AV_PIX_FMT_NONE {
            HW_STATS.flushes.fetch_add(1, Ordering::Relaxed);
        }
        self.draining = false;
    }
}

/// What closing a decoder frees.
struct Teardown {
    ctx: *mut ff::AVCodecContext,
    pkt: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    #[cfg(target_os = "linux")]
    _download: hw::Download,
}

unsafe impl Send for Teardown {}

impl Drop for Teardown {
    fn drop(&mut self) {
        unsafe {
            let op = (*self.ctx).opaque as *mut Opaque;
            ff::avcodec_free_context(&mut self.ctx);
            drop(Box::from_raw(op));
            ff::av_packet_free(&mut self.pkt);
            ff::av_frame_free(&mut self.frame);
        }
    }
}

impl Drop for FfDecoder {
    fn drop(&mut self) {
        let teardown = Teardown {
            ctx: std::mem::replace(&mut self.ctx, ptr::null_mut()),
            pkt: std::mem::replace(&mut self.pkt, ptr::null_mut()),
            frame: std::mem::replace(&mut self.frame, ptr::null_mut()),
            #[cfg(target_os = "linux")]
            _download: std::mem::take(&mut self.download),
        };
        // Destroying an NVDEC decoder blocks for about 200 ms (T4, driver
        // 580), so a closing session would stall its caller: a hardware
        // decoder is freed on a thread of its own instead.
        #[cfg(target_os = "linux")]
        if self.hw_device.is_some() {
            use std::sync::atomic::AtomicUsize;
            use std::sync::mpsc::{Sender, channel};
            use std::sync::{Mutex, OnceLock};
            static REAPER: OnceLock<Option<Mutex<Sender<Teardown>>>> = OnceLock::new();
            static PENDING: AtomicUsize = AtomicUsize::new(0);
            // At exit, before the CUDA driver's own handler (registered
            // earlier, so run later) tears its contexts down.
            extern "C" fn drain() {
                let until = Instant::now() + std::time::Duration::from_secs(2);
                while PENDING.load(Ordering::Acquire) > 0 && Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            let reaper = REAPER.get_or_init(|| {
                let (tx, rx) = channel::<Teardown>();
                std::thread::Builder::new()
                    .name("pm-hwdec-close".into())
                    .spawn(move || {
                        for t in rx {
                            drop(t);
                            PENDING.fetch_sub(1, Ordering::Release);
                        }
                    })
                    .ok()
                    .map(|_| {
                        unsafe { libc::atexit(drain) };
                        Mutex::new(tx)
                    })
            });
            let Some(reaper) = reaper else {
                return drop(teardown);
            };
            PENDING.fetch_add(1, Ordering::AcqRel);
            if let Err(back) = reaper.lock().unwrap().send(teardown) {
                PENDING.fetch_sub(1, Ordering::AcqRel);
                drop(back.0);
            }
            return;
        }
        drop(teardown);
    }
}

/// Converts any FFmpeg pixel format the importer cannot sample (packed,
/// semi-planar, paletted, big-endian, gray) into planar Y′CbCr(A) or
/// G, B, R(A) at the format's own depth, with one copy.
unsafe fn convert_to_planar(
    pool: &FramePool,
    f: *const ff::AVFrame,
    range: Range,
    label: String,
) -> Result<DecodedFrame> {
    unsafe { convert_to_planar_with(pool, f, range, label, true) }
}

/// Splits a row of `width` P010 sample groups (one word each per output)
/// into the LSB-aligned 16-bit rows `out`.
unsafe fn split_p010(src: *const u8, out: &mut [*mut u8], width: usize) {
    unsafe {
        let n = out.len();
        let aligned = src as usize % 2 == 0 && out.iter().all(|p| *p as usize % 2 == 0);
        if aligned {
            let src = std::slice::from_raw_parts(src as *const u16, width * n);
            if let [y] = out {
                let y = std::slice::from_raw_parts_mut(*y as *mut u16, width);
                for (o, &v) in y.iter_mut().zip(src) {
                    *o = u16::from_le(v) >> 6;
                }
            } else if let [cb, cr] = out {
                let cb = std::slice::from_raw_parts_mut(*cb as *mut u16, width);
                let cr = std::slice::from_raw_parts_mut(*cr as *mut u16, width);
                for ((b, r), pair) in cb.iter_mut().zip(cr.iter_mut()).zip(src.chunks_exact(2)) {
                    *b = u16::from_le(pair[0]) >> 6;
                    *r = u16::from_le(pair[1]) >> 6;
                }
            }
            return;
        }
        let src = src as *const u16;
        for x in 0..width {
            for (c, o) in out.iter().enumerate() {
                let v = src.add(x * n + c).read_unaligned();
                (*o as *mut u16)
                    .add(x)
                    .write_unaligned(u16::from_le(v) >> 6);
            }
        }
    }
}

/// `direct` lets NV12 and P010 rows, which hardware decoders return for
/// every frame, be split without the per-sample reader. The result is the
/// same either way.
unsafe fn convert_to_planar_with(
    pool: &FramePool,
    f: *const ff::AVFrame,
    range: Range,
    label: String,
    direct: bool,
) -> Result<DecodedFrame> {
    unsafe {
        let fmt = (*f).format;
        let d = ff::av_pix_fmt_desc_get(fmt);
        if d.is_null() {
            return Err(MediaError::unsupported(format!("pixel format {fmt}")));
        }
        let d = &*d;
        let flags = d.flags as u32;
        if flags
            & (ff::AV_PIX_FMT_FLAG_HWACCEL
                | ff::AV_PIX_FMT_FLAG_BITSTREAM
                | ff::AV_PIX_FMT_FLAG_FLOAT)
            != 0
        {
            return Err(MediaError::unsupported(format!("pixel format {label}")));
        }
        let (w, h) = ((*f).width as usize, (*f).height as usize);
        let pal = flags & ff::AV_PIX_FMT_FLAG_PAL != 0;
        let rgb = pal || flags & ff::AV_PIX_FMT_FLAG_RGB != 0;
        let gray = !rgb && d.nb_components <= 2;
        let alpha = flags & ff::AV_PIX_FMT_FLAG_ALPHA != 0;
        let depth = if pal {
            8
        } else {
            (0..d.nb_components as usize)
                .map(|c| d.comp[c].depth)
                .max()
                .unwrap_or(8) as u8
        };
        let (lw, lh) = if rgb || gray {
            (0, 0)
        } else {
            (d.log2_chroma_w, d.log2_chroma_h)
        };
        let bps = if depth > 8 { 2 } else { 1 };
        let n = 3 + alpha as usize;
        let mut layout = PlanarLayout {
            rgb,
            depth,
            alpha,
            log2_chroma_w: lw,
            log2_chroma_h: lh,
            planes: (0..n)
                .map(|i| {
                    let (pw, ph) = if !rgb && (i == 1 || i == 2) {
                        (lw, lh)
                    } else {
                        (0, 0)
                    };
                    PlanePlacement {
                        offset: 0,
                        stride: 0,
                        width: ceil_rshift(w, pw),
                        height: ceil_rshift(h, ph),
                        bytes_per_sample: bps,
                        log2_w: pw,
                        log2_h: ph,
                    }
                })
                .collect(),
            total: 0,
        };
        layout.pad_to(w, h, &[0; 8]);
        let slot = pool.acquire(layout.total)?;
        let mut line = vec![0u16; w + 1];
        let put = |plane: &PlanePlacement, y: usize, vals: &[u16]| {
            let row = slot.ptr().add(plane.offset + y * plane.stride);
            for (x, &v) in vals.iter().take(plane.width).enumerate() {
                if bps == 2 {
                    *(row as *mut u16).add(x) = v;
                } else {
                    *row.add(x) = v as u8;
                }
            }
        };
        // Planar output order: Y′ Cb Cr A, or G B R A (gbrp order).
        // Component indices in the descriptor: YUV(A) = 0,1,2,(3); RGB(A) = R,G,B,(A).
        let src_comp = |out_plane: usize| -> usize {
            if rgb {
                [1, 2, 0, 3][out_plane]
            } else {
                out_plane
            }
        };
        let neutral = if depth > 8 { 1u16 << (depth - 1) } else { 128 };
        let semi = direct && (fmt == ff::AV_PIX_FMT_NV12 || fmt == ff::AV_PIX_FMT_P010LE);
        for (op, plane) in layout.planes.iter().enumerate() {
            for y in 0..plane.height {
                if semi {
                    // Plane 0 is luma; plane 1 interleaves Cb and Cr, both
                    // split from it in one pass while writing plane 1.
                    if op == 2 {
                        continue;
                    }
                    let src = (*f).data[op].offset(y as isize * (*f).linesize[op] as isize);
                    let dst = slot.ptr().add(plane.offset + y * plane.stride);
                    if op == 0 {
                        if bps == 1 {
                            ptr::copy_nonoverlapping(src, dst, plane.width);
                        } else {
                            // P010 keeps its 10 bits at the top of each word.
                            split_p010(src, &mut [dst], plane.width);
                        }
                        continue;
                    }
                    let cr = &layout.planes[2];
                    let dst_cr = slot.ptr().add(cr.offset + y * cr.stride);
                    if bps == 1 {
                        let src = std::slice::from_raw_parts(src, plane.width * 2);
                        let cb = std::slice::from_raw_parts_mut(dst, plane.width);
                        let crs = std::slice::from_raw_parts_mut(dst_cr, plane.width);
                        for ((b, r), pair) in
                            cb.iter_mut().zip(crs.iter_mut()).zip(src.chunks_exact(2))
                        {
                            *b = pair[0];
                            *r = pair[1];
                        }
                    } else {
                        split_p010(src, &mut [dst, dst_cr], plane.width);
                    }
                    continue;
                }
                if pal {
                    // Palette entries are native-endian 0xAARRGGBB.
                    let palette = (*f).data[1] as *const u32;
                    let idx = (*f).data[0].offset(y as isize * (*f).linesize[0] as isize);
                    for (x, slot) in line.iter_mut().enumerate().take(w) {
                        let argb = *palette.add(*idx.add(x) as usize);
                        *slot = match op {
                            0 => (argb >> 8) & 0xFF,
                            1 => argb & 0xFF,
                            2 => (argb >> 16) & 0xFF,
                            _ => argb >> 24,
                        } as u16;
                    }
                } else if gray && (op == 1 || op == 2) {
                    line[..w].fill(neutral);
                } else {
                    let c = if gray && op == 3 { 1 } else { src_comp(op) };
                    let mut data: [*const u8; 4] =
                        [(*f).data[0], (*f).data[1], (*f).data[2], (*f).data[3]];
                    let linesize: [c_int; 4] = [
                        (*f).linesize[0],
                        (*f).linesize[1],
                        (*f).linesize[2],
                        (*f).linesize[3],
                    ];
                    ff::av_read_image_line2(
                        line.as_mut_ptr() as *mut c_void,
                        data.as_mut_ptr(),
                        linesize.as_ptr(),
                        d,
                        0,
                        y as c_int,
                        c as c_int,
                        plane.width as c_int,
                        0,
                        2,
                    );
                    // Components shallower than the output depth are scaled up.
                    let cd = d.comp[c].depth as u8;
                    if cd < depth {
                        for v in &mut line[..plane.width] {
                            *v <<= depth - cd;
                        }
                    }
                }
                put(plane, y, &line[..plane.width]);
            }
        }
        let planes = layout
            .planes
            .iter()
            .map(|pl| PoolPlane {
                slot: slot.clone(),
                offset: pl.offset,
                stride: pl.stride,
                decoder_ptr: slot.ptr() as usize + pl.offset,
            })
            .collect();
        Ok(DecodedFrame {
            pts: 0,
            format: Arc::new(layout.pixel_format(w, h, range, format!("{label} (converted)"))),
            pixels: Pixels::Pool(Arc::new(PoolFrame {
                planes,
                owner: None,
                copied: true,
            })),
            color: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The direct NV12/P010 split writes what the per-sample reader writes.
    #[test]
    fn direct_semi_planar_conversion_matches_the_per_sample_one() {
        let pool = FramePool::new(64 << 20);
        for fmt in [ff::AV_PIX_FMT_NV12, ff::AV_PIX_FMT_P010LE] {
            for (w, h) in [(64, 36), (37, 21), (2, 2), (1, 1)] {
                unsafe {
                    let mut f = ff::av_frame_alloc();
                    (*f).format = fmt;
                    (*f).width = w;
                    (*f).height = h;
                    assert!(ff::av_frame_get_buffer(f, 0) >= 0);
                    let mut seed = 0x9e37_79b9u32 ^ (w * 131 + h) as u32;
                    for (p, rows) in [(0, h), (1, (h + 1) / 2)] {
                        let len = ((*f).linesize[p] * rows) as usize;
                        for i in 0..len {
                            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                            *(*f).data[p].add(i) = (seed >> 24) as u8;
                        }
                    }
                    let run = |direct| {
                        convert_to_planar_with(&pool, f, Range::Limited, "x".into(), direct)
                            .unwrap()
                    };
                    let (fast, slow) = (run(true), run(false));
                    assert_eq!(fast.format, slow.format, "{fmt} {w}x{h}");
                    assert_eq!(
                        fast.md5_hex().unwrap(),
                        slow.md5_hex().unwrap(),
                        "{fmt} {w}x{h}"
                    );
                    ff::av_frame_free(&mut f);
                }
            }
        }
    }
}
