//! Memory and CPU of a process for the NFR harnesses (`term_nfr.rs`, `memory.rs`), per OS.
//!
//! Include it with `#[path = "common/proc_stats.rs"] mod proc_stats;`. The two tests share this
//! one reader, so the Unix and Windows ways are not repeated in each.
//!
//! - Unix: RSS from `/proc/<pid>/status` (Linux) or `ps -o rss=` (macOS); CPU from `getrusage`
//!   (this process only).
//! - Windows: `GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX`: `WorkingSetSize` is the
//!   RSS-equivalent, `PrivateUsage` is reported too) and `GetProcessTimes` (user plus kernel),
//!   on `GetCurrentProcess` for this process or on an `OpenProcess` handle for a child pid.

/// What one reading holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcStats {
    /// Resident set size in KiB (Windows: the working set).
    pub rss_kib: u64,
    /// Windows only: private bytes (`PrivateUsage`) in KiB; `None` elsewhere.
    pub private_kib: Option<u64>,
    /// User plus kernel CPU time in milliseconds.
    pub cpu_ms: u64,
}

/// The reading for this process.
pub fn own() -> ProcStats {
    stats_of(std::process::id())
}

/// The reading for process `pid`. On Unix only this process's CPU time is known (`getrusage`),
/// so another pid reads 0 CPU there.
pub fn stats_of(pid: u32) -> ProcStats {
    imp::stats_of(pid)
}

#[cfg(unix)]
mod imp {
    use super::ProcStats;

    pub fn stats_of(pid: u32) -> ProcStats {
        ProcStats { rss_kib: rss_kib(pid), private_kib: None, cpu_ms: if pid == std::process::id() { self_cpu_ms() } else { 0 } }
    }

    fn rss_kib(pid: u32) -> u64 {
        if let Ok(s) = std::fs::read_to_string(format!("/proc/{pid}/status")) {
            for line in s.lines() {
                if let Some(v) = line.strip_prefix("VmRSS:") {
                    return v.trim().trim_end_matches("kB").trim().parse().expect("VmRSS number");
                }
            }
        }
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .expect("ps available");
        String::from_utf8_lossy(&out.stdout).trim().parse().expect("ps rss number")
    }

    fn self_cpu_ms() -> u64 {
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
        let tv = |t: libc::timeval| t.tv_sec as u64 * 1000 + t.tv_usec as u64 / 1000;
        tv(ru.ru_utime) + tv(ru.ru_stime)
    }
}

#[cfg(windows)]
mod imp {
    use super::ProcStats;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    /// A FILETIME is a count of 100 ns ticks.
    fn ms(t: FILETIME) -> u64 {
        ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) / 10_000
    }

    pub fn stats_of(pid: u32) -> ProcStats {
        unsafe {
            let own = pid == std::process::id();
            let handle: HANDLE = if own { GetCurrentProcess() } else { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            assert!(!handle.is_null(), "OpenProcess({pid}) failed: {}", std::io::Error::last_os_error());

            let mut mem: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
            mem.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            let mem_ok = GetProcessMemoryInfo(handle, (&mut mem as *mut PROCESS_MEMORY_COUNTERS_EX).cast(), mem.cb);
            let mem_err = std::io::Error::last_os_error();

            let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
            let times_ok = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
            let times_err = std::io::Error::last_os_error();

            if !own {
                CloseHandle(handle);
            }
            assert!(mem_ok != 0, "GetProcessMemoryInfo({pid}) failed: {mem_err}");
            assert!(times_ok != 0, "GetProcessTimes({pid}) failed: {times_err}");
            ProcStats {
                rss_kib: mem.WorkingSetSize as u64 / 1024,
                private_kib: Some(mem.PrivateUsage as u64 / 1024),
                cpu_ms: ms(kernel) + ms(user),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_has_resident_memory() {
        let s = stats_of(std::process::id());
        assert!(s.rss_kib > 0, "{s:?}");
        assert_eq!(s.private_kib.is_some(), cfg!(windows));
        assert!(own().rss_kib > 0);
    }

    #[test]
    fn cpu_time_grows_with_work() {
        let before = own().cpu_ms;
        let mut x = 0u64;
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_millis(300) {
            x = std::hint::black_box(x.wrapping_add(1));
        }
        let after = own().cpu_ms;
        assert!(after > before, "cpu {before} -> {after}");
    }

    #[test]
    fn a_child_process_can_be_read() {
        let mut cmd = if cfg!(windows) {
            let mut c = std::process::Command::new("ping");
            c.args(["-n", "4", "127.0.0.1"]);
            c
        } else {
            let mut c = std::process::Command::new("sleep");
            c.arg("3");
            c
        };
        let mut child = cmd.stdout(std::process::Stdio::null()).spawn().expect("spawn a child");
        let s = stats_of(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(s.rss_kib > 0, "{s:?}");
    }
}
