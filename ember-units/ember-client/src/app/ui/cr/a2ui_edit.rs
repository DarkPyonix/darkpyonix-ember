//! The structure editor of an A2UI surface: 편집 opens the surface's JSON (components and data
//! model) in a sheet, 적용 checks it with the surface core and hands the text on only when it
//! parses. A refused edit shows the parse error, with its line, under the field.

#![allow(non_snake_case)]

use std::rc::Rc;

use compose_rust::runtime::{mutable_state_of, remember_with_key};
use compose_rust::ui::Modifier;
use compose_rust::{SpaceRole, TypeRole};

use super::components::{AppButton, ButtonKind, EmberField, EmberSheetFooted, FieldOptions, Label};
use super::theme::*;
use crate::app::a2ui::Surface;

/// The placeholder and accessible name of the JSON field.
pub const EDIT_FIELD_LABEL: &str = "UI JSON";

/// The surface the edit is checked against: the id and catalog the editor started with, so an
/// edit cannot move the JSON to another surface.
fn base_surface(initial_json: &str) -> Surface {
    let value: serde_json::Value = serde_json::from_str(initial_json).unwrap_or_default();
    let id = value.get("surfaceId").and_then(|v| v.as_str()).unwrap_or_default();
    let mut surface = Surface::new(id);
    surface.catalog_id = value.get("catalogId").and_then(|v| v.as_str()).map(str::to_string);
    surface
}

/// Check `text` as an edit of the surface in `initial_json`: `Ok` with the text to send, or the
/// error to show.
pub fn check_edit(initial_json: &str, text: &str) -> Result<String, String> {
    base_surface(initial_json).parse_edit(text).map(|_| text.to_string()).map_err(|e| e.to_string())
}

