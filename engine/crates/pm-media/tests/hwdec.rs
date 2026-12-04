//! Linux hardware decode (`PM_MEDIA_HWDEC`): the frames a GPU decodes are the
//! frames the software decoder produces, and a machine without a usable
//! device decodes in software as if the switch were off. Without H.264/HEVC
//! fixtures the test says it skipped.
#![cfg(target_os = "linux")]

mod common;

use common::*;
use pm_media::decode::Backend;
use pm_media::vt::DecodePurpose;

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
    for path in files.iter().take(4) {
        let run = run_file(path, Some(&[Backend::Ffmpeg]), DecodePurpose::Export);
        let problems = check(&run);
        assert!(problems.is_empty(), "{}: {problems:?}", path.display());
        eprintln!("{}", summary(&run));
    }
    if std::fs::read_dir("/dev/dri").is_err() && !std::path::Path::new("/dev/nvidiactl").exists() {
        eprintln!(
            "NOTE hardware decode: no GPU device here; this run validated the software fallback only"
        );
    }
}
