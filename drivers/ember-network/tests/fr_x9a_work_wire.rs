//! The work wire's schema and framing (SPEC `FR-X9a` criteria 1 to 4, `FR-X9j` criterion 1).

use std::collections::{BTreeSet, HashMap};

use ember_network::work::*;

fn size() -> Option<PtySize> {
    Some(PtySize { rows: 24, cols: 80 })
}

fn client() -> TermClient {
    TermClient {
        client: 7,
        device: "laptop".into(),
        kind: Some("ember-editor".into()),
        pid: Some(4242),
        read_only: false,
        size: size(),
        attached_ms: 1_700_000_000_000,
    }
}

fn info() -> TermInfo {
    TermInfo {
        id: "t1".into(),
        key: Some("vscode-1".into()),
        title: "zsh".into(),
        origin: TermOrigin::IdeEmber as i32,
        project: Some("/work/app".into()),
        argv: vec!["/bin/zsh".into(), "-l".into()],
        cwd: "/work/app".into(),
        pid: Some(99),
        state: TermState::Running as i32,
        exit: None,
        size: size(),
        created_ms: 1,
        finished_ms: None,
        last_activity_ms: 2,
        tags: HashMap::from([("vscode.pid".into(), "12".into())]),
        clients: vec![client()],
        controller: Some(client()),
        survives_node_restart: true,
        adopted: false,
        has_screen: true,
        session: Some("s1".into()),
    }
}

fn snapshot() -> TermSnapshot {
    TermSnapshot { size: size(), data: b"\x1bc$ ls\r\n".to_vec(), text: "$ ls".into() }
}

