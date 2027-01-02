//! The page: its DOM as the app will carry it, its stylesheets in cascade order, its images,
//! and what was lost (FR-L41.1 (3), (4)).

use scraper::{ElementRef, Html, Node};

use crate::Error;
use crate::assets::{Assets, decode_data_url};
use crate::css;
use crate::report::{Collector, Kind, Report};
use crate::snapshot::{Snapshot, dir_of, resolve};

/// Elements dioxus-compose draws as HTML (its FR-34, forms through its FR-5), kept as written.
const KEPT: &[&str] = &[
    "a", "abbr", "address", "article", "aside", "b", "bdi", "bdo", "blockquote", "br", "button", "caption",
    "cite", "code", "col", "colgroup", "data", "dd", "del", "details", "dfn", "dialog", "div", "dl", "dt", "em",
    "fieldset", "figcaption", "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hgroup",
    "hr", "i", "img", "input", "ins", "kbd", "label", "legend", "li", "main", "mark", "menu", "meter", "nav",
    "ol", "optgroup", "option", "output", "p", "picture", "pre", "progress", "q", "rp", "rt", "ruby", "s",
    "samp", "section", "select", "small", "span", "strong", "sub", "summary", "sup", "table", "tbody", "td",
    "textarea", "tfoot", "th", "thead", "time", "tr", "u", "ul", "var", "wbr",
];

/// Elements with no children.
const VOID: &[&str] = &["br", "col", "hr", "img", "input", "wbr"];

/// Elements with no native form: drawn by script, played media or another document.
const NO_NATIVE: &[&str] = &["canvas", "video", "audio", "iframe", "object", "embed", "frame", "frameset", "applet", "portal", "math"];

/// Elements that draw nothing in a browser either, or only feed an element kept without them.
const SILENT: &[&str] = &["noscript", "template", "meta", "base", "title", "head", "source", "track", "param"];

/// Attributes for loading and fetching, which mean nothing to bundled files.
const LOADING: &[&str] = &["srcset", "sizes", "integrity", "crossorigin", "nonce", "loading", "decoding", "fetchpriority", "referrerpolicy"];

/// Attributes whose presence is their value. An empty value is written as the name, so the
/// attribute stays present in the app.
const BOOLEAN: &[&str] = &["checked", "disabled", "selected", "open", "readonly", "required", "multiple", "hidden", "autofocus", "novalidate", "reversed"];

/// The `<input>` types whose value is written by the page's author and not typed.
const AUTHORED: &[&str] = &["button", "submit", "reset", "checkbox", "radio"];

/// Elements inside a line of text; every other one starts a line of its own in [`words`].
const INLINE: &[&str] = &[
    "a", "abbr", "b", "bdi", "bdo", "cite", "code", "data", "del", "dfn", "em", "i", "img", "ins", "kbd", "label",
    "mark", "q", "s", "samp", "small", "span", "strong", "sub", "sup", "td", "th", "time", "u", "var", "wbr",
];

/// A node of the body as the app carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Out {
    Element { tag: String, attrs: Vec<(String, String)>, children: Vec<Out> },
    Text(String),
}

pub(crate) struct Page {
    pub(crate) title: String,
    /// Author stylesheets in cascade order, imports carried in place.
    pub(crate) sheets: Vec<String>,
    pub(crate) body: Vec<Out>,
    pub(crate) assets: Assets,
    pub(crate) report: Report,
}

/// `captured`: `html` is a page as it stood in a window, so what was typed into it is left out.
pub(crate) fn translate(snapshot: &Snapshot, entry: &str, html: &str, captured: bool) -> Result<Page, Error> {
    let doc = Html::parse_document(html);
    let mut walk = Walk {
        snapshot,
        base: dir_of(entry).to_string(),
        captured,
        report: Collector::default(),
        assets: Assets::default(),
        sheets: Vec::new(),
        title: None,
    };
    let root = doc.root_element();
    walk.root_attrs(root);
    let mut body = Vec::new();
    for child in root.children() {
        let Some(el) = ElementRef::wrap(child) else { continue };
        match el.value().name() {
            "head" => walk.head(el)?,
            "body" => {
                walk.root_attrs(el);
                body.extend(walk.children(el)?);
            }
            _ => body.extend(walk.element(el)?),
        }
    }
    if !has_content(&body) {
        return Err(Error::EmptyBody);
    }
    Ok(Page {
        title: walk.title.unwrap_or_else(|| "Ember app".to_string()),
        sheets: walk.sheets,
        body,
        assets: walk.assets,
        report: walk.report.finish(),
    })
}

