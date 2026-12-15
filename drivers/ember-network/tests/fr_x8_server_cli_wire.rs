//! The server CLI call on the work wire (SPEC `FR-X8`, test `fr_x8_wire_*`): the one kind the
//! node opens, with an exec's input from the node and an exec's events from the server.

use ember_network::work::*;

fn call() -> Work {
    Work {
        kind: Some(work::Kind::ServerCli(ServerCliCall {
            command: "gh".into(),
            args: vec!["auth".into(), "status".into()],
            pty: Some(PtySize { rows: 24, cols: 80 }),
            origin: vec![3; 16],
            node_cwd: "/work/app/src".into(),
            project_cwd: "src".into(),
        })),
        context: Some(WorkContext { work_id: vec![4; 16], ..WorkContext::default() }),
        encoding: Encoding::Zstd as i32,
    }
}

#[tokio::test]
async fn fr_x8_wire_a_call_stream_carries_exec_input_one_way_and_exec_events_the_other() {
    let work = call();
    let kind = work_kind(&work).unwrap().clone();
    assert_eq!(work_name(&kind), "server_cli");
    let compression = compression(&work, &kind).unwrap();
    assert_eq!(compression, Compression::ZstdStream, "a call carries small messages");

    // The node's half: the Work frame plain, then its input in the stream's encoding.
    let mut node_to_server = Vec::new();
    write_frame(&mut node_to_server, &work).await.unwrap();
    let mut writer = FrameWriter::new(compression).unwrap();
    let stdin = Input { kind: Some(input::Kind::Exec(ExecInput { kind: Some(exec_input::Kind::Stdin(b"y\n".to_vec())) })) };
    let resize = Input {
        kind: Some(input::Kind::Exec(ExecInput { kind: Some(exec_input::Kind::Resize(PtySize { rows: 40, cols: 100 })) })),
    };
    writer.write(&mut node_to_server, &stdin).await.unwrap();
    writer.write(&mut node_to_server, &resize).await.unwrap();

    let mut reader = node_to_server.as_slice();
    let back: Work = read_frame(&mut reader).await.unwrap().unwrap();
    assert_eq!(back, work);
    let mut frames = FrameReader::new(compression).unwrap();
    for expected in [stdin, resize] {
        let input: Input = frames.read(&mut reader).await.unwrap().unwrap();
        input_for(&kind, &input).expect("an exec input belongs to a call");
        assert_eq!(input, expected);
    }

    // The server's half: an exec's events, ending with the exit status.
    let exec = |kind| Output { kind: Some(output::Kind::Exec(ExecEvent { kind: Some(kind) })) };
    let events = [
        exec(exec_event::Kind::Started(77)),
        exec(exec_event::Kind::Stdout(ExecOutput { offset: 0, data: b"Logged in to github.com".to_vec() })),
        exec(exec_event::Kind::Exit(ExitStatus { code: Some(0), signal: None })),
    ];
    let mut server_to_node = Vec::new();
    let mut writer = FrameWriter::new(compression).unwrap();
    for event in &events {
        writer.write(&mut server_to_node, event).await.unwrap();
    }
    let mut reader = server_to_node.as_slice();
    let mut frames = FrameReader::new(compression).unwrap();
    for expected in events {
        let output: Output = frames.read(&mut reader).await.unwrap().unwrap();
        assert_eq!(output, expected);
    }
}

#[test]
fn fr_x8_wire_a_terminal_input_does_not_belong_to_a_call() {
    let work = call();
    let kind = work_kind(&work).unwrap();
    let term = Input { kind: Some(input::Kind::Term(TermInput { kind: Some(term_input::Kind::Detach(Empty {})) })) };
    let refusal = input_for(kind, &term).expect_err("a terminal input on a call");
    let Some(output::Kind::Refused(refused)) = refusal.kind else { panic!("{refusal:?}") };
    assert_eq!(refused.code(), RefusalCode::WrongInput);
    assert!(input_for(kind, &Input { kind: Some(input::Kind::Cancel(Cancel {})) }).is_ok());
}

#[test]
fn fr_x8_wire_the_call_refusals_are_typed() {
    for code in [RefusalCode::WrongDirection, RefusalCode::AccessDenied, RefusalCode::UnknownOrigin, RefusalCode::NoProjectFiles] {
        let Some(output::Kind::Refused(refused)) = refused(code, "no").kind else { panic!() };
        assert_eq!(refused.code(), code);
        assert_eq!(RefusalCode::try_from(code as i32), Ok(code));
    }
}

#[test]
fn fr_x8_wire_a_call_takes_the_terminals_answer() {
    let work = call();
    let kind = work_kind(&work).unwrap();
    let answer = Input { kind: Some(input::Kind::ServerCliAnswer(ServerCliAnswer { allow: false })) };
    assert!(input_for(kind, &answer).is_ok());
    let exec = work::Kind::Exec(ExecStart::default());
    assert!(input_for(&exec, &answer).is_err(), "only a call is asked");
}
