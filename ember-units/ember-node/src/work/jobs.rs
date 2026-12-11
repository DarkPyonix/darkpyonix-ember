//! Job and event work (SPEC `FR-X9m`): the node's background jobs ([`crate::jobs`]) and its
//! event log.
//!
//! `JobStart`, `JobList`, `JobGet`, `JobKill` and `JobRemove` answer one `Output`. A job belongs
//! to the node, not to the stream that started it. `NodeEvents` ([`events`]) streams the event
//! log from a sequence number until the server cancels or drops the stream.

use std::path::PathBuf;

use ember_network::work as wire;
use ember_network::work::{output, work, RefusalCode};
use tokio::sync::broadcast::error::RecvError;

use super::{env, exit_status, out, policy_refusal, program, proto, signal, term_info, Inputs, Outputs};
use crate::api::Node;
use crate::jobs::{JobInfo, JobState, NodeEvent, NodeEventKind, Removal};

fn no_job(id: &str) -> wire::Output {
    wire::refused(RefusalCode::NotFound, format!("no job {id}"))
}

/// Starts the job `start` names, in a working directory inside the allowed roots.
pub(super) fn start(node: &Node, start: wire::JobStart) -> wire::Output {
    let (argv, shell) = match start.program {
        Some(wire::job_start::Program::Argv(argv)) => (Some(argv), None),
        Some(wire::job_start::Program::Shell(shell)) => (None, Some(shell)),
        None => (None, None),
    };
    let Some(program) = program(argv, shell) else {
        return wire::refused(RefusalCode::BadRequest, "the job names no program");
    };
    let command = proto::CommandSpec {
        program,
        cwd: PathBuf::from(start.cwd),
        env: env(start.env),
        env_clear: start.env_clear,
    };
    let cwd = match node.policy().resolve_existing(&command.cwd) {
        Ok(cwd) => cwd,
        Err(error) => return policy_refusal(&error),
    };
    match node.jobs().start(&command, start.label, cwd) {
        Ok(info) => out(output::Kind::Job(job_info(&info))),
        Err(error) => wire::refused(RefusalCode::BadRequest, format!("{error:#}")),
    }
}

/// Every job the node holds, oldest first.
pub(super) fn list(node: &Node) -> wire::Output {
    let jobs = node.jobs().list().iter().map(job_info).collect();
    out(output::Kind::JobList(wire::JobInfoList { jobs }))
}

/// One job, with at most `get.tail` bytes of its output tail.
pub(super) fn get(node: &Node, get: wire::JobGet) -> wire::Output {
    let tail = get.tail.map(|bytes| usize::try_from(bytes).unwrap_or(usize::MAX));
    match node.jobs().get(&get.id, tail) {
        Some(detail) => out(output::Kind::JobDetail(wire::JobDetail { job: Some(job_info(&detail.info)), tail: detail.tail })),
        None => no_job(&get.id),
    }
}

/// Signals a job's process group; 0 is SIGTERM.
pub(super) fn kill(node: &Node, kill: wire::JobKill) -> wire::Output {
    if node.jobs().kill(&kill.id, signal(kill.signal)) {
        out(output::Kind::Done(wire::Done {}))
    } else {
        no_job(&kill.id)
    }
}

/// Forgets a finished job.
pub(super) fn remove(node: &Node, remove: wire::JobRemove) -> wire::Output {
    match node.jobs().remove(&remove.id) {
        Removal::Removed => out(output::Kind::Done(wire::Done {})),
        Removal::Unknown => no_job(&remove.id),
        Removal::StillRunning => wire::refused(RefusalCode::Conflict, "the job is still running"),
    }
}

/// Streams the events after `request.after` that the node still holds, then each new one, until
/// the server sends `Cancel` or drops the stream. A subscriber that falls behind the history has
/// its stream ended, so it subscribes again from the last `seq` it received. An `after` counted in
/// another run (`request.boot_id` is not this node's) is ignored: the node restarted since, and
/// the stream starts at the first event it holds.
pub(super) async fn events(node: &Node, request: wire::NodeEvents, inputs: &mut Inputs, out: &mut Outputs) {
    let after = match request.boot_id.as_deref() {
        Some(boot) if boot != node.jobs().boot_id() => 0,
        _ => request.after,
    };
    let (backlog, mut later) = node.jobs().subscribe(after);
    let mut last = after;
    for event in backlog {
        last = event.seq;
        if out.send(&node_event(&event)).await.is_err() {
            return;
        }
    }
    let kind = work::Kind::NodeEvents(request);
    loop {
        tokio::select! {
            event = later.recv() => match event {
                Ok(event) if event.seq <= last => continue,
                Ok(event) => {
                    last = event.seq;
                    if out.send(&node_event(&event)).await.is_err() {
                        return;
                    }
                }
                // Too slow, or the log is gone: end the stream; the server subscribes again.
                Err(RecvError::Lagged(_)) | Err(RecvError::Closed) => return,
            },
            input = inputs.recv() => match input {
                Some(Ok(input)) => match wire::input_for(&kind, &input) {
                    // Cancel is the only input an event stream takes.
                    Ok(_) => return,
                    Err(refusal) => {
                        let _ = out.send(&refusal).await;
                        return;
                    }
                },
                Some(Err(error)) => {
                    let _ = out.send(&error.refusal()).await;
                    return;
                }
                // The server dropped the stream.
                None => return,
            },
        }
    }
}

fn node_event(event: &NodeEvent) -> wire::Output {
    use wire::node_event::Kind;
    let kind = match &event.kind {
        NodeEventKind::JobStarted { job } => Kind::JobStarted(job_info(job)),
        NodeEventKind::JobFinished { job, tail } => {
            Kind::JobFinished(wire::JobFinished { job: Some(job_info(job)), tail: tail.clone() })
        }
        NodeEventKind::TermStarted { term } => Kind::TermStarted(term_info(term)),
        NodeEventKind::TermFinished { term } => Kind::TermFinished(term_info(term)),
    };
    out(output::Kind::NodeEvent(wire::NodeEvent { seq: event.seq, boot_id: event.boot_id.clone(), kind: Some(kind) }))
}

fn job_info(info: &JobInfo) -> wire::JobInfo {
    let program = match &info.program {
        proto::Program::Argv(args) => wire::job_info::Program::Argv(wire::Argv { args: args.clone() }),
        proto::Program::Shell(shell) => wire::job_info::Program::Shell(shell.clone()),
    };
    wire::JobInfo {
        id: info.id.clone(),
        label: info.label.clone(),
        program: Some(program),
        cwd: info.cwd.to_string_lossy().into_owned(),
        pid: info.pid,
        state: (match info.state {
            JobState::Running => wire::JobState::Running,
            JobState::Exited => wire::JobState::Exited,
            JobState::Signaled => wire::JobState::Signaled,
        }) as i32,
        exit: (info.exit_code.is_some() || info.signal.is_some()).then(|| exit_status(info.exit_code, info.signal)),
        started_ms: info.started_ms,
        finished_ms: info.finished_ms,
        output_bytes: info.output_bytes,
    }
}
