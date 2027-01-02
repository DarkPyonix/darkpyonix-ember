use serde_json::json;

use super::*;

const FORM: &str = r#"{"version":"1.0","createSurface":{"surfaceId":"form","catalogId":"basic","components":[{"id":"root","component":"Column","children":["name","email","agree","send","chart"]},{"id":"name","component":"TextField","label":"Name","value":{"@path":"/user/name"},"@checks":[{"condition":{"@call":"required","args":{"value":{"@path":"/user/name"}}},"message":"Name is required"}]},{"id":"email","component":"TextField","value":{"@path":"/user/email"},"@checks":[{"condition":{"@call":"email","args":{"value":{"@path":"/user/email"}}},"message":"Not an email"},{"condition":{"@call":"regex","args":{"value":{"@path":"/user/email"},"pattern":"@example\\.com$"}},"message":"Use example.com"}]},{"id":"agree","component":"CheckBox","value":{"@path":"/agree"}},{"id":"send","component":"Button","child":"send_label","action":{"event":{"name":"submit","context":{"who":{"@path":"/user/name"},"agreed":{"@path":"/agree"},"fixed":7}}}},{"id":"chart","component":"FancyChart","series":[1,2]}]}}
{"version":"1.0","updateComponents":{"surfaceId":"form","components":[{"id":"send_label","component":"Text","text":"Send"}]}}
{"version":"1.0","updateDataModel":{"surfaceId":"form","path":"/user","value":{"name":"Ada"}}}"#;

fn form_store() -> SurfaceStore {
    let mut store = SurfaceStore::new();
    store.apply_block(FORM).expect("the form applies");
    store
}

// A1: parsing.

#[test]
fn fr_l43_a1_parses_every_message_kind_line_by_line() {
    let body = format!("{FORM}\n\n{}", r#"{"version":"1.0","deleteSurface":{"surfaceId":"x"}}"#);
    let messages = parse_block(&body).unwrap();
    assert_eq!(messages.len(), 4);
    assert!(matches!(&messages[0], Message::CreateSurface { surface_id, catalog_id: Some(c), .. }
        if surface_id == "form" && c == "basic"));
    assert!(matches!(&messages[1], Message::UpdateComponents { components, .. }
        if components.len() == 1 && components[0].kind == ComponentKind::Text));
    assert!(matches!(&messages[2], Message::UpdateDataModel { path, .. } if path == "/user"));
    assert_eq!(messages[3], Message::DeleteSurface { surface_id: "x".into() });
}

#[test]
fn fr_l43_a1_parses_a_json_array_and_a_pretty_single_message() {
    let array = r#"[
      {"version":"1.0","createSurface":{"surfaceId":"s","components":[]}},
      {"version":"1.0","updateDataModel":{"surfaceId":"s","value":{"a":1}}}
    ]"#;
    let messages = parse_block(array).unwrap();
    assert_eq!(messages.len(), 2);
    assert!(matches!(&messages[1], Message::UpdateDataModel { path, .. } if path == "/"));

    let pretty = "{\n  \"version\": \"1.0\",\n  \"deleteSurface\": {\"surfaceId\": \"s\"}\n}";
    assert_eq!(parse_block(pretty).unwrap(), [Message::DeleteSurface { surface_id: "s".into() }]);
}

#[test]
fn fr_l43_a1_keeps_unknown_component_types_by_name() {
    let store = form_store();
    let chart = store.get("form").unwrap().component("chart").unwrap();
    assert_eq!(chart.kind, ComponentKind::Unknown("FancyChart".into()));
    assert_eq!(chart.prop("series"), Some(&json!([1, 2])));
    assert_eq!(chart.to_json()["component"], "FancyChart");
}

