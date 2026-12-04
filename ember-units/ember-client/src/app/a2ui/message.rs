//! A2UI v1.0 messages and components, and parsing an `a2ui` block body.

use serde_json::{Map, Value};

use super::{A2UI_VERSION, A2uiError};

/// One agent-to-client A2UI message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    CreateSurface {
        surface_id: String,
        catalog_id: Option<String>,
        send_data_model: bool,
        components: Vec<Component>,
        data_model: Option<Value>,
    },
    UpdateComponents { surface_id: String, components: Vec<Component> },
    /// `path` defaults to `/`; a `null` value removes what the path names.
    UpdateDataModel { surface_id: String, path: String, value: Value },
    DeleteSurface { surface_id: String },
}

impl Message {
    pub fn surface_id(&self) -> &str {
        match self {
            Message::CreateSurface { surface_id, .. }
            | Message::UpdateComponents { surface_id, .. }
            | Message::UpdateDataModel { surface_id, .. }
            | Message::DeleteSurface { surface_id } => surface_id,
        }
    }

    /// The message as A2UI JSON, with its `version`.
    pub fn to_json(&self) -> Value {
        let (key, body) = match self {
            Message::CreateSurface {
                surface_id,
                catalog_id,
                send_data_model,
                components,
                data_model,
            } => {
                let mut body = Map::new();
                body.insert("surfaceId".into(), surface_id.clone().into());
                if let Some(catalog) = catalog_id {
                    body.insert("catalogId".into(), catalog.clone().into());
                }
                if *send_data_model {
                    body.insert("sendDataModel".into(), true.into());
                }
                body.insert(
                    "components".into(),
                    components.iter().map(Component::to_json).collect::<Vec<_>>().into(),
                );
                if let Some(data) = data_model {
                    body.insert("dataModel".into(), data.clone());
                }
                ("createSurface", body)
            }
            Message::UpdateComponents { surface_id, components } => {
                let mut body = Map::new();
                body.insert("surfaceId".into(), surface_id.clone().into());
                body.insert(
                    "components".into(),
                    components.iter().map(Component::to_json).collect::<Vec<_>>().into(),
                );
                ("updateComponents", body)
            }
            Message::UpdateDataModel { surface_id, path, value } => {
                let mut body = Map::new();
                body.insert("surfaceId".into(), surface_id.clone().into());
                body.insert("path".into(), path.clone().into());
                body.insert("value".into(), value.clone());
                ("updateDataModel", body)
            }
            Message::DeleteSurface { surface_id } => {
                let mut body = Map::new();
                body.insert("surfaceId".into(), surface_id.clone().into());
                ("deleteSurface", body)
            }
        };
        let mut out = Map::new();
        out.insert("version".into(), A2UI_VERSION.into());
        out.insert(key.into(), Value::Object(body));
        Value::Object(out)
    }
}

/// The component types of the A2UI basic catalog, and any other type kept by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComponentKind {
    Text,
    Image,
    Icon,
    Video,
    AudioPlayer,
    Row,
    Column,
    List,
    Card,
    Tabs,
    Divider,
    Modal,
    Button,
    CheckBox,
    TextField,
    DateTimeInput,
    ChoicePicker,
    Slider,
    /// A type outside the basic catalog. It is kept, never dropped, so it can be shown as a
    /// placeholder naming its type and written back unchanged.
    Unknown(String),
}

