//! JSON Pointer (RFC 6901) get and set on a surface's data model.

use serde_json::{Map, Value};

use super::A2uiError;

fn tokens(pointer: &str) -> Result<Vec<String>, A2uiError> {
    if pointer.is_empty() || pointer == "/" {
        return Ok(Vec::new());
    }
    let rest = pointer.strip_prefix('/').ok_or_else(|| {
        A2uiError::new(format!("JSON Pointer \"{pointer}\" does not start with /"))
    })?;
    Ok(rest.split('/').map(|t| t.replace("~1", "/").replace("~0", "~")).collect())
}

/// Join a binding path to the item a template is drawing: a path that starts with `/` is
/// absolute, any other is relative to `base`.
pub fn join(base: Option<&str>, path: &str) -> String {
    if path.starts_with('/') {
        return path.to_string();
    }
    match base {
        Some(base) if !path.is_empty() => format!("{}/{}", base.trim_end_matches('/'), path),
        Some(base) => base.to_string(),
        None => format!("/{path}"),
    }
}

/// The value at `pointer`, or `None` when nothing is there. `/` and the empty pointer name the
/// whole model.
pub fn get<'a>(root: &'a Value, pointer: &str) -> Option<&'a Value> {
    let mut current = root;
    for token in tokens(pointer).ok()? {
        current = match current {
            Value::Object(map) => map.get(&token)?,
            Value::Array(list) => list.get(token.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

/// Set the value at `pointer`, creating objects on the way. A `null` value removes the key or
/// the list item instead. `-` as the last token of a list appends.
pub fn set(root: &mut Value, pointer: &str, value: Value) -> Result<(), A2uiError> {
    let tokens = tokens(pointer)?;
    let Some((last, parents)) = tokens.split_last() else {
        *root = if value.is_null() { Value::Object(Map::new()) } else { value };
        return Ok(());
    };
    let mut current = root;
    for token in parents {
        if current.is_null() {
            *current = Value::Object(Map::new());
        }
        current = match current {
            Value::Object(map) => map.entry(token.clone()).or_insert(Value::Null),
            Value::Array(list) => {
                let index = index_in(list.len(), token, pointer)?;
                list.get_mut(index).ok_or_else(|| out_of_range(pointer))?
            }
            _ => return Err(A2uiError::new(format!("\"{pointer}\" passes through a plain value"))),
        };
    }
    if current.is_null() {
        if value.is_null() {
            return Ok(());
        }
        *current = Value::Object(Map::new());
    }
    match current {
        Value::Object(map) => {
            if value.is_null() {
                map.remove(last);
            } else {
                map.insert(last.clone(), value);
            }
        }
        Value::Array(list) => {
            if last == "-" {
                if !value.is_null() {
                    list.push(value);
                }
            } else {
                let index = index_in(list.len(), last, pointer)?;
                if value.is_null() {
                    if index < list.len() {
                        list.remove(index);
                    }
                } else if index == list.len() {
                    list.push(value);
                } else {
                    list[index] = value;
                }
            }
        }
        _ => return Err(A2uiError::new(format!("\"{pointer}\" passes through a plain value"))),
    }
    Ok(())
}

fn index_in(len: usize, token: &str, pointer: &str) -> Result<usize, A2uiError> {
    let index = token
        .parse::<usize>()
        .map_err(|_| A2uiError::new(format!("\"{token}\" in \"{pointer}\" is not a list index")))?;
    if index > len {
        return Err(out_of_range(pointer));
    }
    Ok(index)
}

fn out_of_range(pointer: &str) -> A2uiError {
    A2uiError::new(format!("\"{pointer}\" is past the end of a list"))
}
