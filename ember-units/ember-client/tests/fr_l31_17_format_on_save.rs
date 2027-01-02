//! FR-L31.17, #1652: `editor.formatOnSave` through the pure session core (no server). Each test plays
//! the window and the extension host: it saves, answers the formatter's call, sends the widget's edits
//! back and looks at what is written.

use std::time::{Duration, Instant};

use ember_client::editor::engine::{ReadPurpose, Token};
use ember_client::editor::languages::LanguageRegistry;
use ember_client::editor::settings::{parse_layer, SettingsScopes};
use ember_client::editor::{CoreOptions, Effect, Input, SessionCore, SessionUpdate, WidgetCommand, WidgetEvent, WidgetPos, WidgetRange};
use ember_client::editor_conn::rpc::{Arg, IncomingRequest};
use ember_client::editor_conn::uri::UriComponents;
use serde_json::{json, Value};

const DOC: &str = "/w/a.json";
const OTHER: &str = "/w/b.json";
const FORMAT: &str = "$provideDocumentFormattingEdits";

fn uri(path: &str) -> UriComponents {
    UriComponents::remote("127.0.0.1:9", path)
}

struct Editor {
    core: SessionCore,
    now: Instant,
    generation: u64,
    version: u32,
}

impl Editor {
    /// `DOC` open holding `text`, with `settings` as the user's settings.json and one formatter.
    fn open(text: &str, settings: &str) -> Self {
        let now = Instant::now();
        let langs = LanguageRegistry::from_extensions(&[json!({"contributes": {"languages": [{"id": "json", "extensions": [".json"]}]}})]);
        let mut core = SessionCore::new(langs, CoreOptions::default(), now);
        core.set_settings(SettingsScopes { user: parse_layer(settings).unwrap(), ..Default::default() });
        let mut e = Self { core, now, generation: 0, version: 0 };
        e.generation = e.open_file(DOC, text);
        e.register(4);
        e
    }

    fn open_file(&mut self, path: &str, text: &str) -> u64 {
        self.send(Input::Open { uri: uri(path) });
        let fx = self.send(Input::FileRead { uri: uri(path), purpose: ReadPurpose::Open, result: Ok(text.as_bytes().to_vec()) });
        fx.iter().find_map(|e| if let Effect::Ui(SessionUpdate::Opened { generation, .. }) = e { Some(*generation) } else { None }).expect("opened")
    }

    fn register(&mut self, handle: i64) {
        let name = "MainThreadLanguageFeatures";
        let args = [json!(handle), json!([{"language": "json"}]), json!({"value": "pub.ext"}), json!("Formatter")];
        self.send(Input::ExtHostRequest(IncomingRequest {
            req: handle as u32,
            rpc_id: ember_client::editor_conn::rpc_ids::id_of(name).unwrap(),
            proxy: Some(name),
            method: "$registerDocumentFormattingSupport".into(),
            args: args.into_iter().map(Arg::Json).collect(),
            cancellable: false,
        }));
    }

    fn send(&mut self, input: Input) -> Vec<Effect> {
        self.core.handle(self.now, input)
    }

    fn widget(&mut self, event: WidgetEvent) -> Vec<Effect> {
        let generation = self.generation;
        self.send(Input::Widget { uri: uri(DOC), generation, event })
    }

    fn save(&mut self) -> Vec<Effect> {
        self.widget(WidgetEvent::CodeSaveRequested { version: self.version })
    }

    fn change(&mut self, range: WidgetRange, text: &str) -> Vec<Effect> {
        self.version += 1;
        self.widget(WidgetEvent::CodeChanged { version: self.version, range, text: text.into() })
    }

    /// The widget takes every edit the session sent it, and its answers go back.
    fn take_edits(&mut self, effects: &[Effect]) -> Vec<Effect> {
        let edits: Vec<(WidgetRange, String)> = edits(effects).into_iter().map(|(_, range, text)| (range, text)).collect();
        edits.into_iter().flat_map(|(range, text)| self.change(range, &text)).collect()
    }

    fn reply(&mut self, token: Token, edits: Value) -> Vec<Effect> {
        self.send(Input::RpcReply { token, result: Ok(edits) })
    }

    fn after(&mut self, wait: Duration) -> Vec<Effect> {
        self.now += wait;
        self.send(Input::Tick)
    }
}

fn edits(effects: &[Effect]) -> Vec<(u32, WidgetRange, String)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Ui(SessionUpdate::Command { command: WidgetCommand::EditCode { request_id, range, text, .. }, .. }) => {
                Some((*request_id, *range, text.clone()))
            }
            _ => None,
        })
        .collect()
}

fn asked(effects: &[Effect]) -> Option<Token> {
    effects.iter().find_map(|e| match e {
        Effect::Rpc { token, call } if call.method == FORMAT => *token,
        _ => None,
    })
}

fn written(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| if let Effect::WriteFile { bytes, .. } = e { Some(String::from_utf8(bytes.clone()).unwrap()) } else { None })
        .collect()
}

fn insert(line: u32, column: u32, text: &str) -> Value {
    json!({"range": {"startLineNumber": line, "startColumn": column, "endLineNumber": line, "endColumn": column}, "text": text})
}

