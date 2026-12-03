//! The machine's facts for the super properties and the performance summary,
//! read on the telemetry thread.

#[cfg(target_os = "macos")]
fn sysctl_string(name: &str) -> Option<String> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut len = 0usize;
    // SAFETY: a size query, then a read into a buffer of that size.
    unsafe {
        if libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        let mut buf = vec![0u8; len];
        if libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        buf.truncate(len);
        let s = String::from_utf8_lossy(&buf)
            .trim_end_matches('\0')
            .trim()
            .to_owned();
        (!s.is_empty()).then_some(s)
    }
}

#[cfg(target_os = "macos")]
fn sysctl_u64(name: &str) -> Option<u64> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut value = 0u64;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: reads one integer into `value`.
    let ok = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut u64).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) == 0
    };
    ok.then_some(value)
}

/// The first `key:` value of `/proc/<pid>/status` or `/proc/meminfo`, in the
/// file's own unit (kB for memory counters).
#[cfg(not(target_os = "macos"))]
fn proc_kb(path: &str, key: &str) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            let value: u64 = rest
                .trim_start_matches(':')
                .split_whitespace()
                .next()?
                .parse()
                .ok()?;
            return Some(value);
        }
    }
    None
}

/// `model name` of the first processor in `/proc/cpuinfo`.
#[cfg(not(target_os = "macos"))]
fn proc_cpu_model() -> Option<String> {
    let text = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("model name") {
            let name = rest.trim_start_matches(':').trim();
            if !name.is_empty() {
                return Some(name.to_owned());
            }
        }
    }
    None
}

/// `NAME` and `VERSION_ID` of `/etc/os-release`, quotes removed.
#[cfg(not(target_os = "macos"))]
fn os_release() -> (Option<String>, Option<String>) {
    let Ok(text) = std::fs::read_to_string("/etc/os-release") else {
        return (None, None);
    };
    let mut name = None;
    let mut version = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"').to_owned();
        match key {
            "NAME" => name = Some(value),
            "VERSION_ID" => version = Some(value),
            _ => {}
        }
    }
    (name, version)
}

pub fn chip() -> String {
    #[cfg(target_os = "macos")]
    {
        sysctl_string("machdep.cpu.brand_string").unwrap_or_else(|| "unknown".into())
    }
    #[cfg(not(target_os = "macos"))]
    {
        proc_cpu_model().unwrap_or_else(|| "unknown".into())
    }
}

pub fn ram_bytes() -> u64 {
    #[cfg(target_os = "macos")]
    {
        sysctl_u64("hw.memsize").unwrap_or(0)
    }
    #[cfg(not(target_os = "macos"))]
    {
        proc_kb("/proc/meminfo", "MemTotal").unwrap_or(0) * 1024
    }
}

/// e.g. "26.1" on macOS, "Ubuntu 24.04" on Linux.
pub fn macos_version() -> String {
    #[cfg(target_os = "macos")]
    {
        let v = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
        format!("{}.{}", v.majorVersion, v.minorVersion)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let (name, version) = os_release();
        match (name, version) {
            (Some(name), Some(version)) => format!("{name} {version}"),
            (Some(name), None) => name,
            _ => std::fs::read_to_string("/proc/sys/kernel/osrelease")
                .map(|s| s.trim().to_owned())
                .unwrap_or_else(|_| "unknown".into()),
        }
    }
}

/// The language and region codes only (e.g. "en", "US").
pub fn locale() -> (String, String) {
    #[cfg(target_os = "macos")]
    {
        let locale = objc2_foundation::NSLocale::currentLocale();
        let language = locale.languageCode().to_string();
        let region = locale
            .regionCode()
            .map(|r| r.to_string())
            .unwrap_or_default();
        (language, region)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // LC_ALL wins over LANG; "C"/"POSIX" carry no language or region.
        let raw = ["LC_ALL", "LANG"]
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|v| !v.is_empty());
        let Some(raw) = raw else {
            return (String::new(), String::new());
        };
        let locale = raw.split('.').next().unwrap_or_default();
        if matches!(locale, "C" | "POSIX") {
            return (String::new(), String::new());
        }
        // "en_US.UTF-8" and "en-US" both give ("en", "US").
        let mut parts = locale.split(['_', '-']);
        let language = parts.next().unwrap_or_default().to_owned();
        let region = parts.next().unwrap_or_default().to_owned();
        (language, region)
    }
}

/// This process's resident set, bytes.
pub fn footprint() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        // SAFETY: fills `info` for this process.
        let ok = unsafe {
            libc::proc_pid_rusage(
                libc::getpid(),
                libc::RUSAGE_INFO_V4,
                (&mut info as *mut libc::rusage_info_v4).cast(),
            ) == 0
        };
        if ok { info.ri_phys_footprint } else { 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        proc_kb("/proc/self/status", "VmRSS").unwrap_or(0) * 1024
    }
}