/// One of every kind of work, so that adding a kind to the schema fails to compile in
/// [`work_name`] until it has a sample here.
fn works() -> Vec<work::Kind> {
    vec![
        work::Kind::Describe(Describe::default()),
        work::Kind::OseVsixPut(ember_network::work::OseVsixPut { sha256: "ab".repeat(32), size: 3 << 20, keep: true }),
        work::Kind::EditorVsixMissing(ember_network::work::EditorVsixMissing { sha256s: vec!["ab".repeat(32)] }),
        work::Kind::Exec(ExecStart {
            program: Some(exec_start::Program::Argv(Argv { args: vec!["cargo".into(), "test".into()] })),
            cwd: "/work/app".into(),
            env: HashMap::from([("RUST_LOG".into(), "debug".into())]),
            env_clear: false,
            pty: size(),
            server_clis: Some(ServerClis { commands: vec!["gh".into()], project_root: "/work/app".into() }),
            sandbox: Some(Sandbox {
                read_all: true,
                paths: vec![
                    SandboxPath { target: Some(sandbox_path::Target::Path("/work/app".into())), access: SandboxAccess::Write as i32 },
                    SandboxPath { target: Some(sandbox_path::Target::Special(SpecialPath::Tmpdir as i32)), access: SandboxAccess::Write as i32 },
                ],
                network: false,
                deny_read_globs: vec!["**/.env".into()],
            }),
            env_policy: Some(EnvPolicy {
                inherit: EnvInherit::Core as i32,
                ignore_default_excludes: false,
                exclude: vec!["AWS_*".into()],
                include_only: Vec::new(),
                set: HashMap::from([("CI".into(), "1".into())]),
            }),
        }),
        work::Kind::TermCreate(TermCreate {
            program: Some(term_create::Program::Shell("make watch".into())),
            cwd: "/work/app".into(),
            env: HashMap::new(),
            env_clear: true,
            size: size(),
            origin: TermOrigin::Agent as i32,
            project: Some("/work/app".into()),
            title: Some("watch".into()),
            key: Some("k".into()),
            tags: HashMap::from([("a".into(), "b".into())]),
            session: Some("s1".into()),
            server_clis: Some(ServerClis { commands: vec!["gh".into(), "gcloud".into()], project_root: "/work/app".into() }),
        }),
        work::Kind::TermList(TermList { project: Some("/work/app".into()), origin: Some(TermOrigin::User as i32), running: Some(true), session: Some("s1".into()) }),
        work::Kind::TermGet(TermGet { id: "t1".into() }),
        work::Kind::TermSnapshot(TermSnapshotGet { id: "t1".into() }),
        work::Kind::TermAttach(TermAttach {
            id: "t1".into(),
            device: "laptop".into(),
            kind: Some("agent".into()),
            pid: None,
            size: size(),
            active: true,
            read_only: false,
            snapshot: Some(false),
            from_offset: Some(4096),
            from_epoch: Some(3),
        }),
        work::Kind::TermControl(TermControl { id: "t1".into(), client: 7, take: true }),
        work::Kind::TermKill(TermKill { id: "t1".into(), signal: 9 }),
        work::Kind::TermRemove(TermRemove { id: "t1".into() }),
        work::Kind::FsStat(FsStat { path: "/work/app/main.rs".into() }),
        work::Kind::FsLstat(FsLstat { path: "/work/app/link".into() }),
        work::Kind::FsList(FsList { path: "/work/app".into() }),
        work::Kind::FsRead(FsRead { path: "/work/app/main.rs".into(), offset: 4096, len: Some(100), hash: true }),
        work::Kind::FsWrite(FsWrite {
            path: "/work/app/main.rs".into(),
            size: 12,
            expect: Some(fs_write::Expect::Sha256("ab".repeat(32))),
            create_parents: true,
        }),
        work::Kind::FsPwrite(FsPwrite { path: "/work/app/data.bin".into(), offset: 1 << 33, size: 3 }),
        work::Kind::FsMkdir(FsMkdir { path: "/work/app/src".into(), parents: true, mode: Some(0o750) }),
        work::Kind::FsRemove(FsRemove { path: "/work/app/target".into(), recursive: true }),
        work::Kind::FsRename(FsRename { from: "/work/app/a".into(), to: "/work/app/b".into(), overwrite: false }),
        work::Kind::FsSymlink(FsSymlink { path: "/work/app/cfg".into(), target: "../shared/cfg.toml".into() }),
        work::Kind::FsReadlink(FsReadlink { path: "/work/app/cfg".into() }),
        work::Kind::FsSetattr(FsSetattr {
            path: "/work/app/main.rs".into(),
            mode: Some(0o644),
            size: Some(0),
            atime: Some(SetTime { kind: Some(set_time::Kind::Now(Empty {})) }),
            mtime: Some(SetTime { kind: Some(set_time::Kind::UnixMs(42_000)) }),
        }),
        work::Kind::FsGlob(FsGlob { root: "/work/app".into(), pattern: "**/*.rs".into(), respect_ignore: true, limit: Some(50) }),
        work::Kind::FsGrep(FsGrep {
            root: "/work/app".into(),
            pattern: "fn main".into(),
            glob: Some("*.rs".into()),
            case_insensitive: true,
            respect_ignore: false,
            limit: None,
        }),
        work::Kind::FsWatch(FsWatch { path: "/work/app".into(), recursive: true }),
        work::Kind::ServerCli(ServerCliCall {
            command: "gh".into(),
            args: vec!["auth".into(), "status".into()],
            pty: size(),
            origin: vec![9; 16],
            node_cwd: "/work/app".into(),
            project_cwd: "src".into(),
        }),
    ]
}

fn stat() -> FileStat {
    FileStat {
        path: "/work/app/main.rs".into(),
        kind: FileKind::File as i32,
        size: 12,
        mtime_ms: Some(1_700_000_000_000),
        mode: 0o100644,
        readonly: false,
        ino: Some(77),
        nlink: Some(1),
        atime_ms: Some(1),
        ctime_ms: None,
    }
}

