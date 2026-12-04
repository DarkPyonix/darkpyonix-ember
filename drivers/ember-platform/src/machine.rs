//! What the OS tells about this machine for the monitor sheet (SPEC `FR-X7`, `FR-D3`): the OS
//! name and version, a process's energy counter and the GPU counters. ember-node's `metrics`
//! turns them into a sample.
//!
//! - OS name and version: `/usr/bin/sw_vers` on macOS, `/etc/os-release` (else
//!   `/usr/lib/os-release`) on Linux, nothing elsewhere ([`os_name_version`]).
//! - Process energy: macOS only, `proc_pid_rusage` with the `rusage_info_v6` flavor
//!   (`ri_energy_nj`, nanojoules, in the SDK header `sys/resource.h`) ([`process_energy_nj`]).
//!   [`PROCESS_ENERGY`] says whether this build has a reader.
//! - GPU: Linux only, the AMDGPU driver's sysfs counters under `/sys/class/drm` ([`amd_gpus`]).
//! - Fans: Linux only, the hwmon sysfs interface under `/sys/class/hwmon` ([`fans`], `FR-X7c`).

use std::io;
use std::path::Path;

use crate::os;

/// Whether [`process_energy_nj`] reads anything on this build (macOS).
pub const PROCESS_ENERGY: bool = os::CURRENT.is_macos();

/// The OS name and version of this computer, where the driver knows how to read them.
pub fn os_name_version() -> (Option<String>, Option<String>) {
    match os::current() {
        os::Os::MacOs => (sw_vers("-productName"), sw_vers("-productVersion")),
        os::Os::Linux => std::fs::read_to_string("/etc/os-release")
            .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
            .map(|t| os_release(&t))
            .unwrap_or((None, None)),
        _ => (None, None),
    }
}

/// `NAME` and `VERSION_ID` (else `VERSION`) of an `os-release` file, unquoted; an empty value
/// is `None`.
pub fn os_release(text: &str) -> (Option<String>, Option<String>) {
    let field = |key: &str| {
        text.lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix(key)
                    .and_then(|rest| rest.strip_prefix('='))
            })
            .map(|v| {
                v.trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .trim()
                    .to_string()
            })
            .filter(|v| !v.is_empty())
    };
    (
        field("NAME"),
        field("VERSION_ID").or_else(|| field("VERSION")),
    )
}

/// First line of `/usr/bin/sw_vers <arg>` (a fixed path, as `envinfo` runs it).
fn sw_vers(arg: &str) -> Option<String> {
    let out = std::process::Command::new("/usr/bin/sw_vers")
        .arg(arg)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next().unwrap_or("").trim().to_string();
    (!line.is_empty()).then_some(line)
}

/// The energy counter of a process in nanojoules. `Unsupported` where [`PROCESS_ENERGY`] is
/// false; the OS error for a pid that does not exist or that the call is refused for.
pub fn process_energy_nj(pid: u32) -> io::Result<u64> {
    energy::read(pid)
}

#[cfg(target_os = "macos")]
mod energy {
    pub fn read(pid: u32) -> std::io::Result<u64> {
        // Field for field `struct rusage_info_v6` of the macOS SDK `sys/resource.h` (40 u64
        // before the energy counter at line 410, then 5 more and `ri_reserved[9]`). The `libc`
        // crate stops at `rusage_info_v4`, which has no energy counter.
        #[repr(C)]
        struct RusageInfoV6 {
            ri_uuid: [u8; 16],
            counters: [u64; 40],
            ri_energy_nj: u64,
            ri_penergy_nj: u64,
            tail: [u64; 5],
            ri_reserved: [u64; 9],
        }
        extern "C" {
            fn proc_pid_rusage(
                pid: libc::c_int,
                flavor: libc::c_int,
                buffer: *mut libc::c_void,
            ) -> libc::c_int;
        }
        const RUSAGE_INFO_V6: libc::c_int = 6;
        // SAFETY: an all-zero bit pattern is valid for this plain integer struct, and the call
        // writes at most one `rusage_info_v6` into the buffer we own.
        let mut info: RusageInfoV6 = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            proc_pid_rusage(
                pid as libc::c_int,
                RUSAGE_INFO_V6,
                &mut info as *mut _ as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info.ri_energy_nj)
    }
}

