//! SPEC FR-D1 test (1a): the work interface hands values over in memory. A fake handler stands
//! for the node; the same handler also answers over a framed stream through `serve_stream`.

#![cfg(feature = "work")]

use std::sync::Arc;

use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::{
    exec_event, exec_input, input, output, work, ExecEvent, ExecStart, ExitStatus, Inputs, NodeDescription, Output,
    Outputs, RefusalCode, Work, WorkHandler, MAX_FRAME,
};
use futures::future::BoxFuture;

/// Answers describe, and runs a pretend exec: started, then every stdin value echoed as one
/// stdout value, then the exit when stdin closes. A program of `refuse` is refused.
struct Fake;

fn out(kind: output::Kind) -> Output {
    Output { kind: Some(kind) }
}

fn exec(kind: exec_event::Kind) -> Output {
    out(output::Kind::Exec(ExecEvent { kind: Some(kind) }))
}

impl WorkHandler for Fake {
    fn handle(&self, work: Work, mut inputs: Inputs, mut outputs: Outputs) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            match work.kind {
                Some(work::Kind::Describe(_)) => {
                    let description = NodeDescription { versions: vec!["ember.work.v1".into()], ..Default::default() };
                    let _ = outputs.send(&out(output::Kind::Description(description))).await;
                }
                Some(work::Kind::Exec(start)) if start.cwd == "refuse" => {
                    let _ = outputs.send(&ember_network::work::refused(RefusalCode::ForbiddenPath, "no")).await;
                }
                Some(work::Kind::Exec(_)) => {
                    let _ = outputs.send(&exec(exec_event::Kind::Started(7))).await;
                    while let Some(Ok(given)) = inputs.recv().await {
                        match given.kind {
                            Some(input::Kind::Exec(e)) => match e.kind {
                                Some(exec_input::Kind::Stdin(bytes)) => {
                                    let _ = outputs.send(&exec(exec_event::Kind::Stdout(bytes))).await;
                                }
                                Some(exec_input::Kind::CloseStdin(_)) => break,
                                _ => {}
                            },
                            _ => break,
                        }
                    }
                    let status = ExitStatus { code: Some(0), signal: None };
                    let _ = outputs.send(&exec(exec_event::Kind::Exit(status))).await;
                }
                _ => {
                    let _ = outputs.send(&ember_network::work::refused(RefusalCode::UnknownKind, "unknown")).await;
                }
            }
        })
    }
}

fn client() -> WorkClient {
    WorkClient::in_process(Arc::new(Fake))
}

#[tokio::test]
async fn fr_d1_in_process_describe_answers_the_handler_value() {
    let description = client().describe().await.unwrap();
    assert_eq!(description.versions, vec!["ember.work.v1".to_string()]);
}

#[tokio::test]
async fn fr_d1_in_process_exec_streams_events_and_takes_inputs() {
    let mut running = client().exec(ExecStart { cwd: "/".into(), ..Default::default() }).await.unwrap();
    assert_eq!(running.pid(), 7);
    running.sender().stdin(b"hello").await.unwrap();
    assert_eq!(running.recv().await.unwrap(), Some(exec_event::Kind::Stdout(b"hello".to_vec())));
    running.sender().close_stdin().await.unwrap();
    assert!(matches!(running.recv().await.unwrap(), Some(exec_event::Kind::Exit(ExitStatus { code: Some(0), .. }))));
    assert_eq!(running.recv().await.unwrap(), None);
}

#[tokio::test]
async fn fr_d1_in_process_refusal_is_the_typed_error() {
    let error = client().exec(ExecStart { cwd: "refuse".into(), ..Default::default() }).await.unwrap_err();
    assert!(matches!(error, WorkError::Refused { code: RefusalCode::ForbiddenPath, .. }), "{error:?}");
}

/// Nothing is framed in process: a value larger than one frame passes whole, where the framed
/// path would refuse it.
#[tokio::test]
async fn fr_d1_in_process_carries_a_value_over_the_frame_limit() {
    let big = vec![b'x'; MAX_FRAME + 1];
    let mut running = client().exec(ExecStart { cwd: "/".into(), ..Default::default() }).await.unwrap();
    running.sender().stdin(&big).await.unwrap();
    assert_eq!(running.recv().await.unwrap(), Some(exec_event::Kind::Stdout(big)));
}

/// The framed adapter gives the same handler the same values from a byte stream.
#[tokio::test]
async fn fr_d1_serve_stream_carries_the_same_handler() {
    let (server_side, node_side) = tokio::io::duplex(1 << 16);
    tokio::spawn(ember_network::work::serve_stream(Arc::new(Fake), node_side));
    let (mut reader, mut writer) = tokio::io::split(server_side);
    let describe = Work { kind: Some(work::Kind::Describe(Default::default())), ..Default::default() };
    ember_network::work::write_frame(&mut writer, &describe).await.unwrap();
    let answer: Output = ember_network::work::read_frame(&mut reader).await.unwrap().unwrap();
    assert!(matches!(answer.kind, Some(output::Kind::Description(_))));
}
