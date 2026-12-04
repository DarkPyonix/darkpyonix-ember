//! Finding `a2ui` blocks in message text, and rebuilding a conversation's surfaces.
//!
//! The fence rules are the conversation Markdown's (`parse_markdown_blocks` in the UI): a fence
//! opens with three or more backticks or tildes, an info string of backticks cannot follow
//! backticks, a fence closes on a line of only the same character at least as long, and a fence
//! left open runs to the end of the text. Keeping them the same means a block the conversation
//! draws as a surface is exactly a block this module applies. This module copies the rules
//! rather than calling the UI, so it stays free of UI code.

use super::A2uiError;
use super::store::SurfaceStore;

/// Whether a fenced block's language names an A2UI block.
pub fn is_a2ui_lang(lang: &str) -> bool {
    lang.split_whitespace().next() == Some("a2ui")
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

/// The bodies of the `a2ui` fenced blocks in `text`, in order.
pub fn a2ui_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    // (fence char, fence length, is a2ui, body lines)
    let mut fence: Option<(u8, usize, bool, Vec<&str>)> = None;
    for line in text.lines() {
        if let Some((ch, len, _, ref mut lines)) = fence
            && !is_closing_fence(line, ch, len)
        {
            lines.push(line);
            continue;
        }
        if let Some((_, _, is_a2ui, lines)) = fence.take() {
            if is_a2ui {
                blocks.push(lines.join("\n"));
            }
            continue;
        }
        if let Some((ch, len, lang)) = parse_fence_open(line) {
            fence = Some((ch, len, lang.is_some_and(is_a2ui_lang), Vec::new()));
        }
    }
    if let Some((_, _, true, lines)) = fence {
        blocks.push(lines.join("\n"));
    }
    blocks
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
