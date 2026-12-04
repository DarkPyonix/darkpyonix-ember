//! A fake node for the work interface (feature `fake`): what a unit's tests hand a
//! [`super::client::WorkClient::in_process`] instead of a real node, so no unit's test names
//! another unit (SPEC FR-D1).

use futures::future::BoxFuture;

use super::{exec_event, exec_input, input, output, work, ExecEvent, ExecOutput, ExitStatus, Inputs, NodeDescription, Output, Outputs, RefusalCode, Work, WorkHandler};

/// Answers describe, and runs a pretend exec: started, then every stdin value echoed as one
/// stdout value, then the exit when stdin closes. A program of `refuse` is refused.
pub struct FakeWork;

fn out(kind: output::Kind) -> Output {
    Output { kind: Some(kind) }
}

fn exec(kind: exec_event::Kind) -> Output {
    out(output::Kind::Exec(ExecEvent { kind: Some(kind) }))
}

impl WorkHandler for FakeWork {
    fn handle(&self, work: Work, mut inputs: Inputs, mut outputs: Outputs) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            match work.kind {
                Some(work::Kind::Describe(_)) => {
                    let description = NodeDescription { versions: vec!["ember.work.v1".into()], ..Default::default() };
                    let _ = outputs.send(&out(output::Kind::Description(description))).await;
                }
                Some(work::Kind::Exec(start)) if start.cwd == "refuse" => {
                    let _ = outputs.send(&super::refused(RefusalCode::ForbiddenPath, "no")).await;
                }
                Some(work::Kind::Exec(_)) => {
                    let _ = outputs.send(&exec(exec_event::Kind::Started(7))).await;
                    let mut offset = 0u64;
                    while let Some(Ok(given)) = inputs.recv().await {
                        match given.kind {
                            Some(input::Kind::Exec(e)) => match e.kind {
                                Some(exec_input::Kind::Stdin(bytes)) => {
                                    let len = bytes.len() as u64;
                                    let stdout = ExecOutput { offset, data: bytes };
                                    offset += len;
                                    let _ = outputs.send(&exec(exec_event::Kind::Stdout(stdout))).await;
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
                    let _ = outputs.send(&super::refused(RefusalCode::UnknownKind, "unknown")).await;
                }
            }
        })
    }
}