/// The words of the body: a line for each block, cells and inline elements in one line.
pub(crate) fn words(body: &[Out]) -> String {
    fn add(nodes: &[Out], lines: &mut Vec<String>) {
        for node in nodes {
            match node {
                Out::Text(t) => lines.last_mut().expect("there is a line").push_str(t),
                Out::Element { tag, children, .. } => {
                    let block = !INLINE.contains(&tag.as_str());
                    if block {
                        lines.push(String::new());
                    }
                    add(children, lines);
                    if block {
                        lines.push(String::new());
                    } else if matches!(tag.as_str(), "td" | "th") {
                        lines.last_mut().expect("there is a line").push(' ');
                    }
                }
            }
        }
    }
    let mut lines = vec![String::new()];
    add(body, &mut lines);
    let lines = lines.iter().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "));
    lines.filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

fn has_content(nodes: &[Out]) -> bool {
    nodes.iter().any(|n| match n {
        Out::Element { .. } => true,
        Out::Text(t) => !t.trim().is_empty(),
    })
}

struct Walk<'s> {
    snapshot: &'s Snapshot,
    /// The entry page's folder, which the page's references resolve against.
    base: String,
    captured: bool,
    report: Collector,
    assets: Assets,
    sheets: Vec<String>,
    title: Option<String>,
}

