//! Metrics work on the wire (SPEC `FR-X7`): the work and its answer round-trip through the codec,
//! a sample survives its frame, and the kind takes no input.

use ember_network::node_proto::{
    CpuMetrics, DiskMetrics, FanMetrics, GpuMetrics, GpuReport, MemoryMetrics, MetricsSample, NetMetrics,
    ProcessMetrics, SessionProcess, TempMetrics,
};
use ember_network::work::*;

fn sample() -> MetricsSample {
    MetricsSample {
        at_ms: 1_800_000_000_000,
        cpu: CpuMetrics { total_percent: Some(37.5), cores: vec![50.0, 25.0] },
        memory: Some(MemoryMetrics { total_bytes: 1 << 34, used_bytes: 1 << 33, swap_total_bytes: 1 << 30, swap_used_bytes: 7 }),
        disks: vec![DiskMetrics { name: "disk1".into(), mount: "/".into(), total_bytes: 1 << 40, available_bytes: 1 << 39 }],
        network: vec![NetMetrics { interface: "en0".into(), rx_bytes: 1 << 33, tx_bytes: 9 }],
        temperatures: vec![TempMetrics { label: "cpu".into(), celsius: 51.5 }],
        gpu: GpuReport {
            devices: vec![GpuMetrics {
                name: "amdgpu".into(),
                utilization_percent: Some(12.0),
                memory_total_bytes: Some(1 << 33),
                memory_used_bytes: None,
            }],
            reason: None,
        },
        processes: vec![ProcessMetrics {
            pid: 4242,
            name: "cargo".into(),
            cpu_percent: 180.5,
            memory_bytes: 1 << 28,
            power_watts: Some(3.25),
        }],
        process_count: 512,
        chip: Some("Apple M2 Pro".into()),
        os_name: Some("macOS".into()),
        os_version: Some("15.2".into()),
        power_reason: None,
        sessions: Vec::new(),
        fans: vec![FanMetrics { label: "CPU Fan".into(), rpm: 950 }],
        fan_reason: None,
    }
}

async fn round_trip<M: prost::Message + Default + PartialEq + std::fmt::Debug>(message: M) {
    let mut wire = Vec::new();
    write_frame(&mut wire, &message).await.unwrap();
    let mut reader = wire.as_slice();
    let back: M = read_frame(&mut reader).await.unwrap().expect("a frame");
    assert_eq!(back, message);
}

#[tokio::test]
async fn fr_x7_metrics_work_and_its_sample_round_trip() {
    for top in [None, Some(0), Some(30)] {
        round_trip(Work { kind: Some(work::Kind::Metrics(MetricsGet { top })), ..Work::default() }).await;
    }
    round_trip(Output { kind: Some(output::Kind::Metrics(metrics::encode(&sample()))) }).await;
}

#[test]
fn fr_x7_a_sample_survives_its_frame_and_unknown_values_stay_unknown() {
    assert_eq!(metrics::decode(metrics::encode(&sample())), sample());

    let mut unknown = sample();
    unknown.cpu.total_percent = None;
    unknown.memory = None;
    unknown.gpu = GpuReport { devices: Vec::new(), reason: Some("no verified way".into()) };
    unknown.processes[0].power_watts = None;
    unknown.power_reason = Some("warming up".into());
    unknown.chip = None;
    unknown.fans = Vec::new();
    unknown.fan_reason = Some("no fan reading".into());
    assert_eq!(metrics::decode(metrics::encode(&unknown)), unknown);
}

#[test]
fn fr_x7_the_node_never_sends_sessions() {
    let mut with_sessions = sample();
    with_sessions.sessions = vec![SessionProcess { pid: 4242, session: "s1".into() }];
    assert!(metrics::decode(metrics::encode(&with_sessions)).sessions.is_empty());
}

#[test]
fn fr_x7_metrics_work_takes_no_input_and_is_compressed_as_a_stream() {
    let kind = work::Kind::Metrics(MetricsGet { top: Some(1) });
    assert_eq!(work_name(&kind), "metrics");
    assert!(!carries_chunks(&kind));
    let cancel = Input { kind: Some(input::Kind::Cancel(Cancel {})) };
    assert!(input_for(&kind, &cancel).is_err());
    let work = Work { kind: Some(kind.clone()), encoding: Encoding::Zstd as i32, ..Work::default() };
    assert_eq!(compression(&work, &kind).unwrap(), Compression::ZstdStream);
}
