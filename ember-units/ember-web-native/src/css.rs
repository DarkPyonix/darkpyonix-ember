//! A small CSS scanner. The stylesheets are carried as written and parsed by stylo in the app;
//! the translator only needs to find what it changes or reports: comments, `@import` rules,
//! `url()` references, declarations and `@font-face` rules.

/// Properties stylo parses and dioxus-compose does not draw (FR-L41.1 (3)).
const UNDRAWN: &[&str] = &[
    "filter",
    "backdrop-filter",
    "-webkit-backdrop-filter",
    "mix-blend-mode",
    "background-blend-mode",
    "clip-path",
    "-webkit-clip-path",
];

/// Whether a declaration draws something dioxus-compose leaves out. A value that turns the
/// effect off loses nothing.
pub(crate) fn undrawn(name: &str, value: &str) -> bool {
    let masked = name.starts_with("mask") || name.starts_with("-webkit-mask");
    if !masked && !UNDRAWN.contains(&name) {
        return false;
    }
    let value = value.trim_end_matches("!important").trim().to_ascii_lowercase();
    !matches!(value.as_str(), "none" | "normal" | "initial" | "unset" | "inherit" | "revert" | "")
}

/// The index just past the string literal that starts at `i`.
fn skip_string(b: &[u8], i: usize) -> usize {
    let quote = b[i];
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'\n' => return j,
            c if c == quote => return j + 1,
            _ => j += 1,
        }
    }
    b.len()
}

fn ident_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-' || c == b'_'
}

pub(crate) fn strip_comments(css: &str) -> String {
    let b = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let (mut i, mut start) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => i = skip_string(b, i),
            b'/' if b.get(i + 1) == Some(&b'*') => {
                out.push_str(&css[start..i]);
                let end = css[i + 2..].find("*/").map_or(b.len(), |p| i + 2 + p + 2);
                i = end;
                start = end;
            }
            _ => i += 1,
        }
    }
    out.push_str(&css[start..]);
    out
}

/// Every `name: value` declaration, in order, with the name in lowercase. A `name:` that is
/// followed by a `{` before any `;` or `}` is a selector (`a:hover {`), not a declaration.
pub(crate) fn declarations(css: &str) -> Vec<(String, String)> {
    let b = css.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut at_start = true;
    while i < b.len() {
        let c = b[i];
        if c == b'"' || c == b'\'' {
            i = skip_string(b, i);
            at_start = false;
            continue;
        }
        if matches!(c, b'{' | b';' | b'}') {
            at_start = true;
            i += 1;
            continue;
        }
        if at_start && c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if at_start && (c.is_ascii_alphabetic() || c == b'-' || c == b'_') {
            let s = i;
            while i < b.len() && ident_byte(b[i]) {
                i += 1;
            }
            let name = &css[s..i];
            let mut j = i;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if b.get(j) == Some(&b':') {
                let (end, opens_block) = value_end(b, j + 1);
                if !opens_block {
                    out.push((name.to_ascii_lowercase(), css[j + 1..end].trim().to_string()));
                    i = end;
                }
            }
            at_start = false;
            continue;
        }
        at_start = false;
        i += 1;
    }
    out
}

/// Where a value starting at `i` ends (the `;` or `}` after it, or the end), and whether a `{`
/// came first, which makes it a selector.
fn value_end(b: &[u8], mut i: usize) -> (usize, bool) {
    let mut depth = 0usize;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => {
                i = skip_string(b, i);
                continue;
            }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b';' | b'}' if depth == 0 => return (i, false),
            b'{' if depth == 0 => return (i, true),
            _ => {}
        }
        i += 1;
    }
    (b.len(), false)
}

