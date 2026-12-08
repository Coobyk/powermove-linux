//! Powermove P-FEEL (Linux): opt-in input-to-photon probe (`PM_FEEL_TRACE=<file>`).
//!
//! Mirrors `gpui_apple::feel`: each handled input event notes its `CLOCK_MONOTONIC`
//! timestamp in host seconds (matching `pm_engine_service::trace::now()` on Linux);
//! the next frame drawn carries the oldest pending input and appends one NDJSON line:
//! `{"ui":kind,"path":path,"input":t,"frame":t,"draw":t,"target":t,"presented":t}`.
//! Off unless `PM_FEEL_TRACE` is set: no handler, no file, no clock reads. On, the
//! file is opened and written on its own thread so a slow disk or an unread FIFO
//! never stalls input or drawing (lines past [`QUEUE`] waiting are dropped).
use gpui::PlatformInput;
use parking_lot::Mutex;
use std::{
    io::Write,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};

/// Host seconds now (`CLOCK_MONOTONIC`), matching `pm_engine_service::trace::now()`.
pub fn now() -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `CLOCK_MONOTONIC` is a valid clock id and `ts` is writable.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}

/// Lines waiting for the writer thread.
pub const QUEUE: usize = 4096;

/// Whether the probe is on: the variable alone decides, read once.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PM_FEEL_TRACE").is_some_and(|p| !p.is_empty()))
}

/// The writer thread's queue, started by the first line.
fn sink() -> Option<&'static mpsc::SyncSender<String>> {
    static SINK: OnceLock<Option<mpsc::SyncSender<String>>> = OnceLock::new();
    SINK.get_or_init(|| {
        let path = std::env::var_os("PM_FEEL_TRACE").filter(|_| enabled())?;
        let (sender, lines) = mpsc::sync_channel::<String>(QUEUE);
        std::thread::Builder::new()
            .name("pm-feel-trace".into())
            .spawn(move || {
                let Ok(mut file) = std::fs::File::options()
                    .create(true)
                    .append(true)
                    .open(path)
                else {
                    return;
                };
                for mut line in lines {
                    line.push('\n');
                    if file.write_all(line.as_bytes()).is_err() {
                        return;
                    }
                }
            })
            .ok()?;
        Some(sender)
    })
    .as_ref()
}

/// Queues one line for the trace file; never blocks.
pub fn write(line: &str) {
    if enabled()
        && let Some(sink) = sink()
    {
        let _ = sink.try_send(line.to_owned());
    }
}

/// Formats one feel trace NDJSON line matching `feel-report.py`'s schema.
pub fn format_trace_line(
    kind: &str,
    path: &str,
    input: f64,
    frame: f64,
    draw: f64,
    target: f64,
    presented: f64,
) -> String {
    format!(
        r#"{{"ui":"{kind}","path":"{path}","input":{input:.6},"frame":{frame:.6},"draw":{draw:.6},"target":{target:.6},"presented":{presented:.6}}}"#
    )
}

