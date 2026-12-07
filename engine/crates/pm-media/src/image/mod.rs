//! Still and animated image readers (section 13 "Images"): libjpeg-turbo for
//! JPEG (8 and 12-bit, lossless 2 to 16, arithmetic); the `image` crate for
//! PNG (1 to 16-bit), TIFF, BMP, ICO, GIF, and WebP; dav1d for AVIF;
//! ImageIO for HEIF/HEIC, CMYK with a profile, the TIFF models the `image`
//! crate does not read, animation frames, and anything else macOS reads;
//! OpenEXR's C library for EXR; FFmpeg for DPX; resvg for SVG.
//!
//! Pixels are returned as they are stored, at the file's depth: an RGBA
//! plane in pool memory (8 or 16-bit integer, half or float), or AVIF's
//! Y′CbCr planes. Color facts are returned as the file states them
//! ([`ImageColor`]); only models with no RGB reading (CMYK, Lab, indexed
//! TIFF) are converted, by ColorSync through their profile. Orientation is
//! applied as Chromium shows it (WebP EXIF ignored; AVIF by the consumer).

pub mod animation;
pub mod avif;
pub mod exr;
pub mod icc;
#[cfg(target_os = "macos")]
pub mod imageio;
#[cfg(not(target_os = "macos"))]
pub mod imageio {
    use super::{
        Animation, ImageBackend, ImageFormat, Rgba, StillImage, ffmpeg_still,
        pool_rgba, raster, rgba_unit,
    };
    use crate::error::{MediaError, Result};
    use crate::pool::FramePool;
    use pm_protocol::color::{AlphaMode, Transfer};
    use std::path::Path;

    /// The oriented size and bytes per sample of the RGBA frame the image
    /// crate's reader ([`raster::read`]) gives, read from the header.
    fn header(path: &Path) -> Result<((u32, u32), usize)> {
        use image::ImageDecoder;
        let err = |e: image::ImageError| {
            MediaError::Image(format!("cannot read the header of {}: {e}", path.display()))
        };
        let reader = image::ImageReader::open(path)?.with_guessed_format()?;
        let webp = reader.format() == Some(image::ImageFormat::WebP);
        let mut decoder = reader.into_decoder().map_err(err)?;
        let (w, h) = decoder.dimensions();
        let turned = !webp
            && decoder.orientation().is_ok_and(|o| {
                matches!(
                    o,
                    image::metadata::Orientation::Rotate90
                        | image::metadata::Orientation::Rotate270
                        | image::metadata::Orientation::Rotate90FlipH
                        | image::metadata::Orientation::Rotate270FlipH
                )
            });
        let color = decoder.color_type();
        let sample = usize::from(color.bytes_per_pixel() / color.channel_count().max(1));
        Ok((if turned { (h, w) } else { (w, h) }, sample))
    }

    pub fn pixel_size(path: &Path) -> Result<(u32, u32)> {
        header(path).map(|(size, _)| size)
    }

    pub fn decoded_bytes_estimate(path: &Path) -> Result<usize> {
        let ((w, h), sample) = header(path)?;
        Ok((w as usize)
            .saturating_mul(h as usize)
            .saturating_mul(4 * sample))
    }

    pub fn preview_bytes_estimate(path: &Path, edge: u32) -> Result<usize> {
        let whole = decoded_bytes_estimate(path)?;
        let (w, h) = pixel_size(path)?;
        let ratio = (f64::from(edge) / f64::from(w.max(h).max(1))).min(1.0);
        Ok(((whole as f64) * ratio * ratio).ceil() as usize)
    }

    pub fn has_gain_map(_path: &Path) -> Result<bool> {
        Ok(false)
    }

