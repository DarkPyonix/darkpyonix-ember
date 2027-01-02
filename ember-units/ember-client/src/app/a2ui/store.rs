//! The surfaces of one conversation: messages applied in order, the data model, bindings,
//! client functions, checks, actions and the person's structure edit.

use std::collections::HashSet;

use serde_json::{Map, Value};

use super::functions::{Scope, call_in, coerce_bool, open_url_target, text_of};
use super::message::{Component, ComponentKind, Message, components_from_json, parse_block};
use super::{A2UI_VERSION, A2uiError, pointer};

pub use super::functions::call;

/// What pressing a component does.
#[derive(Debug, Clone, PartialEq)]
pub enum Press {
    /// Send this A2UI `action` message to the agent.
    Send(Value),
    /// Open this `http` or `https` URL (an `openUrl` function call).
    OpenUrl(String),
    /// A local function call ran and gave this value.
    Ran(Value),
}

/// One surface as the messages so far have left it.
#[derive(Debug, Clone, PartialEq)]
pub struct Surface {
    pub id: String,
    pub catalog_id: Option<String>,
    pub send_data_model: bool,
    /// The flat component list in the order the components were first sent.
    pub components: Vec<Component>,
    pub data_model: Value,
}

impl Surface {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            catalog_id: None,
            send_data_model: false,
            components: Vec::new(),
            data_model: Value::Object(Map::new()),
        }
    }

    pub fn component(&self, id: &str) -> Option<&Component> {
        self.components.iter().find(|c| c.id == id)
    }

    /// The component with the id `root`. Until it arrives there is nothing to draw.
    pub fn root(&self) -> Option<&Component> {
        self.component("root")
    }

    /// Add components, or replace the ones whose id is already there.
    pub fn upsert_components(&mut self, components: Vec<Component>) {
        for component in components {
            match self.components.iter_mut().find(|c| c.id == component.id) {
                Some(slot) => *slot = component,
                None => self.components.push(component),
            }
        }
    }

    pub fn data(&self, path: &str) -> Option<&Value> {
        pointer::get(&self.data_model, path)
    }

    /// Write the data model, as `updateDataModel` or an input the person changed does. `null`
    /// removes the value.
    pub fn set_data(&mut self, path: &str, value: Value) -> Result<(), A2uiError> {
        pointer::set(&mut self.data_model, path, value)
    }

    /// Resolve bindings in `value`: `{"@path": ...}` becomes the data at that path (`null` when
    /// absent), `{"@call": ...}` becomes the function's result, and objects and lists are resolved
    /// through. `base` is the item path when a template is being drawn.
    pub fn resolve(&self, value: &Value, base: Option<&str>) -> Result<Value, A2uiError> {
        match value {
            Value::Object(obj) => {
                if let Some(path) = obj.get("@path").and_then(Value::as_str) {
                    let full = pointer::join(base, path);
                    return Ok(self.data(&full).cloned().unwrap_or(Value::Null));
                }
                if let Some(name) = obj.get("@call").and_then(Value::as_str) {
                    let args = match obj.get("args") {
                        Some(args) => self.resolve(args, base)?,
                        None => Value::Object(Map::new()),
                    };
                    return call_in(name, &args, Scope { data: &self.data_model, base });
                }
                let mut out = Map::new();
                for (key, item) in obj {
                    out.insert(key.clone(), self.resolve(item, base)?);
                }
                Ok(Value::Object(out))
            }
            Value::Array(list) => {
                let items: Result<Vec<_>, _> = list.iter().map(|i| self.resolve(i, base)).collect();
                items.map(Value::Array)
            }
            other => Ok(other.clone()),
        }
    }

    /// Resolve `value` and coerce it to a boolean the way A2UI does for boolean properties: a
    /// validation result gives its `valid`, a number is true unless zero, and only the strings
    /// `"true"` and `"false"` (any letter case) count as booleans.
    pub fn resolve_bool(&self, value: &Value, base: Option<&str>) -> Result<bool, A2uiError> {
        self.resolve(value, base).map(|v| coerce_bool(&v))
    }

    /// The ids of the components that bind to `path`, to something inside it, or to something
    /// containing it: the components to redraw when that path changes. A relative path inside a
    /// template depends on the item being drawn, so it counts as bound to every path.
    pub fn components_bound_to(&self, path: &str) -> Vec<&str> {
        let changed = pointer::join(None, path);
        self.components
            .iter()
            .filter(|component| {
                let mut paths = Vec::new();
                for value in component.props.values() {
                    collect_paths(value, &mut paths);
                }
                if let super::message::Children::Template { path, .. } = component.children() {
                    paths.push(path);
                }
                paths.iter().any(|p| {
                    let p = if p.starts_with('/') { p.clone() } else { String::from("/") };
                    overlaps(&p, &changed)
                })
            })
            .map(|c| c.id.as_str())
            .collect()
    }

    /// Run a component's `@checks`. Returns the messages of the checks that fail, in order; an
    /// empty list means the component is valid. A condition that gives a validation result
    /// with its own `message` reports that message; otherwise the check's `message` is used.
    pub fn run_checks(
        &self,
        component_id: &str,
        base: Option<&str>,
    ) -> Result<Vec<String>, A2uiError> {
        let component = self
            .component(component_id)
            .ok_or_else(|| A2uiError::new(format!("no component \"{component_id}\"")))?;
        let Some(checks) = component.prop("@checks") else {
            return Ok(Vec::new());
        };
        let checks = checks
            .as_array()
            .ok_or_else(|| {
                A2uiError::new(format!("\"@checks\" of \"{component_id}\" is not a list"))
            })?;
        let mut failed = Vec::new();
        for check in checks {
            let condition = check.get("condition").unwrap_or(&Value::Null);
            let result = self.resolve(condition, base)?;
            if !coerce_bool(&result) {
                let message = result
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| check.get("message").and_then(Value::as_str))
                    .unwrap_or("Invalid value");
                failed.push(message.to_string());
            }
        }
        Ok(failed)
    }

    /// The A2UI `action` message for pressing `component_id`, with its context and
    /// `userMessage` resolved against the data model now. `timestamp` is RFC 3339. The message
    /// carries only `version` and `action`; a surface created with `sendDataModel` sends its
    /// data model beside it, as [`Surface::renderer_data_model`].
    pub fn action(
        &self,
        component_id: &str,
        base: Option<&str>,
        timestamp: &str,
    ) -> Result<Value, A2uiError> {
        let component = self
            .component(component_id)
            .ok_or_else(|| A2uiError::new(format!("no component \"{component_id}\"")))?;
        let event = component
            .prop("action")
            .and_then(|a| a.get("event"))
            .ok_or_else(|| {
                A2uiError::new(format!("component \"{component_id}\" has no action event"))
            })?;
        let name = event
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                A2uiError::new(format!("the action of \"{component_id}\" has no name"))
            })?;
        let context = match event.get("context") {
            Some(context) => self.resolve(context, base)?,
            None => Value::Object(Map::new()),
        };
        let mut action = Map::new();
        action.insert("name".into(), name.into());
        action.insert("surfaceId".into(), self.id.clone().into());
        action.insert("sourceComponentId".into(), component_id.into());
        action.insert("timestamp".into(), timestamp.into());
        if let Some(user_message) = event.get("userMessage") {
            let text = text_of(&self.resolve(user_message, base)?);
            if !text.is_empty() {
                action.insert("userMessage".into(), text.into());
            }
        }
        action.insert("context".into(), context);
        let mut out = Map::new();
        out.insert("version".into(), A2UI_VERSION.into());
        out.insert("action".into(), Value::Object(action));
        Ok(Value::Object(out))
    }

    /// The renderer data model to send in the transport's metadata, under
    /// `a2uiRendererDataModel`, with every message to the agent: `{"version": "1.0",
    /// "surfaces": {id: model}}`. `None` unless the surface was created with `sendDataModel`.
    pub fn renderer_data_model(&self) -> Option<Value> {
        if !self.send_data_model {
            return None;
        }
        let mut surfaces = Map::new();
        surfaces.insert(self.id.clone(), self.data_model.clone());
        let mut out = Map::new();
        out.insert("version".into(), A2UI_VERSION.into());
        out.insert("surfaces".into(), Value::Object(surfaces));
        Some(Value::Object(out))
    }

    /// What pressing `component_id` does: an `event` action gives the message to send, an
    /// `openUrl` function call gives the URL to open, and any other function call runs here.
    pub fn press(
        &self,
        component_id: &str,
        base: Option<&str>,
        timestamp: &str,
    ) -> Result<Press, A2uiError> {
        let component = self
            .component(component_id)
            .ok_or_else(|| A2uiError::new(format!("no component \"{component_id}\"")))?;
        let Some(function) = component.prop("action").and_then(|a| a.get("functionCall")) else {
            return self.action(component_id, base, timestamp).map(Press::Send);
        };
        let name = function.get("@call").and_then(Value::as_str).ok_or_else(|| {
            A2uiError::new(format!("the function call of \"{component_id}\" has no \"@call\""))
        })?;
        let args = match function.get("args") {
            Some(args) => self.resolve(args, base)?,
            None => Value::Object(Map::new()),
        };
        if name == "openUrl" {
            return open_url_target(&args).map(Press::OpenUrl);
        }
        call_in(name, &args, Scope { data: &self.data_model, base }).map(Press::Ran)
    }

    /// [`Surface::press`] stamped with the current time.
    pub fn press_now(&self, component_id: &str, base: Option<&str>) -> Result<Press, A2uiError> {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        self.press(component_id, base, &now)
    }

    /// [`Surface::action`] stamped with the current time.
    pub fn action_now(&self, component_id: &str, base: Option<&str>) -> Result<Value, A2uiError> {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        self.action(component_id, base, &now)
    }

    /// The first text at or under `id`, depth first: what a button says. `None` when it has no
    /// text that resolves outside a list's row.
    pub fn text_under(&self, id: &str) -> Option<String> {
        self.text_under_in(id, &mut HashSet::new())
    }

    fn text_under_in(&self, id: &str, seen: &mut HashSet<String>) -> Option<String> {
        if !seen.insert(id.to_string()) {
            return None;
        }
        let c = self.component(id)?;
        if c.kind == ComponentKind::Text {
            let text = text_of(&self.resolve(c.prop("text")?, None).ok()?);
            return (!text.trim().is_empty()).then_some(text);
        }
        c.referenced_ids().iter().find_map(|k| self.text_under_in(k, seen))
    }

    /// The surface's structure and data as pretty JSON, for the person's structure editor.
    pub fn to_edit_json(&self) -> String {
        let mut out = Map::new();
        out.insert("surfaceId".into(), self.id.clone().into());
        if let Some(catalog) = &self.catalog_id {
            out.insert("catalogId".into(), catalog.clone().into());
        }
        out.insert(
            "components".into(),
            self.components.iter().map(Component::to_json).collect::<Vec<_>>().into(),
        );
        out.insert("dataModel".into(), self.data_model.clone());
        serde_json::to_string_pretty(&Value::Object(out)).unwrap_or_default()
    }

    /// Parse the editor's JSON back into a surface with this surface's id. Invalid JSON, a
    /// different `surfaceId`, a missing root, a duplicate id or a child id that names no
    /// component is an error, and nothing changes.
    pub fn parse_edit(&self, text: &str) -> Result<Surface, A2uiError> {
        let value: Value = serde_json::from_str(text)
            .map_err(|e| A2uiError::at(e.line(), format!("invalid JSON: {e}")))?;
        let obj =
            value.as_object().ok_or_else(|| A2uiError::new("the surface is not a JSON object"))?;
        if let Some(id) = obj.get("surfaceId")
            && id.as_str() != Some(self.id.as_str())
        {
            return Err(A2uiError::new(format!(
                "\"surfaceId\" must stay \"{}\"; it is {id}",
                self.id
            )));
        }
        if !obj.contains_key("components") {
            return Err(A2uiError::new("the surface has no \"components\""));
        }
        let components = components_from_json(obj.get("components"))?;
        validate_components(&components)?;
        let data_model = match obj.get("dataModel") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(data @ Value::Object(_)) => data.clone(),
            Some(_) => return Err(A2uiError::new("\"dataModel\" is not an object")),
        };
        Ok(Surface {
            id: self.id.clone(),
            catalog_id: match obj.get("catalogId") {
                Some(Value::String(id)) => Some(id.clone()),
                _ => self.catalog_id.clone(),
            },
            send_data_model: self.send_data_model,
            components,
            data_model,
        })
    }

    /// The messages that recreate this surface exactly: `deleteSurface` then `createSurface`
    /// with every component and the data model. Sent after a structure edit, so the agent and a
    /// later replay of the conversation see the same surface.
    pub fn recreate_messages(&self) -> Vec<Message> {
        vec![
            Message::DeleteSurface { surface_id: self.id.clone() },
            Message::CreateSurface {
                surface_id: self.id.clone(),
                catalog_id: self.catalog_id.clone(),
                send_data_model: self.send_data_model,
                components: self.components.clone(),
                data_model: Some(self.data_model.clone()),
            },
        ]
    }

    /// [`Surface::recreate_messages`] as a fenced `a2ui` block, one message per line.
    pub fn recreate_block(&self) -> String {
        let lines: Vec<String> =
            self.recreate_messages().iter().map(|m| m.to_json().to_string()).collect();
        format!("```a2ui\n{}\n```", lines.join("\n"))
    }
}

