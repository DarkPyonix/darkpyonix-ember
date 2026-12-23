//! SPEC NFR-B2: one bridge message takes at most 5 ms p99 from encode to receipt.
//!
//! No screen needed: this drives the real bridge code path, `encode` of a `tab_detach` stamped
//! with `sentAtMs`, then `BridgeHost::handle_from_webview` (decode, state mapping, the opener
//! call). It times the in-process part only. The OS hop between a real webview and the native
//! side (WKWebView, WebView2, WebKitGTK) is not in this number; the on-machine receipt is
//! `BridgeHost::last_detach_latency_ms`, logged by `ember-ide-webview` with each detach.
//!
//! Run with the output shown:
//!
//!   cargo test --locked --test nfr_b2_bridge_latency -- --nocapture
//!
//! It prints `NFR-B2 p50_us=<n> p99_us=<n> n=<n>`. The gate is the spec's 5 ms; the measured
//! cost is tens of microseconds, so a shared CI runner's noise cannot reach it.

use std::time::Instant;

use ember_client::bridge::{
    encode, epoch_ms_now, BridgeError, BridgeHost, BridgeMessage, HostOutcome, OpenWindow,
    Position, Scroll, TabDetach, WindowOpener, Workspace,
};

const MESSAGES: usize = 1000;
const WARMUP: usize = 100;
const GATE_US: u64 = 5_000;

struct CountingOpener(usize);

impl WindowOpener for CountingOpener {
    fn open_window(&mut self, _request: &OpenWindow) -> Result<(), BridgeError> {
        self.0 += 1;
        Ok(())
    }
}

fn detach(i: usize) -> BridgeMessage {
    BridgeMessage::TabDetach(TabDetach {
        source_window_id: "src".into(),
        workspace: Some(Workspace { folder: Some("/Users/me/proj".into()) }),
        file_uri: format!("vscode-remote://localhost:8888/Users/me/proj/src/file{i}.rs"),
        cursor: Some(Position { line: 42, column: 7 }),
        scroll: Some(Scroll { top: 1180.0, left: 3.0 }),
        selection: None,
        screen: None,
        label: None,
        editor: Some("vscode-web".into()),
        state_source: Some("dataTransfer".into()),
        sent_at_ms: Some(epoch_ms_now()),
    })
}

/// Nearest-rank percentile of a sorted slice.
fn percentile(sorted: &[u64], p: f64) -> u64 {
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

#[test]
fn nfr_b2_encode_to_receipt_p99_is_under_5_ms() {
    let mut host = BridgeHost::new(CountingOpener(0), "nfr-b2");
    let mut samples_us: Vec<u64> = Vec::with_capacity(MESSAGES);
    for i in 0..(WARMUP + MESSAGES) {
        let start = Instant::now();
        let payload = encode(&detach(i));
        let outcome = host.handle_from_webview(&payload);
        let elapsed = start.elapsed();
        assert!(matches!(outcome, HostOutcome::Opened(_)), "message {i}: {outcome:?}");
        assert!(host.last_detach_latency_ms().is_some(), "sentAtMs must reach the host");
        if i >= WARMUP {
            samples_us.push(elapsed.as_micros() as u64);
        }
    }
    assert_eq!(host.opener().0, WARMUP + MESSAGES);

    samples_us.sort_unstable();
    let p50 = percentile(&samples_us, 50.0);
    let p99 = percentile(&samples_us, 99.0);
    println!("NFR-B2 p50_us={p50} p99_us={p99} n={}", samples_us.len());
    assert!(p99 <= GATE_US, "NFR-B2 p99 {p99} us is over the {GATE_US} us limit");
}

#[test]
fn percentile_uses_nearest_rank() {
    let v: Vec<u64> = (1..=100).collect();
    assert_eq!(percentile(&v, 50.0), 50);
    assert_eq!(percentile(&v, 99.0), 99);
    assert_eq!(percentile(&v, 100.0), 100);
    assert_eq!(percentile(&[7], 99.0), 7);
}
