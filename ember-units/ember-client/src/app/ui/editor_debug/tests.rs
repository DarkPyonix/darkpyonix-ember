use super::*;
use compose_rust::protocol::{HostEvent, Mutation, PropertyValue, decode_batch, encode_event};
use compose_rust::schema::{EventPayload, PropertyKind, WidgetKind};
use dioxus_compose::html::HtmlDom;

thread_local! {
    static REQUESTS: RefCell<Vec<DebugRequest>> = const { RefCell::new(Vec::new()) };
    static TASK_RUNS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn record(request: DebugRequest) {
    REQUESTS.with_borrow_mut(|requests| requests.push(request));
}

fn requests() -> Vec<DebugRequest> {
    REQUESTS.with_borrow_mut(std::mem::take)
}

fn uri() -> UriComponents {
    UriComponents::remote("sample", "/work/main.py")
}

fn breakpoint() -> SourceBreakpoint {
    SourceBreakpoint {
        id: "bp".into(),
        uri: uri(),
        line: 2,
        column: None,
        condition: Some("count > 0".into()),
        hit_condition: Some("3".into()),
        log_message: None,
        triggered_by: None,
        triggered_in: Vec::new(),
        enabled: true,
        verified: false,
        adapter_line: None,
        message: None,
        adapter_id: None,
        raw: Default::default(),
    }
}

fn gutter_editor() -> Element {
    use dioxus_compose::prelude::*;
    let uri = uri();
    let text = "first\nsecond\n";
    let view = DebugView {
        breakpoints: vec![breakpoint()],
        ..Default::default()
    };
    let gutter = breakpoint_gutter(
        &uri,
        text,
        0,
        &view,
        GutterDecorations::new([GutterDecoration::bar(0, 1, 0)]),
    );
    rsx! {
        CodeEditor {
            text,
            gutter_decorations: gutter,
            on_decoration_click: move |id| {
                if let Some(request) = toggle_from_gutter(&uri, id) {
                    record(request);
                }
            }
        }
    }
}

#[test]
fn fr_l31_42_code_editor_glyph_margin_toggles_empty_and_marked_lines() {
    let mut host = dioxus_compose::Host::new(gutter_editor);
    let batch = decode_batch(host.rebuild().unwrap()).unwrap();
    let editor = batch
        .iter()
        .find_map(|mutation| match mutation {
            Mutation::Create {
                node_id,
                widget: WidgetKind::CodeEditor,
            } => Some(*node_id),
            _ => None,
        })
        .unwrap();
    let marks = batch
        .iter()
        .find_map(|mutation| match mutation {
            Mutation::SetProp {
                node_id,
                property: PropertyKind::GutterDecorations,
                value: PropertyValue::Bytes(bytes),
            } if *node_id == editor => {
                Some(GutterDecorations::from_bytes(bytes.to_vec()).decorations())
            }
            _ => None,
        })
        .unwrap();
    let click_handler = batch
        .iter()
        .find_map(|mutation| match mutation {
            Mutation::SetProp {
                node_id,
                property: PropertyKind::OnDecorationClick,
                value: PropertyValue::Integer(id),
            } if *node_id == editor => Some(*id as u64),
            _ => None,
        })
        .unwrap();
    assert_eq!(marks.len(), 4);
    assert_eq!(marks[0], GutterDecoration::bar(0, 1, 0));
    assert_eq!(marks[1].glyph, ' ' as u32);
    assert_eq!(marks[2].glyph, '◆' as u32);
    assert_eq!(marks[3].line, 2);

    for id in [marks[1].id, marks[2].id, 41] {
        let mut bytes = Vec::new();
        encode_event(
            &HostEvent::new(
                editor,
                click_handler,
                EventPayload::DecorationActivated { decoration: id },
            ),
            &mut bytes,
        )
        .unwrap();
        host.dispatch_event(&bytes).unwrap();
    }
    assert_eq!(
        requests(),
        [
            DebugRequest::ToggleBreakpoint {
                uri: uri(),
                line: 1
            },
            DebugRequest::ToggleBreakpoint {
                uri: uri(),
                line: 2
            },
        ]
    );
}

fn click(dom: &mut HtmlDom, id: &str) {
    dom.layout(1000.0, 600.0, 1.0);
    let node = dom.element_by_id(id).unwrap();
    let rect = dom.display_list().unwrap().get(node).unwrap().rect;
    dom.click(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    dom.render();
}

fn stopped_session() -> SessionInfo {
    SessionInfo {
        id: "session".into(),
        name: "Python".into(),
        debug_type: "debugpy".into(),
        request: "launch".into(),
        parent: None,
        state: SessionState::Stopped {
            reason: "breakpoint".into(),
            thread_id: Some(7),
            description: None,
            text: None,
        },
        thread_id: Some(7),
        frame_id: None,
        can_set_variables: false,
        no_debug: false,
    }
}

fn running_session() -> SessionInfo {
    SessionInfo {
        state: SessionState::Running,
        thread_id: None,
        ..stopped_session()
    }
}

fn toolbar() -> Element {
    rsx! { DebugToolbar { session: stopped_session(), pause_thread: Some(7), send: record } }
}

fn running_toolbar() -> Element {
    rsx! { DebugToolbar { session: running_session(), pause_thread: Some(5), send: record } }
}

// Code-OSS's toolbar puts 일시 중지 where 계속 is while the session runs; the steps wait for a stop.
#[test]
fn fr_l31_42_debug_toolbar_pauses_a_running_session() {
    let mut dom = HtmlDom::new(running_toolbar);
    dom.layout(1000.0, 600.0, 1.0);
    assert!(dom.element_by_id("debug-continue").is_none());
    for id in ["debug-pause", "debug-over", "debug-into", "debug-out", "debug-stop"] {
        click(&mut dom, id);
    }
    assert_eq!(
        requests(),
        [
            DebugRequest::Pause {
                session: "session".into(),
                thread_id: 5
            },
            DebugRequest::Stop {
                session: Some("session".into())
            },
        ]
    );
}

#[test]
fn fr_l31_42_debug_toolbar_dispatches_all_six_actions() {
    let mut dom = HtmlDom::new(toolbar);
    for id in [
        "debug-continue",
        "debug-over",
        "debug-into",
        "debug-out",
        "debug-restart",
        "debug-stop",
    ] {
        click(&mut dom, id);
    }
    let session = "session".to_string();
    assert_eq!(
        requests(),
        [
            DebugRequest::Continue {
                session: session.clone(),
                thread_id: 7
            },
            DebugRequest::StepOver {
                session: session.clone(),
                thread_id: 7
            },
            DebugRequest::StepInto {
                session: session.clone(),
                thread_id: 7
            },
            DebugRequest::StepOut {
                session: session.clone(),
                thread_id: 7
            },
            DebugRequest::Restart {
                session: session.clone()
            },
            DebugRequest::Stop {
                session: Some(session)
            },
        ]
    );
}

fn run_picker() -> Element {
    let mut state = use_hook(|| {
        let mut state = DebugControls::default();
        state.apply(&DebugUpdate::Configurations {
            configurations: ["Python", "Tests"]
                .into_iter()
                .map(|name| ConfigInfo {
                    name: name.to_string(),
                    debug_type: "debugpy".into(),
                    request: "launch".into(),
                    compound: false,
                })
                .collect(),
            error: None,
        }, &DebugView::default());
        Signal::new(state)
    });
    let configuration = state.read().run_command();
    let names = state.read().configuration_names();
    rsx! {
        RunPicker {
            configurations: names,
            selected: state.read().selected.clone(),
            error: None,
            enabled: configuration.is_some(),
            select: move |name| state.write().selected = Some(name),
            run: move |_| { if let Some(request) = &configuration { record(request.clone()); } },
            refresh: move |_| {},
            tasks: move |_| {},
            run_task: move |_| TASK_RUNS.set(TASK_RUNS.get() + 1),
        }
    }
}

// The task runner's 실행 stays beside 디버깅 시작: one runs the default task, the other starts the
// chosen launch configuration, and neither does the other's job.
#[test]
fn fr_l31_42_the_task_run_and_the_debug_start_sit_side_by_side() {
    let mut dom = HtmlDom::new(run_picker);
    TASK_RUNS.set(0);
    click(&mut dom, "task-run");
    assert_eq!(TASK_RUNS.get(), 1);
    assert_eq!(requests(), []);
    click(&mut dom, "debug-run");
    assert_eq!(TASK_RUNS.get(), 1);
    assert_eq!(
        requests(),
        [DebugRequest::Start {
            selector: ConfigSelector::Name("Python".into()),
            no_debug: false,
        }]
    );
    // In the top bar's order: the picker, 실행, then 디버깅 시작.
    let order: Vec<_> = ["debug-configurations", "task-run", "debug-run"]
        .into_iter()
        .map(|id| {
            let node = dom.element_by_id(id).unwrap();
            dom.display_list().unwrap().get(node).unwrap().rect.x
        })
        .collect();
    assert!(order[0] < order[1] && order[1] < order[2], "{order:?}");
}

fn configured(view: DebugView) -> DebugControls {
    let mut controls = DebugControls::default();
    controls.apply(
        &DebugUpdate::Configurations {
            configurations: vec![ConfigInfo {
                name: "Python".into(),
                debug_type: "debugpy".into(),
                request: "launch".into(),
                compound: false,
            }],
            error: None,
        },
        &view,
    );
    controls
}

fn showing(session: SessionInfo) -> DebugView {
    DebugView {
        active: Some(session.id.clone()),
        sessions: vec![session],
        ..Default::default()
    }
}

// F5 and Shift+F5 as Code-OSS binds them: start when nothing runs, continue when stopped, nothing
// while running; stop the shown session, else leave the key to the task runner.
#[test]
fn fr_l31_42_f5_starts_or_continues_and_shift_f5_stops_the_session() {
    let idle = configured(DebugView::default());
    assert_eq!(
        idle.f5_command(),
        Some(DebugRequest::Start {
            selector: ConfigSelector::Name("Python".into()),
            no_debug: false,
        })
    );
    assert_eq!(idle.stop_command(), None);
    assert_eq!(DebugControls::default().f5_command(), None, "no configuration to start");

    let stopped = configured(showing(stopped_session()));
    assert_eq!(
        stopped.f5_command(),
        Some(DebugRequest::Continue {
            session: "session".into(),
            thread_id: 7
        })
    );
    assert_eq!(
        stopped.stop_command(),
        Some(DebugRequest::Stop {
            session: Some("session".into())
        })
    );

    let running = configured(showing(running_session()));
    assert_eq!(running.f5_command(), None);
    assert!(running.stop_command().is_some());

    let ended = configured(showing(SessionInfo {
        state: SessionState::Terminated,
        ..stopped_session()
    }));
    assert!(matches!(ended.f5_command(), Some(DebugRequest::Start { .. })));
    assert_eq!(ended.stop_command(), None);
}

// The bridge's stopped location is the gutter's arrow, and a breakpoint the adapter has not
// verified is hollow while a session runs.
#[test]
fn fr_l31_42_the_gutter_marks_the_stopped_line_and_unverified_breakpoints() {
    let text = "a\nb\nc\n";
    let glyphs = |view: &DebugView| -> Vec<char> {
        breakpoint_gutter(&uri(), text, 0, view, GutterDecorations::default())
            .decorations()
            .into_iter()
            .map(|d| char::from_u32(d.glyph).unwrap())
            .collect()
    };
    let plain = SourceBreakpoint {
        condition: None,
        hit_condition: None,
        ..breakpoint()
    };
    let mut view = DebugView {
        breakpoints: vec![plain.clone()],
        ..Default::default()
    };
    assert_eq!(glyphs(&view)[1], '●', "no session: the user's mark");
    view.breakpoints[0].triggered_by = Some("other".into());
    assert_eq!(glyphs(&view)[1], '◇', "it waits for another one");
    view = DebugView {
        breakpoints: vec![plain.clone()],
        ..showing(running_session())
    };
    assert_eq!(glyphs(&view)[1], '○', "a session the adapter did not verify it for");
    view.breakpoints[0].verified = true;
    assert_eq!(glyphs(&view)[1], '●');
    view.stopped_at = Some(crate::editor::StoppedLocation {
        session: "session".into(),
        thread_id: 7,
        frame_id: 1,
        uri: uri(),
        line: 3,
        column: 1,
    });
    let marks = glyphs(&view);
    assert_eq!((marks[1], marks[2]), ('●', '▶'));
    // The arrow line is still a toggle target.
    let decorations = breakpoint_gutter(&uri(), text, 0, &view, GutterDecorations::default()).decorations();
    assert_eq!(
        toggle_from_gutter(&uri(), decorations[2].id),
        Some(DebugRequest::ToggleBreakpoint { uri: uri(), line: 3 })
    );
}

#[test]
fn fr_l31_42_run_button_starts_the_selected_configuration() {
    let mut dom = HtmlDom::new(run_picker);
    click(&mut dom, "debug-configurations");
    click(&mut dom, "debug-config-1");
    click(&mut dom, "debug-run");
    assert_eq!(
        requests(),
        [DebugRequest::Start {
            selector: ConfigSelector::Name("Tests".into()),
            no_debug: false,
        }]
    );
}

thread_local! {
    static CLOSES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static LOADS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn breakpoint_editor() -> Element {
    rsx! { BreakpointEditor { breakpoint: BreakpointDraft::of(&breakpoint(), &[breakpoint()]), folder: "/work", style: "", lines: HashMap::new(), to_read: Vec::new(), read: |_| {}, send: record, close: |_| CLOSES.set(CLOSES.get() + 1) } }
}

#[test]
fn fr_l31_42_breakpoint_editor_saves_conditions_and_log_messages() {
    let mut dom = HtmlDom::new(breakpoint_editor);
    dom.layout(1000.0, 600.0, 1.0);
    let condition = dom.element_by_id("debug-breakpoint-condition").expect("the editor is open as it shows");
    let hit = dom.element_by_id("debug-breakpoint-hit").unwrap();
    let log = dom.element_by_id("debug-breakpoint-log").unwrap();
    dom.input(condition, "count == 2");
    dom.input(hit, "> 4");
    dom.input(log, "count = {count}");
    CLOSES.set(0);
    click(&mut dom, "debug-save-breakpoint");
    assert_eq!(
        requests(),
        [DebugRequest::EditBreakpoint {
            id: "bp".into(),
            condition: Some("count == 2".into()),
            hit_condition: Some("> 4".into()),
            log_message: Some("count = {count}".into()),
            triggered_by: None,
            enabled: true,
        }]
    );
    assert_eq!(CLOSES.get(), 1, "저장 closes the editor");
}

#[test]
fn fr_l31_42_breakpoint_editor_opens_with_the_keyboard_in_the_condition() {
    let mut dom = HtmlDom::new(breakpoint_editor);
    dom.layout(1000.0, 600.0, 1.0);
    let condition = dom.element_by_id("debug-breakpoint-condition");
    assert!(condition.is_some());
    assert_eq!(dom.focused(), condition);
}

#[test]
fn fr_l31_42_breakpoint_editor_fields_have_the_themes_colours() {
    let mut dom = HtmlDom::new(breakpoint_editor);
    dom.layout(1000.0, 600.0, 1.0);
    for id in ["debug-breakpoint-condition", "debug-breakpoint-hit", "debug-breakpoint-log"] {
        assert!(dom.element_by_id(id).is_some(), "{id}");
    }
    // The class whose rule sets ground and ink from the theme's tokens (#1542).
    let source = include_str!("../editor_debug.rs");
    for id in ["condition", "hit", "log"] {
        assert!(source.contains(&format!("input {{ id: \"debug-breakpoint-{id}\", class: \"ed-dbg-input\"")), "{id}");
    }
    let css = include_str!("../../../../assets/editor/editor.css");
    let rule = css.lines().find(|l| l.starts_with(".ed-dbg-input{")).expect("the field's rule");
    assert!(rule.contains("background:var(--surface)") && rule.contains("color:var(--text)"), "{rule}");
}

#[test]
fn fr_l31_42_breakpoint_editor_stands_at_its_line() {
    let pane = Some(PaneBox { x: 300.0, y: 100.0, width: 800.0, height: 600.0 });
    let line = |x: f32, y: f32| Some(CodeRect::new(x, y, 1.0, 22.0));
    // Under the line.
    let style = breakpoint_editor_style(line(360.0, 200.0), pane);
    assert_eq!(style, "position:fixed; left:360px; top:222px; bottom:auto; max-height:400px;");
    // Above it near the bottom of the pane.
    let style = breakpoint_editor_style(line(360.0, 640.0), pane);
    assert_eq!(style, "position:fixed; left:360px; top:auto; bottom:calc(100vh - 640px); max-height:400px;");
    // Scrolled sideways, it stays in the pane.
    assert!(breakpoint_editor_style(line(-500.0, 200.0), pane).contains("left:300px;"));
    assert!(breakpoint_editor_style(line(2000.0, 200.0), pane).contains("left:860px;"));
    // Out of sight with its line, and before the editor said where that is.
    for (line, pane) in [(line(360.0, 60.0), pane), (line(360.0, 700.0), pane), (None, pane), (line(360.0, 200.0), None)] {
        assert_eq!(breakpoint_editor_style(line, pane), "display:none;");
    }
}

#[test]
fn fr_l31_42_breakpoint_editor_opens_only_when_asked_not_on_the_caret_line() {
    let mut controls = DebugControls {
        view: DebugView { breakpoints: vec![breakpoint()], ..Default::default() },
        ..Default::default()
    };
    // The caret on line 2, the breakpoint's line, opens nothing (#1158): nothing asked for it.
    assert_eq!(controls.editing_target(&uri()), None);
    // Edit Breakpoint asks for it, for this breakpoint only, in its own file only.
    controls.editing = Some(Editing::Breakpoint("bp".into()));
    assert_eq!(controls.editing_target(&uri()), Some(BreakpointDraft::of(&breakpoint(), &[])));
    assert_eq!(controls.editing_target(&UriComponents::remote("sample", "/work/other.py")), None);
    controls.editing = Some(Editing::Breakpoint("gone".into()));
    assert_eq!(controls.editing_target(&uri()), None);
}

#[test]
fn fr_l31_42_escape_closes_the_breakpoint_editor() {
    use dioxus_compose::html::prelude::dioxus_elements::{Code, Modifiers};
    let mut dom = HtmlDom::new(breakpoint_editor);
    dom.layout(1000.0, 600.0, 1.0);
    let condition = dom.element_by_id("debug-breakpoint-condition").unwrap();
    dom.input(condition, "count == 2");
    CLOSES.set(0);
    dom.key_down(condition, Key::Escape, Code::Escape, Modifiers::empty());
    assert_eq!(CLOSES.get(), 1);
    assert!(requests().is_empty(), "nothing is saved");
}

fn new_logpoint_editor() -> Element {
    rsx! { BreakpointEditor { breakpoint: BreakpointDraft::new(&uri(), 1, Field::Log, &[]), folder: "/work", style: "", lines: HashMap::new(), to_read: Vec::new(), read: |_| {}, send: record, close: |_| {} } }
}

#[test]
fn fr_l31_42_a_new_breakpoint_is_added_when_its_editor_is_saved() {
    let mut dom = HtmlDom::new(new_logpoint_editor);
    dom.layout(1000.0, 600.0, 1.0);
    let log = dom.element_by_id("debug-breakpoint-log");
    assert!(log.is_some());
    assert_eq!(dom.focused(), log, "a logpoint starts in its message");
    dom.input(log.unwrap(), "here");
    assert!(requests().is_empty(), "nothing is added before 저장");
    click(&mut dom, "debug-save-breakpoint");
    assert_eq!(
        requests(),
        [DebugRequest::AddBreakpoint {
            uri: uri(),
            line: 1,
            column: None,
            condition: None,
            hit_condition: None,
            log_message: Some("here".into()),
            triggered_by: None,
        }]
    );
}

#[test]
fn fr_l31_42_a_new_breakpoint_has_its_editor_in_its_own_file_only() {
    let controls = DebugControls {
        editing: Some(Editing::New { uri: uri(), line: 5, first: Field::Condition }),
        ..Default::default()
    };
    assert_eq!(controls.editing_target(&uri()), Some(BreakpointDraft::new(&uri(), 5, Field::Condition, &[])));
    assert_eq!(controls.editing_target(&UriComponents::remote("sample", "/work/other.py")), None);
}

#[test]
fn fr_l31_42_a_secondary_press_asks_for_the_menu_over_the_gutter_only() {
    use compose_rust::{PointerEvent, PointerType, WheelDeltaMode};
    let at = |kind, gutter_line| CodePointer {
        event: PointerEvent::new(kind, 1, PointerType::Mouse, 0.0, 0.0, 2, 0, 0, 0, 0.0, 0.0, WheelDeltaMode::Pixel, 0),
        position: None,
        gutter_line,
    };
    assert_eq!(gutter_menu_line(&at(PointerKind::ContextMenu, Some(0))), Some(1), "lines are counted from 1");
    assert_eq!(gutter_menu_line(&at(PointerKind::ContextMenu, None)), None, "over the text");
    assert_eq!(gutter_menu_line(&at(PointerKind::Down, Some(0))), None, "a press toggles, on its own path");
}

fn labels(rows: &[GutterRow]) -> Vec<String> {
    let label = |row: &GutterRow| match row {
        GutterRow::Item(label, _) => label.clone(),
        GutterRow::Group(label, items) => {
            format!("{label}: {}", items.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>().join(", "))
        }
        GutterRow::Separator => "-".to_owned(),
    };
    rows.iter().map(label).collect()
}

#[test]
fn fr_l31_42_the_gutter_menu_offers_what_its_line_can_do() {
    let mut view = DebugView { breakpoints: vec![breakpoint()], ..Default::default() };
    let at = |view: &DebugView, line| labels(&gutter_menu_rows(view, &uri(), line));
    assert_eq!(at(&view, 1), ["중단점 추가", "조건부 중단점 추가", "로그포인트 추가", "트리거된 중단점 추가"]);
    assert_eq!(at(&view, 2), ["중단점 제거", "중단점 편집", "중단점 사용 안 함"]);
    // Turning it off keeps the rest of it.
    assert_eq!(
        gutter_menu_rows(&view, &uri(), 2)[2],
        GutterRow::Item(
            "중단점 사용 안 함".into(),
            GutterChoice::Send(Box::new(DebugRequest::EditBreakpoint {
                id: "bp".into(),
                condition: Some("count > 0".into()),
                hit_condition: Some("3".into()),
                log_message: None,
                triggered_by: None,
                enabled: false,
            }))
        )
    );
    view.breakpoints[0].enabled = false;
    assert_eq!(at(&view, 2)[2], "중단점 사용");
    view.breakpoints[0].log_message = Some("here".into());
    assert_eq!(at(&view, 2), ["로그포인트 제거", "로그포인트 편집", "로그포인트 사용"]);
}

#[test]
fn fr_l31_42_the_gutter_menu_runs_to_the_line_while_the_session_is_stopped() {
    let stopped = showing(stopped_session());
    let rows = gutter_menu_rows(&stopped, &uri(), 4);
    assert_eq!(labels(&rows)[4..], ["-", "줄까지 실행"]);
    let run = DebugRequest::RunToLine { uri: uri(), line: 4 };
    assert_eq!(rows[5], GutterRow::Item("줄까지 실행".into(), GutterChoice::Send(Box::new(run))));
    assert_eq!(gutter_menu_rows(&showing(running_session()), &uri(), 4).len(), 4);
}

#[test]
fn fr_l31_42_the_gutter_menu_lists_each_breakpoint_of_a_line_that_has_several() {
    let inline = |id: &str, column, enabled| SourceBreakpoint { id: id.into(), column: Some(column), enabled, ..breakpoint() };
    let view = DebugView {
        breakpoints: vec![inline("b", 12, false), inline("a", 5, true), breakpoint()],
        ..Default::default()
    };
    let rows = gutter_menu_rows(&view, &uri(), 2);
    assert_eq!(
        labels(&rows),
        [
            "중단점 제거: 줄 중단점 제거, 5열의 인라인 중단점 제거, 12열의 인라인 중단점 제거",
            "중단점 편집: 줄 중단점 편집, 5열의 인라인 중단점 편집, 12열의 인라인 중단점 편집",
            "중단점 사용/사용 안 함: 줄 중단점 사용 안 함, 5열의 인라인 중단점 사용 안 함, 12열의 인라인 중단점 사용",
        ]
    );
    let GutterRow::Group(_, items) = &rows[0] else { panic!("a submenu") };
    assert_eq!(items[1].1, GutterChoice::Send(Box::new(DebugRequest::RemoveBreakpoint { id: "a".into() })));
}

thread_local! {
    static CHOICES: RefCell<Vec<GutterChoice>> = const { RefCell::new(Vec::new()) };
}

fn gutter_menu_of_two() -> Element {
    let other = SourceBreakpoint { id: "other".into(), column: Some(5), ..breakpoint() };
    let view = DebugView { breakpoints: vec![breakpoint(), other], ..Default::default() };
    let rows = gutter_menu_rows(&view, &uri(), 2);
    rsx! {
        GutterMenu { line: 2, rows, x: 10.0, y: 10.0, pane: None,
            choose: |choice| CHOICES.with_borrow_mut(|choices| choices.push(choice)), close: |_| {} }
    }
}

#[test]
fn fr_l31_42_the_gutter_menu_opens_a_submenu_and_acts_on_the_chosen_breakpoint() {
    let mut dom = HtmlDom::new(gutter_menu_of_two);
    dom.layout(1000.0, 600.0, 1.0);
    assert!(dom.element_by_id("debug-gutter-submenu").is_none());
    click(&mut dom, "debug-gutter-menu-1");
    assert!(CHOICES.with_borrow(Vec::is_empty), "opening a submenu chooses nothing");
    click(&mut dom, "debug-gutter-submenu-1");
    assert_eq!(CHOICES.with_borrow_mut(std::mem::take), [GutterChoice::Edit(Editing::Breakpoint("other".into()))]);
    // The same row closes it.
    click(&mut dom, "debug-gutter-menu-1");
    assert!(dom.element_by_id("debug-gutter-submenu").is_none());
}

#[test]
fn fr_l31_42_the_gutter_menu_stays_inside_the_code_area() {
    let pane = Some(PaneBox { x: 300.0, y: 100.0, width: 800.0, height: 600.0 });
    let rows = gutter_menu_rows(&DebugView::default(), &uri(), 1);
    assert_eq!(gutter_menu_place(310.0, 200.0, &rows, pane), (310.0, 200.0));
    // Four rows of 34 px, 4 px of padding and the borders.
    assert_eq!(gutter_menu_place(1090.0, 690.0, &rows, pane), (860.0, 554.0));
    assert_eq!(gutter_menu_style((860.0, 554.0)), "position:fixed; left:860px; top:554px; right:auto; width:240px;");
    // A submenu is level with its row, right of the menu or, without room there, left of it.
    assert_eq!(gutter_submenu_place((310.0, 200.0), &rows, 2, 3, pane), (550.0, 268.0));
    assert_eq!(gutter_submenu_place((860.0, 200.0), &rows, 2, 3, pane), (620.0, 268.0));
}

/// Two files with a breakpoint each and a logpoint, which nothing can wait for.
fn others() -> Vec<SourceBreakpoint> {
    let at = |id: &str, path: &str, line| SourceBreakpoint {
        id: id.into(),
        uri: UriComponents::remote("sample", path),
        line,
        condition: None,
        hit_condition: None,
        ..breakpoint()
    };
    let log = SourceBreakpoint { log_message: Some("here".into()), ..at("log", "/work/main.py", 9) };
    vec![at("t1", "/work/lib/util.py", 7), log, at("t2", "/elsewhere/x.py", 1)]
}

/// The line of the second one, whose file is not open.
fn second_line() -> Vec<BreakpointLine> {
    vec![BreakpointLine { id: "t2".into(), uri: UriComponents::remote("sample", "/elsewhere/x.py"), line: 1 }]
}

fn triggered_editor() -> Element {
    let draft = BreakpointDraft::new(&uri(), 4, Field::Trigger, &others());
    // The text of the first is there, and the second is still being read.
    let lines = HashMap::from([("t1".to_owned(), Some("return a + b".to_owned()))]);
    rsx! { BreakpointEditor { breakpoint: draft, folder: "/work/", style: "", lines, to_read: second_line(), read: |_| LOADS.set(LOADS.get() + 1), send: record, close: |_| {} } }
}

#[test]
fn fr_l31_42_the_breakpoint_editor_lists_what_a_breakpoint_can_wait_for() {
    let mut dom = HtmlDom::new(triggered_editor);
    dom.layout(1000.0, 600.0, 1.0);
    let first = dom.element_by_id("debug-breakpoint-trigger-1");
    assert!(first.is_some());
    assert_eq!(dom.focused(), first, "the first one is chosen and has the keyboard");
    assert!(dom.element_by_id("debug-breakpoint-trigger-3").is_none(), "a logpoint is no choice");
    assert!(dom.element_by_id("debug-breakpoint-condition").is_none(), "it waits, and has nothing else");
    click(&mut dom, "debug-breakpoint-trigger-2");
    click(&mut dom, "debug-save-breakpoint");
    let added = |triggered_by| DebugRequest::AddBreakpoint {
        uri: uri(),
        line: 4,
        column: None,
        condition: None,
        hit_condition: None,
        log_message: None,
        triggered_by,
    };
    assert_eq!(requests(), [added(Some("t2".into()))]);
    // 없음 brings the other fields back.
    click(&mut dom, "debug-breakpoint-trigger-0");
    assert!(dom.element_by_id("debug-breakpoint-condition").is_some());
    click(&mut dom, "debug-save-breakpoint");
    assert_eq!(requests(), [added(None)]);
    let names: Vec<String> = TriggerChoice::all(&others(), None).iter().map(|t| t.label("/work/")).collect();
    assert_eq!(names, ["lib/util.py:7", "/elsewhere/x.py:1"]);
}

#[test]
fn fr_l31_42_what_a_breakpoint_can_wait_for_shows_the_text_of_its_line() {
    LOADS.set(0);
    let mut dom = HtmlDom::new(triggered_editor);
    dom.layout(1000.0, 600.0, 1.0);
    assert!(dom.element_by_id("debug-breakpoint-source-0").is_none(), "없음 has no line");
    assert!(dom.element_by_id("debug-breakpoint-source-1").is_some());
    assert!(dom.element_by_id("debug-breakpoint-source-2").is_some());
    // A choice draws the editor again and reads nothing again.
    click(&mut dom, "debug-breakpoint-trigger-2");
    dom.layout(1000.0, 600.0, 1.0);
    assert_eq!(LOADS.get(), 1, "the lines are asked for once, as the editor opens");
    requests();

    let triggers = TriggerChoice::all(&others(), None);
    let lines = HashMap::from([("t1".to_owned(), Some("return a + b".to_owned())), ("t2".to_owned(), None)]);
    assert_eq!(triggers[0].source(&HashMap::new()), "불러오는 중...");
    assert_eq!(triggers[0].source(&lines), "return a + b");
    assert_eq!(triggers[1].source(&lines), "소스를 읽지 못했습니다");
}

#[test]
fn fr_l31_42_only_the_lines_of_files_that_are_not_open_are_read() {
    let triggers = TriggerChoice::all(&others(), None);
    let open = HashMap::from([("t1".to_owned(), Some("return a + b".to_owned()))]);
    assert_eq!(
        lines_to_read(&triggers, &open),
        second_line()
    );
}

#[test]
fn fr_l31_42_a_line_is_being_read_only_while_there_is_a_connection() {
    let asked = second_line();
    let read = |text: Option<&str>, line| HashMap::from([(("t2".to_owned(), line), text.map(str::to_owned))]);
    let known = |read, connected| read_lines(&asked, &read, connected).get("t2").cloned();
    assert_eq!(known(HashMap::new(), true), None, "it is being read");
    assert_eq!(known(HashMap::new(), false), Some(None), "nothing will answer");
    assert_eq!(known(read(Some("import x"), 1), false), Some(Some("import x".to_owned())));
    assert_eq!(known(read(None, 1), true), Some(None), "it could not be read");
    assert_eq!(known(read(Some("the line it was on before"), 9), true), None);
}

#[test]
fn fr_l31_42_the_breakpoint_editor_saves_a_trigger_without_the_other_fields() {
    let draft = BreakpointDraft::of(&breakpoint(), &others());
    assert_eq!(draft.triggers.len(), 2);
    let DebugRequest::EditBreakpoint { condition, hit_condition, log_message, triggered_by, .. } =
        draft.save("x > 1", "2", "here", Some("t1".into()))
    else {
        panic!("an edit")
    };
    assert_eq!((condition, hit_condition, log_message, triggered_by.as_deref()), (None, None, None, Some("t1")));
}

#[test]
fn fr_l31_42_the_breakpoint_editor_opens_in_the_field_its_breakpoint_uses() {
    let plain = SourceBreakpoint { condition: None, hit_condition: None, ..breakpoint() };
    let first = |bp: SourceBreakpoint| BreakpointDraft::of(&bp, &[]).first;
    assert_eq!(first(plain.clone()), Field::Condition);
    assert_eq!(first(breakpoint()), Field::Condition, "a condition and a hit count");
    assert_eq!(first(SourceBreakpoint { hit_condition: Some("3".into()), ..plain.clone() }), Field::HitCount);
    assert_eq!(first(SourceBreakpoint { log_message: Some("x".into()), ..plain.clone() }), Field::Log);
    assert_eq!(first(SourceBreakpoint { triggered_by: Some("t1".into()), ..plain }), Field::Trigger);
}

fn stopped_at(line: u32, column: u32) -> StoppedLocation {
    StoppedLocation {
        session: "session".into(),
        thread_id: 7,
        frame_id: 1,
        uri: uri(),
        line,
        column,
    }
}

// Code-OSS's `debug-top-stack-frame-line`: the stopped line is tinted in the document it is in,
// after the document's own decorations so it covers a diff tint there.
#[test]
fn fr_l31_42_the_stopped_line_is_tinted_over_the_document_decorations() {
    let diff = Decoration::line_background(4, 1, 3, ColorRole::DiffModified);
    let own = || Decorations::new([diff.clone()]);
    let view = DebugView {
        stopped_at: Some(stopped_at(3, 5)),
        ..showing(stopped_session())
    };
    let tinted = stopped_line_decorations(&uri(), 4, &view, own()).decorations();
    assert_eq!(
        tinted,
        [diff.clone(), Decoration::line_background(4, 2, 2, ColorRole::StackFrameHighlight)]
    );
    let other = UriComponents::remote("sample", "/work/other.py");
    assert_eq!(
        stopped_line_decorations(&other, 4, &view, own()).decorations(),
        std::slice::from_ref(&diff),
        "another document keeps its own decorations"
    );
    let running = showing(running_session());
    assert_eq!(
        stopped_line_decorations(&uri(), 4, &running, own()).decorations(),
        std::slice::from_ref(&diff),
        "no stop, no tint"
    );
}

// `focusStackFrame` with `debug.focusEditorOnBreak`: each new stop opens its file at the line;
// the same stop reported again does not move the reader.
#[test]
fn fr_l31_42_a_new_stop_is_revealed_once() {
    let first = stopped_at(3, 5);
    assert_eq!(reveal_target(None, Some(&first)), Some(&first));
    assert_eq!(reveal_target(Some(&first), Some(&first)), None, "the same stop again");
    let next = stopped_at(4, 1);
    assert_eq!(reveal_target(Some(&first), Some(&next)), Some(&next), "a step");
    let other_frame = StoppedLocation {
        frame_id: 2,
        ..first.clone()
    };
    assert_eq!(
        reveal_target(Some(&first), Some(&other_frame)),
        Some(&other_frame),
        "a new stop on the same line after continuing"
    );
    assert_eq!(reveal_target(Some(&first), None), None, "running again");
}

// The focused code editor passes F5 and Shift+F5 on (compose-rust#554), read from the keymap and
// keybindings.json as the page's key handler reads them; other keys stay with the editor.
#[test]
fn fr_l31_42_the_code_editor_passes_f5_and_shift_f5_on() {
    use compose_rust::Key;
    let vscode = |rules: &[KeybindingRule], key, text: &str, shift| {
        code_key_action(Keymap::VsCode, Os::Other, rules, key, text, false, shift, false, false)
    };
    assert_eq!(vscode(&[], Key::F5, "", false), Some(Action::Debug));
    assert_eq!(vscode(&[], Key::F5, "", true), Some(Action::Stop));
    assert_eq!(vscode(&[], Key::F12, "", false), None, "a language chord is not a debug one");
    assert_eq!(vscode(&[], Key::Other, "a", false), None);
    assert_eq!(
        code_key_action(Keymap::VsCode, Os::Other, &[], Key::F5, "", true, false, false, false),
        Some(Action::RunConfig),
        "Ctrl+F5 is Run Without Debugging, not F5"
    );
    assert_eq!(
        code_key_action(Keymap::JetBrains, Os::Other, &[], Key::F9, "", false, true, false, false),
        Some(Action::Debug),
        "the JetBrains keymap's Debug"
    );
    let rule = |key: &str, command: &str| KeybindingRule {
        key: key.into(),
        command: command.into(),
        when: None,
        args: None,
    };
    let unbound = [rule("f5", "-workbench.action.debug.start")];
    assert_eq!(vscode(&unbound, Key::F5, "", false), None, "removed in keybindings.json");
    let moved = [rule("f8", "workbench.action.debug.start")];
    assert_eq!(vscode(&moved, Key::F8, "", false), Some(Action::Debug), "bound in keybindings.json");
}

// F9 (`editor.debug.action.toggleBreakpoint`), and Ctrl+F8 or ⌘F8 in the JetBrains keymap (#1556).
#[test]
fn fr_l31_42_the_toggle_breakpoint_key_works_in_the_code_editor_under_both_keymaps() {
    use compose_rust::Key;
    let toggle = Some(Action::ToggleBreakpoint);
    for os in [Os::Mac, Os::Other] {
        let (ctrl, meta) = (os == Os::Other, os == Os::Mac);
        let press = |keymap, rules: &[KeybindingRule], key, ctrl, meta| {
            code_key_action(keymap, os, rules, key, "", ctrl, false, false, meta)
        };
        assert_eq!(press(Keymap::VsCode, &[], Key::F9, false, false), toggle, "{os:?}");
        assert_eq!(press(Keymap::JetBrains, &[], Key::F8, ctrl, meta), toggle, "{os:?}");
        assert_eq!(press(Keymap::JetBrains, &[], Key::F9, false, false), None, "{os:?}");

        let rule = |key: &str, command: &str| KeybindingRule {
            key: key.into(),
            command: command.into(),
            when: None,
            args: None,
        };
        let moved = [
            rule("f9", "-editor.debug.action.toggleBreakpoint"),
            rule("f8", "editor.debug.action.toggleBreakpoint"),
        ];
        assert_eq!(press(Keymap::VsCode, &moved, Key::F9, false, false), None, "{os:?} removed");
        assert_eq!(press(Keymap::VsCode, &moved, Key::F8, false, false), toggle, "{os:?} moved");
    }
}

// The key asks for what a press in the gutter of the caret's line asks for, so it adds the
// breakpoint and takes it away again as the gutter does.
#[test]
fn fr_l31_42_the_toggle_breakpoint_key_asks_what_the_gutter_of_the_carets_line_asks() {
    let gutter = toggle_from_gutter(&uri(), BREAKPOINT_ACTION | 3);
    assert!(gutter.is_some());
    assert_eq!(toggle_at(Some(uri()), 3), gutter);
    assert_eq!(toggle_at(None, 3), None, "no file is shown");
}

// Only the code editor's key: elsewhere the page leaves it alone, and the palette lists it.
#[test]
fn fr_l31_42_toggle_breakpoint_is_in_the_palette_and_its_key_is_the_code_editors() {
    use crate::app::ui::palette::{Payload, action_items};
    for action in Action::ALL {
        assert_eq!(action.key_needs_code_focus(), action == Action::ToggleBreakpoint, "{action:?}");
    }
    for (keymap, hint) in [(Keymap::VsCode, "F9"), (Keymap::JetBrains, "Ctrl+F8")] {
        let items = action_items(keymap, Os::Other);
        let row = items
            .iter()
            .find(|item| matches!(item.payload, Payload::Action(Action::ToggleBreakpoint)))
            .expect("a palette row");
        assert_eq!((row.title.as_str(), row.hint.as_str(), row.enabled), ("중단점 설정/해제", hint, true));
    }
}

// Ctrl+F5 (`workbench.action.debug.run`): the chosen configuration with `noDebug`, also while a
// session runs or is stopped, as Code-OSS starts another session.
#[test]
fn fr_l31_42_ctrl_f5_runs_the_chosen_configuration_without_debugging() {
    let run = Some(DebugRequest::Start {
        selector: ConfigSelector::Name("Python".into()),
        no_debug: true,
    });
    assert_eq!(configured(DebugView::default()).run_without_debugging_command(), run);
    assert_eq!(configured(showing(stopped_session())).run_without_debugging_command(), run);
    assert_eq!(configured(showing(running_session())).run_without_debugging_command(), run);
    assert_eq!(DebugControls::default().run_without_debugging_command(), None, "no configuration");
    // 디버깅 시작 and F5 still debug.
    assert_eq!(
        configured(DebugView::default()).run_command(),
        Some(DebugRequest::Start { selector: ConfigSelector::Name("Python".into()), no_debug: false })
    );
}

// A frame selected below the top one (Code-OSS `debug-focused-stack-frame-line`): its line gets a
// tint and an arrow apart from the top frame's, which keeps its own.
#[test]
fn fr_l31_42_a_focused_lower_frame_is_tinted_apart_from_the_top_frame() {
    use crate::editor::debugger::FrameInfo;
    let frame = |id: i64, line: u32| FrameInfo {
        id,
        name: format!("f{id}"),
        uri: Some(uri()),
        source_name: None,
        line,
        column: 1,
        hint: None,
    };
    let mut view = DebugView {
        stopped_at: Some(stopped_at(3, 1)),
        stack: vec![frame(1, 3), frame(2, 5)],
        ..showing(SessionInfo { frame_id: Some(1), ..stopped_session() })
    };
    let top_only = stopped_line_decorations(&uri(), 4, &view, Decorations::default()).decorations();
    assert_eq!(top_only, [Decoration::line_background(4, 2, 2, ColorRole::StackFrameHighlight)]);

    view.sessions[0].frame_id = Some(2);
    let both = stopped_line_decorations(&uri(), 4, &view, Decorations::default()).decorations();
    assert_eq!(
        both,
        [
            Decoration::line_background(4, 2, 2, ColorRole::StackFrameHighlight),
            Decoration::line_background(4, 4, 4, ColorRole::FocusedStackFrameHighlight),
        ]
    );
    let gutter = breakpoint_gutter(&uri(), "a\nb\nc\nd\ne\n", 0, &view, GutterDecorations::default()).decorations();
    assert_eq!(char::from_u32(gutter[2].glyph), Some('▶'));
    assert_eq!(char::from_u32(gutter[4].glyph), Some('▶'));
    assert_ne!(gutter[2].color, gutter[4].color, "the two arrows differ");
}
