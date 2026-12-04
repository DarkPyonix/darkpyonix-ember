//! Computer metrics for the monitor sheet (SPEC FR-X7, FR-L21).
//!
//! One call to [`sample`] returns the CPU per core, memory, disks, network counters,
//! temperatures and the busiest processes, read through the `sysinfo` crate (macOS and Linux).
//! A metric the OS does not expose is `None` or an empty list. Linux reads the AMDGPU driver's
//! sysfs counters when available. GPU and temperature reads run only while serving a sample
//! request, which the monitor sends while it is open.
//!
//! The sampler keeps one `sysinfo` state between calls, because CPU percent is the change
//! since the previous refresh. The first call primes it and waits the minimum interval.
//!
//! The chip (the CPU brand `sysinfo` reads) and the OS name and version are read once, when
//! the sampler starts (#389). The OS name and version, process energy and GPU counters come
//! from the platform driver ([`ember_platform::machine`]: `sw_vers` or `os-release`,
//! `proc_pid_rusage` on macOS, AMDGPU sysfs on Linux). Power is a rate, so the sampler keeps
//! each pid's last energy reading and reports watts from the change between two samples; a
//! pid's first sample, a counter that went down, and a process the call is refused for
//! (another user's) stay `None`. Without an energy reader every process keeps `None` and the
//! sample says why ([`POWER_UNAVAILABLE`]).
//!
//! Fans (FR-X7c) come from the platform driver too ([`ember_platform::machine::fans`]: the hwmon
//! sysfs interface on Linux); elsewhere there are none and the sample says why
//! ([`FANS_UNAVAILABLE`]). [`health`] is the node's health answer with its OS and kinds of work
//! (FR-X10a).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use sysinfo::{Components, Disks, Networks, ProcessesToUpdate, System, MINIMUM_CPU_UPDATE_INTERVAL};

use ember_network::node_proto::*;

pub const DEFAULT_TOP: usize = 20;
pub const MAX_TOP: usize = 200;

/// Why the GPU list is empty.
pub const GPU_UNAVAILABLE: &str =
    "GPU metrics are not collected: no verified GPU API on this node";

/// Why every process's power is empty on an OS with no per-process energy API.
pub const POWER_UNAVAILABLE: &str =
    "process power is not collected: no verified per-process energy API on this node";

/// Why no process has a power value yet on macOS: a rate needs two readings of a pid.
pub const POWER_WARMING_UP: &str =
    "process power needs two samples of a process; none has a rate yet";

/// Watts from two energy readings of one process: `prev_nj` (the earlier reading, if any),
/// `now_nj` and the nanoseconds between them. One nanojoule per nanosecond is one watt.
/// `None` for an unknown first reading, a counter that went down (a reset or a reused pid)
/// and no elapsed time.
pub fn watts_between(prev_nj: Option<u64>, now_nj: u64, elapsed_ns: u128) -> Option<f32> {
    let prev = prev_nj?;
    if now_nj < prev || elapsed_ns == 0 {
        return None;
    }
    let w = (now_nj - prev) as f64 / elapsed_ns as f64;
    w.is_finite().then_some(w as f32)
}

struct Sampler {
    /// The last energy reading per pid (macOS), with when it was taken.
    energy: HashMap<u32, (u64, Instant)>,
    sys: System,
    chip: Option<String>,
    os_name: Option<String>,
    os_version: Option<String>,
}

