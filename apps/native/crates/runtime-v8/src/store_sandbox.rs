//! Confinement is applied after trusted V8 initialization, before extension input.
use crate::{Error, Result};
use serde_json::{Value, json};
pub const STORE_SEATBELT: &str = include_str!("../store.sb");
pub trait StoreSandbox {
    fn confine(&self) -> Result<Value>;
}
pub struct PlatformStoreSandbox;
#[cfg(all(feature = "macos-sandbox", target_os = "macos"))]
impl StoreSandbox for PlatformStoreSandbox {
    fn confine(&self) -> Result<Value> {
        use std::ffi::{CStr, CString};
        #[link(name = "sandbox")]
        unsafe extern "C" {
            fn sandbox_init(profile: *const i8, flags: u64, error: *mut *mut i8) -> i32;
            fn sandbox_free_error(error: *mut i8);
        }
        let profile = CString::new(STORE_SEATBELT).unwrap();
        let mut error = std::ptr::null_mut();
        // SAFETY: owned NUL-terminated profile and a valid out pointer.
        if unsafe { sandbox_init(profile.as_ptr(), 0, &mut error) } != 0 {
            let reason = if error.is_null() {
                "seatbelt failed".into()
            } else {
                // SAFETY: sandbox_init returned this C string; release with its matching API.
                let text = unsafe { CStr::from_ptr(error) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { sandbox_free_error(error) };
                text
            };
            return Err(Error::Host(reason));
        }
        Ok(json!({"platform":"macos", "seatbelt":true}))
    }
}

#[cfg(target_os = "linux")]
fn last_os_error() -> Error {
    Error::Host(std::io::Error::last_os_error().to_string())
}

/// Lower a resource soft limit without raising an already tighter limit.
/// Address-space limits are deliberately not used: V8 reserves very large
/// virtual regions even when its committed heap is small.
#[cfg(target_os = "linux")]
fn lower_rlimit(resource: libc::__rlimit_resource_t, ceiling: libc::rlim_t) -> Result<bool> {
    let mut current = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    // SAFETY: getrlimit writes a complete rlimit into this valid out pointer.
    if unsafe { libc::getrlimit(resource, current.as_mut_ptr()) } != 0 {
        return Err(last_os_error());
    }
    // SAFETY: getrlimit succeeded, so the pointee is initialized.
    let mut current = unsafe { current.assume_init() };
    if current.rlim_cur <= ceiling {
        return Ok(false);
    }
    current.rlim_cur = ceiling;
    // SAFETY: resource names one process limit and the structure is valid.
    if unsafe { libc::setrlimit(resource, &current) } != 0 {
        return Err(last_os_error());
    }
    Ok(true)
}

/// Best-effort Landlock confinement. With no path exceptions, a ruleset that
/// handles every filesystem operation supported by the running ABI denies all
/// filesystem access of those kinds after enforcement. This complements the
/// explicit syscall filter: Landlock covers LSM-mediated object access, while
/// seccomp covers socket/process/syscall entry points on kernels without LSM.
#[cfg(target_os = "linux")]
fn enforce_landlock() -> (bool, Option<i64>) {
    const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;
    const EXECUTE: u64 = 1 << 0;
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    const REMOVE_DIR: u64 = 1 << 4;
    const REMOVE_FILE: u64 = 1 << 5;
    const MAKE_CHAR: u64 = 1 << 6;
    const MAKE_DIR: u64 = 1 << 7;
    const MAKE_REG: u64 = 1 << 8;
    const MAKE_SOCK: u64 = 1 << 9;
    const MAKE_FIFO: u64 = 1 << 10;
    const MAKE_BLOCK: u64 = 1 << 11;
    const MAKE_SYM: u64 = 1 << 12;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;
    const ABI1: u64 = EXECUTE
        | WRITE_FILE
        | READ_FILE
        | READ_DIR
        | REMOVE_DIR
        | REMOVE_FILE
        | MAKE_CHAR
        | MAKE_DIR
        | MAKE_REG
        | MAKE_SOCK
        | MAKE_FIFO
        | MAKE_BLOCK
        | MAKE_SYM;
    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }
    // SAFETY: the version query is a null-pointer metadata call with no output object.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if abi < 0 {
        return (false, None);
    }
    let mut access = ABI1;
    if abi >= 2 {
        access |= REFER | TRUNCATE;
    }
    let attr = RulesetAttr {
        handled_access_fs: access,
    };
    // SAFETY: attr is a complete ruleset attribute of the size passed here.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr,
            std::mem::size_of::<RulesetAttr>(),
            0,
        )
    };
    if fd < 0 {
        return (false, Some(abi));
    }
    // SAFETY: fd is a valid Landlock ruleset descriptor; no memory is passed.
    let enforced = unsafe { libc::syscall(libc::SYS_landlock_restrict_self, fd, 0) } == 0;
    // SAFETY: fd is owned and closed exactly once.
    unsafe { libc::close(fd as libc::c_int) };
    (enforced, Some(abi))
}

