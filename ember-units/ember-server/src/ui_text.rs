//! Messages that carry UI as data, as plain text for search results (SPEC `FR-L43` (A8)).
//!
//! The app has the same rule in its `a2ui::plain_text`. A unit does not use another unit's code
//! (INTENT D58), so both are held to `vectors/a2ui/plain_text.json`.

use serde_json::Value;

use crate::store::{SNIPPET_CLOSE, SNIPPET_OPEN};

/// Words of a snippet, as many as the index's own snippets have.
const WORDS: usize = 16;

/// The character, length and language of a line that opens a fenced block.
fn opens(line: &str) -> Option<(char, usize, &str)> {
    let line = line.trim_start();
    let mark = line.chars().next().filter(|c| matches!(*c, '`' | '~'))?;
    let info = line.trim_start_matches(mark);
    let len = line.len() - info.len();
    (len >= 3 && !(mark == '`' && info.contains('`'))).then(|| (mark, len, info.split_whitespace().next().unwrap_or("")))
}

fn closes(line: &str, mark: char, len: usize) -> bool {
    let line = line.trim();
    line.len() >= len && line.chars().all(|c| c == mark)
}

/// The line for a pressed button: the agent's own sentence for it, else the action's name.
fn press(body: &[&str]) -> Option<String> {
    let message: Value = serde_json::from_str(body.first()?).ok()?;
    let action = &message["action"];
    let name = action["name"].as_str()?;
    action["surfaceId"].as_str()?;
    action["sourceComponentId"].as_str()?;
    Some(match action["userMessage"].as_str().filter(|t| !t.trim().is_empty()) {
        Some(said) => said.to_owned(),
        None => format!("버튼을 누름: {name}"),
    })
}

/// `text` with each block of UI as a short line. Everything else stays as it is.
pub fn plain_text(text: &str, from_person: bool) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let Some((mark, len, lang)) = opens(lines[at]) else {
            out.push(lines[at].to_owned());
            at += 1;
            continue;
        };
        let body = at + 1;
        let end = (body..lines.len()).find(|&i| closes(lines[i], mark, len)).unwrap_or(lines.len());
        let next = (end + 1).min(lines.len());
        let line = match lang {
            "a2ui" => Some(if from_person { "UI를 편집함" } else { "UI" }.to_owned()),
            "a2ui-action" if from_person => press(&lines[body..end]),
            _ => None,
        };
        match line {
            Some(line) => out.push(line),
            None => out.extend(lines[at..next].iter().map(|l| (*l).to_owned())),
        }
        at = next;
    }
    out.join("\n")
}

/// The part of `plain` around the first word that `query` matches, matched words between the
/// snippet markers, as the index writes them. Its start when only the UI's data matched.
pub fn snippet(plain: &str, query: &str) -> String {
    let fold = |w: &str| w.trim_start_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    let terms: Vec<String> = query.split_whitespace().map(fold).filter(|t| !t.is_empty()).collect();
    let words: Vec<&str> = plain.split_whitespace().collect();
    let hit = |w: &str| terms.iter().any(|t| fold(w).starts_with(t.as_str()));
    let first = words.iter().position(|w| hit(w)).unwrap_or(0);
    let start = first.saturating_sub(WORDS / 2).min(words.len().saturating_sub(WORDS));
    let end = (start + WORDS).min(words.len());
    let shown: Vec<String> = words[start..end]
        .iter()
        .map(|w| if hit(w) { format!("{SNIPPET_OPEN}{w}{SNIPPET_CLOSE}") } else { (*w).to_owned() })
        .collect();
    let cut = |is: bool| if is { "\u{2026}" } else { "" };
    format!("{}{}{}", cut(start > 0), shown.join(" "), cut(end < words.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l43_a8_plain_text_follows_the_shared_vectors() {
        let vectors: Vec<Value> = serde_json::from_str(include_str!("../vectors/a2ui/plain_text.json")).unwrap();
        assert!(!vectors.is_empty());
        for v in &vectors {
            let plain = plain_text(v["text"].as_str().unwrap(), v["from_person"].as_bool().unwrap());
            assert_eq!(plain, v["plain"].as_str().unwrap(), "{}", v["name"]);
        }
    }

    #[test]
    fn fr_l43_a8_a_snippet_is_cut_around_the_match() {
        let long = format!("{} 예약이 끝 {}", "a ".repeat(20), "b ".repeat(20));
        let cut = snippet(&long, "예약");
        assert!(cut.starts_with('\u{2026}') && cut.ends_with('\u{2026}'), "{cut}");
        assert!(cut.contains("\u{ab}예약이\u{bb} 끝"), "{cut}");
        assert_eq!(cut.split_whitespace().count(), WORDS);
        assert_eq!(snippet("보세요\nUI", "surfaceId"), "보세요 UI");
        assert_eq!(snippet("", "x"), "");
    }
}
