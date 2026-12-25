//! Job and event work on the wire (SPEC `FR-X9m` criterion 1): every job kind and output
//! round-trips through the codec, and each kind takes only its own inputs.

use std::collections::HashMap;

use ember_network::work::*;

fn job() -> JobInfo {
    JobInfo {
        id: "j1".into(),
        label: Some("session-1".into()),
        program: Some(job_info::Program::Shell("cargo build".into())),
        cwd: "/work/app".into(),
        pid: None,
        state: JobState::Exited as i32,
        exit: Some(ExitStatus { code: Some(4), signal: None }),
        started_ms: 1_700_000_000_000,
        finished_ms: Some(1_700_000_001_000),
        output_bytes: 14,
    }
}

fn term() -> TermInfo {
    TermInfo { id: "t1".into(), title: "zsh".into(), state: TermState::Running as i32, ..Default::default() }
}

fn job_works() -> Vec<work::Kind> {
    vec![
        work::Kind::JobStart(JobStart {
            program: Some(job_start::Program::Argv(Argv { args: vec!["make".into(), "all".into()] })),
            cwd: "/work/app".into(),
            env: HashMap::from([("CI".into(), "1".into())]),
            env_clear: true,
            label: Some("session-1".into()),
        }),
        work::Kind::JobList(Empty {}),
        work::Kind::JobGet(JobGet { id: "j1".into(), tail: Some(5) }),
        work::Kind::JobKill(JobKill { id: "j1".into(), signal: 9 }),
        work::Kind::JobRemove(JobRemove { id: "j1".into() }),
        work::Kind::NodeEvents(NodeEvents { after: 41, boot_id: Some("b1".into()) }),
    ]
}

fn job_outputs() -> Vec<output::Kind> {
    let event = |seq, kind| output::Kind::NodeEvent(NodeEvent { seq, boot_id: "b1".into(), kind: Some(kind) });
    vec![
        output::Kind::Job(job()),
        output::Kind::JobList(JobInfoList { jobs: vec![job(), job()] }),
        output::Kind::JobDetail(JobDetail { job: Some(job()), tail: "done\n".into() }),
        event(1, node_event::Kind::JobStarted(job())),
        event(2, node_event::Kind::JobFinished(JobFinished { job: Some(job()), tail: "building\ndone\n".into() })),
        event(3, node_event::Kind::TermStarted(term())),
        event(4, node_event::Kind::TermFinished(term())),
    ]
}

fn inputs() -> Vec<input::Kind> {
    vec![
        input::Kind::Cancel(Cancel {}),
        input::Kind::Exec(ExecInput { kind: Some(exec_input::Kind::Stdin(b"y\n".to_vec())) }),
        input::Kind::Term(TermInput { kind: Some(term_input::Kind::Detach(Empty {})) }),
        input::Kind::FileChunk(FileChunk { offset: 0, data: b"x".to_vec() }),
    ]
}

async fn round_trip<M: prost::Message + Default + PartialEq + std::fmt::Debug>(message: M) {
    let mut wire = Vec::new();
    write_frame(&mut wire, &message).await.unwrap();
    let mut reader = wire.as_slice();
    let back: M = read_frame(&mut reader).await.unwrap().expect("a frame");
    assert_eq!(back, message);
    assert!(read_frame::<_, M>(&mut reader).await.unwrap().is_none(), "one frame, then a clean end");
}

#[tokio::test]
async fn fr_x9m_job_kinds_round_trip_and_take_only_their_inputs() {
    let works = job_works();
    let names: std::collections::BTreeSet<_> = works.iter().map(work_name).collect();
    assert_eq!(
        names.into_iter().collect::<Vec<_>>(),
        vec!["job_get", "job_kill", "job_list", "job_remove", "job_start", "node_events"]
    );
    for kind in works.clone() {
        assert!(!carries_chunks(&kind), "{} is a stream of small messages", work_name(&kind));
        round_trip(Work { kind: Some(kind), context: Some(WorkContext { work_id: vec![3; 16], ..Default::default() }), encoding: Encoding::Zstd as i32 }).await;
    }
    for kind in job_outputs() {
        round_trip(Output { kind: Some(kind) }).await;
    }

    for given in inputs() {
        let given = Input { kind: Some(given) };
        let cancel = matches!(given.kind, Some(input::Kind::Cancel(_)));
        for kind in &works {
            let taken = input_for(kind, &given);
            if matches!(kind, work::Kind::NodeEvents(_)) {
                assert_eq!(taken.is_ok(), cancel, "an event stream takes only Cancel");
            } else {
                let refusal = taken.expect_err("a unary job kind takes no input");
                let Some(output::Kind::Refused(refused)) = refusal.kind else { panic!() };
                assert_eq!(refused.code(), RefusalCode::WrongInput, "{}", work_name(kind));
            }
        }
    }
}
