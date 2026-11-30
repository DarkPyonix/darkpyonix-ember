//! SPEC FR-D1 test (1a): the work interface hands values over in memory. The driver's fake handler
//! (`work::fake::FakeWork`) stands for the node; the same handler also answers over a framed stream through `serve_stream`.

#![cfg(all(feature = "work", feature = "fake"))]

use std::sync::Arc;

use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::fake::FakeWork;
use ember_network::work::{exec_event, output, work, ExecOutput, ExecStart, ExitStatus, Output, RefusalCode, Work, MAX_FRAME};

fn client() -> WorkClient {
    WorkClient::in_process(Arc::new(FakeWork))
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
    assert_eq!(running.recv().await.unwrap(), Some(exec_event::Kind::Stdout(ExecOutput { offset: 0, data: b"hello".to_vec() })));
    running.sender().close_stdin().await.unwrap();
    assert!(matches!(running.recv().await.unwrap(), Some(exec_event::Kind::Exit(ExitStatus { code: Some(0), .. }))));
    assert_eq!(running.recv().await.unwrap(), None);
}

#[tokio::test]
async fn fr_d1_in_process_refusal_is_the_typed_error() {
    let Err(error) = client().exec(ExecStart { cwd: "refuse".into(), ..Default::default() }).await else { panic!("the exec was not refused") };
    assert!(matches!(error, WorkError::Refused { code: RefusalCode::ForbiddenPath, .. }), "{error:?}");
}

/// Nothing is framed in process: a value larger than one frame passes whole, where the framed
/// path would refuse it.
#[tokio::test]
async fn fr_d1_in_process_carries_a_value_over_the_frame_limit() {
    let big = vec![b'x'; MAX_FRAME + 1];
    let mut running = client().exec(ExecStart { cwd: "/".into(), ..Default::default() }).await.unwrap();
    running.sender().stdin(&big).await.unwrap();
    assert_eq!(running.recv().await.unwrap(), Some(exec_event::Kind::Stdout(ExecOutput { offset: 0, data: big })));
}

/// The framed adapter gives the same handler the same values from a byte stream.
#[tokio::test]
async fn fr_d1_serve_stream_carries_the_same_handler() {
    let (server_side, node_side) = tokio::io::duplex(1 << 16);
    tokio::spawn(ember_network::work::serve_stream(Arc::new(FakeWork), node_side));
    let (mut reader, mut writer) = tokio::io::split(server_side);
    let describe = Work { kind: Some(work::Kind::Describe(Default::default())), ..Default::default() };
    ember_network::work::write_frame(&mut writer, &describe).await.unwrap();
    let answer: Output = ember_network::work::read_frame(&mut reader).await.unwrap().unwrap();
    assert!(matches!(answer.kind, Some(output::Kind::Description(_))));
}