    /// Composited frames of an animated GIF, APNG or WebP (the image
    /// crate's decoders); None for stills and other formats.
    fn frames(path: &Path) -> Result<Option<image::Frames<'static>>> {
        use image::AnimationDecoder;
        use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
        let err = |e: image::ImageError| MediaError::Image(format!("{}: {e}", path.display()));
        let file = || -> Result<std::io::BufReader<std::fs::File>> {
            Ok(std::io::BufReader::new(std::fs::File::open(path)?))
        };
        let format = image::ImageReader::open(path)?
            .with_guessed_format()?
            .format();
        Ok(match format {
            Some(image::ImageFormat::Gif) => {
                Some(GifDecoder::new(file()?).map_err(err)?.into_frames())
            }
            Some(image::ImageFormat::Png) => {
                let d = PngDecoder::new(file()?).map_err(err)?;
                if d.is_apng().map_err(err)? {
                    Some(d.apng().map_err(err)?.into_frames())
                } else {
                    None
                }
            }
            Some(image::ImageFormat::WebP) => {
                let d = WebPDecoder::new(file()?).map_err(err)?;
                d.has_animation().then(|| d.into_frames())
            }
            _ => None,
        })
    }

    pub fn animation(path: &Path) -> Result<Option<Animation>> {
        let Some(frames) = frames(path)? else {
            return Ok(None);
        };
        let mut delays = Vec::new();
        for frame in frames {
            let frame = frame.map_err(|e| MediaError::Image(format!("{}: {e}", path.display())))?;
            let (n, d) = frame.delay().numer_denom_ms();
            delays.push(f64::from(n) / f64::from(d.max(1)) / 1000.0);
        }
        Ok((delays.len() > 1).then_some(Animation {
            frames: delays.len(),
            delays,
            loop_count: None,
        }))
    }

    /// Frame `index` of an animation, as ImageIO gives it: 8-bit straight
    /// RGBA, fully composited.
    fn animation_frame(
        path: &Path,
        mut frames: image::Frames<'static>,
        index: usize,
        pool: &FramePool,
        format: ImageFormat,
    ) -> Result<StillImage> {
        let frame = frames
            .nth(index)
            .ok_or_else(|| MediaError::Image(format!("{} has no frame {index}", path.display())))?
            .map_err(|e| MediaError::Image(format!("{}: {e}", path.display())))?;
        let buffer = frame.into_buffer();
        let (w, h) = (buffer.width() as usize, buffer.height() as usize);
        let label = format!("{format:?} frame {index}").to_lowercase();
        let frame = pool_rgba(pool, w, h, Rgba::U8(buffer.as_raw()), false, 8, label)?;
        Ok(StillImage {
            frame,
            format,
            backend: ImageBackend::ImageCrate,
            bit_depth: 8,
            float: false,
            color: super::ImageColor::plain(Transfer::DisplayE, AlphaMode::Straight),
            orientation: 1,
            oriented: true,
        })
    }

    pub fn read_still(
        path: &Path,
        pool: &FramePool,
        format: ImageFormat,
        _hdr: bool,
    ) -> Result<StillImage> {
        read_frame(path, 0, pool, format)
    }

    pub fn read_frame(
        path: &Path,
        index: usize,
        pool: &FramePool,
        format: ImageFormat,
    ) -> Result<StillImage> {
        if let Some(frames) = frames(path)? {
            return animation_frame(path, frames, index, pool, format);
        }
        if index > 0 {
            return Err(MediaError::Image(format!(
                "animated frame {index} requires macOS ImageIO for {}",
                path.display()
            )));
        }
        match format {
            ImageFormat::Psd => return psd(path, pool),
            ImageFormat::Heif => {
                return Err(MediaError::Unsupported(format!(
                    "HEIF/HEIC stills are read by macOS ImageIO; {} cannot be read on this platform",
                    path.display()
                )));
            }
            _ => {}
        }
        raster::read(path, pool, format).or_else(|_| ffmpeg_still(path, pool))
    }

    /// A Photoshop document's flattened composite (RGB or gray, 8 or 16
    /// bits, raw or PackBits), with its alpha when it has a fourth channel.
    fn psd(path: &Path, pool: &FramePool) -> Result<StillImage> {
        let bytes = std::fs::read(path)?;
        let bad = |why: &str| MediaError::Image(format!("{}: {why}", path.display()));
        let be16 = |at: usize| -> Result<usize> {
            bytes
                .get(at..at + 2)
                .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
                .ok_or_else(|| bad("truncated Photoshop document"))
        };
        let be32 = |at: usize| -> Result<usize> {
            bytes
                .get(at..at + 4)
                .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
                .ok_or_else(|| bad("truncated Photoshop document"))
        };
        if bytes.get(..4) != Some(b"8BPS") || be16(4)? != 1 {
            return Err(bad("not a Photoshop document"));
        }
        let (channels, h, w, depth, mode) = (be16(12)?, be32(14)?, be32(18)?, be16(22)?, be16(24)?);
        let gray = match mode {
            1 => true,
            3 => false,
            _ => {
                return Err(bad(
                    "only RGB and grayscale Photoshop documents are read here",
                ));
            }
        };
        if !matches!(depth, 8 | 16) || w == 0 || h == 0 {
            return Err(bad("unsupported Photoshop sample depth or size"));
        }
        let color = if gray { 1 } else { 3 };
        let alpha = channels > color;
        let planes = color + usize::from(alpha);
        let mut at: usize = 26;
        for _ in 0..3 {
            at = at
                .checked_add(4 + be32(at)?)
                .ok_or_else(|| bad("corrupt Photoshop sections"))?;
        }
        let row = w * depth / 8;
        let compression = be16(at)?;
        at += 2;
        let mut data = Vec::with_capacity(planes * h * row);
        match compression {
            0 => data.extend_from_slice(
                bytes
                    .get(at..at + planes * h * row)
                    .ok_or_else(|| bad("truncated Photoshop image data"))?,
            ),
            1 => {
                let mut src = at + channels * h * 2;
                for line in 0..planes * h {
                    let end = src + be16(at + line * 2)?;
                    let packed = bytes
                        .get(src..end)
                        .ok_or_else(|| bad("truncated PackBits row"))?;
                    let start = data.len();
                    let mut i = 0;
                    while i < packed.len() && data.len() - start < row {
                        let n = packed[i] as i8;
                        i += 1;
                        if n >= 0 {
                            let lit = packed
                                .get(i..i + n as usize + 1)
                                .ok_or_else(|| bad("corrupt PackBits row"))?;
                            data.extend_from_slice(lit);
                            i += lit.len();
                        } else if n != -128 {
                            let v = *packed.get(i).ok_or_else(|| bad("corrupt PackBits row"))?;
                            data.extend(std::iter::repeat_n(v, (1 - n as isize) as usize));
                            i += 1;
                        }
                    }
                    if data.len() - start != row {
                        return Err(bad("corrupt PackBits row"));
                    }
                    src = end;
                }
            }
            _ => return Err(bad("unsupported Photoshop compression")),
        }
        let plane = h * row;
        let sample = |c: usize, i: usize| -> u16 {
            if depth == 16 {
                u16::from_be_bytes([data[c * plane + i * 2], data[c * plane + i * 2 + 1]])
            } else {
                u16::from(data[c * plane + i])
            }
        };
        let max = if depth == 16 { u16::MAX } else { 255 };
        let px: Vec<u16> = (0..w * h)
            .flat_map(|i| {
                let rgb = if gray { [0, 0, 0] } else { [0, 1, 2] };
                let a = if alpha { sample(color, i) } else { max };
                [sample(rgb[0], i), sample(rgb[1], i), sample(rgb[2], i), a]
            })
            .collect();
        let label = format!("psd {depth}-bit");
        let frame = if depth == 16 {
            pool_rgba(pool, w, h, Rgba::U16(&px), false, 16, label)?
        } else {
            let px: Vec<u8> = px.iter().map(|&v| v as u8).collect();
            pool_rgba(pool, w, h, Rgba::U8(&px), false, 8, label)?
        };
        Ok(StillImage {
            frame,
            format: ImageFormat::Psd,
            backend: ImageBackend::ImageCrate,
            bit_depth: depth as u8,
            float: false,
            color: super::ImageColor::plain(
                Transfer::DisplayE,
                if alpha {
                    AlphaMode::Straight
                } else {
                    AlphaMode::Opaque
                },
            ),
            orientation: 1,
            oriented: true,
        })
    }

    pub fn read_preview(path: &Path, pool: &FramePool, max_edge: u32) -> Result<StillImage> {
        preview_of(&super::read(path, pool)?, pool, max_edge)
    }

    /// A packed RGBA still scaled down (box filter) so its longest edge is
    /// at most `max_edge`, at the depth it was decoded at; the stand-in for
    /// ImageIO's thumbnails. Planar stills are refused.
    pub fn preview_of(still: &StillImage, pool: &FramePool, max_edge: u32) -> Result<StillImage> {
        use crate::frame::{Layout, PlaneFormat};
        let format = &still.frame.format;
        if format.layout != Layout::Rgba || !still.oriented {
            return Err(MediaError::Image("preview of a planar still".into()));
        }
        let (w, h) = (format.width, format.height);
        let edge = (max_edge.max(1) as usize).min(w.max(h).max(1));
        let (pw, ph) = if w >= h {
            (edge, (h * edge).div_ceil(w.max(1)).max(1))
        } else {
            ((w * edge).div_ceil(h.max(1)).max(1), edge)
        };
        let unit = rgba_unit(&still.frame)?;
        let straight = !format.rgba_premultiplied
            && !matches!(
                still.color.alpha,
                AlphaMode::Opaque | AlphaMode::Premultiplied
            );
        let mut out = vec![0f32; pw * ph * 4];
        for py in 0..ph {
            let (y0, y1) = (py * h / ph, ((py + 1) * h / ph).max(py * h / ph + 1));
            for px in 0..pw {
                let (x0, x1) = (px * w / pw, ((px + 1) * w / pw).max(px * w / pw + 1));
                let mut sum = [0f64; 4];
                for y in y0..y1.min(h) {
                    for x in x0..x1.min(w) {
                        let p = &unit[(y * w + x) * 4..][..4];
                        let a = f64::from(p[3]);
                        let k = if straight { a } else { 1.0 };
                        for c in 0..3 {
                            sum[c] += f64::from(p[c]) * k;
                        }
                        sum[3] += a;
                    }
                }
                let n = ((y1.min(h) - y0) * (x1.min(w) - x0)).max(1) as f64;
                let o = &mut out[(py * pw + px) * 4..][..4];
                let d = if straight { sum[3] } else { n };
                for c in 0..3 {
                    o[c] = if d > 0.0 { (sum[c] / d) as f32 } else { 0.0 };
                }
                o[3] = (sum[3] / n) as f32;
            }
        }
        let premultiplied = format.rgba_premultiplied;
        let label = "preview".to_string();
        let frame = match format.planes[0].format {
            PlaneFormat::Rgba8 => {
                let v: Vec<u8> = out
                    .iter()
                    .map(|&c| (c.clamp(0.0, 1.0) * 255.0).round() as u8)
                    .collect();
                pool_rgba(pool, pw, ph, Rgba::U8(&v), premultiplied, 8, label)?
            }
            PlaneFormat::Rgba16 => {
                let bits = format.bits.clamp(1, 16);
                let max = ((1u32 << bits) - 1) as f32;
                let v: Vec<u16> = out
                    .iter()
                    .map(|&c| (c.clamp(0.0, 1.0) * max).round() as u16)
                    .collect();
                pool_rgba(pool, pw, ph, Rgba::U16(&v), premultiplied, bits, label)?
            }
            PlaneFormat::Rgba16Float => {
                let v: Vec<u16> = out
                    .iter()
                    .map(|&c| half::f16::from_f32(c).to_bits())
                    .collect();
                pool_rgba(pool, pw, ph, Rgba::F16(&v), premultiplied, 16, label)?
            }
            _ => pool_rgba(pool, pw, ph, Rgba::F32(&out), premultiplied, 32, label)?,
        };
        Ok(StillImage {
            frame,
            ..still.clone()
        })
    }

    pub fn convert_to_linear_srgb(
        still: &StillImage,
        pool: &FramePool,
        alpha: AlphaMode,
    ) -> Result<StillImage> {
        let unit = rgba_unit(&still.frame)?;
        let (w, h) = (still.frame.format.width, still.frame.format.height);
        let to_lin = |c: f32| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let mut out = Vec::with_capacity(unit.len());
        for px in unit.chunks_exact(4) {
            let a = if matches!(alpha, AlphaMode::Opaque) {
                1.0
            } else {
                px[3]
            };
            let (r, g, b) = if matches!(alpha, AlphaMode::Premultiplied) && a > 1e-6 {
                (px[0] / a, px[1] / a, px[2] / a)
            } else {
                (px[0], px[1], px[2])
            };
            let (lr, lg, lb) = match still.color.transfer {
                Transfer::Linear => (r, g, b),
                _ => (to_lin(r), to_lin(g), to_lin(b)),
            };
            out.extend_from_slice(&[lr * a, lg * a, lb * a, a]);
        }
        let frame = pool_rgba(pool, w, h, Rgba::F32(&out), true, 32, "linear_srgb".into())?;
        let mut color = still.color.clone();
        color.transfer = Transfer::Linear;
        color.alpha = AlphaMode::Premultiplied;
        color.icc = None;
        color.icc_bytes = None;
        color.icc_class = Some(super::icc::IccClass::ConvertedToSrgb);
        Ok(StillImage {
            frame,
            format: still.format,
            backend: ImageBackend::ImageCrate,
            bit_depth: 32,
            float: true,
            color,
            orientation: 1,
            oriented: true,
        })
    }
}
pub mod jpeg;
pub mod png_color;
pub mod raster;
pub mod sequence;
pub mod svg;
mod svg_broken;