/// Replaces each `url(...)` whose target `f` maps to a new URL with `url("<new>")`, and
/// leaves the others as written. `f` sees the target unquoted.
pub(crate) fn rewrite_urls(css: &str, mut f: impl FnMut(&str) -> Option<String>) -> String {
    let b = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let (mut i, mut start) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => i = skip_string(b, i),
            b'u' | b'U'
                if b.len() >= i + 4
                    && b[i..i + 4].eq_ignore_ascii_case(b"url(")
                    && (i == 0 || !ident_byte(b[i - 1])) =>
            {
                let Some((target, end)) = url_target(css, i + 4) else {
                    i += 1;
                    continue;
                };
                if let Some(new) = f(target) {
                    out.push_str(&css[start..i]);
                    out.push_str("url(\"");
                    out.push_str(&new.replace('\\', "\\\\").replace('"', "\\\""));
                    out.push_str("\")");
                    start = end;
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    out.push_str(&css[start..]);
    out
}

/// The target of a `url(` whose argument starts at `i`, unquoted, and the index past its `)`.
fn url_target(css: &str, mut i: usize) -> Option<(&str, usize)> {
    let b = css.as_bytes();
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
        let e = skip_string(b, i);
        if e < i + 2 || b[e - 1] != b[i] {
            return None;
        }
        let target = &css[i + 1..e - 1];
        let mut k = e;
        while k < b.len() && b[k].is_ascii_whitespace() {
            k += 1;
        }
        (b.get(k) == Some(&b')')).then_some((target, k + 1))
    } else {
        let close = css[i..].find(')')? + i;
        Some((css[i..close].trim(), close + 1))
    }
}

/// One `@import` rule: its span, its target and its media list.
pub(crate) struct Import {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) target: String,
    pub(crate) media: String,
}

/// The `@import` rules of a sheet whose comments are stripped, in order.
pub(crate) fn imports(css: &str) -> Vec<Import> {
    let b = css.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => i = skip_string(b, i),
            b'@' if b.len() >= i + 7 && b[i + 1..i + 7].eq_ignore_ascii_case(b"import") && !b.get(i + 7).is_some_and(|c| ident_byte(*c)) => {
                let (end, _) = value_end(b, i + 7);
                let rule = css[i + 7..end].trim();
                let rest_end = if b.get(end) == Some(&b';') { end + 1 } else { end };
                let parsed = if rule.starts_with(['"', '\'']) {
                    let rb = rule.as_bytes();
                    let e = skip_string(rb, 0);
                    (e >= 2 && rb[e - 1] == rb[0]).then(|| (rule[1..e - 1].to_string(), rule[e..].trim().to_string()))
                } else if rule.len() >= 4 && rule.as_bytes()[..4].eq_ignore_ascii_case(b"url(") {
                    url_target(rule, 4).map(|(t, e)| (t.to_string(), rule[e..].trim().to_string()))
                } else {
                    None
                };
                if let Some((target, media)) = parsed {
                    out.push(Import { start: i, end: rest_end, target, media });
                }
                i = rest_end.max(i + 1);
            }
            _ => i += 1,
        }
    }
    out
}

/// The `font-family` of each `@font-face` rule of a sheet whose comments are stripped.
pub(crate) fn font_faces(css: &str) -> Vec<String> {
    let lower = css.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = lower[from..].find("@font-face") {
        let start = from + at;
        let Some(open) = css[start..].find('{').map(|p| start + p) else { break };
        let close = css[open..].find('}').map_or(css.len(), |p| open + p);
        let family = declarations(&css[open + 1..close])
            .into_iter()
            .find(|(n, _)| n == "font-family")
            .map(|(_, v)| v.trim_matches(['"', '\'']).to_string())
            .unwrap_or_default();
        out.push(family);
        from = close.max(start + 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l41_1_css_scanner() {
        let css = strip_comments("a:hover { color: red; /* x: y */ filter: url('#f') }\n.s{--k:\"a;b\"}");
        assert!(!css.contains("x: y"));
        let decls = declarations(&css);
        assert_eq!(decls, [
            ("color".to_string(), "red".to_string()),
            ("filter".to_string(), "url('#f')".to_string()),
            ("--k".to_string(), "\"a;b\"".to_string()),
        ]);
        let out = rewrite_urls(".a{background:url( 'x.png' )} .b{background:URL(y.png)} .c{content:\"url(z)\"}", |t| Some(format!("n/{t}")));
        assert_eq!(out, ".a{background:url(\"n/x.png\")} .b{background:url(\"n/y.png\")} .c{content:\"url(z)\"}");
        let src = "@import url(\"a.css\") screen;@import 'b.css';\n.x{}";
        let found = imports(src);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].target.as_str(), found[0].media.as_str()), ("a.css", "screen"));
        assert_eq!((found[1].target.as_str(), found[1].media.as_str()), ("b.css", ""));
        assert_eq!(&src[found[1].end..], "\n.x{}");
        assert_eq!(font_faces("@font-face{font-family:'Brand';src:url(a.woff2)}"), ["Brand"]);
        assert!(undrawn("filter", "blur(2px)") && !undrawn("filter", "none") && !undrawn("color", "red"));
        assert!(undrawn("-webkit-mask-image", "url(a.svg)") && !undrawn("mix-blend-mode", "normal !important"));
    }
}