impl ComponentKind {
    pub fn from_name(name: &str) -> Self {
        match name {
            "Text" => Self::Text,
            "Image" => Self::Image,
            "Icon" => Self::Icon,
            "Video" => Self::Video,
            "AudioPlayer" => Self::AudioPlayer,
            "Row" => Self::Row,
            "Column" => Self::Column,
            "List" => Self::List,
            "Card" => Self::Card,
            "Tabs" => Self::Tabs,
            "Divider" => Self::Divider,
            "Modal" => Self::Modal,
            "Button" => Self::Button,
            "CheckBox" => Self::CheckBox,
            "TextField" => Self::TextField,
            "DateTimeInput" => Self::DateTimeInput,
            "ChoicePicker" => Self::ChoicePicker,
            "Slider" => Self::Slider,
            other => Self::Unknown(other.to_string()),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Text => "Text",
            Self::Image => "Image",
            Self::Icon => "Icon",
            Self::Video => "Video",
            Self::AudioPlayer => "AudioPlayer",
            Self::Row => "Row",
            Self::Column => "Column",
            Self::List => "List",
            Self::Card => "Card",
            Self::Tabs => "Tabs",
            Self::Divider => "Divider",
            Self::Modal => "Modal",
            Self::Button => "Button",
            Self::CheckBox => "CheckBox",
            Self::TextField => "TextField",
            Self::DateTimeInput => "DateTimeInput",
            Self::ChoicePicker => "ChoicePicker",
            Self::Slider => "Slider",
            Self::Unknown(name) => name,
        }
    }
}

/// How a container names its children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Children {
    None,
    /// Ids listed in `children`, or the single `child`.
    Ids(Vec<String>),
    /// `{"path": "/items", "componentId": "template"}`: one copy of the template per item.
    Template { path: String, component_id: String },
}

/// One component of a surface's flat list. Every field other than `id` and `component`
/// (`children`, `text`, `action`, `@checks` and the rest) stays in `props` as sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Component {
    pub id: String,
    pub kind: ComponentKind,
    pub props: Map<String, Value>,
}

impl Component {
    pub fn from_json(value: &Value) -> Result<Self, A2uiError> {
        let obj = value.as_object().ok_or_else(|| A2uiError::new("a component is not an object"))?;
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| A2uiError::new("a component has no string \"id\""))?
            .to_string();
        let kind = obj
            .get("component")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                A2uiError::new(format!("component \"{id}\" has no \"component\" type"))
            })?;
        let kind = ComponentKind::from_name(kind);
        let mut props = obj.clone();
        props.remove("id");
        props.remove("component");
        Ok(Self { id, kind, props })
    }

    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), self.id.clone().into());
        out.insert("component".into(), self.kind.name().into());
        for (key, value) in &self.props {
            out.insert(key.clone(), value.clone());
        }
        Value::Object(out)
    }

    pub fn prop(&self, name: &str) -> Option<&Value> {
        self.props.get(name)
    }

    pub fn children(&self) -> Children {
        if let Some(children) = self.props.get("children") {
            if let Some(list) = children.as_array() {
                return Children::Ids(
                    list.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                );
            }
            if let Some(obj) = children.as_object()
                && let (Some(path), Some(id)) = (
                    obj.get("path").and_then(Value::as_str),
                    obj.get("componentId").and_then(Value::as_str),
                )
            {
                return Children::Template { path: path.to_string(), component_id: id.to_string() };
            }
        }
        if let Some(child) = self.props.get("child").and_then(Value::as_str) {
            return Children::Ids(vec![child.to_string()]);
        }
        Children::None
    }

    /// Every id this component refers to: its children, its template and its tab contents.
    pub fn referenced_ids(&self) -> Vec<String> {
        let mut ids = match self.children() {
            Children::None => Vec::new(),
            Children::Ids(ids) => ids,
            Children::Template { component_id, .. } => vec![component_id],
        };
        if let Some(tabs) = self.props.get("tabs").and_then(Value::as_array) {
            for tab in tabs {
                if let Some(child) = tab.get("child").and_then(Value::as_str) {
                    ids.push(child.to_string());
                }
            }
        }
        for key in ["trigger", "content"] {
            if let Some(id) = self.props.get(key).and_then(Value::as_str) {
                ids.push(id.to_string());
            }
        }
        ids
    }
}

pub(crate) fn components_from_json(value: Option<&Value>) -> Result<Vec<Component>, A2uiError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(list)) => list.iter().map(Component::from_json).collect(),
        Some(_) => Err(A2uiError::new("\"components\" is not a list")),
    }
}

fn surface_id_of(body: &Map<String, Value>, kind: &str) -> Result<String, A2uiError> {
    body.get("surfaceId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| A2uiError::new(format!("{kind} has no string \"surfaceId\"")))
}

