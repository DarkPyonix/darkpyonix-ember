use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use ember_node::editor_manager::{connect_endpoint, RelayTarget, CONNECT_TIMEOUT};
use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const RELAY_READ_CHUNK: usize = 32 * 1024;

/// One relayed editor connection: the client's WebSocket on one side, a connection to the
/// DarkPyonix manager of `target` on the other (TCP, or TLS for an `https` manager), until either
/// side ends or both are idle for the target's idle timeout. Nothing is rewritten: each client
/// message goes to the manager as exactly one write (`FR-N9.1`), and the client authenticates to
/// the manager with its launch ticket. The relay permit in `target` is released when this returns.
pub(super) async fn pump_ose_relay(socket: WebSocket, target: RelayTarget) {
    let stream = match tokio::time::timeout(CONNECT_TIMEOUT, connect_endpoint(&target.endpoint)).await {
        Ok(Ok(s)) => s,
        _ => {
            let mut socket = socket;
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 1011,
                    reason: "cannot connect to the DarkPyonix manager".into(),
                })))
                .await;
            return;
        }
    };
    let (mut tcp_read, mut tcp_write) = tokio::io::split(stream);
    let (mut ws_out, mut ws_in) = socket.split();
    let idle = target.idle_timeout;
    let last_activity_ns = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let started = std::time::Instant::now();
    let touch = {
        let last = last_activity_ns.clone();
        move || {
            last.store(
                started.elapsed().as_nanos().min(u64::MAX as u128) as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
    };

    // Bounded channel (capacity 4) for control frames (Pong / 1003 Close) from the reader side so
    // `ws_in` and `ws_out` never block each other across `tokio::select!`.
    let (ctrl_tx, mut ctrl_rx) = tokio::sync::mpsc::channel::<Message>(4);

    let touch_in = touch.clone();
    let c2s = async move {
        while let Some(msg) = ws_in.next().await {
            touch_in();
            match msg {
                Ok(Message::Binary(bytes)) => {
                    if !bytes.is_empty() && tcp_write.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                Ok(Message::Text(_)) => {
                    let _ = ctrl_tx
                        .send(Message::Close(Some(CloseFrame {
                            code: 1003,
                            reason: "text frames are not allowed on the OSE binary relay".into(),
                        })))
                        .await;
                    let _ = tcp_write.shutdown().await;
                    break;
                }
                Ok(Message::Ping(p)) => {
                    if ctrl_tx.send(Message::Pong(p)).await.is_err() {
                        break;
                    }
                }
                Ok(Message::Pong(_)) => {}
                Ok(Message::Close(_)) | Err(_) => break,
            }
        }
        let _ = tcp_write.shutdown().await;
    };

    let s2c = async move {
        let mut read_buf = vec![0u8; RELAY_READ_CHUNK];
        loop {
            tokio::select! {
                biased;
                ctrl = ctrl_rx.recv(), if !ctrl_rx.is_closed() => {
                    if let Some(frame) = ctrl {
                        let is_close = matches!(frame, Message::Close(_));
                        if ws_out.send(frame).await.is_err() || is_close {
                            break;
                        }
                    }
                }
                n = tcp_read.read(&mut read_buf) => {
                    match n {
                        Ok(0) | Err(_) => {
                            if let Ok(frame) = ctrl_rx.try_recv() {
                                let _ = ws_out.send(frame).await;
                            } else {
                                let _ = ws_out.close().await;
                            }
                            break;
                        }
                        Ok(n) => {
                            touch();
                            if ws_out.send(Message::Binary(read_buf[..n].to_vec().into())).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        }
    };

    let idle_watchdog = async {
        let check_step = (idle / 4).clamp(Duration::from_millis(20), Duration::from_secs(5));
        loop {
            tokio::time::sleep(check_step).await;
            let last = Duration::from_nanos(last_activity_ns.load(std::sync::atomic::Ordering::Relaxed));
            if started.elapsed().saturating_sub(last) >= idle {
                break;
            }
        }
    };

    let both = async {
        tokio::join!(c2s, s2c);
    };
    tokio::select! {
        _ = both => {}
        _ = idle_watchdog => {}
    }
}