#[cfg(not(target_os = "macos"))]
mod energy {
    pub fn read(_pid: u32) -> std::io::Result<u64> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "no per-process energy API on this OS",
        ))
    }
}

/// One AMD GPU's counters from the AMDGPU driver's sysfs files. A counter the driver does not
/// expose (or exposes out of range) is `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct AmdGpu {
    /// The DRM card name, such as `card1`.
    pub card: String,
    /// Busy percent, 0 to 100 (`gpu_busy_percent`).
    pub utilization_percent: Option<f32>,
    /// VRAM size in bytes (`mem_info_vram_total`).
    pub memory_total_bytes: Option<u64>,
    /// VRAM in use in bytes (`mem_info_vram_used`).
    pub memory_used_bytes: Option<u64>,
}

/// The AMD GPUs of this computer, in card order; `None` where the driver has no GPU reader
/// (every OS but Linux). Reads only when called.
pub fn amd_gpus() -> Option<Vec<AmdGpu>> {
    os::current()
        .is_linux()
        .then(|| amd_gpus_at(Path::new("/sys/class/drm")))
}

/// The AMD GPUs under the DRM class directory `drm`, in card order. A card is listed when its
/// vendor is AMD (`0x1002`) and at least one counter reads.
pub fn amd_gpus_at(drm: &Path) -> Vec<AmdGpu> {
    let mut devices: Vec<_> = std::fs::read_dir(drm)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            // A connector such as card0-HDMI-A-1 belongs to a card, but is not a GPU.
            let index = name.strip_prefix("card")?.parse::<u32>().ok()?;
            let device = entry.path().join("device");
            let read = |name| std::fs::read_to_string(device.join(name)).ok();
            if read("vendor")?.trim() != "0x1002" {
                return None;
            }
            let counter = |name| read(name)?.trim().parse::<u64>().ok();
            // The driver documents this as a percent, and the two VRAM counters as bytes.
            let utilization_percent = counter("gpu_busy_percent")
                .filter(|n| *n <= 100)
                .map(|n| n as f32);
            let memory_total_bytes = counter("mem_info_vram_total");
            let memory_used_bytes = counter("mem_info_vram_used");
            if utilization_percent.is_none()
                && memory_total_bytes.is_none()
                && memory_used_bytes.is_none()
            {
                return None;
            }
            Some((
                index,
                AmdGpu {
                    card: name.to_string(),
                    utilization_percent,
                    memory_total_bytes,
                    memory_used_bytes,
                },
            ))
        })
        .collect();
    devices.sort_by_key(|(index, _)| *index);
    devices.into_iter().map(|(_, device)| device).collect()
}

/// One fan's speed from the hwmon sysfs interface.
#[derive(Debug, Clone, PartialEq)]
pub struct Fan {
    /// `fan<N>_label`, else the chip's `name` and N, else `fan<N>`.
    pub label: String,
    /// Revolutions per minute (`fan<N>_input`).
    pub rpm: u32,
}

/// The fans of this computer; `None` where the driver has no fan reader (every OS but Linux:
/// macOS and Windows offer no fan reading to an unprivileged process through a public interface).
pub fn fans() -> Option<Vec<Fan>> {
    os::current()
        .is_linux()
        .then(|| fans_at(Path::new("/sys/class/hwmon")))
}

