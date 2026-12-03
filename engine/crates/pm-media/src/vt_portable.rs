//! Portable decoder-purpose API shared with the macOS VideoToolbox backend.
//!
//! Linux has no VideoToolbox implementation; the types in this module keep the
//! public decode-service API identical while backend selection chooses FFmpeg
//! or dav1d.

use crate::apple::cf::Cf;

/// What a decoded frame is for: ProRes 422 decodes to 16-bit `v216` when it
/// can reach an export (amendment 6), to `x422` for display only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DecodePurpose {
    Display,
    Export,
}

/// Sample description extension atoms: (type, payload).
pub type Atoms = Vec<([u8; 4], Vec<u8>)>;

/// The portable shape of a VideoToolbox stream configuration. It is reported
/// only on macOS, where the full backend fills it.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VtConfig {
    pub codec_type: String,
    pub pixel_format: String,
    #[serde(skip)]
    pub codec_fcc: u32,
    #[serde(skip)]
    pub format_fcc: u32,
    #[serde(skip)]
    pub atoms: Atoms,
    pub annexb: bool,
    pub alpha_layer: bool,
    pub prores: bool,
    pub hardware_supported: bool,
    pub format_source: String,
    #[serde(skip)]
    pub format: Option<Cf>,
    pub full_range: bool,
    pub prores_header: bool,
}

/// Whether the stream is ProRes (decoded only through VideoToolbox on macOS,
/// decision 12).
pub fn is_prores_fourcc(f: &[u8; 4]) -> bool {
    matches!(f, b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x")
}

/// vps_max_layers_minus1 + 1 from the first VPS in an hvcC record.
pub fn hevc_max_layers(hvcc: &[u8]) -> u32 {
    if hvcc.len() < 23 {
        return 1;
    }
    let mut p = 23;
    for _ in 0..hvcc[22] {
        if p + 3 > hvcc.len() {
            return 1;
        }
        let ty = hvcc[p] & 0x3F;
        let n = u16::from_be_bytes([hvcc[p + 1], hvcc[p + 2]]) as usize;
        p += 3;
        for _ in 0..n {
            if p + 2 > hvcc.len() {
                return 1;
            }
            let len = u16::from_be_bytes([hvcc[p], hvcc[p + 1]]) as usize;
            let nal = &hvcc[(p + 2).min(hvcc.len())..(p + 2 + len).min(hvcc.len())];
            if ty == 32 && nal.len() >= 4 {
                // 2-byte NAL header, then id(4) base_internal(1) base_available(1) max_layers_minus1(6).
                let v = u16::from_be_bytes([nal[2], nal[3]]);
                return ((v >> 4) & 0x3F) as u32 + 1;
            }
            p += 2 + len;
        }
    }
    1
}

/// Splits an Annex B byte stream into NAL units.
pub fn annexb_nals(b: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= b.len() {
        if b[i] == 0 && b[i + 1] == 0 && b[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut e = if k + 1 < starts.len() {
            starts[k + 1] - 3
        } else {
            b.len()
        };
        while e > s && b[e - 1] == 0 {
            e -= 1;
        }
        if e > s {
            out.push(&b[s..e]);
        }
    }
    out
}