use crate::error::{MediaError, Result};
use crate::frame::{
    DecodedFrame, Layout, PixelFormat, Pixels, PlaneDesc, PlaneFormat, PoolFrame, PoolPlane,
};
use crate::pool::{FramePool, ROW_ALIGN};
use icc::IccClass;
use pm_protocol::color::{AlphaMode, Range, SampleAlignment, Transfer};
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageBackend {
    LibjpegTurbo,
    ImageCrate,
    ImageIo,
    OpenExr,
    Ffmpeg,
    Resvg,
    Dav1d,
}

/// Formats recognized from the first bytes of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageFormat {
    Png,
    Jpeg,
    Tiff,
    Bmp,
    Ico,
    Gif,
    WebP,
    Exr,
    Dpx,
    /// Truevision TGA, read by ImageIO.
    Tga,
    /// A Photoshop document's flattened image (PSD, PSB), read by ImageIO.
    Psd,
    Heif,
    Avif,
    Svg,
    Other,
}

pub fn sniff(head: &[u8]) -> ImageFormat {
    let at = |o: usize, m: &[u8]| head.get(o..o + m.len()) == Some(m);
    if at(0, b"\x89PNG\r\n\x1a\n") {
        ImageFormat::Png
    } else if at(0, &[0xFF, 0xD8, 0xFF]) {
        ImageFormat::Jpeg
    } else if at(0, b"II*\0") || at(0, b"MM\0*") || at(0, b"II+\0") || at(0, b"MM\0+") {
        ImageFormat::Tiff
    } else if at(0, b"BM") {
        ImageFormat::Bmp
    } else if at(0, &[0, 0, 1, 0]) {
        ImageFormat::Ico
    } else if at(0, b"GIF87a") || at(0, b"GIF89a") {
        ImageFormat::Gif
    } else if at(0, b"RIFF") && at(8, b"WEBP") {
        ImageFormat::WebP
    } else if at(0, &[0x76, 0x2F, 0x31, 0x01]) {
        ImageFormat::Exr
    } else if at(0, b"SDPX") || at(0, b"XPDS") {
        ImageFormat::Dpx
    } else if at(0, b"8BPS\0\x01") || at(0, b"8BPS\0\x02") {
        ImageFormat::Psd
    } else if at(4, b"ftyp") {
        // Only image brands: MOV and MP4 movies carry `ftyp` too.
        let size = head
            .get(..4)
            .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
        let brand = head.get(8..12).unwrap_or(&[]);
        let compat: Vec<&[u8]> = head
            .get(16..size.clamp(16, head.len()))
            .unwrap_or(&[])
            .chunks_exact(4)
            .collect();
        let any = |set: &[&[u8; 4]]| {
            set.iter()
                .any(|b| brand == &b[..] || compat.iter().any(|c| *c == &b[..]))
        };
        if any(&[b"avif", b"avis"]) {
            ImageFormat::Avif
        } else if any(&[
            b"mif1", b"msf1", b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis",
        ]) {
            ImageFormat::Heif
        } else {
            ImageFormat::Other
        }
    } else if svg::sniff(head) {
        ImageFormat::Svg
    } else if tga(head) {
        ImageFormat::Tga
    } else {
        ImageFormat::Other
    }
}