/// 0 nominal … 3 critical.
pub fn thermal_state() -> u8 {
    #[cfg(target_os = "macos")]
    {
        objc2_foundation::NSProcessInfo::processInfo()
            .thermalState()
            .0
            .clamp(0, 3) as u8
    }
    #[cfg(not(target_os = "macos"))]
    {
        // The hottest thermal zone, in millidegrees Celsius; without zones
        // there is nothing to report.
        let Ok(zones) = std::fs::read_dir("/sys/class/thermal") else {
            return 0;
        };
        let mut hottest = 0i64;
        for zone in zones.flatten() {
            if !zone
                .file_name()
                .to_string_lossy()
                .starts_with("thermal_zone")
            {
                continue;
            }
            if let Ok(temp) = std::fs::read_to_string(zone.path().join("temp"))
                && let Ok(millideg) = temp.trim().parse::<i64>()
            {
                hottest = hottest.max(millideg);
            }
        }
        match hottest / 1000 {
            t if t >= 90 => 3,
            t if t >= 80 => 2,
            t if t >= 70 => 1,
            _ => 0,
        }
    }
}

#[cfg(target_os = "macos")]
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPSCopyPowerSourcesInfo() -> *const std::ffi::c_void;
    fn IOPSGetProvidingPowerSourceType(
        snapshot: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;
}
#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const std::ffi::c_void);
    fn CFStringGetCString(
        s: *const std::ffi::c_void,
        buf: *mut i8,
        len: isize,
        encoding: u32,
    ) -> u8;
}

/// Running on battery power now.
pub fn on_battery() -> bool {
    #[cfg(target_os = "macos")]
    // SAFETY: the snapshot is released after its (non-owned) type string is
    // copied out.
    unsafe {
        let snapshot = IOPSCopyPowerSourcesInfo();
        if snapshot.is_null() {
            return false;
        }
        let kind = IOPSGetProvidingPowerSourceType(snapshot);
        let mut buf = [0i8; 64];
        let ok =
            !kind.is_null() && CFStringGetCString(kind, buf.as_mut_ptr(), 64, 0x0800_0100) != 0;
        CFRelease(snapshot);
        ok && std::ffi::CStr::from_ptr(buf.as_ptr()).to_bytes() == b"Battery Power"
    }
    #[cfg(not(target_os = "macos"))]
    {
        // A battery supply reporting "Discharging".
        let Ok(supplies) = std::fs::read_dir("/sys/class/power_supply") else {
            return false;
        };
        supplies.flatten().any(|supply| {
            let is_battery = std::fs::read_to_string(supply.path().join("type"))
                .is_ok_and(|kind| kind.trim() == "Battery");
            is_battery
                && std::fs::read_to_string(supply.path().join("status"))
                    .is_ok_and(|status| status.trim() == "Discharging")
        })
    }
}

/// When this process started (seconds since 1970).
pub fn process_start() -> Option<f64> {
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: fills `info` for this process.
        let n = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        (n == size).then(|| info.pbi_start_tvsec as f64 + info.pbi_start_tvusec as f64 / 1e6)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // `/proc/self/stat` field 22 is the start time in clock ticks since
        // boot; the fields after the last ')' start at field 3, so it is
        // index 19 there.
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        let rest = stat.rsplit_once(')')?.1;
        let ticks: u64 = rest.split_whitespace().nth(19)?.parse().ok()?;
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        if hz <= 0. {
            return None;
        }
        let uptime: f64 = std::fs::read_to_string("/proc/uptime")
            .ok()?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64();
        Some(now - uptime + ticks as f64 / hz)
    }
}

/// When the machine last started (seconds since 1970).
pub fn boot_time() -> Option<f64> {
    #[cfg(target_os = "macos")]
    {
        let mut tv: libc::timeval = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::timeval>();
        let name = c"kern.boottime";
        // SAFETY: reads one timeval.
        let ok = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&mut tv as *mut libc::timeval).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) == 0
        };
        ok.then(|| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        stat.lines()
            .find_map(|line| line.strip_prefix("btime "))
            .and_then(|value| value.trim().parse::<f64>().ok())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_machine_answers() {
        assert!(super::ram_bytes() > 1 << 30);
        assert_ne!(super::chip(), "unknown");
        assert!(super::macos_version().contains('.'));
        assert!(super::footprint() > 0);
        let start = super::process_start().unwrap();
        assert!(start > super::boot_time().unwrap());
        let _ = (super::on_battery(), super::thermal_state(), super::locale());
    }
}