/// Every `fan<N>_input` (RPM) under a hwmon class directory, in the kernel's hwmon sysfs
/// interface: `hwmon<M>/fan<N>_input`, labelled by `fan<N>_label`, else by the chip's `name` and N.
/// An input that cannot be read or parsed is left out. Ordered by hwmon index, then fan index.
pub fn fans_at(hwmon: &Path) -> Vec<Fan> {
    let mut out: Vec<(u32, u32, Fan)> = Vec::new();
    for entry in std::fs::read_dir(hwmon)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
    {
        let dir_name = entry.file_name();
        let Some(m) = dir_name
            .to_str()
            .and_then(|n| n.strip_prefix("hwmon"))
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let dir = entry.path();
        let chip = std::fs::read_to_string(dir.join("name"))
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        for file in std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
        {
            let file_name = file.file_name();
            let Some(n) = file_name
                .to_str()
                .and_then(|f| f.strip_prefix("fan"))
                .and_then(|f| f.strip_suffix("_input"))
                .and_then(|f| f.parse::<u32>().ok())
            else {
                continue;
            };
            let Some(rpm) = std::fs::read_to_string(file.path())
                .ok()
                .and_then(|t| t.trim().parse::<u32>().ok())
            else {
                continue;
            };
            let label = std::fs::read_to_string(dir.join(format!("fan{n}_label")))
                .ok()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| match &chip {
                    Some(c) => format!("{c} fan{n}"),
                    None => format!("fan{n}"),
                });
            out.push((m, n, Fan { label, rpm }));
        }
    }
    out.sort_by_key(|(m, n, _)| (*m, *n));
    out.into_iter().map(|(_, _, f)| f).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_x7_os_release_gives_name_and_version() {
        let text = "PRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nNAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nVERSION=\"24.04.1 LTS (Noble Numbat)\"\nID=ubuntu\n";
        assert_eq!(
            os_release(text),
            (Some("Ubuntu".into()), Some("24.04".into()))
        );
        // No VERSION_ID (a rolling release): VERSION, else nothing.
        assert_eq!(
            os_release("NAME=Arch Linux\nVERSION=rolling\n"),
            (Some("Arch Linux".into()), Some("rolling".into()))
        );
        assert_eq!(
            os_release("NAME='Alpine Linux'\n"),
            (Some("Alpine Linux".into()), None)
        );
        // PRETTY_NAME and VERSION_CODENAME are not NAME or VERSION.
        assert_eq!(
            os_release("PRETTY_NAME=x\nVERSION_CODENAME=noble\n"),
            (None, None)
        );
        assert_eq!(os_release("NAME=\"\"\n"), (None, None));
    }

    #[test]
    fn fr_x7_this_computer_names_its_os_where_the_driver_reads_it() {
        let (name, _) = os_name_version();
        if os::CURRENT.is_macos() || os::CURRENT.is_linux() {
            assert!(name.as_deref().is_some_and(|n| !n.is_empty()), "{name:?}");
        } else {
            assert_eq!(name, None);
        }
    }

    #[test]
    fn fr_x7_amdgpu_counters_are_read_from_sysfs() {
        let drm = tempfile::tempdir().unwrap();
        let device = drm.path().join("card1/device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("vendor"), "0x1002\n").unwrap();
        std::fs::write(device.join("gpu_busy_percent"), "41\n").unwrap();
        std::fs::write(device.join("mem_info_vram_total"), "8388608\n").unwrap();
        std::fs::write(device.join("mem_info_vram_used"), "2097152\n").unwrap();
        // A connector and another vendor's card are not GPUs here.
        std::fs::create_dir_all(drm.path().join("card1-HDMI-A-1")).unwrap();
        let other = drm.path().join("card0/device");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("vendor"), "0x10de\n").unwrap();
        std::fs::write(other.join("gpu_busy_percent"), "5\n").unwrap();

        let gpus = amd_gpus_at(drm.path());
        assert_eq!(
            gpus,
            [AmdGpu {
                card: "card1".into(),
                utilization_percent: Some(41.0),
                memory_total_bytes: Some(8 * 1024 * 1024),
                memory_used_bytes: Some(2 * 1024 * 1024),
            }]
        );
        std::fs::write(device.join("gpu_busy_percent"), "55\n").unwrap();
        assert_eq!(amd_gpus_at(drm.path())[0].utilization_percent, Some(55.0));
    }

    #[test]
    fn fr_x7_unavailable_amdgpu_counters_remain_unknown() {
        let drm = tempfile::tempdir().unwrap();
        let device = drm.path().join("card0/device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("vendor"), "0x1002").unwrap();
        std::fs::write(device.join("gpu_busy_percent"), "101").unwrap();
        assert!(
            amd_gpus_at(drm.path()).is_empty(),
            "an out-of-range percent alone is no counter"
        );

        std::fs::write(device.join("mem_info_vram_total"), "4096").unwrap();
        let gpus = amd_gpus_at(drm.path());
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].utilization_percent, None);
        assert_eq!(gpus[0].memory_total_bytes, Some(4096));
        assert_eq!(gpus[0].memory_used_bytes, None);
        assert!(amd_gpus_at(&drm.path().join("missing")).is_empty());
    }

    #[test]
    fn fr_x7_gpus_are_read_on_linux_only() {
        assert_eq!(amd_gpus().is_some(), os::CURRENT.is_linux());
    }

    #[test]
    fn fr_x7_process_energy_reads_this_process_where_supported() {
        let pid = std::process::id();
        if !PROCESS_ENERGY {
            let e = process_energy_nj(pid).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::Unsupported);
            return;
        }
        let first = process_energy_nj(pid).expect("proc_pid_rusage on the current process");
        let at = std::time::Instant::now();
        let mut x = 0u64;
        while at.elapsed() < std::time::Duration::from_millis(300) {
            x = std::hint::black_box(x.wrapping_add(1));
        }
        let second = process_energy_nj(pid).expect("a second reading");
        assert!(
            second >= first,
            "the counter does not go down for a live process"
        );
        // A pid that does not exist is an error, not a value.
        assert!(process_energy_nj(u32::MAX >> 1).is_err());
    }

    #[test]
    fn fr_x7c_hwmon_fans_give_rpm_and_label() {
        let root = tempfile::tempdir().unwrap();
        let h1 = root.path().join("hwmon1");
        let h0 = root.path().join("hwmon0");
        std::fs::create_dir_all(&h1).unwrap();
        std::fs::create_dir_all(&h0).unwrap();
        std::fs::write(h0.join("name"), "nct6775\n").unwrap();
        std::fs::write(h0.join("fan2_input"), "1180\n").unwrap();
        std::fs::write(h0.join("fan1_input"), "950\n").unwrap();
        std::fs::write(h0.join("fan1_label"), "CPU Fan\n").unwrap();
        // Unreadable values are left out, and other files are not fans.
        std::fs::write(h0.join("fan3_input"), "n/a\n").unwrap();
        std::fs::write(h0.join("temp1_input"), "41000\n").unwrap();
        std::fs::write(h1.join("fan1_input"), "2400\n").unwrap();
        // A directory that is not `hwmon<N>` is skipped.
        std::fs::create_dir_all(root.path().join("other")).unwrap();
        std::fs::write(root.path().join("other/fan1_input"), "1\n").unwrap();

        assert_eq!(
            fans_at(root.path()),
            vec![
                Fan {
                    label: "CPU Fan".into(),
                    rpm: 950
                },
                Fan {
                    label: "nct6775 fan2".into(),
                    rpm: 1180
                },
                Fan {
                    label: "fan1".into(),
                    rpm: 2400
                },
            ]
        );
    }

    #[test]
    fn fr_x7c_no_hwmon_gives_no_fans() {
        let root = tempfile::tempdir().unwrap();
        assert!(fans_at(root.path()).is_empty());
        assert!(fans_at(&root.path().join("missing")).is_empty());
        assert_eq!(fans().is_some(), os::current().is_linux());
    }
}