/// A Truevision TGA header. The format has no signature (the TGA 2.0
/// footer is at the end of the file), so all 18 header bytes must describe
/// an image: a color map exactly when the type is paletted, a depth its
/// type takes, attribute bits a depth can carry, a size, and the reserved
/// interleave bits clear. Other media's first bytes fail it.
fn tga(head: &[u8]) -> bool {
    let Some(h) = head.get(..18) else {
        return false;
    };
    let le = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
    let no_map = h[1] == 0 && h[3..8] == [0; 5];
    let image = match h[2] {
        1 | 9 => h[1] == 1 && le(5) > 0 && matches!(h[7], 15 | 16 | 24 | 32) && h[16] == 8,
        2 | 10 => no_map && matches!(h[16], 15 | 16 | 24 | 32),
        3 | 11 => no_map && matches!(h[16], 8 | 16),
        _ => false,
    };
    let attribute = h[17] & 0x0f;
    let attributes = attribute == 0 || matches!(h[16], 16 | 32) && attribute <= 8;
    image && attributes && h[17] & 0xc0 == 0 && le(12) > 0 && le(14) > 0
}

/// How a still's values relate to light and to its alpha: the file's own
/// color facts, as stored. Which of them applies is decided by the reader
/// (PNG's chunk precedence, AVIF's `colr` boxes); the renderer turns them
/// into a conversion.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageColor {
    #[serde(skip)]
    pub icc: Option<Vec<u8>>,
    pub icc_bytes: Option<usize>,
    /// The embedded profile's class; None without a profile (read as sRGB).
    pub icc_class: Option<IccClass>,
    pub transfer: Transfer,
    pub alpha: AlphaMode,
    /// Chromaticities (red, green, blue, white x/y): OpenEXR
    /// `chromaticities`, PNG `cHRM`. Absent means the primaries come from
    /// `cicp`, the profile, or Rec.709.
    pub chromaticities: Option<[f32; 8]>,
    /// H.273 colour primaries, transfer characteristics, matrix
    /// coefficients and full-range flag: PNG `cICP`, AVIF `colr nclx` (or
    /// the AV1 sequence header). An ICC profile overrides its primaries and
    /// transfer (AVIF); a PNG `cICP` overrides everything else.
    pub cicp: Option<[u8; 4]>,
    /// PNG `gAMA` when it is the transfer (no `cICP`, `iCCP` or `sRGB`):
    /// the file gamma `g`, stored samples being linear light to the power
    /// `g`.
    pub gamma: Option<f32>,
    /// Maximum luminance of the mastering display in cd/m² (PNG `mDCV`),
    /// the content peak of a PQ still's tone map.
    pub mastering_peak: Option<f64>,
    /// H.273 `chroma_sample_loc_type` of Y′CbCr samples (AVIF), when known.
    pub chroma_location: Option<u8>,
    /// The file carries a gain map (ISO 21496-1 or Apple's), whichever
    /// rendition was read ([`Rendition`]).
    pub gain_map: bool,
}

