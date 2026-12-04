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
    assert_eq!(parse_block(pretty).unwrap(), vec![Message::DeleteSurface { surface_id: "s".into() }]);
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
    assert_eq!(form.run_checks("email", None).unwrap(), vec!["Not an email", "Use example.com"]);
    form.set_data("/user/email", json!("ada@other.org")).unwrap();
    assert_eq!(form.run_checks("email", None).unwrap(), vec!["Use example.com"]);
    form.set_data("/user/email", json!("ada@example.com")).unwrap();
    assert!(form.run_checks("email", None).unwrap().is_empty());
    form.set_data("/user/name", json!("  ")).unwrap();
    assert_eq!(form.run_checks("name", None).unwrap(), vec!["Name is required"]);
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
    assert_eq!(a2ui_blocks("```a2ui\nA\n````\nB"), vec!["A"]);
    assert_eq!(a2ui_blocks("````a2ui\nA\n```\nB\n````"), vec!["A\n```\nB"]);
    assert!(a2ui_blocks("``a2ui\nA\n``").is_empty());
    assert!(a2ui_blocks("```a2uix\nA\n```").is_empty());
    assert_eq!(a2ui_blocks("  ```a2ui extra\nA\n```"), vec!["A"]);
    assert!(is_a2ui_lang("a2ui") && !is_a2ui_lang("json"));
}
