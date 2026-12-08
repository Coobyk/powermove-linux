//! Linux per-thread retired hardware instruction counter via `perf_event_open(2)`.
//!
//! Mirrors macOS `thread_selfcounts(1, ...)` in `ui_latency_bench.rs`:
//! opens one `PERF_TYPE_HARDWARE` / `PERF_COUNT_HW_INSTRUCTIONS` descriptor
//! per thread (`pid = 0`, `cpu = -1`, `exclude_kernel = 1`, `exclude_hv = 1`)
//! and reads retired user-space instructions with a single 8-byte `read(2)`.
//! Returns `None` when the kernel denies PMU access (`perf_event_paranoid`),
//! when no hardware PMU is exposed (some VMs), or if the reading is zero.

#[cfg(target_os = "linux")]
mod linux_perf {
    use std::cell::RefCell;
    use std::os::fd::RawFd;

    pub(super) const PERF_TYPE_HARDWARE: u32 = 0;
    pub(super) const PERF_COUNT_HW_INSTRUCTIONS: u64 = 1;
    pub(super) const PERF_ATTR_SIZE_VER0: u32 = 64;
    pub(super) const PERF_FLAG_FD_CLOEXEC: libc::c_ulong = 1 << 3;
    /// Bit 5 (`exclude_kernel`) | Bit 6 (`exclude_hv`) in `perf_event_attr` flags.
    pub(super) const EXCLUDE_KERNEL_AND_HV: u64 = (1 << 5) | (1 << 6);

    /// ABI-compatible prefix (`PERF_ATTR_SIZE_VER0`, 64 bytes) of Linux's
    /// `struct perf_event_attr`. The kernel zero-extends fields beyond `size`.
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub(super) struct PerfEventAttr {
        pub type_: u32,
        pub size: u32,
        pub config: u64,
        pub sample_period_or_freq: u64,
        pub sample_type: u64,
        pub read_format: u64,
        pub flags: u64,
        pub wakeup_events_or_watermark: u32,
        pub bp_type: u32,
        pub bp_addr_or_config1: u64,
    }

    impl PerfEventAttr {
        pub(super) const fn hardware_instructions() -> Self {
            Self {
                type_: PERF_TYPE_HARDWARE,
                size: PERF_ATTR_SIZE_VER0,
                config: PERF_COUNT_HW_INSTRUCTIONS,
                sample_period_or_freq: 0,
                sample_type: 0,
                read_format: 0,
                flags: EXCLUDE_KERNEL_AND_HV,
                wakeup_events_or_watermark: 0,
                bp_type: 0,
                bp_addr_or_config1: 0,
            }
        }
    }

    struct ThreadCounter {
        fd: Result<RawFd, i32>,
    }

    impl ThreadCounter {
        fn open() -> Self {
            let attr = PerfEventAttr::hardware_instructions();
            // SAFETY: `attr` is a valid `PERF_ATTR_SIZE_VER0` struct for the duration of the syscall.
            let fd = unsafe {
                libc::syscall(
                    libc::SYS_perf_event_open,
                    &attr as *const PerfEventAttr,
                    0 as libc::pid_t,
                    -1 as libc::c_int,
                    -1 as libc::c_int,
                    PERF_FLAG_FD_CLOEXEC,
                )
            };
            if fd >= 0 {
                Self {
                    fd: Ok(fd as RawFd),
                }
            } else {
                let err = std::io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EINVAL);
                Self { fd: Err(err) }
            }
        }

        fn read(&self) -> Result<u64, i32> {
            let fd = self.fd?;
            let mut count: u64 = 0;
            // SAFETY: `count` is 8 writable bytes; `fd` is an open perf_event descriptor.
            let n = unsafe {
                libc::read(
                    fd,
                    (&mut count as *mut u64).cast::<libc::c_void>(),
                    std::mem::size_of::<u64>(),
                )
            };
            if n == std::mem::size_of::<u64>() as isize {
                Ok(count)
            } else {
                Err(std::io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EIO))
            }
        }
    }

    impl Drop for ThreadCounter {
        fn drop(&mut self) {
            if let Ok(fd) = self.fd {
                // SAFETY: `fd` is owned exclusively by this thread-local counter.
                unsafe {
                    libc::close(fd);
                }
            }
        }
    }

    thread_local! {
        static COUNTER: RefCell<Option<ThreadCounter>> = const { RefCell::new(None) };
    }

    pub fn read_thread_instructions() -> Result<u64, i32> {
        COUNTER.with(|slot| {
            let mut slot = slot.borrow_mut();
            let counter = slot.get_or_insert_with(ThreadCounter::open);
            counter.read()
        })
    }
}

/// Instructions this thread has retired; `None` where the counters are
/// unavailable or return zero (never fabricates a zero reading).
pub fn thread_instructions() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        linux_perf::read_thread_instructions()
            .ok()
            .filter(|&n| n > 0)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Diagnostic read returning either the retired instruction count or the raw
/// `errno` from `perf_event_open(2)` / `read(2)`.
pub fn thread_instructions_result() -> Result<u64, i32> {
    #[cfg(target_os = "linux")]
    {
        linux_perf::read_thread_instructions()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(libc::ENOSYS)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::linux_perf::*;
    use super::*;

    #[test]
    fn perf_event_attr_matches_kernel_ver0_abi() {
        assert_eq!(std::mem::size_of::<PerfEventAttr>(), PERF_ATTR_SIZE_VER0 as usize);
        let attr = PerfEventAttr::hardware_instructions();
        assert_eq!(attr.type_, PERF_TYPE_HARDWARE);
        assert_eq!(attr.size, PERF_ATTR_SIZE_VER0);
        assert_eq!(attr.config, PERF_COUNT_HW_INSTRUCTIONS);
        assert_eq!(attr.flags, EXCLUDE_KERNEL_AND_HV);
    }

    #[test]
    fn thread_instructions_is_monotonic_when_available_or_reports_errno() {
        match thread_instructions_result() {
            Ok(first) => {
                // Burn a small amount of user-space work so the retired counter advances.
                let mut acc = 0u64;
                for i in 0..10_000u64 {
                    acc = acc.wrapping_add(std::hint::black_box(i));
                }
                std::hint::black_box(acc);
                let second = thread_instructions().expect("available counter must return > 0");
                assert!(
                    second > first,
                    "retired instructions should advance after work: {first} -> {second}"
                );
            }
            Err(errno) => {
                assert!(
                    matches!(
                        errno,
                        libc::EACCES | libc::EPERM | libc::ENOENT | libc::ENODEV | libc::EOPNOTSUPP
                    ),
                    "unexpected perf_event_open errno: {errno}"
                );
                assert_eq!(
                    thread_instructions(),
                    None,
                    "unavailable counter must return None, never Some(0)"
                );
            }
        }
    }
}