impl ImageColor {
    /// No profile or color description: read as sRGB.
    pub fn plain(transfer: Transfer, alpha: AlphaMode) -> ImageColor {
        ImageColor {
            icc: None,
            icc_bytes: None,
            icc_class: None,
            transfer,
            alpha,
            chromaticities: None,
            cicp: None,
            gamma: None,
            mastering_peak: None,
            chroma_location: None,
            gain_map: false,
        }
    }

    /// With an embedded ICC profile, classified.
    pub fn with_icc(mut self, icc: Option<Vec<u8>>) -> ImageColor {
        self.icc_class = icc.as_deref().map(icc::classify);
        self.icc_bytes = icc.as_ref().map(Vec::len);
        self.icc = icc;
        self
    }
}

/// A decoded still (or one animation frame).
#[derive(Clone, Debug)]
pub struct StillImage {
    /// The samples in pool memory: one RGBA plane (`Layout::Rgba`), or
    /// Y′CbCr planes with an optional alpha plane (`Layout::Planar`: AVIF).
    pub frame: DecodedFrame,
    pub format: ImageFormat,
    pub backend: ImageBackend,
    /// Bits per stored component (8, 16, 32 for float; 16 for half).
    pub bit_depth: u8,
    pub float: bool,
    pub color: ImageColor,
    /// EXIF orientation (1 to 8) the image is shown with.
    pub orientation: u8,
    /// Whether `frame` already shows `orientation` (packed RGBA readers
    /// permute their pixels). Planar AVIF samples are stored unoriented; the
    /// consumer applies `orientation` after conversion.
    pub oriented: bool,
}

