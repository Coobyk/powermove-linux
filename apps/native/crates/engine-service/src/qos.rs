//! Thread QoS classes for engine processes (contract 13, invariant 10).
//!
//! Job infrastructure and agent work run at utility QoS. A user-started
//! export uses default QoS until playback starts, then utility until it stops.
//! The interactive engine keeps the default class; its render and audio
//! threads raise their own.
//!
//! On macOS a thread does not inherit its creator's QoS class: a thread
//! made with `std::thread::spawn` starts at the default class even when its
//! creator runs at utility. Engine threads are therefore made with
//! [`spawn_engine_thread`], which applies the process's class first.
//! Threads Chromium starts in the utility process itself (its IO and IPC
//! threads) keep their own classes.

use std::io;
use std::thread::{Builder, JoinHandle};

use pm_protocol::error::EngineProcess;

/// The two QoS classes used by job-engine work. Darwin's background class
/// slows the response to playback deadline signals and has no GPU effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobQos {
    Default,
    Utility,
}

/// Sets the calling thread's class. A thread can only set its own Darwin QoS;
/// workers refresh at work boundaries when playback state changes.
pub fn set_job_qos(class: JobQos) -> Result<(), String> {
    #[cfg(target_vendor = "apple")]
    {
        let native = match class {
            JobQos::Default => libc::qos_class_t::QOS_CLASS_DEFAULT,
            JobQos::Utility => libc::qos_class_t::QOS_CLASS_UTILITY,
        };
        // SAFETY: sets the calling thread's QoS class; no pointers involved.
        let status = unsafe { libc::pthread_set_qos_class_self_np(native, 0) };
        if status != 0 {
            return Err(format!("pthread_set_qos_class_self_np failed ({status})"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        // Linux has no QoS class equivalent. Nice values give the same broad
        // scheduling intent for ordinary threads; negative nice values can
        // require privilege, so a refusal is not fatal to engine startup.
        let nice = match class {
            JobQos::Default => 0,
            JobQos::Utility => 5,
        };
        // SAFETY: PRIO_PROCESS with pid 0 addresses the calling thread on
        // Linux's thread-aware scheduler interfaces.
        let result = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) };
        if result != 0 && nice == 0 {
            return Err(format!("setpriority failed ({result})"));
        }
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
    let _ = class;
    Ok(())
}

/// Raises the calling thread to the user-interactive class: a thread a
/// frame on screen is waiting for (the disk frame readers while playing).
pub fn set_interactive_qos() {
    #[cfg(target_vendor = "apple")]
    // SAFETY: sets the calling thread's QoS class; no pointers involved.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
    #[cfg(target_os = "linux")]
    {
        // Interactive render work gets the best unprivileged nice level we
        // can request. A negative nice level is a privilege-dependent bonus:
        // try it, but keep running when the kernel refuses it.
        // SAFETY: affects only the calling thread/process priority.
        unsafe {
            libc::setpriority(libc::PRIO_PROCESS, 0, -5);
        }
    }
}

/// Sets the calling thread's QoS class for `process`.
pub fn apply_process_qos(process: EngineProcess) -> Result<(), String> {
    if process != EngineProcess::Job {
        return Ok(());
    }
    set_job_qos(JobQos::Utility)
}

/// Starts an engine thread at `process`'s QoS class. Every long-lived
/// thread an engine starts (render lanes, decoders, readers) goes through
/// this.
pub fn spawn_engine_thread<F, T>(
    process: EngineProcess,
    name: impl Into<String>,
    work: F,
) -> io::Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let name = name.into();
    Builder::new().name(name.clone()).spawn(move || {
        #[cfg(target_os = "linux")]
        {
            // Linux thread names are limited to 16 bytes including NUL. Rust
            // already names the thread where supported; PR_SET_NAME keeps that
            // contract explicit for the engine's scheduler-facing threads.
            let bytes = name.as_bytes();
            let mut native = [0i8; 16];
            let keep = bytes.len().min(15);
            for (dst, src) in native.iter_mut().zip(&bytes[..keep]) {
                *dst = *src as i8;
            }
            // SAFETY: the fixed-size buffer is NUL-terminated by construction.
            unsafe { libc::prctl(libc::PR_SET_NAME, native.as_ptr(), 0, 0, 0) };
        }
        // Only the job engine changes class, and the call only fails for
        // an invalid class; a failure leaves the default class.
        let _ = apply_process_qos(process);
        work()
    })
}

/// The calling thread's class, to start helper threads in: macOS gives a new
/// thread the default class whatever its creator runs at, so a worker
/// applies this first ([`apply_class`]).
#[derive(Clone, Copy)]
pub struct Class(#[cfg(target_vendor = "apple")] libc::qos_class_t);
pub fn class() -> Class {
    #[cfg(target_vendor = "apple")]
    {
        let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut priority = 0;
        // SAFETY: reads the calling thread's class into locals.
        unsafe { libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut priority) };
        Class(class)
    }
    #[cfg(not(target_vendor = "apple"))]
    Class()
}
/// Gives the calling thread `class` (a no-op for an unspecified class).
pub fn apply_class(class: Class) {
    #[cfg(target_vendor = "apple")]
    if !matches!(class.0, libc::qos_class_t::QOS_CLASS_UNSPECIFIED) {
        // SAFETY: sets the calling thread's QoS class; no pointers involved.
        unsafe { libc::pthread_set_qos_class_self_np(class.0, 0) };
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = class;
}

/// The calling thread's QoS class as text (for status and tests).
pub fn current_qos() -> &'static str {
    #[cfg(target_vendor = "apple")]
    {
        let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut priority = 0;
        // SAFETY: both out-pointers are valid for writes.
        let status = unsafe {
            libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut priority)
        };
        if status != 0 {
            return "unknown";
        }
        match class {
            libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE => "userInteractive",
            libc::qos_class_t::QOS_CLASS_USER_INITIATED => "userInitiated",
            libc::qos_class_t::QOS_CLASS_DEFAULT => "default",
            libc::qos_class_t::QOS_CLASS_UTILITY => "utility",
            libc::qos_class_t::QOS_CLASS_BACKGROUND => "background",
            _ => "unspecified",
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        "unspecified"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why the render thread sets its class through pthread: a thread that
    /// is already running keeps its class when `NSThread.qualityOfService`
    /// is set on it.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_running_thread_takes_the_interactive_class_from_pthread_only() {
        let (started, through_nsthread, through_pthread) = std::thread::spawn(|| {
            let started = current_qos();
            objc2_foundation::NSThread::currentThread()
                .setQualityOfService(objc2_foundation::NSQualityOfService::UserInteractive);
            let through_nsthread = current_qos();
            set_interactive_qos();
            (started, through_nsthread, current_qos())
        })
        .join()
        .unwrap();
        assert_eq!(started, "default");
        assert_eq!(through_nsthread, "default");
        assert_eq!(through_pthread, "userInteractive");
    }

    #[test]
    fn threads_do_not_inherit_qos_but_engine_threads_get_their_class() {
        let (parent, plain, engine, interactive) = std::thread::spawn(|| {
            apply_process_qos(EngineProcess::Job).unwrap();
            let plain = std::thread::spawn(current_qos).join().unwrap();
            let engine = spawn_engine_thread(EngineProcess::Job, "pm-test-job", current_qos)
                .unwrap()
                .join()
                .unwrap();
            let interactive =
                spawn_engine_thread(EngineProcess::Interactive, "pm-test-int", current_qos)
                    .unwrap()
                    .join()
                    .unwrap();
            (current_qos(), plain, engine, interactive)
        })
        .join()
        .unwrap();
        if cfg!(target_vendor = "apple") {
            assert_eq!(parent, "utility");
            assert_eq!(plain, "default", "macOS threads do not inherit QoS");
            assert_eq!(engine, "utility");
            assert_eq!(interactive, "default");
        }
    }
}