/// One A2UI message from its JSON value.
pub fn parse_message(value: &Value) -> Result<Message, A2uiError> {
    let obj = value.as_object().ok_or_else(|| A2uiError::new("a message is not a JSON object"))?;
    if let Some(version) = obj.get("version") {
        let version = version.as_str().unwrap_or("");
        if version != A2UI_VERSION && !version.starts_with("1.") {
            return Err(A2uiError::new(format!(
                "A2UI version \"{version}\" is not supported; this client reads {A2UI_VERSION}"
            )));
        }
    }
    let keys: Vec<&String> = obj.keys().filter(|k| k.as_str() != "version").collect();
    let [key] = keys.as_slice() else {
        return Err(A2uiError::new(format!(
            "a message carries exactly one of createSurface, updateComponents, \
             updateDataModel, deleteSurface; found {}",
            if keys.is_empty() {
                "none".to_string()
            } else {
                keys.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", ")
            }
        )));
    };
    let body = obj[key.as_str()]
        .as_object()
        .ok_or_else(|| A2uiError::new(format!("\"{key}\" is not an object")))?;
    match key.as_str() {
        "createSurface" => Ok(Message::CreateSurface {
            surface_id: surface_id_of(body, key)?,
            catalog_id: body.get("catalogId").and_then(Value::as_str).map(str::to_string),
            send_data_model: body.get("sendDataModel").and_then(Value::as_bool).unwrap_or(false),
            components: components_from_json(body.get("components"))?,
            data_model: body.get("dataModel").cloned(),
        }),
        "updateComponents" => {
            let surface_id = surface_id_of(body, key)?;
            if !body.contains_key("components") {
                return Err(A2uiError::new("updateComponents has no \"components\""));
            }
            Ok(Message::UpdateComponents {
                surface_id,
                components: components_from_json(body.get("components"))?,
            })
        }
        "updateDataModel" => {
            let surface_id = surface_id_of(body, key)?;
            let path = match body.get("path") {
                None => "/".to_string(),
                Some(Value::String(path)) => path.clone(),
                Some(_) => return Err(A2uiError::new("updateDataModel \"path\" is not a string")),
            };
            let value = body
                .get("value")
                .cloned()
                .ok_or_else(|| A2uiError::new("updateDataModel has no \"value\""))?;
            Ok(Message::UpdateDataModel { surface_id, path, value })
        }
        "deleteSurface" => Ok(Message::DeleteSurface { surface_id: surface_id_of(body, key)? }),
        other => Err(A2uiError::new(format!("unknown A2UI message \"{other}\""))),
    }
}

/// Parse the body of an `a2ui` block: a JSON array of messages, one message per line, or one
/// message spread over several lines. The first error is returned with its line number.
pub fn parse_block(body: &str) -> Result<Vec<Message>, A2uiError> {
    let trimmed = body.trim_start();
    let lead = body.len() - trimmed.len();
    let first_line = body[..lead].matches('\n').count() + 1;
    if trimmed.starts_with('[') {
        let value: Value = serde_json::from_str(body)
            .map_err(|e| A2uiError::at(e.line(), format!("invalid JSON: {e}")))?;
        let list = value.as_array().expect("starts with [");
        return list
            .iter()
            .enumerate()
            .map(|(i, v)| {
                parse_message(v).map_err(|e| A2uiError::new(format!("message {}: {}", i + 1, e)))
            })
            .collect();
    }
    if trimmed.is_empty() {
        return Err(A2uiError::new("the a2ui block is empty"));
    }
    // One message per line, the common form. A pretty-printed single message is accepted too.
    let mut messages = Vec::new();
    for (index, line) in body.lines().enumerate() {
        let line_no = index + 1;
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(line_err) => {
                return match serde_json::from_str::<Value>(body) {
                    Ok(whole) => Ok(vec![parse_message(&whole).map_err(|e| A2uiError {
                        line: Some(first_line),
                        message: e.message,
                    })?]),
                    Err(_) => Err(A2uiError::at(line_no, format!("invalid JSON: {line_err}"))),
                };
            }
        };
        messages.push(parse_message(&value).map_err(|e| A2uiError::at(line_no, e.message))?);
    }
    Ok(messages)
}