#[test]
fn fr_l43_a1_malformed_input_is_an_error_with_its_line() {
    let body = "{\"version\":\"1.0\",\"deleteSurface\":{\"surfaceId\":\"s\"}}\n{not json";
    let err = parse_block(body).unwrap_err();
    assert_eq!(err.line, Some(2));
    assert!(err.to_string().starts_with("line 2: invalid JSON"), "{err}");

    let err = parse_block(r#"{"version":"1.0","createSurface":{"components":[]}}"#).unwrap_err();
    assert!(err.message.contains("surfaceId"), "{err}");

    let err = parse_block(r#"{"version":"1.0","explode":{"surfaceId":"s"}}"#).unwrap_err();
    assert!(err.message.contains("explode"), "{err}");

    let err = parse_block(r#"{"version":"1.0","deleteSurface":{"surfaceId":"s"},"updateComponents":{}}"#)
        .unwrap_err();
    assert!(err.message.contains("exactly one"), "{err}");

    let err = parse_block(r#"{"version":"2.0","deleteSurface":{"surfaceId":"s"}}"#).unwrap_err();
    assert!(err.message.contains("2.0"), "{err}");

    let err = parse_block("[1, 2").unwrap_err();
    assert!(err.message.starts_with("invalid JSON"), "{err}");

    assert!(parse_block("   \n").is_err());
    assert!(parse_block(r#"[{"version":"1.0","createSurface":{"surfaceId":"s","components":[{"component":"Text"}]}}]"#).is_err());
}

#[test]
fn fr_l43_a1_update_before_create_is_an_error_not_a_panic() {
    let mut store = SurfaceStore::new();
    let err = store
        .apply_block(r#"{"version":"1.0","updateDataModel":{"surfaceId":"nope","value":1}}"#)
        .unwrap_err();
    assert!(err.message.contains("nope"), "{err}");
    assert!(store.is_empty());
}

// A3: binding and data updates.

#[test]
fn fr_l43_a3_bindings_resolve_against_the_data_model() {
    let store = form_store();
    let form = store.get("form").unwrap();
    let name = form.component("name").unwrap();
    assert_eq!(form.resolve(name.prop("value").unwrap(), None).unwrap(), json!("Ada"));
    let email = form.component("email").unwrap();
    assert_eq!(form.resolve(email.prop("value").unwrap(), None).unwrap(), json!(null));
}

#[test]
fn fr_l43_a3_an_input_edit_changes_the_model_and_names_bound_components() {
    let mut store = form_store();
    let form = store.get_mut("form").unwrap();
    form.set_data("/agree", json!(true)).unwrap();
    assert_eq!(form.data("/agree"), Some(&json!(true)));
    let bound = form.components_bound_to("/agree");
    assert!(bound.contains(&"agree") && bound.contains(&"send"), "{bound:?}");
    assert!(!bound.contains(&"name"));
    // A change above a bound path reaches it too.
    let bound = form.components_bound_to("/user");
    assert!(bound.contains(&"name") && bound.contains(&"email"), "{bound:?}");
}

#[test]
fn fr_l43_a3_a_later_update_data_model_updates_and_null_deletes() {
    let mut store = form_store();
    store
        .apply_block(r#"{"version":"1.0","updateDataModel":{"surfaceId":"form","path":"/user/name","value":"Grace"}}"#)
        .unwrap();
    assert_eq!(store.get("form").unwrap().data("/user/name"), Some(&json!("Grace")));
    store
        .apply_block(r#"{"version":"1.0","updateDataModel":{"surfaceId":"form","path":"/user/name","value":null}}"#)
        .unwrap();
    assert_eq!(store.get("form").unwrap().data("/user/name"), None);
    assert_eq!(store.get("form").unwrap().data("/user"), Some(&json!({})));
}

#[test]
fn fr_l43_a3_pointer_handles_lists_escapes_and_relative_paths() {
    let mut data = json!({});
    pointer::set(&mut data, "/items", json!([])).unwrap();
    pointer::set(&mut data, "/items/-", json!({"n": 1})).unwrap();
    pointer::set(&mut data, "/items/1", json!({"n": 2})).unwrap();
    pointer::set(&mut data, "/a~1b", json!(3)).unwrap();
    assert_eq!(data, json!({"items": [{"n": 1}, {"n": 2}], "a/b": 3}));
    assert_eq!(pointer::get(&data, "/items/1/n"), Some(&json!(2)));
    assert_eq!(pointer::join(Some("/items/1"), "n"), "/items/1/n");
    assert_eq!(pointer::join(Some("/items/1"), "/abs"), "/abs");
    pointer::set(&mut data, "/items/0", json!(null)).unwrap();
    assert_eq!(pointer::get(&data, "/items/0/n"), Some(&json!(2)));
    assert!(pointer::set(&mut data, "/items/9", json!(1)).is_err());
}

#[test]
fn fr_l43_a3_checks_run_required_email_and_regex() {
    let mut store = form_store();
    let form = store.get_mut("form").unwrap();
    assert!(form.run_checks("name", None).unwrap().is_empty());
    assert_eq!(form.run_checks("email", None).unwrap(), ["Not an email", "Use example.com"]);
    form.set_data("/user/email", json!("ada@other.org")).unwrap();
    assert_eq!(form.run_checks("email", None).unwrap(), ["Use example.com"]);
    form.set_data("/user/email", json!("ada@example.com")).unwrap();
    assert!(form.run_checks("email", None).unwrap().is_empty());
    // `required` refuses null, "" and [] only, as the catalog defines it.
    form.set_data("/user/name", json!("  ")).unwrap();
    assert!(form.run_checks("name", None).unwrap().is_empty());
    form.set_data("/user/name", json!("")).unwrap();
    assert_eq!(form.run_checks("name", None).unwrap(), ["Name is required"]);
    assert!(store::call("nope", &json!({})).is_err());
    assert!(store::call("regex", &json!({"value": "a", "pattern": "("})).is_err());
}

// A4: the action event.

#[test]
fn fr_l43_a4_action_carries_the_resolved_context() {
    let mut store = form_store();
    let form = store.get_mut("form").unwrap();
    form.set_data("/agree", json!(true)).unwrap();
    let action = form.action("send", None, "2026-12-04T10:00:00Z").unwrap();
    assert_eq!(
        action,
        json!({"version": "1.0", "action": {
            "name": "submit", "surfaceId": "form", "sourceComponentId": "send",
            "timestamp": "2026-12-04T10:00:00Z",
            "context": {"who": "Ada", "agreed": true, "fixed": 7}
        }})
    );
    assert!(form.action("name", None, "t").is_err());
    assert!(form.action_now("send", None).unwrap()["action"]["timestamp"].is_string());
}

// A5: the structure edit.

#[test]
fn fr_l43_a5_edit_round_trips_and_replaces_the_surface() {
    let mut store = form_store();
    let text = store.get("form").unwrap().to_edit_json();
    let mut edited: serde_json::Value = serde_json::from_str(&text).unwrap();
    edited["components"][0]["children"] = json!(["name"]);
    edited["dataModel"]["user"]["name"] = json!("Edited");
    let block = store.apply_edit("form", &edited.to_string()).unwrap();
    let form = store.get("form").unwrap();
    assert_eq!(form.root().unwrap().children(), Children::Ids(vec!["name".into()]));
    assert_eq!(form.data("/user/name"), Some(&json!("Edited")));
    assert_eq!(form.catalog_id.as_deref(), Some("basic"));
    // The block sent to the agent recreates the same surface on replay.
    let (replayed, errors) = rebuild_surfaces([FORM_FENCED, block.as_str()]);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(replayed.get("form"), store.get("form"));
}

const FORM_FENCED: &str = "Here is a form.\n```a2ui\n{\"version\":\"1.0\",\"createSurface\":{\"surfaceId\":\"form\",\"components\":[{\"id\":\"root\",\"component\":\"Text\"}]}}\n```";

#[test]
fn fr_l43_a5_invalid_edits_are_refused_and_change_nothing() {
    let mut store = form_store();
    let before = store.clone();
    let cases = [
        ("{ nope", "invalid JSON"),
        (r#"{"components":[{"id":"a","component":"Text"}]}"#, "root"),
        (
            r#"{"components":[{"id":"root","component":"Text"},{"id":"root","component":"Text"}]}"#,
            "twice",
        ),
        (r#"{"components":[{"id":"root","component":"Column","children":["ghost"]}]}"#, "ghost"),
        (r#"{"components":[{"id":"root","component":"Card","child":"ghost"}]}"#, "ghost"),
        (
            r#"{"components":[{"id":"root","component":"List","children":{"path":"/x","componentId":"t"}}]}"#,
            "\"t\"",
        ),
        (r#"{"surfaceId":"other","components":[{"id":"root","component":"Text"}]}"#, "surfaceId"),
        (r#"{"dataModel":{}}"#, "components"),
    ];
    for (text, needle) in cases {
        let err = store.apply_edit("form", text).unwrap_err();
        assert!(err.to_string().contains(needle), "{text}: {err}");
        assert_eq!(store, before);
    }
    assert_eq!(store.apply_edit("form", "{ nope").unwrap_err().line, Some(1));
}

// A6: replay on reopen.

#[test]
fn fr_l43_a6_replay_rebuilds_surfaces_as_last_updated() {
    let messages = [
        format!("Let me show you.\n\n```a2ui\n{FORM}\n```\nFill it in."),
        "Sure.\n```python\nprint('{\"not\": \"a2ui\"}')\n```".to_string(),
        "~~~~ a2ui\n{\"version\":\"1.0\",\"updateDataModel\":{\"surfaceId\":\"form\",\"path\":\"/user/name\",\"value\":\"Linus\"}}\n~~~~".to_string(),
        "```a2ui\n{\"version\":\"1.0\",\"createSurface\":{\"surfaceId\":\"gone\",\"components\":[]}}\n```\n```a2ui\n{\"version\":\"1.0\",\"deleteSurface\":{\"surfaceId\":\"gone\"}}\n```".to_string(),
        "```a2ui\n{broken\n```".to_string(),
        // Still streaming: an open fence runs to the end, as the Markdown draws it.
        "```a2ui\n{\"version\":\"1.0\",\"createSurface\":{\"surfaceId\":\"late\",\"components\":[]}}".to_string(),
    ];
    let (store, errors) = rebuild_surfaces(messages.iter().map(String::as_str));
    let ids: Vec<&str> = store.surfaces().iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["form", "late"]);
    assert_eq!(store.get("form").unwrap().data("/user/name"), Some(&json!("Linus")));
    assert_eq!(errors.len(), 1);
    assert_eq!((errors[0].message_index, errors[0].block_index), (4, 0));
    assert_eq!(errors[0].error.line, Some(1));
}

#[test]
fn fr_l43_a6_fence_rules_match_the_markdown() {
    assert_eq!(a2ui_blocks("```a2ui\nA\n````\nB"), ["A"]);
    assert_eq!(a2ui_blocks("````a2ui\nA\n```\nB\n````"), ["A\n```\nB"]);
    assert!(a2ui_blocks("``a2ui\nA\n``").is_empty());
    assert!(a2ui_blocks("```a2uix\nA\n```").is_empty());
    assert_eq!(a2ui_blocks("  ```a2ui extra\nA\n```"), ["A"]);
    assert!(is_a2ui_lang("a2ui") && !is_a2ui_lang("json"));
}

// A3: the basic catalog's client functions.

fn valid(ok: bool) -> serde_json::Value {
    json!({ "valid": ok })
}

fn run(name: &str, args: serde_json::Value) -> serde_json::Value {
    functions::call(name, &args).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn surface_with(data: serde_json::Value) -> Surface {
    let mut surface = Surface::new("s");
    surface.set_data("/", data).unwrap();
    surface
}

#[test]
fn fr_l43_a3_fn_required() {
    assert_eq!(run("required", json!({"value": ""})), valid(false));
    assert_eq!(run("required", json!({"value": null})), valid(false));
    assert_eq!(run("required", json!({"value": []})), valid(false));
    assert_eq!(run("required", json!({"value": "  "})), valid(true));
    assert_eq!(run("required", json!({"value": 0})), valid(true));
    assert_eq!(run("required", json!({"value": {}})), valid(true));
}

#[test]
fn fr_l43_a3_fn_regex_dialect() {
    assert_eq!(run("regex", json!({"value": "abc", "pattern": "^a.c$"})), valid(true));
    // `.` leaves out line terminators, `\d` is ASCII only, `$` is the very end.
    assert_eq!(run("regex", json!({"value": "a\nc", "pattern": "^a.c$"})), valid(false));
    assert_eq!(run("regex", json!({"value": "\u{663}", "pattern": "^\\d$"})), valid(false));
    assert_eq!(run("regex", json!({"value": "3", "pattern": "^\\d$"})), valid(true));
    assert_eq!(run("regex", json!({"value": "ab\n", "pattern": "b$"})), valid(false));
    assert_eq!(run("regex", json!({"value": "a b", "pattern": "\\bb"})), valid(true));
    assert_eq!(run("regex", json!({"value": "x/y", "pattern": "^x\\/y$"})), valid(true));
    assert_eq!(run("regex", json!({"value": "a@b.co", "pattern": "^[^\\s@]+@[^\\s@]+\\.[^\\s@]+$"})), valid(true));
    assert_eq!(run("regex", json!({"value": null, "pattern": "a"})), valid(false));
    for bad in [
        "(a)\\1", "\\k<n>", "(?<=a)b", "(?<n>a)", "\\p{L}", "(?i)a", "\\cA", "\\01", "[]",
        "(a+)+", "(ab|ac)*", "\\d+\\d+", "(",
    ] {
        assert!(functions::call("regex", &json!({"value": "a", "pattern": bad})).is_err(), "{bad}");
    }
    assert!(functions::call("regex", &json!({"value": "a", "pattern": "a".repeat(257)})).is_err());
    // A value over the cap is invalid without the pattern being looked at.
    assert_eq!(run("regex", json!({"value": "a".repeat(4097), "pattern": "("})), valid(false));
}

#[test]
fn fr_l43_a3_fn_length() {
    assert_eq!(run("length", json!({"value": "h\u{e9}llo", "min": 5, "max": 5})), valid(true));
    assert_eq!(run("length", json!({"value": "ab", "min": 3})), valid(false));
    assert_eq!(run("length", json!({"value": "abcd", "max": 3})), valid(false));
    assert!(functions::call("length", &json!({"value": "ab"})).is_err());
}

#[test]
fn fr_l43_a3_fn_numeric() {
    assert_eq!(run("numeric", json!({"value": "12.5", "min": 10, "max": 20})), valid(true));
    assert_eq!(run("numeric", json!({"value": 5, "max": 4})), valid(false));
    assert_eq!(run("numeric", json!({"value": "abc", "min": 0})), valid(false));
    assert_eq!(run("numeric", json!({"value": "", "min": 0})), valid(false));
    assert!(functions::call("numeric", &json!({"value": 1})).is_err());
}

#[test]
fn fr_l43_a3_fn_email() {
    assert_eq!(run("email", json!({"value": "a@b.co"})), valid(true));
    assert_eq!(run("email", json!({"value": "a@b"})), valid(false));
    assert_eq!(run("email", json!({"value": "a b@c.d"})), valid(false));
    assert_eq!(run("email", json!({"value": "a@@b.c"})), valid(false));
    assert_eq!(run("email", json!({"value": null})), valid(false));
}

#[test]
fn fr_l43_a3_fn_format_string() {
    let surface = surface_with(json!({"user": {"name": "Ada", "n": 3}, "d": "2026-01-16"}));
    let template = "Hi ${/user/name}, ${n} items, \\${x} ${formatNumber(value: 1234.5, decimals: 2)} \
                    ${'q'} ${formatDate(value: ${/d}, format: 'yyyy')}";
    let call = json!({"@call": "formatString", "args": {"value": template}});
    assert_eq!(
        surface.resolve(&call, Some("/user")).unwrap(),
        json!("Hi Ada, 3 items, ${x} 1,234.50 q 2026")
    );
    let broken = json!({"@call": "formatString", "args": {"value": "${/user/name"}});
    assert!(surface.resolve(&broken, None).is_err());
}

#[test]
fn fr_l43_a3_fn_format_number() {
    assert_eq!(run("formatNumber", json!({"value": 1234567.891})), json!("1,234,567.891"));
    assert_eq!(run("formatNumber", json!({"value": 1000})), json!("1,000"));
    assert_eq!(run("formatNumber", json!({"value": 1234.4, "decimals": 0, "grouping": false})), json!("1234"));
    assert_eq!(run("formatNumber", json!({"value": -1234.5, "decimals": 1})), json!("-1,234.5"));
    assert_eq!(run("formatNumber", json!({"value": "12"})), json!("12"));
    assert!(functions::call("formatNumber", &json!({"value": "x"})).is_err());
}

#[test]
fn fr_l43_a3_fn_format_currency() {
    assert_eq!(run("formatCurrency", json!({"value": 1234.5, "currency": "USD"})), json!("$1,234.50"));
    assert_eq!(run("formatCurrency", json!({"value": -5, "currency": "eur"})), json!("-\u{20ac}5.00"));
    assert_eq!(run("formatCurrency", json!({"value": 1234, "currency": "KRW"})), json!("\u{20a9}1,234"));
    assert_eq!(run("formatCurrency", json!({"value": 2, "currency": "CHF"})), json!("CHF\u{a0}2.00"));
    assert!(functions::call("formatCurrency", &json!({"value": 2, "currency": "US"})).is_err());
}

#[test]
fn fr_l43_a3_fn_format_date() {
    let when = "2026-01-16T14:05:09";
    assert_eq!(
        run("formatDate", json!({"value": when, "format": "EEEE, d MMMM yyyy 'at' h:mm a"})),
        json!("Friday, 16 January 2026 at 2:05 PM")
    );
    assert_eq!(
        run("formatDate", json!({"value": when, "format": "yy-MM-dd HH:mm:ss E MMM ''"})),
        json!("26-01-16 14:05:09 Fri Jan '")
    );
    assert_eq!(run("formatDate", json!({"value": "2026-01-16", "format": "M/d"})), json!("1/16"));
    let ms = 1_768_572_309_000_i64;
    let local = chrono::DateTime::from_timestamp_millis(ms).unwrap().with_timezone(&chrono::Local);
    assert_eq!(
        run("formatDate", json!({"value": ms, "format": "yyyy-MM-dd HH:mm"})),
        json!(local.format("%Y-%m-%d %H:%M").to_string())
    );
    assert!(functions::call("formatDate", &json!({"value": when, "format": "Q"})).is_err());
    assert!(functions::call("formatDate", &json!({"value": "nope", "format": "d"})).is_err());
}

#[test]
fn fr_l43_a3_fn_pluralize() {
    let forms = |n: i64| json!({"value": n, "one": "item", "other": "items"});
    assert_eq!(run("pluralize", forms(1)), json!("item"));
    assert_eq!(run("pluralize", forms(0)), json!("items"));
    assert_eq!(run("pluralize", forms(2)), json!("items"));
    assert_eq!(run("pluralize", json!({"value": 1, "other": "things"})), json!("things"));
    assert!(functions::call("pluralize", &json!({"value": 2, "one": "x"})).is_err());
}

#[test]
fn fr_l43_a3_fn_open_url() {
    // Never while drawing; only from a press, and only to http or https.
    assert!(functions::call("openUrl", &json!({"url": "https://example.com"})).is_err());
    let block = r#"{"version":"1.0","createSurface":{"surfaceId":"s","dataModel":{"u":"https://example.com/x"},"components":[{"id":"root","component":"Button","child":"t","action":{"functionCall":{"@call":"openUrl","args":{"url":{"@path":"/u"}}}}},{"id":"t","component":"Text","text":"Go"},{"id":"bad","component":"Button","child":"t","action":{"functionCall":{"@call":"openUrl","args":{"url":"javascript:alert(1)"}}}}]}}"#;
    let mut store = SurfaceStore::new();
    store.apply_block(block).unwrap();
    let surface = store.get("s").unwrap();
    assert_eq!(surface.press("root", None, "t").unwrap(), Press::OpenUrl("https://example.com/x".into()));
    assert!(surface.press("bad", None, "t").is_err());
}

#[test]
fn fr_l43_a3_fn_and_or_not() {
    assert_eq!(run("and", json!({"values": [true, {"valid": true}]})), json!(true));
    assert_eq!(run("and", json!({"values": [true, "false"]})), json!(false));
    assert_eq!(run("or", json!({"values": [false, 1]})), json!(true));
    assert_eq!(run("or", json!({"values": [false, "yes"]})), json!(false));
    assert!(functions::call("or", &json!({"values": [true]})).is_err());
    assert_eq!(run("not", json!({"value": {"valid": false}})), json!(true));
    assert_eq!(run("not", json!({"value": "TRUE"})), json!(false));
}

#[test]
fn fr_l43_a3_fn_index() {
    let surface = surface_with(json!({}));
    let call = json!({"@call": "@index", "args": {"offset": 1}});
    assert_eq!(surface.resolve(&call, Some("/items/2")).unwrap(), json!(3));
    assert_eq!(surface.resolve(&json!({"@call": "@index"}), Some("/items/0")).unwrap(), json!(0));
    assert!(surface.resolve(&call, None).is_err());
}

#[test]
fn fr_l43_a3_fn_coercion_and_combined_checks() {
    for (value, want) in [
        (json!(true), true),
        (json!({"valid": true}), true),
        (json!("TrUe"), true),
        (json!("hello"), false),
        (json!(0), false),
        (json!(2.5), true),
        (json!(null), false),
        (json!({"a": 1}), false),
        (json!([1]), false),
    ] {
        assert_eq!(functions::coerce_bool(&value), want, "{value}");
    }
    let block = r#"{"version":"1.0","createSurface":{"surfaceId":"s","components":[{"id":"root","component":"TextField","value":{"@path":"/a"},"@checks":[{"condition":{"@call":"and","args":{"values":[{"@call":"required","args":{"value":{"@path":"/a"}}},{"@call":"numeric","args":{"value":{"@path":"/a"},"min":1}}]}},"message":"Need a positive number"}]}]}}"#;
    let mut store = SurfaceStore::new();
    store.apply_block(block).unwrap();
    let surface = store.get_mut("s").unwrap();
    assert_eq!(surface.run_checks("root", None).unwrap(), ["Need a positive number"]);
    surface.set_data("/a", json!("4")).unwrap();
    assert!(surface.run_checks("root", None).unwrap().is_empty());
    assert!(surface.resolve_bool(&json!({"@call": "required", "args": {"value": "x"}}), None).unwrap());
}

// A4: the action message matches the renderer-to-agent schema.

#[test]
fn fr_l43_a4_action_has_only_version_and_action_and_the_data_model_rides_beside_it() {
    let block = r#"{"version":"1.0","createSurface":{"surfaceId":"s","sendDataModel":true,"dataModel":{"name":"Ada"},"components":[{"id":"root","component":"Button","child":"t","action":{"event":{"name":"go","userMessage":{"@path":"/name"}}}},{"id":"t","component":"Text","text":"Go"}]}}"#;
    let mut store = SurfaceStore::new();
    store.apply_block(block).unwrap();
    let surface = store.get("s").unwrap();
    let action = surface.action("root", None, "2026-12-04T10:00:00Z").unwrap();
    assert_eq!(
        action,
        json!({"version": "1.0", "action": {
            "name": "go", "surfaceId": "s", "sourceComponentId": "root",
            "timestamp": "2026-12-04T10:00:00Z", "userMessage": "Ada", "context": {}
        }})
    );
    assert_eq!(
        surface.renderer_data_model(),
        Some(json!({"version": "1.0", "surfaces": {"s": {"name": "Ada"}}}))
    );
    assert_eq!(surface.press("root", None, "2026-12-04T10:00:00Z").unwrap(), Press::Send(action));
    assert_eq!(store.get("s").map(|s| s.id.as_str()), Some("s"));
    let quiet = form_store();
    assert_eq!(quiet.get("form").unwrap().renderer_data_model(), None);
}

// A8: no JSON where a message is shown.

const PRESS: &str = r#"{"version":"1.0","action":{"name":"submit","surfaceId":"form","sourceComponentId":"send","timestamp":"2027-01-02T00:00:00Z","context":{"who":"Ada"}}}"#;

#[test]
fn fr_l43_a8_a_press_is_the_agents_sentence_else_the_buttons_text_else_the_name() {
    let store = form_store();
    let form = store.get("form").unwrap();
    assert_eq!(form.text_under("send").as_deref(), Some("Send"));
    assert_eq!(form.text_under("name"), None);
    let sent = parse_action(&format!("{PRESS}\n{{\"a2uiRendererDataModel\":{{}}}}")).unwrap();
    assert_eq!(sent.line(Some("Send")), "버튼을 누름: Send");
    assert_eq!(sent.line(None), "버튼을 누름: submit");
    let said = PRESS.replace("\"context\"", "\"userMessage\":\"예약할게요\",\"context\"");
    assert_eq!(parse_action(&said).unwrap().line(Some("Send")), "예약할게요");
    for bad in ["", "{broken", "{}", r#"{"action":{"name":"x"}}"#] {
        assert_eq!(parse_action(bad), None, "{bad}");
    }
}

#[test]
fn fr_l43_a8_plain_text_has_no_ui_json() {
    let press = format!("```a2ui-action\n{PRESS}\n```");
    let ui = format!("보세요\n```a2ui\n{FORM}\n```\n끝");
    assert_eq!(plain_text(&press, true), "버튼을 누름: submit");
    assert_eq!(plain_text(&press, false), press, "an agent pressed nothing");
    assert_eq!(plain_text(&ui, false), "보세요\nUI\n끝");
    assert_eq!(plain_text(&ui, true), "보세요\nUI를 편집함\n끝");
    assert_eq!(plain_text("```a2ui\n{\"vers", false), "UI", "a block still arriving");
    let code = "a\n```rust\nfn a() {}\n```\n\nb";
    assert_eq!(plain_text(code, true), code);
    let broken = "```a2ui-action\n{broken\n```";
    assert_eq!(plain_text(broken, true), broken);
}

/// The server cuts search results by the same rule (`ui_text`), held to the same file.
#[test]
fn fr_l43_a8_plain_text_follows_the_shared_vectors() {
    let vectors: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../../../ember-server/vectors/a2ui/plain_text.json")).unwrap();
    assert!(!vectors.is_empty());
    for v in &vectors {
        let plain = plain_text(v["text"].as_str().unwrap(), v["from_person"].as_bool().unwrap());
        assert_eq!(plain, v["plain"].as_str().unwrap(), "{}", v["name"]);
    }
}