/// The oldest input not yet painted, and what it was. One per process: the
/// window an input changes is the one that paints next.
static PENDING: Mutex<Option<(f64, &'static str)>> = Mutex::new(None);

/// Notes an input event (`input`: its host-seconds timestamp).
pub fn note(input: f64, kind: &'static str) {
    if enabled() && input > 0. {
        PENDING.lock().get_or_insert((input, kind));
    }
}

/// Notes an input handled now; off, the clock is not read.
pub fn note_now(kind: &'static str) {
    if enabled() {
        note(now(), kind);
    }
}

pub(crate) fn take() -> Option<(f64, &'static str)> {
    if !enabled() {
        return None;
    }
    PENDING.lock().take()
}

/// Classifies a GPUI platform input for both P-FEEL-OBSERVE and P-FEEL.
pub(crate) fn note_platform_input(input: &PlatformInput) {
    if observing() {
        match input {
            PlatformInput::MouseMove(e) if e.pressed_button.is_some() => observed_input(1),
            PlatformInput::ScrollWheel(_) => observed_input(2),
            _ => {}
        }
    }
    if enabled() {
        let kind = match input {
            PlatformInput::KeyDown(_) => Some("key"),
            PlatformInput::MouseDown(_) => Some("down"),
            PlatformInput::MouseUp(_) => Some("up"),
            PlatformInput::MouseMove(e) if e.pressed_button.is_some() => Some("drag"),
            PlatformInput::ScrollWheel(_) => Some("scroll"),
            _ => None,
        };
        if let Some(kind) = kind {
            note(now(), kind);
        }
    }
}

/// The target presentation time for the update being drawn (0 if unknown).
static TARGET: Mutex<f64> = Mutex::new(0.);

pub fn set_target(t: f64) {
    if enabled() {
        *TARGET.lock() = t;
    }
}

pub(crate) fn target() -> f64 {
    *TARGET.lock()
}

/// When the frame being drawn began (layout, prepaint and paint come first).
static FRAME_START: Mutex<f64> = Mutex::new(0.);

pub fn set_frame_start() {
    let trace_on = enabled();
    let observe_on = OBSERVERS.get().is_some();
    if trace_on || observe_on {
        let t = now();
        if trace_on {
            *FRAME_START.lock() = t;
        }
        if observe_on {
            OBSERVED_START.store(t.to_bits(), Ordering::Relaxed);
        }
    }
}

pub(crate) fn frame_start() -> f64 {
    *FRAME_START.lock()
}

/// P-FEEL-OBSERVE (Powermove telemetry): the app's observers of each
/// frame's build time (ms, from its start until it is encoded/submitted)
/// and of drags and scrolls (`1` drag, `2` scroll). Unset, one atomic load a frame.
struct Observers {
    frame: fn(f32),
    input: fn(u8),
}
static OBSERVERS: OnceLock<Observers> = OnceLock::new();
static OBSERVED_START: AtomicU64 = AtomicU64::new(0);

/// Sets the observers, once per process.
pub fn observe(frame: fn(f32), input: fn(u8)) {
    let _ = OBSERVERS.set(Observers { frame, input });
}

pub(crate) fn observed_frame() {
    if let Some(observers) = OBSERVERS.get() {
        let start = f64::from_bits(OBSERVED_START.swap(0, Ordering::Relaxed));
        if start > 0. {
            (observers.frame)(((now() - start) * 1000.) as f32);
        }
    }
}

/// Whether anything observes input (the window classifies events only then).
pub fn observing() -> bool {
    OBSERVERS.get().is_some()
}

pub fn observed_input(kind: u8) {
    if let Some(observers) = OBSERVERS.get() {
        (observers.input)(kind);
    }
}

/// Completes a drawn frame: notifies the telemetry observer and, when
/// `PM_FEEL_TRACE` is enabled and an input was pending, writes one NDJSON line.
pub(crate) fn finish_frame(path: &'static str, draw_started: f64) {
    if let Some((input, kind)) = take() {
        let presented = now();
        let frame = frame_start();
        let target = target();
        write(&format_trace_line(
            kind,
            path,
            input,
            frame,
            draw_started,
            target,
            presented,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64 as StdAtomicU64};

    #[test]
    fn clock_is_monotonic_and_positive() {
        let a = now();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = now();
        assert!(a > 0., "CLOCK_MONOTONIC seconds must be positive: {a}");
        assert!(b >= a, "CLOCK_MONOTONIC must not move backwards: {a} -> {b}");
    }

    #[test]
    fn format_trace_line_matches_feel_report_schema() {
        let line = format_trace_line("drag", "x11", 10.125, 10.130, 10.132, 10.141, 10.142);
        assert_eq!(
            line,
            r#"{"ui":"drag","path":"x11","input":10.125000,"frame":10.130000,"draw":10.132000,"target":10.141000,"presented":10.142000}"#
        );
    }

    static FRAME_CALLS: AtomicU32 = AtomicU32::new(0);
    static LAST_FRAME_MS_BITS: StdAtomicU64 = StdAtomicU64::new(0);
    static LAST_INPUT_KIND: AtomicU32 = AtomicU32::new(0);

    fn on_frame(ms: f32) {
        FRAME_CALLS.fetch_add(1, Ordering::Relaxed);
        LAST_FRAME_MS_BITS.store((ms as f64).to_bits(), Ordering::Relaxed);
    }

    fn on_input(kind: u8) {
        LAST_INPUT_KIND.store(kind as u32, Ordering::Relaxed);
    }

    #[test]
    fn observers_record_frame_build_time_and_drag_scroll_kinds() {
        observe(on_frame, on_input);
        assert!(observing());

        let before = FRAME_CALLS.load(Ordering::Relaxed);
        set_frame_start();
        std::thread::sleep(std::time::Duration::from_millis(1));
        observed_frame();
        // Second call without a new frame start is a no-op.
        observed_frame();
        assert_eq!(FRAME_CALLS.load(Ordering::Relaxed), before + 1);
        let ms = f64::from_bits(LAST_FRAME_MS_BITS.load(Ordering::Relaxed));
        assert!(ms >= 0.0 && ms < 5000.0, "unexpected frame ms: {ms}");

        observed_input(1);
        assert_eq!(LAST_INPUT_KIND.load(Ordering::Relaxed), 1);
        observed_input(2);
        assert_eq!(LAST_INPUT_KIND.load(Ordering::Relaxed), 2);
    }
}
