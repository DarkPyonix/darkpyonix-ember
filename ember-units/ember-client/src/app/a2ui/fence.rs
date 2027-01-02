//! Finding `a2ui` blocks in message text, and rebuilding a conversation's surfaces.
//!
//! The fence rules are the conversation Markdown's (`parse_markdown_blocks` in the UI): a fence
//! opens with three or more backticks or tildes, an info string of backticks cannot follow
//! backticks, a fence closes on a line of only the same character at least as long, and a fence
//! left open runs to the end of the text. Keeping them the same means a block the conversation
//! draws as a surface is exactly a block this module applies. This module copies the rules
//! rather than calling the UI, so it stays free of UI code.

use serde_json::Value;

use super::A2uiError;
use super::store::SurfaceStore;

/// Whether a fenced block's language names an A2UI block.
pub fn is_a2ui_lang(lang: &str) -> bool {
    lang.split_whitespace().next() == Some("a2ui")
}

/// The language of the block that carries a pressed button's action to the agent.
pub const ACTION_LANG: &str = "a2ui-action";

/// Whether a fenced block's language names a pressed button's action.
pub fn is_a2ui_action_lang(lang: &str) -> bool {
    lang.split_whitespace().next() == Some(ACTION_LANG)
}

fn parse_fence_open(line: &str) -> Option<(u8, usize, Option<&str>)> {
    let trimmed = line.trim_start();
    let first = *trimmed.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let len = trimmed.bytes().take_while(|&b| b == first).count();
    if len < 3 {
        return None;
    }
    let info = trimmed[len..].trim();
    if first == b'`' && info.contains('`') {
        return None;
    }
    Some((first, len, if info.is_empty() { None } else { Some(info) }))
}

fn is_closing_fence(line: &str, ch: u8, min_len: usize) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= min_len && trimmed.bytes().all(|b| b == ch)
}

/// A piece of a message: a line outside every fence, or a whole fenced block.
enum Piece<'a> {
    Line(&'a str),
    Block { open: &'a str, lang: Option<&'a str>, body: Vec<&'a str>, close: Option<&'a str> },
}

/// A fence that is still open: fence char, fence length, opening line, language, body lines.
type OpenFence<'a> = (u8, usize, &'a str, Option<&'a str>, Vec<&'a str>);

fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut fence: Option<OpenFence<'_>> = None;
    for line in text.lines() {
        if let Some((ch, len, .., ref mut body)) = fence
            && !is_closing_fence(line, ch, len)
        {
            body.push(line);
            continue;
        }
        if let Some((_, _, open, lang, body)) = fence.take() {
            out.push(Piece::Block { open, lang, body, close: Some(line) });
            continue;
        }
        match parse_fence_open(line) {
            Some((ch, len, lang)) => fence = Some((ch, len, line, lang, Vec::new())),
            None => out.push(Piece::Line(line)),
        }
    }
    if let Some((_, _, open, lang, body)) = fence {
        out.push(Piece::Block { open, lang, body, close: None });
    }
    out
}

/// The bodies of the `a2ui` fenced blocks in `text`, in order.
pub fn a2ui_blocks(text: &str) -> Vec<String> {
    pieces(text)
        .into_iter()
        .filter_map(|p| match p {
            Piece::Block { lang: Some(lang), body, .. } if is_a2ui_lang(lang) => Some(body.join("\n")),
            _ => None,
        })
        .collect()
}

/// A button the person pressed, read back from the message that carried it to the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentAction {
    pub name: String,
    pub surface_id: String,
    pub component_id: String,
    /// The sentence the agent wrote for this press.
    pub user_message: Option<String>,
}

impl SentAction {
    /// The line the conversation shows for the press (FR-L43 A8): the agent's sentence, else the
    /// button's own text (`label`), else the action's name.
    pub fn line(&self, label: Option<&str>) -> String {
        match &self.user_message {
            Some(said) => said.clone(),
            None => format!("버튼을 누름: {}", label.unwrap_or(&self.name)),
        }
    }
}

/// The action in an `a2ui-action` block's body: its first line (a data model may follow).
pub fn parse_action(body: &str) -> Option<SentAction> {
    let message: Value = serde_json::from_str(body.lines().next()?).ok()?;
    let action = message.get("action")?;
    let text = |key: &str| action.get(key).and_then(Value::as_str).map(str::to_string);
    Some(SentAction {
        name: text("name")?,
        surface_id: text("surfaceId")?,
        component_id: text("sourceComponentId")?,
        user_message: text("userMessage").filter(|t| !t.trim().is_empty()),
    })
}

/// `text` for a place that shows a message as plain text (FR-L43 A8): each block of UI is a
/// short line instead of its JSON. Everything else, other code included, stays as it is.
pub fn plain_text(text: &str, from_person: bool) -> String {
    let mut out: Vec<String> = Vec::new();
    for piece in pieces(text) {
        match piece {
            Piece::Line(line) => out.push(line.into()),
            Piece::Block { lang: Some(lang), .. } if is_a2ui_lang(lang) => {
                out.push(if from_person { "UI를 편집함" } else { "UI" }.into());
            }
            Piece::Block { open, lang, body, close } => {
                let action = lang
                    .filter(|l| from_person && is_a2ui_action_lang(l))
                    .and_then(|_| parse_action(&body.join("\n")));
                match action {
                    Some(action) => out.push(action.line(None)),
                    None => out.extend(std::iter::once(open).chain(body).chain(close).map(String::from)),
                }
            }
        }
    }
    out.join("\n")
}

/// A block that failed while a conversation was replayed: which message, which `a2ui` block
/// within it (both 0-based), and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockError {
    pub message_index: usize,
    pub block_index: usize,
    pub error: A2uiError,
}

/// Rebuild every surface of a conversation from its message texts in order, as on reopen. A
/// failing block is reported and the replay goes on with the next one.
pub fn rebuild_surfaces<'a>(
    messages: impl IntoIterator<Item = &'a str>,
) -> (SurfaceStore, Vec<BlockError>) {
    let mut store = SurfaceStore::new();
    let mut errors = Vec::new();
    for (message_index, text) in messages.into_iter().enumerate() {
        for (block_index, body) in a2ui_blocks(text).iter().enumerate() {
            if let Err(error) = store.apply_block(body) {
                errors.push(BlockError { message_index, block_index, error });
            }
        }
    }
    (store, errors)
}