/// The editor sheet for the surface in `initial_json`. Its field starts with `draft` and
/// `on_draft` gets every change, so the caller can keep what was typed while the sheet is off
/// screen. `on_apply` gets the edited JSON once it parses; `on_cancel` closes it. The parse error
/// stays in the sheet: 적용 finds it again.
pub fn A2uiEditSheet(
    initial_json: String,
    draft: String,
    on_draft: impl Fn(String) + 'static,
    on_apply: impl Fn(String) + 'static,
    on_cancel: impl Fn() + 'static,
) {
    let p = ember_theme().palette;
    let key = initial_json.clone();
    let text = remember_with_key(key.clone(), || mutable_state_of(draft));
    let error = remember_with_key(key, || mutable_state_of(None::<String>));
    let on_apply = Rc::new(on_apply);
    let on_cancel = Rc::new(on_cancel);
    let close = {
        let on_cancel = on_cancel.clone();
        move || on_cancel()
    };
    EmberSheetFooted("UI 편집", true, close.clone(), || {
        { use ::compose_rust::ui::Column; Column!(space_role = SpaceRole::Md, modifier = Modifier::new().fill_max_width().padding(SP[4]), {
            let v = text;
            let e = error;
            EmberField(FieldOptions {
                fill_max_width: true,
                multiline: true,
                height: Some(320.0),
                text: Some(text.get_untracked()),
                placeholder: EDIT_FIELD_LABEL.to_string(),
                label: Some(EDIT_FIELD_LABEL),
                type_role: Some(TypeRole::Mono),
                on_value_change: Some(Box::new(move |t: String| {
                    on_draft(t.clone());
                    v.set(t);
                    e.set(None);
                })),
                ..Default::default()
            });
            if let Some(message) = error.get() {
                Label(&message, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), Some(4));
            }
        }) };
    }, || {
        AppButton("취소", None, ButtonKind::Default, true, true, false, close);
        let initial = initial_json.clone();
        let apply = on_apply.clone();
        AppButton("적용", None, ButtonKind::Primary, true, true, false, move || {
            match check_edit(&initial, &text.get_untracked()) {
                Ok(edited) => {
                    error.set(None);
                    apply(edited);
                }
                Err(message) => error.set(Some(message)),
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;
    use compose_rust::protocol::{decode_batch, HostEvent, Mutation, PropertyValue};
    use compose_rust::schema::PropertyKind;
    use compose_rust::{EventPayload, Host, Recomposer};

    const INITIAL: &str = r#"{
  "surfaceId": "s1",
  "components": [
    { "id": "root", "component": "Text", "text": "hi" }
  ],
  "dataModel": {}
}"#;

    thread_local! {
        static APPLIED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static DRAFT: RefCell<Option<String>> = const { RefCell::new(None) };
        static CANCELLED: RefCell<usize> = const { RefCell::new(0) };
    }

    /// The texts, parents and handlers the sheet sent, kept across batches.
    #[derive(Default)]
    struct Tree {
        text: HashMap<u32, String>,
        placeholder: HashMap<u32, String>,
        parent: HashMap<u32, u32>,
        handler: Vec<(u32, PropertyKind, u64)>,
    }

    impl Tree {
        fn read(&mut self, bytes: &[u8]) {
            for m in decode_batch(bytes).expect("decode") {
                match m {
                    Mutation::SetProp { node_id, property: PropertyKind::Text, value: PropertyValue::String(s) } => {
                        self.text.insert(node_id, s.to_string());
                    }
                    Mutation::SetProp { node_id, property: PropertyKind::Placeholder, value: PropertyValue::String(s) } => {
                        self.placeholder.insert(node_id, s.to_string());
                    }
                    Mutation::SetProp { node_id, property, value: PropertyValue::Integer(h) } => {
                        self.handler.retain(|(n, k, _)| !(*n == node_id && *k == property));
                        self.handler.push((node_id, property, h as u64));
                    }
                    Mutation::Insert { parent_id, node_id, .. } => {
                        self.parent.insert(node_id, parent_id);
                    }
                    _ => {}
                }
            }
        }

        fn has_containing(&self, want: &str) -> bool {
            self.text.values().any(|t| t.contains(want))
        }

        fn handler_of(&self, node: u32, property: PropertyKind) -> Option<u64> {
            self.handler.iter().find(|(n, k, _)| *n == node && *k == property).map(|(_, _, h)| *h)
        }

        fn click_target(&self, label: &str) -> (u32, u64) {
            let mut node = *self.text.iter().find(|(_, t)| t.as_str() == label).unwrap_or_else(|| panic!("no text {label}")).0;
            loop {
                if let Some(h) = self.handler_of(node, PropertyKind::OnClick) {
                    return (node, h);
                }
                node = *self.parent.get(&node).unwrap_or_else(|| panic!("{label} has no clickable ancestor"));
            }
        }

        fn field(&self) -> (u32, u64) {
            let node = *self.placeholder.iter().find(|(_, t)| t.as_str() == EDIT_FIELD_LABEL).expect("field").0;
            (node, self.handler_of(node, PropertyKind::OnValueChange).expect("handler"))
        }
    }

    fn sheet() -> (Host, Tree) {
        DRAFT.with(|d| *d.borrow_mut() = None);
        reopened_sheet()
    }

    /// The sheet drawn anew over the draft the last one reported.
    fn reopened_sheet() -> (Host, Tree) {
        APPLIED.with(|a| a.borrow_mut().clear());
        CANCELLED.with(|c| *c.borrow_mut() = 0);
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                A2uiEditSheet(
                    INITIAL.to_string(),
                    DRAFT.with(|d| d.borrow().clone()).unwrap_or_else(|| INITIAL.to_string()),
                    |t| DRAFT.with(|d| *d.borrow_mut() = Some(t)),
                    |t| APPLIED.with(|a| a.borrow_mut().push(t)),
                    || CANCELLED.with(|c| *c.borrow_mut() += 1),
                );
            }))
        });
        let mut tree = Tree::default();
        tree.read(host.rebuild().expect("rebuild"));
        (host, tree)
    }

    fn type_text(host: &mut Host, tree: &mut Tree, text: &str) {
        let (node, handler) = tree.field();
        let (bytes, _) = host.dispatch(HostEvent::new(node, handler, EventPayload::TextChanged(text))).expect("type");
        tree.read(bytes);
        tree.read(host.render_frame(1).expect("frame"));
    }

    fn click(host: &mut Host, tree: &mut Tree, label: &str) {
        let (node, handler) = tree.click_target(label);
        let (bytes, _) = host.dispatch(HostEvent::new(node, handler, EventPayload::Clicked)).expect("click");
        tree.read(bytes);
        tree.read(host.render_frame(2).expect("frame"));
    }

    #[test]
    fn fr_l43_a5_valid_edit_calls_on_apply_once_with_the_text() {
        let (mut host, mut tree) = sheet();
        assert!(tree.has_containing("UI 편집") && tree.has_containing("적용") && tree.has_containing("취소"));
        let edited = INITIAL.replace("\"hi\"", "\"bye\"");
        type_text(&mut host, &mut tree, &edited);
        click(&mut host, &mut tree, "적용");
        assert_eq!(APPLIED.with(|a| a.borrow().clone()), vec![edited]);
        assert_eq!(CANCELLED.with(|c| *c.borrow()), 0);
    }

    #[test]
    fn fr_l43_a5_invalid_json_shows_the_error_and_calls_nothing() {
        let (mut host, mut tree) = sheet();
        type_text(&mut host, &mut tree, "{\n  \"surfaceId\": \"s1\",\n  \"components\": [\n");
        click(&mut host, &mut tree, "적용");
        assert!(APPLIED.with(|a| a.borrow().is_empty()), "an invalid edit is not applied");
        assert_eq!(CANCELLED.with(|c| *c.borrow()), 0);
        assert!(tree.has_containing("invalid JSON"), "the parse error is shown: {:?}", tree.text);
        assert!(tree.has_containing("line "), "the error names its line: {:?}", tree.text);
    }

    #[test]
    fn fr_l43_a5_a_sheet_drawn_again_starts_with_the_reported_draft() {
        let (mut host, mut tree) = sheet();
        let edited = INITIAL.replace("\"hi\"", "\"bye\"");
        type_text(&mut host, &mut tree, &edited);
        drop(host);
        let (mut host, mut tree) = reopened_sheet();
        assert!(tree.has_containing("\"bye\""), "{:?}", tree.text);
        click(&mut host, &mut tree, "적용");
        assert_eq!(APPLIED.with(|a| a.borrow().clone()), vec![edited]);
    }

    #[test]
    fn fr_l43_a5_cancel_calls_on_cancel() {
        let (mut host, mut tree) = sheet();
        click(&mut host, &mut tree, "취소");
        assert_eq!(CANCELLED.with(|c| *c.borrow()), 1);
        assert!(APPLIED.with(|a| a.borrow().is_empty()));
    }

    #[test]
    fn fr_l43_a5_an_edit_keeps_its_surface() {
        assert!(check_edit(INITIAL, INITIAL).is_ok());
        let moved = INITIAL.replace("\"s1\"", "\"s2\"");
        assert!(check_edit(INITIAL, &moved).unwrap_err().contains("surfaceId"));
    }
}