const ON: &str = r#"{ "editor.formatOnSave": true }"#;
const START: WidgetRange = WidgetRange { start: WidgetPos { line: 0, col: 0 }, end: WidgetPos { line: 0, col: 0 } };

#[test]
fn fr_l31_17_a_save_writes_the_formatted_text() {
    let mut e = Editor::open("{\"a\":1,\n\"b\":2}\n", ON);
    let fx = e.save();
    assert!(written(&fx).is_empty(), "the formatter goes first");
    let fx = e.reply(asked(&fx).expect("the formatter is asked"), json!([insert(1, 6, " "), insert(2, 1, "    ")]));
    assert!(written(&fx).is_empty() && edits(&fx).len() == 2, "{fx:#?}");
    let fx = e.take_edits(&fx);
    assert_eq!(written(&fx), ["{\"a\": 1,\n    \"b\":2}\n"], "one write, with both edits");
    let version = e.version;
    assert!(fx.contains(&Effect::Ui(SessionUpdate::FormattedForSave { uri: uri(DOC), version })), "a tab closing on this save waits for that version");
}

#[test]
fn fr_l31_17_the_setting_and_its_language_block_decide() {
    for (settings, formats) in [
        ("{}", false),
        (r#"{ "editor.formatOnSave": false }"#, false),
        (r#"{ "[json]": { "editor.formatOnSave": true } }"#, true),
        (r#"{ "editor.formatOnSave": true, "[json]": { "editor.formatOnSave": false } }"#, false),
    ] {
        let mut e = Editor::open("{}\n", settings);
        let fx = e.save();
        assert_eq!((asked(&fx).is_some(), written(&fx).len()), (formats, usize::from(!formats)), "{settings}");
    }
}

/// Code-OSS's `SaveReason.AUTO` skips the formatter, so the text does not move under the person's hands.
#[test]
fn fr_l31_17_an_auto_save_after_the_delay_does_not_format() {
    let mut e = Editor::open("{}\n", ON);
    e.change(START, " ");
    let fx = e.widget(WidgetEvent::CodeDelaySaveRequested { version: 1 });
    assert_eq!((asked(&fx), written(&fx)), (None, vec![" {}\n".to_string()]));
}

#[test]
fn fr_l31_17_a_save_goes_on_when_the_formatter_has_nothing_to_give() {
    // Nothing to change, and a failure.
    let mut e = Editor::open("{}\n", ON);
    let token = asked(&e.save()).unwrap();
    assert_eq!(written(&e.reply(token, Value::Null)), ["{}\n"]);
    let mut e = Editor::open("{}\n", ON);
    let token = asked(&e.save()).unwrap();
    assert_eq!(written(&e.send(Input::RpcReply { token, result: Err("crashed".into()) })), ["{}\n"]);
    // Typed in while it ran: its edits are of an older text.
    let mut e = Editor::open("{}\n", ON);
    let token = asked(&e.save()).unwrap();
    assert!(written(&e.change(START, "x")).is_empty());
    let fx = e.reply(token, json!([insert(1, 2, " ")]));
    assert_eq!((edits(&fx).len(), written(&fx)), (0, vec!["x{}\n".to_string()]));
    // An edit the widget refuses.
    let mut e = Editor::open("{}\n", ON);
    let token = asked(&e.save()).unwrap();
    let request_id = edits(&e.reply(token, json!([insert(1, 2, " ")])))[0].0;
    let fx = e.widget(WidgetEvent::CodeEditRejected { request_id, base_version: 0, current_version: 1, range: START });
    assert_eq!(written(&fx), ["{}\n"]);
}

#[test]
fn fr_l31_17_a_save_does_not_wait_forever() {
    // For the formatter.
    let mut e = Editor::open("{}\n", ON);
    let token = asked(&e.save()).unwrap();
    assert!(e.core.next_wake().is_some_and(|at| at <= e.now + Duration::from_secs(5)));
    assert!(written(&e.save()).is_empty(), "a second save is the same save");
    assert!(written(&e.after(Duration::from_millis(4900))).is_empty());
    let fx = e.after(Duration::from_millis(100));
    assert!(fx.contains(&Effect::Cancel(token)), "{fx:#?}");
    assert_eq!(written(&fx), ["{}\n"]);
    assert!(edits(&e.reply(token, json!([insert(1, 2, " ")]))).is_empty(), "a late answer changes nothing");
    // For a widget that is gone.
    let mut e = Editor::open("{}\n", ON);
    let token = asked(&e.save()).unwrap();
    e.reply(token, json!([insert(1, 2, " ")]));
    assert_eq!(written(&e.after(Duration::from_secs(1))), ["{}\n"]);
}

/// 다른 탭으로 옮길 때 saves a document no widget shows any more: the session's text takes the edits.
#[test]
fn fr_l31_17_a_document_that_is_not_shown_is_formatted_too() {
    let mut e = Editor::open("{}\n", ON);
    e.open_file(OTHER, "[]\n");
    e.send(Input::Focus { uri: uri(OTHER) });
    let token = asked(&e.save()).unwrap();
    let fx = e.reply(token, json!([insert(1, 2, " ")]));
    assert!(edits(&fx).is_empty());
    assert_eq!(written(&fx), ["{ }\n"]);
}