/// Animation facts.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Animation {
    pub frames: usize,
    /// Each frame's delay in seconds.
    pub delays: Vec<f64>,
    pub loop_count: Option<u32>,
}

/// Which picture of a still with a gain map is read (Interpret Footage's
/// `gainMap`: `"hdr"`, `"sdrBase"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Rendition {
    /// The HDR picture: the base with its gain map applied at the headroom
    /// the map describes (BT.709 PQ, SDR white at 203 cd/m²).
    #[default]
    Hdr,
    /// The SDR base image only, as its own decoder reads it.
    SdrBase,
}

/// The pixel size an image is drawn at (after its orientation), read from
/// its header without decoding it.
pub fn pixel_size(path: &Path) -> Result<(u32, u32)> {
    imageio::pixel_size(path)
}

/// The samples of a packed RGBA frame as 0..1 RGBA (integers over their
/// maximum code; floats as stored).
pub fn rgba_unit(f: &crate::frame::DecodedFrame) -> Result<Vec<f32>> {
    use crate::frame::PlaneFormat;
    let (w, h) = (f.format.width, f.format.height);
    let format = f.format.planes[0].format;
    let max = ((1u32 << f.format.bits.clamp(1, 16)) - 1) as f32;
    f.with_planes(|pl| {
        let p = &pl[0];
        let mut out = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            // SAFETY: the plane holds `height` rows of `stride` bytes.
            let row = |n: usize| unsafe { std::slice::from_raw_parts(p.ptr.add(y * p.stride), n) };
            match format {
                PlaneFormat::Rgba8 => out.extend(row(w * 4).iter().map(|&v| f32::from(v) / max)),
                PlaneFormat::Rgba16 => out.extend(
                    row(w * 8)
                        .chunks_exact(2)
                        .map(|c| f32::from(u16::from_le_bytes([c[0], c[1]])) / max),
                ),
                PlaneFormat::Rgba16Float => out.extend(
                    row(w * 8)
                        .chunks_exact(2)
                        .map(|c| half::f16::from_bits(u16::from_le_bytes([c[0], c[1]])).to_f32()),
                ),
                _ => out.extend(
                    row(w * 16)
                        .chunks_exact(4)
                        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])),
                ),
            }
        }
        out
    })
}

/// Decode a viewer-sized image without allocating the native-resolution bitmap.
pub fn read_preview(path: &Path, pool: &FramePool, max_edge: u32) -> Result<StillImage> {
    imageio::read_preview(path, pool, max_edge)
}

/// Reads a still (the first frame of an animation); a still with a gain
/// map as HDR.
pub fn read(path: &Path, pool: &FramePool) -> Result<StillImage> {
    read_with(path, pool, Rendition::Hdr)
}

/// [`read`], choosing the rendition of a still with a gain map. JPEG and
/// AVIF stills are asked of ImageIO only when their headers carry the
/// structure a gain map needs (a JPEG's MPF segment, an AVIF's `tmap`), so
/// others keep their own decoders.
pub fn read_with(path: &Path, pool: &FramePool, rendition: Rendition) -> Result<StillImage> {
    let mut head = [0u8; 4096];
    let n = {
        use std::io::Read;
        std::fs::File::open(path)?.read(&mut head)?
    };
    let format = sniff(&head[..n]);
    let hdr = rendition == Rendition::Hdr;
    let mapped = !matches!(format, ImageFormat::Heif) && gain_map(path, format, &head[..n])?;
    if mapped && hdr {
        return imageio::read_still(path, pool, format, true);
    }
    let mut still = read_native(path, pool, format, hdr)?;
    still.color.gain_map |= mapped;
    Ok(still)
}

/// Whether the still at `path` carries a gain map (Interpret Footage offers
/// its SDR base then).
pub fn has_gain_map(path: &Path) -> Result<bool> {
    let mut head = [0u8; 512];
    let n = {
        use std::io::Read;
        std::fs::File::open(path)?.read(&mut head)?
    };
    gain_map(path, sniff(&head[..n]), &head[..n])
}

/// A JPEG, AVIF or HEIF still with a gain map, asking ImageIO only when the
/// header has the structure one needs.
fn gain_map(path: &Path, format: ImageFormat, head: &[u8]) -> Result<bool> {
    Ok(match format {
        ImageFormat::Jpeg => jpeg_mpf(path)? && imageio::has_gain_map(path)?,
        ImageFormat::Avif => head.windows(4).any(|w| w == b"tmap") && imageio::has_gain_map(path)?,
        ImageFormat::Heif => imageio::has_gain_map(path)?,
        _ => false,
    })
}