impl Walk<'_> {
    /// `<html>` and `<body>` are the app's own, so their attributes cannot be carried.
    fn root_attrs(&mut self, el: ElementRef) {
        let tag = el.value().name();
        let mut attrs: Vec<(&str, &str)> = el.value().attrs().collect();
        attrs.sort();
        for (name, value) in attrs {
            if is_handler(name) {
                self.report.add(Kind::ScriptLost, format!("{name} on <{tag}>"));
            } else if !matches!(name, "lang" | "xmlns") {
                self.report.add(Kind::DroppedAttribute, format!("<{tag} {name}=\"{value}\">"));
            }
        }
    }

    fn head(&mut self, head: ElementRef) -> Result<(), Error> {
        for child in head.children() {
            let Some(el) = ElementRef::wrap(child) else { continue };
            match el.value().name() {
                "title" => {
                    let text: String = el.text().collect();
                    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !text.is_empty() {
                        self.title = Some(text);
                    }
                }
                "style" => self.style(el)?,
                "link" => self.link(el)?,
                "script" => self.script(el),
                _ => {}
            }
        }
        Ok(())
    }

    fn children(&mut self, el: ElementRef) -> Result<Vec<Out>, Error> {
        let mut out = Vec::new();
        for child in el.children() {
            match child.value() {
                Node::Text(text) => out.push(Out::Text((**text).to_string())),
                Node::Element(_) => {
                    if let Some(child) = ElementRef::wrap(child) {
                        out.extend(self.element(child)?);
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// One element as zero or more nodes of the app: none when it is left out, its children
    /// when only the element itself is.
    fn element(&mut self, el: ElementRef) -> Result<Vec<Out>, Error> {
        let tag = el.value().name();
        match tag {
            "script" => {
                self.script(el);
                Ok(Vec::new())
            }
            "style" => {
                self.style(el)?;
                Ok(Vec::new())
            }
            "link" => {
                self.link(el)?;
                Ok(Vec::new())
            }
            "svg" => Ok(self.inline_svg(el)),
            // A shadow root (written in the page, or named by the capture) is not drawn.
            "template" if el.value().attr("shadowrootmode").is_some() => {
                let host = el.parent().and_then(ElementRef::wrap).map_or("?", |h| h.value().name());
                self.report.add(Kind::DroppedElement, format!("shadow root of <{host}>"));
                Ok(Vec::new())
            }
            t if SILENT.contains(&t) => Ok(Vec::new()),
            t if NO_NATIVE.contains(&t) => {
                self.report.add(Kind::DroppedElement, describe(el));
                Ok(Vec::new())
            }
            t if KEPT.contains(&t) => {
                let attrs = self.attrs(el);
                let typed = self.captured && (t == "textarea" || is_editable(el));
                let children = if typed || VOID.contains(&t) { Vec::new() } else { self.children(el)? };
                Ok(vec![Out::Element { tag: t.to_string(), attrs, children }])
            }
            _ => {
                self.report.add(Kind::DroppedElement, format!("{} (its content kept)", describe(el)));
                self.children(el)
            }
        }
    }

    fn script(&mut self, el: ElementRef) {
        let what = match el.value().attr("src") {
            Some(src) => format!("<script src=\"{src}\">"),
            None => "<script> (inline)".to_string(),
        };
        self.report.add(Kind::ScriptLost, what);
    }

    fn attrs(&mut self, el: ElementRef) -> Vec<(String, String)> {
        let tag = el.value().name();
        let mut attrs: Vec<(&str, &str)> = el.value().attrs().collect();
        attrs.sort();
        let mut out = Vec::new();
        for (name, value) in attrs {
            if is_handler(name) {
                self.report.add(Kind::ScriptLost, format!("{name} on <{tag}>"));
                continue;
            }
            if LOADING.contains(&name) || (self.captured && name == "value" && is_typed(el)) {
                continue;
            }
            let value = match name {
                "href" if value.trim_start().to_ascii_lowercase().starts_with("javascript:") => {
                    self.report.add(Kind::ScriptLost, format!("javascript: link on <{tag}>"));
                    continue;
                }
                "style" => self.inline_style(value, tag),
                "src" if tag == "img" => {
                    let base = self.base.clone();
                    self.image_ref(&base, value).unwrap_or_else(|| value.to_string())
                }
                n if value.is_empty() && BOOLEAN.contains(&n) => n.to_string(),
                _ => value.to_string(),
            };
            out.push((name.to_string(), value));
        }
        out
    }

    /// An inline `<svg>` becomes an SVG asset drawn by an `<img>` that keeps the element's
    /// id, class, style and size (FR-L41.1 (3)).
    fn inline_svg(&mut self, el: ElementRef) -> Vec<Out> {
        let mut markup = el.html();
        if !markup.contains("xmlns=") {
            markup = markup.replacen("<svg", "<svg xmlns=\"http://www.w3.org/2000/svg\"", 1);
        }
        for node in el.descendants() {
            if ElementRef::wrap(node).is_some_and(|d| d.value().name() == "script") {
                self.report.add(Kind::ScriptLost, "<script> in <svg>");
            }
        }
        let snapshot = self.snapshot;
        let Some(url) = self.assets.add_inline("svg", markup.as_bytes(), |p| snapshot.contains(p)) else {
            self.report.add(Kind::DroppedElement, describe(el));
            return Vec::new();
        };
        let mut attrs = vec![("src".to_string(), url)];
        for (name, value) in el.value().attrs() {
            match name {
                "id" | "class" | "width" | "height" => attrs.push((name.to_string(), value.to_string())),
                "style" => {
                    let style = self.inline_style(value, "svg");
                    attrs.push(("style".to_string(), style));
                }
                "aria-label" => attrs.push(("alt".to_string(), value.to_string())),
                _ => {}
            }
        }
        attrs.sort();
        vec![Out::Element { tag: "img".to_string(), attrs, children: Vec::new() }]
    }

    fn style(&mut self, el: ElementRef) -> Result<(), Error> {
        let text: String = el.text().collect();
        let base = self.base.clone();
        let sheet = self.sheet(&text, &base, &mut Vec::new())?;
        self.push_sheet(sheet, el.value().attr("media"));
        Ok(())
    }

    fn link(&mut self, el: ElementRef) -> Result<(), Error> {
        let rel = el.value().attr("rel").unwrap_or("").to_ascii_lowercase();
        let rels: Vec<&str> = rel.split_whitespace().collect();
        if !rels.contains(&"stylesheet") || rels.contains(&"alternate") {
            return Ok(());
        }
        let Some(href) = el.value().attr("href") else { return Ok(()) };
        let base = self.base.clone();
        let Some(path) = self.local(&base, href) else { return Ok(()) };
        let text = self.text_of(&path)?;
        let sheet = self.sheet(&text, dir_of(&path), &mut vec![path.clone()])?;
        self.push_sheet(sheet, el.value().attr("media"));
        Ok(())
    }

    fn push_sheet(&mut self, sheet: String, media: Option<&str>) {
        match media.map(str::trim) {
            Some(m) if !m.is_empty() && !m.eq_ignore_ascii_case("all") => self.sheets.push(format!("@media {m} {{\n{sheet}\n}}\n")),
            _ => self.sheets.push(sheet),
        }
    }

    /// A stylesheet with its local `@import` rules carried in place (under their media) and
    /// its own `url()` references made snapshot paths. `chain` holds the sheets being
    /// imported, so a cycle imports each sheet once.
    fn sheet(&mut self, css: &str, base: &str, chain: &mut Vec<String>) -> Result<String, Error> {
        let css = css::strip_comments(css);
        let mut out = String::new();
        let mut last = 0;
        for import in css::imports(&css) {
            out.push_str(&self.own_css(&css[last..import.start], base, None));
            last = import.end;
            let Some(path) = self.local(base, &import.target) else { continue };
            if chain.contains(&path) {
                continue;
            }
            let text = self.text_of(&path)?;
            chain.push(path.clone());
            let inner = self.sheet(&text, dir_of(&path), chain)?;
            chain.pop();
            if import.media.is_empty() {
                out.push_str(&inner);
            } else {
                out.push_str(&format!("@media {} {{\n{inner}\n}}\n", import.media));
            }
        }
        out.push_str(&self.own_css(&css[last..], base, None));
        Ok(out)
    }

    /// A `style` attribute's declarations, with `url()` made snapshot paths.
    fn inline_style(&mut self, value: &str, tag: &str) -> String {
        let value = css::strip_comments(value);
        let base = self.base.clone();
        self.own_css(&value, &base, Some(tag))
    }

    /// CSS written in one place: its `url()` references rewritten, its undrawn declarations
    /// and web fonts reported. `on` names the element of a `style` attribute.
    fn own_css(&mut self, text: &str, base: &str, on: Option<&str>) -> String {
        let rewritten = css::rewrite_urls(text, |target| self.url_in_css(base, target));
        for (name, value) in css::declarations(&rewritten) {
            if css::undrawn(&name, &value) {
                let what = match on {
                    Some(tag) => format!("{name}: {value} (style on <{tag}>)"),
                    None => format!("{name}: {value}"),
                };
                self.report.add(Kind::UnsupportedCss, what);
            }
        }
        for family in css::font_faces(&rewritten) {
            self.report.add(Kind::UnsupportedCss, format!("@font-face font-family: {family} (web fonts are not loaded)"));
        }
        rewritten
    }

    fn url_in_css(&mut self, base: &str, target: &str) -> Option<String> {
        let target = target.trim();
        if target.is_empty() || target.starts_with('#') {
            return None;
        }
        // A web font is reported with its @font-face rule.
        let path = target.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
        if [".woff", ".woff2", ".ttf", ".otf", ".eot"].iter().any(|e| path.ends_with(e)) {
            return None;
        }
        self.image_ref(base, target)
    }

    /// An image reference as the URL the app's resolver answers, or `None` (reported) when it
    /// cannot be bundled.
    fn image_ref(&mut self, base: &str, reference: &str) -> Option<String> {
        let r = reference.trim();
        if r.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
            let snapshot = self.snapshot;
            let url = decode_data_url(r).and_then(|bytes| self.assets.add_inline("data", &bytes, |p| snapshot.contains(p)));
            if url.is_none() {
                self.report.add(Kind::UnsupportedImage, shorten(r));
            }
            return url;
        }
        let path = self.local(base, r)?;
        let snapshot = self.snapshot;
        let bytes = snapshot.get(&path).expect("local() checked the file");
        if self.assets.add(&path, bytes) {
            Some(path)
        } else {
            self.report.add(Kind::UnsupportedImage, path);
            None
        }
    }

    /// The snapshot path a reference names, or `None` (reported) when it is external or not in
    /// the snapshot.
    fn local(&mut self, base: &str, reference: &str) -> Option<String> {
        let r = reference.trim();
        let path = if is_external(r) { None } else { resolve(base, r) };
        match path {
            Some(p) if self.snapshot.contains(&p) => Some(p),
            _ => {
                self.report.add(Kind::MissingUrl, shorten(r));
                None
            }
        }
    }

    fn text_of(&self, path: &str) -> Result<String, Error> {
        let bytes = self.snapshot.get(path).unwrap_or_default();
        String::from_utf8(bytes.to_vec()).map_err(|_| Error::NotUtf8(path.to_string()))
    }
}

/// An `<input>` a person types or picks a value in, or a hidden one.
fn is_typed(el: ElementRef) -> bool {
    let kind = el.value().attr("type").unwrap_or("text").to_ascii_lowercase();
    el.value().name() == "input" && !AUTHORED.contains(&kind.as_str())
}

fn is_editable(el: ElementRef) -> bool {
    el.value().attr("contenteditable").is_some_and(|v| !v.eq_ignore_ascii_case("false"))
}

/// `onclick`, `onload` and the rest: script.
fn is_handler(name: &str) -> bool {
    name.len() > 2 && name.starts_with("on") && name.bytes().skip(2).all(|c| c.is_ascii_lowercase())
}

/// A reference with a scheme (`https:`, `mailto:`) or a network path (`//host/x`).
fn is_external(r: &str) -> bool {
    if r.starts_with("//") {
        return true;
    }
    let Some(colon) = r.find(':') else { return false };
    let scheme = &r[..colon];
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `<tag id="..." class="...">`, how the report names an element.
fn describe(el: ElementRef) -> String {
    let v = el.value();
    let mut s = format!("<{}", v.name());
    for name in ["id", "class"] {
        if let Some(value) = v.attr(name) {
            s.push_str(&format!(" {name}=\"{value}\""));
        }
    }
    s.push('>');
    s
}

/// A long reference (a `data:` URL) cut for the report.
fn shorten(r: &str) -> String {
    const MAX: usize = 80;
    if r.chars().count() <= MAX {
        r.to_string()
    } else {
        format!("{}...", r.chars().take(MAX).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l41_1_references() {
        assert!(is_handler("onclick") && !is_handler("on") && !is_handler("one-x"));
        assert!(is_external("https://a/b") && is_external("//cdn/x") && is_external("mailto:a@b"));
        assert!(!is_external("img/a.png") && !is_external("/a:b.png") && !is_external("a/b:c"));
    }
}
