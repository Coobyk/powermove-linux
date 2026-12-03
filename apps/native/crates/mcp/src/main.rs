use pm_mcp::{Automation, McpSession, transport};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
fn main() {
    log_signal_senders();
    let result = std::thread::spawn(run).join().expect("MCP worker panicked");
    if let Err(e) = result {
        eprintln!("Powermove MCP: {e}");
        std::process::exit(1);
    }
}
/// Log which process sends this headless server SIGINT or SIGTERM on Linux.
/// The `SA_SIGINFO` handler receives the sender pid directly. It uses only
/// fixed buffers and kernel calls while it reads the sender's executable and
/// parent from `/proc`, so children do not inherit a blocked signal mask the
/// way they would with a signalfd listener.
#[cfg(target_os = "linux")]
mod signal_report {
    use std::sync::atomic::{AtomicBool, Ordering};

    static REPORTED: AtomicBool = AtomicBool::new(false);

    struct Buf<const N: usize> {
        bytes: [u8; N],
        len: usize,
    }
    impl<const N: usize> Buf<N> {
        fn new() -> Self {
            Self {
                bytes: [0; N],
                len: 0,
            }
        }
        fn byte(&mut self, byte: u8) {
            if self.len < N {
                self.bytes[self.len] = byte;
                self.len += 1;
            }
        }
        fn text(&mut self, text: &[u8]) {
            for byte in text {
                self.byte(*byte);
            }
        }
        fn number(&mut self, mut number: u32) {
            let mut digits = [0u8; 10];
            let mut len = 0;
            loop {
                digits[len] = b'0' + (number % 10) as u8;
                len += 1;
                number /= 10;
                if number == 0 {
                    break;
                }
            }
            while len != 0 {
                len -= 1;
                self.byte(digits[len]);
            }
        }
        fn as_bytes(&self) -> &[u8] {
            &self.bytes[..self.len.min(N)]
        }
    }

    fn proc_path(pid: u32, leaf: &str) -> Buf<96> {
        let mut path = Buf::new();
        path.text(b"/proc/");
        path.number(pid);
        path.byte(b'/');
        path.text(leaf.as_bytes());
        path.byte(0);
        path
    }

    /// The sender executable's symlink target, without allocation.
    fn exe_path(pid: u32) -> Buf<256> {
        let mut out = Buf::new();
        let path = proc_path(pid, "exe");
        // SAFETY: both buffers are fixed, writable storage. `readlink` does
        // not append a NUL, and the returned length selects the valid bytes.
        let len = unsafe {
            libc::readlink(
                path.bytes.as_ptr().cast(),
                out.bytes.as_mut_ptr().cast(),
                255,
            )
        };
        if len > 0 {
            out.len = len as usize;
        }
        out
    }

