//! Linux hardware decode (`PM_MEDIA_HWDEC`): the frames a GPU decodes are the
//! frames the software decoder produces, and a machine without a usable
//! device decodes in software as if the switch were off.
//!
//! Each file reports `HWDEC <file>: hardware <device> <n>/<frames> frames`
//! or `HWDEC <file>: software (<why>)`. Where the pinned FFmpeg opens a CUDA
//! device, a software fallback for plain 8-bit 4:2:0 H.264/HEVC fails the
//! test (`PM_MEDIA_HWDEC_REQUIRE=0` reports instead; `=1` requires hardware
//! frames from whichever device opens).
#![cfg(target_os = "linux")]

mod common;

use common::*;
use pm_media::decode::Backend;
use pm_media::vt::DecodePurpose;

/// Whether the pinned FFmpeg creates a hardware device of `kind` here.
fn device_opens(kind: &str) -> bool {
    std::process::Command::new(ffmpeg_bin())
        .args(["-v", "error", "-init_hw_device", kind])
        .args(["-f", "lavfi", "-i", "color=s=64x64:d=0.1"])
        .args(["-frames:v", "1", "-f", "null", "-"])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn hardware_decode_matches_the_reference_or_falls_back() {
    // Read once per process; this file is its own test binary.
    unsafe { std::env::set_var("PM_MEDIA_HWDEC", "auto") };
    let files = videos(&fixtures_dir(), &|name| {
        let n = name.to_ascii_lowercase();
        n.contains("h264") || n.contains("hevc") || n.contains("avc")
    });
    if files.is_empty() {
        eprintln!("SKIP hardware decode: no H.264/HEVC fixtures");
        return;
    }
    let (cuda, vaapi) = (device_opens("cuda"), device_opens("vaapi"));
    eprintln!("HWDEC devices the pinned FFmpeg opens: cuda={cuda} vaapi={vaapi}");
    let require = match std::env::var("PM_MEDIA_HWDEC_REQUIRE").as_deref() {
        Ok("0") => |_plain: bool| false,
        Ok("1") => |_plain: bool| true,
        _ if cuda => |plain: bool| plain,
        _ => |_plain: bool| false,
    };
    let mut fell_back = vec![];
    for path in files.iter().take(4) {
        let run = run_file(path, Some(&[Backend::Ffmpeg]), DecodePurpose::Export);
        eprintln!("{}", summary(&run));
        // Hardware frames are copied back from the GPU by design, so the
        // harness's zero-copy rule does not apply to a run that produced
        // them; every other rule (reference match, random access) does.
        let copied_back = run
            .runs
            .iter()
            .any(|r| r.hardware_device.as_ref().is_some_and(|(_, n)| *n > 0));
        let problems: Vec<String> = check(&run)
            .into_iter()
            .filter(|p| !(copied_back && p.ends_with("GPU-shareable memory without a copy")))
            .collect();
        assert!(problems.is_empty(), "{}: {problems:?}", path.display());
        // NVDEC decodes plain 8-bit 4:2:0 on every GPU it runs on; alpha
        // layers and other samplings are the driver's to refuse.
        let plain = run.source.info.pix_fmt == "yuv420p" && !run.name.contains("alpha");
        for r in &run.runs {
            match &r.hardware_device {
                Some((device, frames)) if *frames > 0 => {
                    assert!(r.hardware, "{}: hardware frames unreported", run.name);
                    eprintln!(
                        "HWDEC {}: hardware {device} {frames}/{} frames",
                        run.name, r.frames
                    );
                }
                given => {
                    let why = match given {
                        Some((device, _)) => format!("{device} was attached but decoded nothing"),
                        None if !cuda && !vaapi => "no hardware device opens here".to_string(),
                        None => "a device opens, but the linked FFmpeg decoder has no hwaccel \
                                 for it (a build without NVDEC/VAAPI: rebuild \
                                 engine/third_party/ffmpeg)"
                            .to_string(),
                    };
                    eprintln!("HWDEC {}: software ({why})", run.name);
                    if require(plain) {
                        fell_back.push(format!("{}: {why}", run.name));
                    }
                }
            }
        }
    }
    assert!(
        fell_back.is_empty(),
        "PM_MEDIA_HWDEC=auto fell back to software although a device opens \
         (cuda={cuda} vaapi={vaapi}): {fell_back:?}"
    );
    if !cuda && !vaapi {
        eprintln!("NOTE hardware decode: no GPU device here; only the software fallback ran");
    }
}