/// Check a component list as a whole surface: a `root`, unique ids, and every child, template
/// and tab id naming a component in the list.
pub fn validate_components(components: &[Component]) -> Result<(), A2uiError> {
    let mut ids = HashSet::new();
    for component in components {
        if !ids.insert(component.id.as_str()) {
            return Err(A2uiError::new(format!("the id \"{}\" is used twice", component.id)));
        }
    }
    if !ids.contains("root") {
        return Err(A2uiError::new("no component has the id \"root\""));
    }
    for component in components {
        for child in component.referenced_ids() {
            if !ids.contains(child.as_str()) {
                return Err(A2uiError::new(format!(
                    "\"{}\" refers to \"{child}\", which is not a component",
                    component.id
                )));
            }
        }
    }
    Ok(())
}

/// The surfaces of one conversation, in the order they were created.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SurfaceStore {
    surfaces: Vec<Surface>,
}

impl SurfaceStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, surface_id: &str) -> Option<&Surface> {
        self.surfaces.iter().find(|s| s.id == surface_id)
    }

    pub fn get_mut(&mut self, surface_id: &str) -> Option<&mut Surface> {
        self.surfaces.iter_mut().find(|s| s.id == surface_id)
    }

    pub fn surfaces(&self) -> &[Surface] {
        &self.surfaces
    }

    pub fn len(&self) -> usize {
        self.surfaces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.surfaces.is_empty()
    }

    /// Apply one message. `createSurface` on an existing id replaces that surface; an update
    /// for a surface that does not exist is an error and changes nothing.
    pub fn apply(&mut self, message: &Message) -> Result<(), A2uiError> {
        match message {
            Message::CreateSurface {
                surface_id,
                catalog_id,
                send_data_model,
                components,
                data_model,
            } => {
                let mut surface = Surface::new(surface_id.clone());
                surface.catalog_id = catalog_id.clone();
                surface.send_data_model = *send_data_model;
                surface.upsert_components(components.clone());
                if let Some(data) = data_model {
                    surface.data_model = data.clone();
                }
                match self.get_mut(surface_id) {
                    Some(slot) => *slot = surface,
                    None => self.surfaces.push(surface),
                }
                Ok(())
            }
            Message::UpdateComponents { surface_id, components } => {
                self.existing(surface_id)?.upsert_components(components.clone());
                Ok(())
            }
            Message::UpdateDataModel { surface_id, path, value } => {
                self.existing(surface_id)?.set_data(path, value.clone())
            }
            Message::DeleteSurface { surface_id } => {
                self.surfaces.retain(|s| &s.id != surface_id);
                Ok(())
            }
        }
    }

    /// Parse a block body and apply its messages in order. Messages before an error stay
    /// applied, as they would have been had they arrived one by one.
    pub fn apply_block(&mut self, body: &str) -> Result<(), A2uiError> {
        for message in parse_block(body)? {
            self.apply(&message)?;
        }
        Ok(())
    }

    /// Validate the editor's JSON for `surface_id` and, when it is valid, replace the surface
    /// with it. Returns the fenced block to send to the agent.
    pub fn apply_edit(&mut self, surface_id: &str, text: &str) -> Result<String, A2uiError> {
        let current = self
            .get(surface_id)
            .ok_or_else(|| A2uiError::new(format!("no surface \"{surface_id}\"")))?;
        let edited = current.parse_edit(text)?;
        let block = edited.recreate_block();
        if let Some(slot) = self.get_mut(surface_id) {
            *slot = edited;
        }
        Ok(block)
    }

    fn existing(&mut self, surface_id: &str) -> Result<&mut Surface, A2uiError> {
        self.get_mut(surface_id).ok_or_else(|| {
            A2uiError::new(format!("no surface \"{surface_id}\"; createSurface comes first"))
        })
    }
}

fn collect_paths(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(obj) => {
            if let Some(path) = obj.get("@path").and_then(Value::as_str) {
                out.push(path.to_string());
            }
            for item in obj.values() {
                collect_paths(item, out);
            }
        }
        Value::Array(list) => list.iter().for_each(|item| collect_paths(item, out)),
        _ => {}
    }
}

/// Whether one pointer is the other or lies inside it.
fn overlaps(a: &str, b: &str) -> bool {
    let inside = |outer: &str, inner: &str| {
        outer == "/"
            || inner == outer
            || inner.starts_with(&format!("{}/", outer.trim_end_matches('/')))
    };
    inside(a, b) || inside(b, a)
}
