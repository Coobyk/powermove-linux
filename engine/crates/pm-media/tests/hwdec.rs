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
use pm_media::ff::decoder::HW_STATS;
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
    // FFmpeg says why a hwaccel refused a stream only at its error level.
    if std::env::var_os("PM_FFMPEG_LOG").is_none() {
        unsafe { std::env::set_var("PM_FFMPEG_LOG", "error") };
    }
    let files = videos(&fixtures_dir(), &|name| {
        let n = name.to_ascii_lowercase();
        n.contains("h264") || n.contains("hevc") || n.contains("avc")
    });
    if files.is_empty() {
        eprintln!("SKIP hardware decode: no H.264/HEVC fixtures");
        return;
    }
    let mut files = files;
    files.truncate(4);
    let (cuda, vaapi) = (device_opens("cuda"), device_opens("vaapi"));
    // The fixtures are 160x90, and a T4 attached CUDA to the HEVC one yet
    // decoded it in software. The suspected cause, not yet confirmed, is
    // NVDEC's smallest HEVC frame; FFmpeg's error line above the summary
    // says. So where NVENC can make one, a 1280x720 clip of each codec is
    // decoded too. `nvenc-` in the name marks them.
    let made = std::env::temp_dir().join(format!("pm-media-hwdec-{}", std::process::id()));
    if cuda {
        std::fs::create_dir_all(&made).unwrap();
        for encoder in ["h264_nvenc", "hevc_nvenc"] {
            let out = made.join(format!("nvenc-{encoder}.mp4"));
            let ok = std::process::Command::new(ffmpeg_bin())
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg("testsrc2=s=1280x720:r=30:d=2")
                .args(["-c:v", encoder, "-pix_fmt", "nv12", "-g", "30", "-bf", "0"])
                .arg(&out)
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                files.push(out);
            } else {
                eprintln!("HWDEC: {encoder} could not make a 1280x720 clip here");
            }
        }
    }
    eprintln!("HWDEC devices the pinned FFmpeg opens: cuda={cuda} vaapi={vaapi}");
    let require = match std::env::var("PM_MEDIA_HWDEC_REQUIRE").as_deref() {
        Ok("0") => |_plain: bool| false,
        Ok("1") => |_plain: bool| true,
        _ if cuda => |plain: bool| plain,
        _ => |_plain: bool| false,
    };
    let mut fell_back = vec![];
    for path in &files {
        let before = HW_STATS.snapshot();
        let started = std::time::Instant::now();
        let run = run_file(path, Some(&[Backend::Ffmpeg]), DecodePurpose::Export);
        let wall_ms = started.elapsed().as_secs_f64() * 1e3;
        eprintln!("{}", summary(&run));
        // Where the time of this file's hardware decoders went: one
        // sequential pass, then a new decoder per probe, then one decoder
        // seeking for every probe.
        let after = HW_STATS.snapshot();
        let [opens, open, first, decode, download, frames, adopt, flushes] =
            std::array::from_fn(|i| after[i] - before[i]);
        if opens > 0 {
            let ms = |us: u64| us as f64 / 1e3;
            eprintln!(
                "HWDEC {} time: wall {wall_ms:.0} ms; {opens} decoders opened in {:.0} ms; \
                 first packet to first frame {:.0} ms in all ({:.1} ms per decoder); \
                 inside FFmpeg decode calls {:.0} ms; {frames} frames downloaded in {:.0} ms \
                 ({:.2} ms each); wrapped/converted in {:.0} ms; {flushes} seeks in a session",
                run.name,
                ms(open),
                ms(first),
                ms(first) / opens as f64,
                ms(decode),
                ms(download),
                ms(download) / frames.max(1) as f64,
                ms(adopt),
            );
        }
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
        // The small HEVC fixture's fallback is reported, not required, until
        // its cause is known; the 1280x720 HEVC clip is required.
        let small_hevc = run.source.info.codec == "hevc" && !run.name.starts_with("nvenc-");
        let plain =
            run.source.info.pix_fmt == "yuv420p" && !run.name.contains("alpha") && !small_hevc;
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
    let _ = std::fs::remove_dir_all(&made);
    assert!(
        fell_back.is_empty(),
        "PM_MEDIA_HWDEC=auto fell back to software although a device opens \
         (cuda={cuda} vaapi={vaapi}): {fell_back:?}"
    );
    if !cuda && !vaapi {
        eprintln!("NOTE hardware decode: no GPU device here; only the software fallback ran");
    }
}