    /// `/proc/<pid>/stat`'s ppid field. The final close parenthesis bounds
    /// the parenthesized command, which may contain spaces or parentheses.
    fn parent_pid(pid: u32) -> Option<u32> {
        let path = proc_path(pid, "stat");
        // SAFETY: the path is NUL-terminated fixed storage.
        let fd = unsafe { libc::open(path.bytes.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let mut bytes = [0u8; 1024];
        // SAFETY: `bytes` is writable for its length and `fd` is open.
        let len = unsafe { libc::read(fd, bytes.as_mut_ptr().cast(), bytes.len()) };
        unsafe {
            libc::close(fd);
        }
        if len <= 0 {
            return None;
        }
        let bytes = &bytes[..len as usize];
        let close = bytes.iter().rposition(|byte| *byte == b')')?;
        let mut fields = bytes[close + 1..]
            .split(|byte| byte.is_ascii_whitespace())
            .filter(|part| !part.is_empty());
        fields.next()?; // state
        let ppid = fields.next()?;
        ppid.iter().try_fold(0u32, |value, digit| {
            if digit.is_ascii_digit() {
                value.checked_mul(10)?.checked_add(u32::from(digit - b'0'))
            } else {
                None
            }
        })
    }

    fn write_stderr(bytes: &[u8]) {
        let mut written = 0;
        while written < bytes.len() {
            // SAFETY: the bytes remain live for each synchronous write.
            let wrote = unsafe {
                libc::write(
                    libc::STDERR_FILENO,
                    bytes[written..].as_ptr().cast(),
                    bytes.len() - written,
                )
            };
            if wrote > 0 {
                written += wrote as usize;
            } else if wrote < 0 && unsafe { *libc::__errno_location() } == libc::EINTR {
                continue;
            } else {
                break;
            }
        }
    }

    /// Report and then restore the default disposition before re-raising, so
    /// the parent still observes termination by the original signal.
    unsafe extern "C" fn report(
        signal: libc::c_int,
        info: *mut libc::siginfo_t,
        _context: *mut libc::c_void,
    ) {
        if REPORTED.swap(true, Ordering::SeqCst) {
            unsafe { libc::_exit(128 + signal) };
        }
        // SAFETY: SA_SIGINFO supplies a valid siginfo for this handler.
        let sender = if info.is_null() {
            0
        } else {
            unsafe { (*info).si_pid() }
        };
        let mut out = Buf::<1536>::new();
        out.text(b"Powermove MCP: received signal ");
        out.number(signal as u32);
        if sender <= 0 {
            out.text(b" from the kernel or terminal\n");
        } else {
            let sender = sender as u32;
            out.text(b" from pid ");
            out.number(sender);
            out.text(b" (");
            let exe = exe_path(sender);
            if exe.len == 0 {
                out.text(b"unknown path");
            } else {
                out.text(exe.as_bytes());
            }
            out.text(b", parent ");
            if let Some(parent) = parent_pid(sender) {
                out.number(parent);
                out.text(b" (");
                let parent_exe = exe_path(parent);
                if parent_exe.len == 0 {
                    out.text(b"unknown path");
                } else {
                    out.text(parent_exe.as_bytes());
                }
                out.byte(b')');
            } else {
                out.text(b"unknown");
            }
            out.text(b")\n");
        }
        write_stderr(out.as_bytes());

        // SAFETY: restore the default disposition, unblock this signal in the
        // current thread, and re-raise it. If delivery still fails, preserve a
        // conventional shell signal status as a last resort.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            let mut set = std::mem::zeroed::<libc::sigset_t>();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, signal);
            libc::sigprocmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
            libc::raise(signal);
            libc::_exit(128 + signal);
        }
    }

    pub fn install() {
        unsafe {
            let mut action = std::mem::zeroed::<libc::sigaction>();
            if libc::sigemptyset(&mut action.sa_mask) != 0 {
                return;
            }
            action.sa_sigaction = report as usize;
            action.sa_flags = libc::SA_SIGINFO;
            libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
            libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
        }
    }
}

#[cfg(target_os = "linux")]
fn log_signal_senders() {
    signal_report::install();
}

#[cfg(not(target_os = "linux"))]
fn log_signal_senders() {}

fn run() -> pm_mcp::Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from)
    };
    let profile = value("--profile").ok_or_else(|| {
        pm_mcp::Error::invalid(
            "Supply --profile /absolute/isolated-native-profile; no user profile is discovered",
        )
    })?;
    if args.iter().any(|a| a == "--powermove-mcp") {
        let run = value("--agent-run").map(|p| p.to_string_lossy().into_owned());
        return transport::proxy_stdio(&profile, run);
    }
    let exports = value("--exports").unwrap_or_else(|| profile.join("exports"));
    let host = Arc::new(Mutex::new(Automation::new(profile.clone(), exports)?));
    let server = if args.iter().any(|a| a == "--listen") {
        Some(transport::LoopbackServer::start_unix(
            &profile,
            host.clone(),
        )?)
    } else {
        None
    };
    let result = if server.is_some() {
        pm_mcp::aero_rpc::serve(
            std::io::BufReader::new(std::io::stdin()),
            std::io::stdout().lock(),
            host.clone(),
            profile,
        )
    } else {
        transport::serve_stdio(
            std::io::stdin().lock(),
            std::io::stdout().lock(),
            McpSession::new(host.clone()),
        )
    };
    drop(server);
    result.and_then(|()| host.lock().unwrap().close_headless())
}