/// A processor name with its runs of spaces folded to one (Intel brands pad with spaces);
/// `None` when nothing is left.
pub fn chip_name(brand: &str) -> Option<String> {
    let name = brand.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

static SAMPLER: Mutex<Option<Sampler>> = Mutex::new(None);

/// The OS name and version, read once per process (the health answer is probed every 30 s).
static OS_ABOUT: std::sync::OnceLock<(Option<String>, Option<String>)> = std::sync::OnceLock::new();

/// The kinds of agent work ember-node takes (SPEC FR-X10a): Common Agent only. Computer Use,
/// Mobile Use and Browser Use are not built in the node.
pub const NODE_KINDS: &[NodeKind] = &[NodeKind::CommonAgent];

/// This node's health answer (SPEC FR-X10a): healthy, its version, what the computer is and the
/// kinds of work it takes.
pub fn health() -> Health {
    let (os_name, os_version) = OS_ABOUT.get_or_init(ember_platform::machine::os_name_version).clone();
    Health {
        ok: true,
        version: env!("CARGO_PKG_VERSION").into(),
        os: Some(std::env::consts::OS.to_string()),
        os_name,
        os_version,
        arch: Some(std::env::consts::ARCH.to_string()),
        kinds: NODE_KINDS.to_vec(),
    }
}

/// Why `fans` is empty on an OS where the node has no fan reading (FR-X7c).
pub const FANS_UNAVAILABLE: &str =
    "fan speed is not collected: this OS offers no fan reading to an unprivileged process through a public interface";

/// Why `fans` is empty on Linux with no readable `fan<N>_input`.
pub const FANS_NONE_ON_LINUX: &str = "no readable fan<N>_input under /sys/class/hwmon on this Linux node";

/// The fans of this computer and, when there are none, why (FR-X7c).
pub fn fan_report() -> (Vec<FanMetrics>, Option<String>) {
    match ember_platform::machine::fans() {
        None => (Vec::new(), Some(FANS_UNAVAILABLE.into())),
        Some(found) => {
            let fans: Vec<FanMetrics> = found.into_iter().map(|f| FanMetrics { label: f.label, rpm: f.rpm }).collect();
            let reason = fans.is_empty().then(|| FANS_NONE_ON_LINUX.to_string());
            (fans, reason)
        }
    }
}

/// Clamp a percent into 0 to 100, mapping NaN to 0.
pub fn clamp_percent(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(0.0, 100.0)
    }
}

/// Busiest first (CPU, then memory, then PID for a stable order), cut to `top`.
pub fn rank_processes(mut all: Vec<ProcessMetrics>, top: usize) -> Vec<ProcessMetrics> {
    all.sort_by(|a, b| {
        b.cpu_percent
            .partial_cmp(&a.cpu_percent)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.memory_bytes.cmp(&a.memory_bytes))
            .then(a.pid.cmp(&b.pid))
    });
    all.truncate(top);
    all
}

/// The GPU part of a sample, from the platform driver's reader.
pub fn gpu_report() -> GpuReport {
    gpu_report_from(ember_platform::machine::amd_gpus())
}

/// The GPU report for what the driver found: `None` (no reader on this OS) is
/// [`GPU_UNAVAILABLE`]; an empty list says no AMDGPU counters were readable.
pub fn gpu_report_from(found: Option<Vec<ember_platform::machine::AmdGpu>>) -> GpuReport {
    let Some(gpus) = found else {
        return GpuReport { devices: Vec::new(), reason: Some(GPU_UNAVAILABLE.into()) };
    };
    let reason = gpus.is_empty().then(|| "no readable AMDGPU counters on this Linux node".into());
    let devices = gpus
        .into_iter()
        .map(|g| GpuMetrics {
            name: format!("AMD GPU ({})", g.card),
            utilization_percent: g.utilization_percent,
            memory_total_bytes: g.memory_total_bytes,
            memory_used_bytes: g.memory_used_bytes,
        })
        .collect();
    GpuReport { devices, reason }
}

/// Why power is empty, `None` when some process has a value.
fn power_reason(any_power: bool) -> Option<String> {
    if any_power {
        None
    } else if ember_platform::machine::PROCESS_ENERGY {
        Some(POWER_WARMING_UP.into())
    } else {
        Some(POWER_UNAVAILABLE.into())
    }
}

/// Read one pid's energy, store it in `next` and return the watts since its reading in `prev`.
/// `None` without a reading (no energy API on this OS, or the call was refused).
fn process_power(pid: u32, prev: &HashMap<u32, (u64, Instant)>, next: &mut HashMap<u32, (u64, Instant)>) -> Option<f32> {
    if !ember_platform::machine::PROCESS_ENERGY {
        return None;
    }
    let nj = ember_platform::machine::process_energy_nj(pid).ok()?;
    let now = Instant::now();
    next.insert(pid, (nj, now));
    let (p_nj, p_at) = prev.get(&pid).copied()?;
    watts_between(Some(p_nj), nj, now.duration_since(p_at).as_nanos())
}

