//! Software against hardware decode on one file through the decode service:
//! the cost of the first frame (device and decoder warm-up), sequential
//! export throughput, random access, and where hardware time goes
//! (`HW_STATS`: decode calls, GPU copy-back, wrapping).
//!
//!   PM_MEDIA_HWDEC=cuda cargo run --release -p pm-media --example hwdec_bench -- FILE [--frames 300] [--seeks 30] [--pool-free-mb 16]
//!
//! Without `PM_MEDIA_HWDEC` the run is the software reference.

use pm_media::decode::service::{DecodeService, MediaSource, ServiceConfig};
use pm_media::ff::decoder::HW_STATS;
use pm_media::vt::DecodePurpose;
use std::time::Instant;

fn dist(xs: &mut [f64]) -> String {
    if xs.is_empty() {
        return "n 0".into();
    }
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let at = |p: f64| xs[((xs.len() - 1) as f64 * p + 1e-9).floor() as usize];
    format!(
        "n {} p50 {:.1} p95 {:.1} max {:.1} ms",
        xs.len(),
        at(0.5),
        at(0.95),
        at(1.0)
    )
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = std::path::PathBuf::from(args.first().expect("FILE"));
    let (mut frames, mut seeks) = (300usize, 30usize);
    let mut pool_free_bytes = ServiceConfig::default().pool_free_bytes;
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--frames" => frames = it.next().unwrap().parse().unwrap(),
            "--seeks" => seeks = it.next().unwrap().parse().unwrap(),
            "--pool-free-mb" => {
                pool_free_bytes = it.next().unwrap().parse::<usize>().unwrap() << 20
            }
            other => panic!("unknown argument {other}"),
        }
    }
    let mode = std::env::var("PM_MEDIA_HWDEC").unwrap_or_else(|_| "off".into());
    let src = MediaSource::open(&path).unwrap_or_else(|e| panic!("{e}"));
    let frames = frames.min(src.pts.len());
    let svc = DecodeService::new(ServiceConfig {
        cache_bytes: 0,
        pool_free_bytes,
        ..Default::default()
    });

    // Warm-up: the first session of the process opens the device.
    let t = Instant::now();
    let mut s = svc.session(&src, 1, DecodePurpose::Export).unwrap();
    let opened = t.elapsed().as_secs_f64() * 1e3;
    drop(s.frame(0).unwrap());
    let first = t.elapsed().as_secs_f64() * 1e3;
    let info = s.info();
    let t = Instant::now();
    for k in 1..frames {
        drop(s.frame(k).unwrap());
    }
    let seq = t.elapsed().as_secs_f64();
    drop(s);
    // A second decoder in the same process: the device is already open.
    let t = Instant::now();
    let mut s = svc.session(&src, 2, DecodePurpose::Export).unwrap();
    drop(s.frame(0).unwrap());
    let second = t.elapsed().as_secs_f64() * 1e3;
    drop(s);

    let mut seed = 7.0f64;
    let mut random = || {
        seed = (seed * 1103515245.0 + 12345.0) % 2147483648.0;
        seed / 2147483648.0
    };
    let mut lat = vec![];
    let mut s = svc.session(&src, 3, DecodePurpose::Display).unwrap();
    for _ in 0..seeks {
        let k = (random() * (src.pts.len() - 1) as f64).floor() as usize;
        let t = Instant::now();
        drop(s.frame(k).unwrap());
        lat.push(t.elapsed().as_secs_f64() * 1e3);
    }
    drop(s);
    // A new decoder per probe (a new instance each, so no idle session is
    // reused), as when a clip first enters the viewer.
    let (mut fresh, mut closed) = (vec![], vec![]);
    for i in 0..seeks.min(10) {
        let k = (random() * (src.pts.len() - 1) as f64).floor() as usize;
        let t = Instant::now();
        let mut s = svc
            .session(&src, 100 + i as u64, DecodePurpose::Display)
            .unwrap();
        drop(s.frame(k).unwrap());
        fresh.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        drop(s);
        svc.keep_idle(&[]);
        closed.push(t.elapsed().as_secs_f64() * 1e3);
    }

    let [
        opens,
        open_us,
        first_us,
        decode_us,
        download_us,
        hw_frames,
        adopt_us,
        flushes,
    ] = HW_STATS.snapshot();
    let ms = |us: u64| us as f64 / 1e3;
    println!(
        "{} [{mode}] {} ({:?}) hardware={}: session {opened:.1} ms, first frame {first:.1} ms, \
         second decoder first frame {second:.1} ms",
        path.file_name().unwrap().to_string_lossy(),
        info.name,
        info.backend,
        info.hardware
    );
    println!(
        "  sequential {frames} frames in {:.0} ms: {:.1} fps",
        seq * 1e3,
        (frames - 1) as f64 / seq
    );
    println!("  random access: {}", dist(&mut lat));
    println!("  new decoder + frame: {}", dist(&mut fresh));
    println!("  decoder close: {}", dist(&mut closed));
    if opens > 0 {
        println!(
            "  hardware: {opens} decoders opened in {:.1} ms; first packet to first frame {:.1} ms; \
             decode calls {:.0} ms; {hw_frames} frames copied back in {:.0} ms ({:.2} ms each); \
             wrap {:.0} ms ({:.2} ms each); {flushes} flushes",
            ms(open_us),
            ms(first_us),
            ms(decode_us),
            ms(download_us),
            ms(download_us) / hw_frames.max(1) as f64,
            ms(adopt_us),
            ms(adopt_us) / hw_frames.max(1) as f64,
        );
    }
}