/// Real Linux confinement: resource limits and no-new-privs are mandatory,
/// Landlock is best-effort for older kernels, and the seccomp filter explicitly
/// denies filesystem mutation/access, network creation, process execution and
/// namespace operations after trusted V8 initialization. It is deliberately not
/// a macOS seatbelt equivalence claim.
#[cfg(target_os = "linux")]
impl StoreSandbox for PlatformStoreSandbox {
    fn confine(&self) -> Result<Value> {
        let namespaces;
        // SAFETY: child-only setup; no pointers are passed to unshare/prctl.
        unsafe {
            namespaces =
                libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET | libc::CLONE_NEWNS) == 0;
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(last_os_error());
            }
        }
        let mut rlimits = serde_json::Map::new();
        for (name, resource, ceiling) in [
            ("core", libc::RLIMIT_CORE, 0),
            ("file_size", libc::RLIMIT_FSIZE, 0),
            ("memory_lock", libc::RLIMIT_MEMLOCK, 0),
            ("message_queue", libc::RLIMIT_MSGQUEUE, 0),
            ("realtime_priority", libc::RLIMIT_RTPRIO, 0),
            ("open_files", libc::RLIMIT_NOFILE, 256),
        ] {
            rlimits.insert(
                name.into(),
                json!({"ceiling":ceiling,"lowered":lower_rlimit(resource, ceiling)?}),
            );
        }
        let (landlock, landlock_abi) = enforce_landlock();
        fn stmt(code: u16, k: u32) -> libc::sock_filter {
            libc::sock_filter {
                code,
                jt: 0,
                jf: 0,
                k,
            }
        }
        let arch = if cfg!(target_arch = "x86_64") {
            0xc000003e
        } else if cfg!(target_arch = "aarch64") {
            0xc00000b7
        } else {
            return Err(Error::Invalid("Unsupported seccomp test architecture"));
        };
        let mut filter = vec![
            stmt(0x20, 4),
            libc::sock_filter {
                code: 0x15,
                jt: 1,
                jf: 0,
                k: arch,
            },
            stmt(0x06, 0x80000000),
            stmt(0x20, 0),
        ];
        // Deny the x32 syscall ABI as well as native syscall numbers.
        if cfg!(target_arch = "x86_64") {
            filter.extend([
                libc::sock_filter {
                    code: 0x45,
                    jt: 0,
                    jf: 1,
                    k: 0x40000000,
                },
                stmt(0x06, 0x80000000),
            ]);
        }
        for syscall in [
            libc::SYS_openat,
            libc::SYS_openat2,
            libc::SYS_socket,
            libc::SYS_connect,
            libc::SYS_bind,
            libc::SYS_listen,
            libc::SYS_execve,
            libc::SYS_execveat,
            libc::SYS_ptrace,
            libc::SYS_mount,
            libc::SYS_unshare,
            libc::SYS_setns,
            libc::SYS_unlinkat,
            libc::SYS_renameat,
            libc::SYS_renameat2,
            libc::SYS_mkdirat,
            libc::SYS_linkat,
            libc::SYS_symlinkat,
            libc::SYS_readlinkat,
        ] {
            filter.extend([
                libc::sock_filter {
                    code: 0x15,
                    jt: 0,
                    jf: 1,
                    k: syscall as u32,
                },
                stmt(0x06, 0x00050000 | libc::EPERM as u32),
            ]);
        }
        #[cfg(target_arch = "x86_64")]
        for syscall in [
            libc::SYS_open,
            libc::SYS_creat,
            libc::SYS_unlink,
            libc::SYS_rename,
            libc::SYS_mkdir,
            libc::SYS_rmdir,
            libc::SYS_link,
            libc::SYS_symlink,
            libc::SYS_readlink,
            libc::SYS_fork,
            libc::SYS_vfork,
        ] {
            filter.extend([
                libc::sock_filter {
                    code: 0x15,
                    jt: 0,
                    jf: 1,
                    k: syscall as u32,
                },
                stmt(0x06, 0x00050000 | libc::EPERM as u32),
            ]);
        }
        filter.push(stmt(0x06, 0x7fff0000));
        let program = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_mut_ptr(),
        };
        // SAFETY: kernel copies the bounded filter. TSYNC covers existing V8 workers.
        if unsafe { libc::syscall(libc::SYS_seccomp, 1, 1, &program) } != 0 {
            return Err(last_os_error());
        }
        Ok(
            json!({"platform":"linux","seccomp":true,"landlock":landlock,"landlock_abi":landlock_abi,"namespaces":namespaces,"rlimits":rlimits}),
        )
    }
}
#[cfg(not(any(
    target_os = "linux",
    all(feature = "macos-sandbox", target_os = "macos")
)))]
impl StoreSandbox for PlatformStoreSandbox {
    fn confine(&self) -> Result<Value> {
        Err(Error::Invalid("Unsupported Store platform"))
    }
}
