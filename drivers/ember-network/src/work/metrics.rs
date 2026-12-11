//! The computer's metrics sample ([`MetricsSample`]) to and from its work frame,
//! [`ComputerSample`] (SPEC `FR-X7`). `sessions` is not part of the frame: the node leaves it
//! empty and the server fills it for its own computer.

use crate::node_proto::{
    CpuMetrics, DiskMetrics, FanMetrics, GpuMetrics, GpuReport, MemoryMetrics, MetricsSample, NetMetrics,
    ProcessMetrics, TempMetrics,
};

use super::{
    ComputerSample, SampleCpu, SampleDisk, SampleFan, SampleGpu, SampleMemory, SampleNet, SampleProcess, SampleTemp,
};

/// The frame of `sample`.
pub fn encode(sample: &MetricsSample) -> ComputerSample {
    ComputerSample {
        at_ms: sample.at_ms,
        cpu: Some(SampleCpu { total_percent: sample.cpu.total_percent, cores: sample.cpu.cores.clone() }),
        memory: sample.memory.as_ref().map(|m| SampleMemory {
            total_bytes: m.total_bytes,
            used_bytes: m.used_bytes,
            swap_total_bytes: m.swap_total_bytes,
            swap_used_bytes: m.swap_used_bytes,
        }),
        disks: sample
            .disks
            .iter()
            .map(|d| SampleDisk {
                name: d.name.clone(),
                mount: d.mount.clone(),
                total_bytes: d.total_bytes,
                available_bytes: d.available_bytes,
            })
            .collect(),
        network: sample
            .network
            .iter()
            .map(|n| SampleNet { interface: n.interface.clone(), rx_bytes: n.rx_bytes, tx_bytes: n.tx_bytes })
            .collect(),
        temperatures: sample.temperatures.iter().map(|t| SampleTemp { label: t.label.clone(), celsius: t.celsius }).collect(),
        gpus: sample
            .gpu
            .devices
            .iter()
            .map(|g| SampleGpu {
                name: g.name.clone(),
                utilization_percent: g.utilization_percent,
                memory_total_bytes: g.memory_total_bytes,
                memory_used_bytes: g.memory_used_bytes,
            })
            .collect(),
        gpu_reason: sample.gpu.reason.clone(),
        processes: sample
            .processes
            .iter()
            .map(|p| SampleProcess {
                pid: p.pid,
                name: p.name.clone(),
                cpu_percent: p.cpu_percent,
                memory_bytes: p.memory_bytes,
                power_watts: p.power_watts,
            })
            .collect(),
        process_count: sample.process_count,
        chip: sample.chip.clone(),
        os_name: sample.os_name.clone(),
        os_version: sample.os_version.clone(),
        power_reason: sample.power_reason.clone(),
        fans: sample.fans.iter().map(|f| SampleFan { label: f.label.clone(), rpm: f.rpm }).collect(),
        fan_reason: sample.fan_reason.clone(),
    }
}

/// The sample a frame carries, with no `sessions`.
pub fn decode(frame: ComputerSample) -> MetricsSample {
    let cpu = frame.cpu.unwrap_or_default();
    MetricsSample {
        at_ms: frame.at_ms,
        cpu: CpuMetrics { total_percent: cpu.total_percent, cores: cpu.cores },
        memory: frame.memory.map(|m| MemoryMetrics {
            total_bytes: m.total_bytes,
            used_bytes: m.used_bytes,
            swap_total_bytes: m.swap_total_bytes,
            swap_used_bytes: m.swap_used_bytes,
        }),
        disks: frame
            .disks
            .into_iter()
            .map(|d| DiskMetrics { name: d.name, mount: d.mount, total_bytes: d.total_bytes, available_bytes: d.available_bytes })
            .collect(),
        network: frame
            .network
            .into_iter()
            .map(|n| NetMetrics { interface: n.interface, rx_bytes: n.rx_bytes, tx_bytes: n.tx_bytes })
            .collect(),
        temperatures: frame.temperatures.into_iter().map(|t| TempMetrics { label: t.label, celsius: t.celsius }).collect(),
        gpu: GpuReport {
            devices: frame
                .gpus
                .into_iter()
                .map(|g| GpuMetrics {
                    name: g.name,
                    utilization_percent: g.utilization_percent,
                    memory_total_bytes: g.memory_total_bytes,
                    memory_used_bytes: g.memory_used_bytes,
                })
                .collect(),
            reason: frame.gpu_reason,
        },
        processes: frame
            .processes
            .into_iter()
            .map(|p| ProcessMetrics {
                pid: p.pid,
                name: p.name,
                cpu_percent: p.cpu_percent,
                memory_bytes: p.memory_bytes,
                power_watts: p.power_watts,
            })
            .collect(),
        process_count: frame.process_count,
        chip: frame.chip,
        os_name: frame.os_name,
        os_version: frame.os_version,
        power_reason: frame.power_reason,
        sessions: Vec::new(),
        fans: frame.fans.into_iter().map(|f| FanMetrics { label: f.label, rpm: f.rpm }).collect(),
        fan_reason: frame.fan_reason,
    }
}