/// Take one sample. Blocks (the first call sleeps ~200 ms); call it from the blocking pool.
pub fn sample(top: usize) -> MetricsSample {
    let top = top.min(MAX_TOP);
    let mut guard = SAMPLER.lock().unwrap_or_else(|e| e.into_inner());
    let sampler = guard.get_or_insert_with(|| {
        let mut sys = System::new();
        sys.refresh_cpu_usage();
        sys.refresh_processes(ProcessesToUpdate::All, true);
        std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
        let chip = sys.cpus().first().and_then(|c| chip_name(c.brand()));
        let (os_name, os_version) = ember_platform::machine::os_name_version();
        Sampler { energy: HashMap::new(), sys, chip, os_name, os_version }
    });
    let sys = &mut sampler.sys;
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    sys.refresh_processes(ProcessesToUpdate::All, true);

    let cores: Vec<f32> = sys.cpus().iter().map(|c| clamp_percent(c.cpu_usage())).collect();
    let total_percent = if cores.is_empty() { None } else { Some(clamp_percent(sys.global_cpu_usage())) };
    let memory = (sys.total_memory() > 0).then(|| MemoryMetrics {
        total_bytes: sys.total_memory(),
        used_bytes: sys.used_memory(),
        swap_total_bytes: sys.total_swap(),
        swap_used_bytes: sys.used_swap(),
    });
    let disks = Disks::new_with_refreshed_list()
        .iter()
        .map(|d| DiskMetrics {
            name: d.name().to_string_lossy().into_owned(),
            mount: d.mount_point().to_string_lossy().into_owned(),
            total_bytes: d.total_space(),
            available_bytes: d.available_space(),
        })
        .collect();
    let network = Networks::new_with_refreshed_list()
        .iter()
        .map(|(name, d)| NetMetrics {
            interface: name.clone(),
            rx_bytes: d.total_received(),
            tx_bytes: d.total_transmitted(),
        })
        .collect();
    let temperatures = Components::new_with_refreshed_list()
        .iter()
        .filter_map(|c| c.temperature().map(|t| TempMetrics { label: c.label().to_string(), celsius: t }))
        .filter(|t| t.celsius.is_finite())
        .collect();
    let mut energy = HashMap::new();
    let all: Vec<ProcessMetrics> = sys
        .processes()
        .iter()
        .map(|(pid, p)| {
            let pid = pid.as_u32();
            ProcessMetrics {
                pid,
                name: p.name().to_string_lossy().into_owned(),
                cpu_percent: if p.cpu_usage().is_finite() { p.cpu_usage().max(0.0) } else { 0.0 },
                memory_bytes: p.memory(),
                power_watts: process_power(pid, &sampler.energy, &mut energy),
            }
        })
        .collect();
    // Pids that are gone drop out: only this sample's readings are kept.
    sampler.energy = energy;
    let any_power = all.iter().any(|p| p.power_watts.is_some());
    let process_count = all.len() as u32;
    let (fans, fan_reason) = fan_report();
    MetricsSample {
        at_ms: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
        cpu: CpuMetrics { total_percent, cores },
        memory,
        disks,
        network,
        temperatures,
        gpu: gpu_report(),
        processes: rank_processes(all, top),
        process_count,
        chip: sampler.chip.clone(),
        os_name: sampler.os_name.clone(),
        os_version: sampler.os_version.clone(),
        power_reason: power_reason(any_power),
        sessions: Vec::new(),
        fans,
        fan_reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_x7c_a_sample_has_fans_or_says_why() {
        let (fans, reason) = fan_report();
        assert_eq!(fans.is_empty(), reason.is_some());
        if ember_platform::machine::fans().is_none() {
            assert_eq!(reason.as_deref(), Some(FANS_UNAVAILABLE));
        }
    }

    #[test]
    fn fr_x10a_health_names_the_os_and_common_agent() {
        let h = health();
        assert!(h.ok);
        assert_eq!(h.os.as_deref(), Some(std::env::consts::OS));
        assert_eq!(h.arch.as_deref(), Some(std::env::consts::ARCH));
        assert_eq!(h.kinds, vec![NodeKind::CommonAgent]);
        let v = serde_json::to_value(&h).unwrap();
        assert_eq!(v["kinds"], serde_json::json!(["common_agent"]));
        if ember_platform::os::current() == ember_platform::os::Os::MacOs {
            assert_eq!(h.os_name.as_deref(), Some("macOS"));
        }
    }

    #[test]
    fn fr_x10a_a_health_without_the_announcement_decodes_empty() {
        let h: Health = serde_json::from_str(r#"{"ok":true,"version":"0.1.0"}"#).unwrap();
        assert_eq!(h, Health { ok: true, version: "0.1.0".into(), ..Default::default() });
        let h: Health = serde_json::from_str(r#"{"ok":true,"version":"x","kinds":["common_agent","browser_use"]}"#).unwrap();
        assert_eq!(h.kinds, vec![NodeKind::CommonAgent, NodeKind::BrowserUse]);
    }

    #[test]
    fn fr_x7_the_gpu_report_names_each_amd_card_and_says_why_it_is_empty() {
        use ember_platform::machine::AmdGpu;
        let gpu = AmdGpu { card: "card1".into(), utilization_percent: Some(41.0), memory_total_bytes: Some(8), memory_used_bytes: None };
        let report = gpu_report_from(Some(vec![gpu]));
        assert!(report.reason.is_none());
        assert_eq!(report.devices.len(), 1);
        assert_eq!(report.devices[0].name, "AMD GPU (card1)");
        assert_eq!(report.devices[0].utilization_percent, Some(41.0));
        assert_eq!(report.devices[0].memory_total_bytes, Some(8));
        assert_eq!(report.devices[0].memory_used_bytes, None);
        // Read but nothing found, and no reader at all: empty, each with its reason.
        let none_read = gpu_report_from(Some(Vec::new()));
        assert!(none_read.devices.is_empty() && none_read.reason.as_deref().is_some_and(|r| r.contains("AMDGPU")));
        assert_eq!(gpu_report_from(None).reason.as_deref(), Some(GPU_UNAVAILABLE));
    }

    fn p(pid: u32, cpu: f32, mem: u64) -> ProcessMetrics {
        ProcessMetrics { pid, name: format!("p{pid}"), cpu_percent: cpu, memory_bytes: mem, power_watts: None }
    }

    #[test]
    fn fr_x7_rank_orders_by_cpu_then_memory_then_pid_and_cuts() {
        let r = rank_processes(vec![p(3, 1.0, 10), p(1, 5.0, 1), p(2, 1.0, 20), p(4, 1.0, 20)], 3);
        assert_eq!(r.iter().map(|x| x.pid).collect::<Vec<_>>(), vec![1, 2, 4]);
    }

    #[test]
    fn fr_x7_rank_survives_nan_and_zero_top() {
        assert!(rank_processes(vec![p(1, f32::NAN, 1), p(2, 1.0, 1)], 0).is_empty());
        assert_eq!(rank_processes(vec![p(1, f32::NAN, 1), p(2, 1.0, 1)], 5).len(), 2);
    }

    #[test]
    fn fr_x7_percent_is_clamped() {
        assert_eq!(clamp_percent(-3.0), 0.0);
        assert_eq!(clamp_percent(140.0), 100.0);
        assert_eq!(clamp_percent(f32::NAN), 0.0);
        assert_eq!(clamp_percent(42.5), 42.5);
    }

    #[test]
    fn fr_x7_gpu_is_empty_with_a_reason_never_invented() {
        let g = gpu_report();
        if g.devices.is_empty() {
            assert!(g.reason.as_deref().is_some_and(|r| !r.is_empty()));
        }
    }

    #[test]
    fn fr_x7_sample_reads_this_computer() {
        let s = sample(5);
        assert!(!s.cpu.cores.is_empty(), "a computer has at least one core");
        assert!(s.cpu.cores.iter().all(|c| (0.0..=100.0).contains(c)));
        let m = s.memory.expect("memory is exposed on macOS and Linux");
        assert!(m.total_bytes > 0 && m.used_bytes <= m.total_bytes);
        assert!(s.processes.len() <= 5);
        assert!(s.process_count as usize >= s.processes.len());
        assert!(s.processes.iter().any(|x| x.pid == std::process::id()) || s.process_count > 5);
        assert!(s.at_ms > 0);
    }

    // ---- #389: chip, OS and power ----

    #[test]
    fn fr_x7_chip_name_is_trimmed_and_empty_is_none() {
        assert_eq!(chip_name("  Apple M2 Pro "), Some("Apple M2 Pro".into()));
        assert_eq!(chip_name("Intel(R) Core(TM) i7-9750H CPU   @ 2.60GHz"), Some("Intel(R) Core(TM) i7-9750H CPU @ 2.60GHz".into()));
        assert_eq!(chip_name("   "), None);
        assert_eq!(chip_name(""), None);
    }

    #[test]
    fn fr_x7_sample_reports_chip_and_os_and_never_invents_power() {
        let s = sample(5);
        if let Some(chip) = &s.chip {
            assert!(!chip.trim().is_empty() && chip.trim() == chip, "{chip:?}");
        }
        if ember_platform::machine::os_name_version().0.is_some() {
            assert!(s.os_name.as_deref().is_some_and(|n| !n.is_empty()), "{:?}", s.os_name);
        }
        // Power is never invented. Without an energy reader (every OS but macOS) no process has
        // a value and the reason is the fixed one. With one, a value is a finite, non-negative
        // rate, and the reason is set exactly when no process has one (the first sample of a pid
        // has none).
        if ember_platform::machine::PROCESS_ENERGY {
            assert!(s.processes.iter().all(|p| p.power_watts.is_none_or(|w| w.is_finite() && w >= 0.0)));
            let any = s.processes.iter().any(|p| p.power_watts.is_some());
            if s.power_reason.is_none() {
                assert!(any || s.process_count > 5, "no reason is given only when power is reported");
            } else {
                assert_eq!(s.power_reason.as_deref(), Some(POWER_WARMING_UP));
            }
        } else {
            assert!(s.processes.iter().all(|p| p.power_watts.is_none()), "no per-process energy API is verified");
            assert_eq!(s.power_reason.as_deref(), Some(POWER_UNAVAILABLE));
        }
        assert!(s.sessions.is_empty(), "the node does not know sessions; the server fills them");
    }

    #[test]
    fn fr_x7_watts_are_the_energy_change_over_the_time() {
        // 2_000_000_000 nJ in 1 s is 2 W.
        assert_eq!(watts_between(Some(1_000), 2_000_001_000, 1_000_000_000), Some(2.0));
        assert_eq!(watts_between(Some(5), 5, 10), Some(0.0));
        // An unknown first reading, a counter that went down and no time are not a rate.
        assert_eq!(watts_between(None, 5, 10), None);
        assert_eq!(watts_between(Some(10), 9, 10), None);
        assert_eq!(watts_between(Some(1), 2, 0), None);
    }

    #[test]
    fn fr_x7_power_reason_is_set_only_when_no_power_is_reported() {
        assert_eq!(power_reason(true), None);
        let why = power_reason(false).expect("a reason when nothing is reported");
        assert!(why == POWER_WARMING_UP || why == POWER_UNAVAILABLE);
    }

    #[test]
    fn fr_x7_a_busy_loop_has_a_power_rate_where_energy_is_read() {
        if !ember_platform::machine::PROCESS_ENERGY {
            return;
        }
        let pid = std::process::id();
        let first = ember_platform::machine::process_energy_nj(pid).expect("a first reading");
        let at = Instant::now();
        let mut x = 0u64;
        while at.elapsed() < std::time::Duration::from_millis(300) {
            x = std::hint::black_box(x.wrapping_add(1));
        }
        let second = ember_platform::machine::process_energy_nj(pid).expect("a second reading");
        let w = watts_between(Some(first), second, at.elapsed().as_nanos()).expect("two readings give a rate");
        assert!(w >= 0.0 && w.is_finite(), "{w}");
    }

    #[test]
    fn fr_x7_an_older_sample_without_the_new_fields_still_decodes() {
        let v = serde_json::json!({
            "at_ms": 1, "cpu": {"total_percent": null, "cores": []}, "memory": null, "disks": [],
            "network": [], "temperatures": [], "gpu": {"devices": [], "reason": null},
            "processes": [{"pid": 1, "name": "a", "cpu_percent": 0.0, "memory_bytes": 0}], "process_count": 1
        });
        let s: MetricsSample = serde_json::from_value(v).unwrap();
        assert_eq!((s.chip, s.os_name, s.os_version, s.power_reason), (None, None, None, None));
        assert!(s.sessions.is_empty());
        assert_eq!(s.processes[0].power_watts, None);
    }
}