fn inputs() -> Vec<input::Kind> {
    let exec = |kind| input::Kind::Exec(ExecInput { kind: Some(kind) });
    let term = |kind| input::Kind::Term(TermInput { kind: Some(kind) });
    vec![
        input::Kind::Cancel(Cancel {}),
        exec(exec_input::Kind::Stdin(b"y\n".to_vec())),
        exec(exec_input::Kind::CloseStdin(Empty {})),
        exec(exec_input::Kind::Resize(PtySize { rows: 50, cols: 120 })),
        exec(exec_input::Kind::Kill(2)),
        term(term_input::Kind::Input(b"ls\r".to_vec())),
        term(term_input::Kind::Resize(PtySize { rows: 40, cols: 100 })),
        term(term_input::Kind::TakeControl(Empty {})),
        term(term_input::Kind::ReleaseControl(Empty {})),
        term(term_input::Kind::Kill(15)),
        term(term_input::Kind::Detach(Empty {})),
        input::Kind::FileChunk(FileChunk { offset: 1 << 33, data: b"fn main() {}".to_vec() }),
        input::Kind::ServerCliAnswer(ServerCliAnswer { allow: true }),
    ]
}

fn outputs() -> Vec<output::Kind> {
    let exec = |kind| output::Kind::Exec(ExecEvent { kind: Some(kind) });
    let term = |kind| output::Kind::TermEvent(TermEvent { kind: Some(kind) });
    vec![
        output::Kind::Refused(Refused {
            code: RefusalCode::ForbiddenPath as i32,
            message: "outside".into(),
            errno: "EACCES".into(),
            actual_sha256: None,
        }),
        output::Kind::Refused(Refused {
            code: RefusalCode::PreconditionFailed as i32,
            message: "changed".into(),
            errno: String::new(),
            actual_sha256: Some("cd".repeat(32)),
        }),
        output::Kind::Description(NodeDescription {
            versions: vec![VERSION.into()],
            kinds: vec![NodeKind::CommonAgent as i32],
            node_version: "0.1.0".into(),
            os: "macos".into(),
            arch: "aarch64".into(),
            encodings: ENCODINGS.iter().map(|e| *e as i32).collect(),
            environment: None,
            os_name: Some("macOS".into()),
            os_version: Some("15.2".into()),
            ose_version: Some("1.139.1".into()),
        }),
        exec(exec_event::Kind::Started(321)),
        exec(exec_event::Kind::Stdout(ExecOutput { offset: 0, data: b"ok\n".to_vec() })),
        exec(exec_event::Kind::Stderr(ExecOutput { offset: 3, data: b"warn\n".to_vec() })),
        exec(exec_event::Kind::Exit(ExitStatus { code: Some(0), signal: None })),
        exec(exec_event::Kind::Error("no such file".into())),
        output::Kind::TermCreated(TermCreated { created: true, term: Some(info()) }),
        output::Kind::TermList(TermInfoList { terms: vec![info(), info()] }),
        output::Kind::Term(info()),
        output::Kind::TermSnapshot(snapshot()),
        term(term_event::Kind::Attached(TermAttached { client: 7, term: Some(info()), epoch: 3 })),
        term(term_event::Kind::Snapshot(snapshot())),
        term(term_event::Kind::Output(TermOutput { offset: 1 << 33, data: b"\x1b[32mok\x1b[0m".to_vec() })),
        term(term_event::Kind::Resized(PtySize { rows: 30, cols: 90 })),
        term(term_event::Kind::Control(TermControlChanged { controller: None })),
        term(term_event::Kind::Refused(TermInputRefused { reason: TermRefusal::Controlled as i32, controller: Some(client()) })),
        term(term_event::Kind::Clients(TermClients { clients: vec![client()] })),
        term(term_event::Kind::Title(TermTitle { title: Some("vim".into()) })),
        term(term_event::Kind::Exit(ExitStatus { code: None, signal: Some(1) })),
        term(term_event::Kind::Error("too slow".into())),
        output::Kind::Done(Done {}),
        output::Kind::FileStat(stat()),
        output::Kind::DirListing(DirListing {
            path: "/work/app".into(),
            entries: vec![DirEntry {
                name: "main.rs".into(),
                kind: FileKind::File as i32,
                size: 12,
                mtime_ms: Some(1),
                mode: Some(0o100644),
                ino: Some(77),
            }],
        }),
        output::Kind::FileRead(FileReadHead {
            path: "/work/app/main.rs".into(),
            size: 1 << 34,
            mtime_ms: None,
            sha256: Some("ef".repeat(32)),
            offset: 4096,
            len: 100,
            eof: false,
            ino: Some(77),
        }),
        output::Kind::FileChunk(FileChunk { offset: 4096, data: vec![0, 1, 2, 255] }),
        output::Kind::FileWritten(FileWritten { path: "/work/app/main.rs".into(), size: 12, sha256: "01".repeat(32) }),
        output::Kind::LinkTarget(LinkTarget { path: "/work/app/cfg".into(), target: "../shared/cfg.toml".into() }),
        output::Kind::GlobMatches(GlobMatches { paths: vec!["/work/app/main.rs".into()], truncated: true }),
        output::Kind::GrepMatches(GrepMatches {
            matches: vec![GrepMatch { path: "/work/app/main.rs".into(), line: 1, text: "fn main() {}".into() }],
            truncated: false,
        }),
        output::Kind::FsWatchEvent(FsWatchEvent { kind: Some(fs_watch_event::Kind::Watching("/work/app".into())) }),
        output::Kind::FsWatchEvent(FsWatchEvent {
            kind: Some(fs_watch_event::Kind::Changes(FsChanges {
                events: vec![
                    FsChange { kind: FsChangeKind::Created as i32, path: "/work/app/a.rs".into(), to: None },
                    FsChange { kind: FsChangeKind::Renamed as i32, path: "/work/app/b".into(), to: Some("/work/app/c".into()) },
                ],
            })),
        }),
        output::Kind::FsWatchEvent(FsWatchEvent { kind: Some(fs_watch_event::Kind::Overflow(Empty {})) }),
        output::Kind::ServerCliAsk(ServerCliAsk { prompt: "Run gh on the server?".into() }),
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
async fn fr_x9a_every_message_kind_round_trips() {
    let works = works();
    let names: BTreeSet<_> = works.iter().map(work_name).collect();
    assert_eq!(names.len(), works.len(), "one sample per kind of work");
    for kind in works {
        round_trip(Work {
            kind: Some(kind),
            context: Some(WorkContext {
                work_id: vec![7; 16],
                agent: "claude".into(),
                session: "s1".into(),
                deadline_ms: Some(1_800_000_000_000),
                resume_offset: Some(12),
                scope: Some(Sandbox { read_all: false, paths: Vec::new(), network: false, deny_read_globs: Vec::new() }),
            }),
            encoding: Encoding::Zstd as i32,
        })
        .await;
    }
    for kind in inputs() {
        round_trip(Input { kind: Some(kind) }).await;
    }
    for kind in outputs() {
        round_trip(Output { kind: Some(kind) }).await;
    }
}

#[tokio::test]
async fn fr_x9n_environment_round_trips() {
    round_trip(Work { kind: Some(work::Kind::Describe(Describe { environment: true, editor: true })), ..Work::default() }).await;
    let environment = NodeEnvironment {
        os_version: Some("macOS 26.5".into()),
        kernel: Some("25.5.0".into()),
        hostname: "gpu-box".into(),
        user: Some("dev".into()),
        home: Some("/Users/dev".into()),
        shell: Some("/bin/zsh".into()),
        roots: vec!["/work".into(), "/data".into()],
        toolchains: HashMap::from([
            ("git".into(), Toolchain { path: "/usr/bin/git".into(), version: Some("git version 2.50.1".into()) }),
            ("cargo".into(), Toolchain { path: "/opt/cargo/bin/cargo".into(), version: None }),
        ]),
    };
    round_trip(Output {
        kind: Some(output::Kind::Description(NodeDescription {
            versions: vec![VERSION.into()],
            kinds: vec![NodeKind::CommonAgent as i32],
            node_version: "0.1.0".into(),
            os: "macos".into(),
            arch: "aarch64".into(),
            encodings: ENCODINGS.iter().map(|e| *e as i32).collect(),
            environment: Some(environment),
            os_name: None,
            os_version: None,
            ose_version: None,
        })),
    })
    .await;
}

#[tokio::test]
async fn fr_x9a_frames_follow_one_another_on_a_stream() {
    let mut wire = Vec::new();
    for kind in works() {
        write_frame(&mut wire, &Work { kind: Some(kind), ..Work::default() }).await.unwrap();
    }
    let mut reader = wire.as_slice();
    let mut count = 0;
    while let Some(work) = read_frame::<_, Work>(&mut reader).await.unwrap() {
        assert!(work.kind.is_some());
        count += 1;
    }
    assert_eq!(count, works().len());
}

#[tokio::test]
async fn fr_x9a_a_kind_this_schema_lacks_is_refused() {
    // Field 1000, length-delimited and empty: a kind of work a newer schema might add, far from the
    // numbers in use. Its key is (1000 << 3) | 2 = 8002, the varint 0xc2 0x3e.
    let wire = [3u8, 0xc2, 0x3e, 0x00];

    let work: Work = read_frame(&mut wire.as_slice()).await.unwrap().expect("a frame");
    let refusal = work_kind(&work).expect_err("an unknown kind is refused");
    let Some(output::Kind::Refused(refused)) = refusal.kind else { panic!("not a refusal: {refusal:?}") };
    assert_eq!(refused.code(), RefusalCode::UnknownKind);
}

#[tokio::test]
async fn fr_x9a_a_frame_over_the_limit_is_a_bad_frame() {
    let mut wire = Vec::new();
    let mut length = MAX_FRAME as u64 + 1;
    while length >= 0x80 {
        wire.push((length as u8) | 0x80);
        length >>= 7;
    }
    wire.push(length as u8);
    let error = read_frame::<_, Work>(&mut wire.as_slice()).await.expect_err("over the limit");
    assert!(matches!(error, FrameError::TooLarge(_)), "{error:?}");
    let Some(output::Kind::Refused(refused)) = error.refusal().kind else { panic!() };
    assert_eq!(refused.code(), RefusalCode::BadFrame);

    let too_big = Output { kind: Some(output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Stdout(ExecOutput { offset: 0, data: vec![0; MAX_FRAME] })) })) };
    assert!(matches!(write_frame(&mut Vec::new(), &too_big).await, Err(FrameError::TooLarge(_))), "a sender keeps to the limit too");
}

