//! P-FEEL (Linux): verifies that `PM_FEEL_TRACE` opens and writes its trace file
//! off the asking thread (an unread FIFO never blocks the probe) and that emitted
//! NDJSON lines validate cleanly against `apps/native/crates/app/tools/feel-report.py`.
#![cfg(target_os = "linux")]

use gpui_ce_linux::feel;
use std::{
    io::BufRead,
    path::PathBuf,
    process::Command,
    sync::mpsc,
    time::Duration,
};

#[test]
fn a_trace_fifo_without_a_reader_never_blocks_the_probe_and_matches_feel_report() {
    let dir = std::env::temp_dir().join(format!("pm-linux-feel-trace-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fifo = dir.join("trace");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );

    // SAFETY: this integration test binary has a single test; nothing else mutates env.
    unsafe { std::env::set_var("PM_FEEL_TRACE", &fifo) };

    let input_t = feel::now();
    let frame_t = input_t + 0.002;
    let draw_t = input_t + 0.004;
    let target_t = input_t + 0.008;
    let presented_t = input_t + 0.009;
    let expected = feel::format_trace_line(
        "drag",
        "x11",
        input_t,
        frame_t,
        draw_t,
        target_t,
        presented_t,
    );

    // Opening a FIFO for writing blocks until a reader opens it; the probe must not.
    let (done, asked) = mpsc::channel();
    let expected_to_write = expected.clone();
    std::thread::spawn(move || {
        let on = feel::enabled();
        feel::note_now("down");
        feel::write(&expected_to_write);
        done.send(on).unwrap();
    });
    let on = asked
        .recv_timeout(Duration::from_secs(5))
        .expect("the probe blocked on its trace FIFO");
    assert!(on);

    // A reader arriving later still receives the line.
    let (sent, read) = mpsc::channel();
    let fifo_path = fifo.clone();
    std::thread::spawn(move || {
        let mut line = String::new();
        let file = std::fs::File::open(fifo_path).unwrap();
        std::io::BufReader::new(file).read_line(&mut line).unwrap();
        sent.send(line).unwrap();
    });
    let line = read
        .recv_timeout(Duration::from_secs(5))
        .expect("the trace line never arrived");
    assert_eq!(line, format!("{expected}\n"));

    // Validate the emitted NDJSON line with `crates/app/tools/feel-report.py --json`.
    let report_dir = dir.join("run");
    std::fs::create_dir_all(&report_dir).unwrap();
    std::fs::write(report_dir.join("feel.ndjson"), &line).unwrap();

    let feel_report = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../crates/app/tools/feel-report.py");
    assert!(
        feel_report.exists(),
        "expected feel-report.py at {}",
        feel_report.display()
    );
    let output = Command::new("python3")
        .arg(&feel_report)
        .arg(&report_dir)
        .arg("--hz")
        .arg("120")
        .arg("--json")
        .output()
        .expect("failed to execute feel-report.py");
    assert!(
        output.status.success(),
        "feel-report.py failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains(r#""drag""#), "missing drag bucket: {stdout}");
    assert!(
        stdout.contains(r#""input_to_photon_ms": {"n": 1, "p50": 9.0, "p95": 9.0, "max": 9.0}"#),
        "unexpected feel-report output: {stdout}"
    );
    assert!(
        stdout.contains(r#""frame_cpu_ms": {"n": 1, "p50": 2.0, "p95": 2.0, "max": 2.0}"#),
        "unexpected frame_cpu_ms in feel-report output: {stdout}"
    );

    let _ = std::fs::remove_dir_all(dir);
}