/// Whether a JPEG has an MPF segment (APP2 `MPF\0`) before its scan: where
/// gain-map JPEGs (ISO 21496-1, Apple's, Adobe's) keep their second image.
fn jpeg_mpf(path: &Path) -> Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut at = 2u64;
    for _ in 0..64 {
        file.seek(SeekFrom::Start(at))?;
        let mut marker = [0u8; 8];
        if file.read_exact(&mut marker).is_err() || marker[0] != 0xFF {
            return Ok(false);
        }
        let length = u64::from(u16::from_be_bytes([marker[2], marker[3]]));
        match marker[1] {
            0xDA | 0xD9 => return Ok(false),
            0xE2 if &marker[4..8] == b"MPF\0" => return Ok(true),
            _ => at += 2 + length,
        }
    }
    Ok(false)
}

fn read_native(
    path: &Path,
    pool: &FramePool,
    format: ImageFormat,
    hdr: bool,
) -> Result<StillImage> {
    match format {
        ImageFormat::Exr => exr::read(path, pool),
        ImageFormat::Jpeg => jpeg::read(path, pool),
        ImageFormat::Svg => svg::read(path, pool),
        ImageFormat::Dpx => ffmpeg_still(path, pool),
        ImageFormat::Avif => avif::read(path, pool),
        ImageFormat::Heif | ImageFormat::Tga | ImageFormat::Psd | ImageFormat::Other => {
            imageio::read_still(path, pool, format, hdr)
        }
        // The `image` crate reads RGB and gray TIFFs only: it fails on
        // palette, YCbCr, and Lab, and turns CMYK into RGB without its
        // profile. ImageIO converts those through their profile.
        #[cfg(target_os = "macos")]
        ImageFormat::Tiff if !matches!(raster::tiff_photometric(path)?, Some(0..=2)) => {
            imageio::read_frame(path, 0, pool, format)
        }
        // Gray+alpha TIFF is a valid app import that image's TIFF adapter
        // cannot expand. ImageIO preserves its source precision and alpha.
        ImageFormat::Tiff => {
            raster::read(path, pool, format).or_else(|_| imageio::read_frame(path, 0, pool, format))
        }
        _ => raster::read(path, pool, format),
    }
}

/// Animation frame count and delays (GIF, APNG, animated WebP and AVIF,
/// HEIF sequences), through ImageIO. None for stills.
pub fn animation(path: &Path) -> Result<Option<Animation>> {
    imageio::animation(path)
}

/// Frame `index` of an animated image, fully composited.
pub fn read_animation_frame(path: &Path, index: usize, pool: &FramePool) -> Result<StillImage> {
    let mut head = [0u8; 64];
    let n = {
        use std::io::Read;
        std::fs::File::open(path)?.read(&mut head)?
    };
    imageio::read_frame(path, index, pool, sniff(&head[..n]))
}

/// Packed RGBA samples ready to place in pool memory.
pub enum Rgba<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
    F16(&'a [u16]),
    F32(&'a [f32]),
}

/// Copies packed RGBA rows into a pool frame (Metal-aligned rows).
pub fn pool_rgba(
    pool: &FramePool,
    w: usize,
    h: usize,
    px: Rgba<'_>,
    premultiplied: bool,
    bits: u8,
    label: String,
) -> Result<DecodedFrame> {
    let (pf, bpp) = match px {
        Rgba::U8(_) => (PlaneFormat::Rgba8, 4),
        Rgba::U16(_) => (PlaneFormat::Rgba16, 8),
        Rgba::F16(_) => (PlaneFormat::Rgba16Float, 8),
        Rgba::F32(_) => (PlaneFormat::Rgba32Float, 16),
    };
    let stride = (w * bpp).div_ceil(ROW_ALIGN) * ROW_ALIGN;
    let slot = pool.acquire(stride * h.max(1))?;
    let src: &[u8] = match px {
        Rgba::U8(v) => v,
        Rgba::U16(v) | Rgba::F16(v) => unsafe {
            std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2)
        },
        Rgba::F32(v) => unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 4) },
    };
    if src.len() < w * h * bpp {
        return Err(MediaError::Image(format!(
            "{} bytes for a {w}×{h} image",
            src.len()
        )));
    }
    for y in 0..h {
        unsafe {
            std::ptr::copy_nonoverlapping(
                src.as_ptr().add(y * w * bpp),
                slot.ptr().add(y * stride),
                w * bpp,
            )
        };
    }
    let float = matches!(pf, PlaneFormat::Rgba16Float | PlaneFormat::Rgba32Float);
    Ok(DecodedFrame {
        pts: 0,
        format: Arc::new(PixelFormat {
            layout: Layout::Rgba,
            bits: if float { 16 } else { bits },
            alignment: SampleAlignment::Lsb,
            range: Range::Full,
            log2_chroma_w: 0,
            log2_chroma_h: 0,
            alpha_bits: if float { 16 } else { bits },
            planes: vec![PlaneDesc {
                format: pf,
                width: w,
                height: h,
            }],
            width: w,
            height: h,
            label,
            rgba_premultiplied: premultiplied,
        }),
        pixels: Pixels::Pool(Arc::new(PoolFrame {
            planes: vec![PoolPlane {
                decoder_ptr: slot.ptr() as usize,
                slot,
                offset: 0,
                stride,
            }],
            owner: None,
            copied: true,
        })),
        color: None,
    })
}