#[tokio::test]
async fn fr_x9a_a_frame_that_does_not_decode_is_a_bad_frame() {
    // A length of 3, then a field 1 of wire type 7, which protobuf does not have.
    let wire = [3u8, 0x0f, 0xff, 0xff];
    let error = read_frame::<_, Work>(&mut wire.as_slice()).await.expect_err("not protobuf");
    assert!(matches!(error, FrameError::Decode(_)), "{error:?}");
    let Some(output::Kind::Refused(refused)) = error.refusal().kind else { panic!() };
    assert_eq!(refused.code(), RefusalCode::BadFrame);

    let cut = [5u8, 0x0a, 0x00];
    let error = read_frame::<_, Work>(&mut cut.as_slice()).await.expect_err("cut short");
    assert!(matches!(error, FrameError::Truncated), "{error:?}");
}

/// The kinds that take inputs: exec, attach, the file writes, a VSIX (FR-L31.14a), the file watch
/// (SPEC `FR-X9j`) and the server CLI call (FR-X8).
fn takes_input(kind: &work::Kind) -> bool {
    matches!(
        kind,
        work::Kind::Exec(_)
            | work::Kind::TermAttach(_)
            | work::Kind::FsWrite(_)
            | work::Kind::FsPwrite(_)
            | work::Kind::OseVsixPut(_)
            | work::Kind::FsWatch(_)
            | work::Kind::ServerCli(_)
    )
}