/// Applies EXIF orientation (1 to 8) to packed pixels of `c` components.
pub fn orient<T: Copy>(
    px: &[T],
    w: usize,
    h: usize,
    c: usize,
    orientation: u8,
) -> (Vec<T>, usize, usize) {
    let swap = matches!(orientation, 5..=8);
    let (ow, oh) = if swap { (h, w) } else { (w, h) };
    let mut out = Vec::with_capacity(px.len());
    for oy in 0..oh {
        for ox in 0..ow {
            // Source coordinates for each output pixel (EXIF definitions).
            let (sx, sy) = match orientation {
                2 => (w - 1 - ox, oy),
                3 => (w - 1 - ox, h - 1 - oy),
                4 => (ox, h - 1 - oy),
                5 => (oy, ox),
                6 => (oy, h - 1 - ox),
                7 => (w - 1 - oy, h - 1 - ox),
                8 => (w - 1 - oy, ox),
                _ => (ox, oy),
            };
            let i = (sy * w + sx) * c;
            out.extend_from_slice(&px[i..i + c]);
        }
    }
    (out, ow, oh)
}

/// DPX and other single-image formats FFmpeg reads: the first frame,
/// decoded into pool memory (planar RGB or Y′CbCr at native depth).
pub fn ffmpeg_still(path: &Path, pool: &FramePool) -> Result<StillImage> {
    use crate::ff::{Input, PacketReader};
    let input = Input::open(path)?;
    let v = input
        .best_video()
        .ok_or_else(|| MediaError::invalid("no image stream"))?;
    let info = input.codec_info(v);
    let idx = crate::index::build(path, &input, v)?;
    let mut dec = crate::ff::decoder::FfDecoder::new(&input, v, None, pool.clone(), 1)?;
    let mut reader = PacketReader::new(path, v)?;
    let pkts = reader.read(&idx, &idx.decode_plan_for_frame(0))?;
    let mut out = Vec::new();
    for p in &pkts {
        dec.send(Some(p), &mut out)?;
    }
    dec.send(None, &mut out)?;
    let frame = out
        .into_iter()
        .next()
        .ok_or_else(|| MediaError::decode("FFmpeg output no image"))?;
    let bits = frame.format.bits;
    // Preserve explicit DPX/FFmpeg color metadata. Still defaults are sRGB,
    // not the SD-video heuristic; unknown explicit codes stay visible to
    // the interpreted-image capability check instead of becoming sRGB.
    let tagged = |value: u32, default: u8| match value {
        0 | 2 => default,
        v => u8::try_from(v).unwrap_or(255),
    };
    let cicp = [
        tagged(info.color_primaries, 1),
        tagged(info.color_trc, 13),
        0,
        1,
    ];
    let transfer = crate::interpret::still_cicp(cicp).map_or(Transfer::DisplayE, |c| c.1);
    let mut color = ImageColor::plain(transfer, AlphaMode::Straight);
    color.cicp = Some(cicp);
    Ok(StillImage {
        format: ImageFormat::Dpx,
        backend: ImageBackend::Ffmpeg,
        bit_depth: bits,
        float: false,
        color,
        orientation: 1,
        oriented: true,
        frame,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_rotates_and_flips() {
        // 3×2 image, one component: 1 2 3 / 4 5 6.
        let px = [1, 2, 3, 4, 5, 6];
        assert_eq!(orient(&px, 3, 2, 1, 1), (px.to_vec(), 3, 2));
        assert_eq!(orient(&px, 3, 2, 1, 2).0, vec![3, 2, 1, 6, 5, 4]);
        assert_eq!(orient(&px, 3, 2, 1, 3).0, vec![6, 5, 4, 3, 2, 1]);
        // 6: rotate 90° clockwise to display.
        assert_eq!(orient(&px, 3, 2, 1, 6), (vec![4, 1, 5, 2, 6, 3], 2, 3));
        // 8: rotate 90° counterclockwise.
        assert_eq!(orient(&px, 3, 2, 1, 8), (vec![3, 6, 2, 5, 1, 4], 2, 3));
    }

    #[test]
    fn sniffs_formats() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n...."), ImageFormat::Png);
        assert_eq!(
            sniff(b"\0\0\0\x1cftypheic\0\0\0\0mif1heic"),
            ImageFormat::Heif
        );
        assert_eq!(sniff(b"\0\0\0\x1cftypavif\0\0\0\0"), ImageFormat::Avif);
        // Movies are not images.
        assert_eq!(
            sniff(b"\0\0\0\x14ftypqt  \0\0\x02\0qt  \0\0\0\x08wide"),
            ImageFormat::Other
        );
        assert_eq!(
            sniff(b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41"),
            ImageFormat::Other
        );
        assert_eq!(
            sniff(&[0x76, 0x2F, 0x31, 0x01, 2, 0, 0, 0]),
            ImageFormat::Exr
        );
    }
}