#[test]
fn fr_x9a_an_input_of_another_kind_is_refused() {
    let works = works();
    let exec = works.iter().find(|w| matches!(w, work::Kind::Exec(_))).unwrap();
    let attach = works.iter().find(|w| matches!(w, work::Kind::TermAttach(_))).unwrap();
    let server_cli = works.iter().find(|w| matches!(w, work::Kind::ServerCli(_))).unwrap();
    let writes: Vec<_> = works.iter().filter(|w| matches!(w, work::Kind::FsWrite(_) | work::Kind::FsPwrite(_) | work::Kind::OseVsixPut(_))).collect();
    assert_eq!(writes.len(), 3);
    for input in inputs() {
        let input = Input { kind: Some(input) };
        let cancel = matches!(input.kind, Some(input::Kind::Cancel(_)));
        let for_exec = matches!(input.kind, Some(input::Kind::Exec(_)));
        let for_term = matches!(input.kind, Some(input::Kind::Term(_)));
        let chunk = matches!(input.kind, Some(input::Kind::FileChunk(_)));
        let answer = matches!(input.kind, Some(input::Kind::ServerCliAnswer(_)));
        assert_eq!(input_for(exec, &input).is_ok(), for_exec || cancel);
        assert_eq!(input_for(attach, &input).is_ok(), for_term || cancel);
        // A server CLI call takes an exec's input and the terminal's answer, sent by the node
        // (FR-X8).
        assert_eq!(input_for(server_cli, &input).is_ok(), for_exec || cancel || answer);
        for write in &writes {
            assert_eq!(input_for(write, &input).is_ok(), chunk || cancel, "{}", work_name(write));
        }
        let watch = works.iter().find(|w| matches!(w, work::Kind::FsWatch(_))).unwrap();
        assert_eq!(input_for(watch, &input).is_ok(), cancel, "a watch takes only Cancel");
        for unary in works.iter().filter(|w| !takes_input(w)) {
            let refusal = input_for(unary, &input).expect_err("a unary kind takes no input");
            let Some(output::Kind::Refused(refused)) = refusal.kind else { panic!() };
            assert_eq!(refused.code(), RefusalCode::WrongInput, "{}", work_name(unary));
        }
    }
    let empty = Input { kind: None };
    assert!(input_for(exec, &empty).is_err(), "an input of a kind this schema lacks");
}

#[test]
fn fr_x9a_payloads_are_cut_into_chunks() {
    let data = vec![1u8; MAX_CHUNK * 2 + 5];
    let sizes: Vec<_> = chunks(&data).map(<[u8]>::len).collect();
    assert_eq!(sizes, [MAX_CHUNK, MAX_CHUNK, 5]);
    assert_eq!(chunks(&[]).count(), 0);
}

#[test]
fn fr_x9j_the_file_data_kinds_compress_chunk_by_chunk() {
    for kind in works() {
        let work = Work { kind: Some(kind.clone()), encoding: Encoding::Zstd as i32, ..Work::default() };
        let data = matches!(
            kind,
            work::Kind::FsRead(_) | work::Kind::FsWrite(_) | work::Kind::FsPwrite(_) | work::Kind::OseVsixPut(_)
        );
        assert_eq!(carries_chunks(&kind), data, "{}", work_name(&kind));
        let expected = if data { Compression::ZstdChunks } else { Compression::ZstdStream };
        assert_eq!(compression(&work, &kind).unwrap(), expected, "{}", work_name(&kind));
    }
}
