//! The coverage report the install sheet shows before a native build (FR-L41.1 (5)).

use std::collections::BTreeMap;

use serde::Serialize;

/// How many instances of each item the report names; the count covers them all.
pub const FIRST: usize = 10;

/// What was lost, by kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// An element with no native form (`canvas`, `video`, `iframe`, ...), or an unknown
    /// element whose children were kept without it.
    DroppedElement,
    /// An attribute the app cannot carry, such as a class on `<body>`.
    DroppedAttribute,
    /// A CSS property or rule dioxus-compose parses but does not draw.
    UnsupportedCss,
    /// An image in a format the renderer does not take (only PNG, JPEG and SVG).
    UnsupportedImage,
    /// Script behaviour: a `<script>`, an `on*` handler, a `javascript:` link.
    ScriptLost,
    /// A URL that is not a file in the snapshot, external or missing.
    MissingUrl,
}

/// One kind of loss: how often, and the first [`FIRST`] instances in document order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Item {
    pub kind: Kind,
    pub count: usize,
    pub first: Vec<String>,
}

/// The verdict the install sheet leads with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Nothing lost.
    Full,
    /// Scripts lost, layout kept.
    Static,
    /// Elements, properties, images or URLs dropped.
    Partial,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    pub verdict: Verdict,
    /// One entry per kind that occurred, in [`Kind`] order.
    pub items: Vec<Item>,
}

impl Report {
    pub fn item(&self, kind: Kind) -> Option<&Item> {
        self.items.iter().find(|i| i.kind == kind)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a report serializes")
    }
}

/// Collects losses while a page is translated.
#[derive(Default)]
pub(crate) struct Collector {
    items: BTreeMap<Kind, Item>,
}

impl Collector {
    pub(crate) fn add(&mut self, kind: Kind, what: impl Into<String>) {
        let item = self.items.entry(kind).or_insert_with(|| Item { kind, count: 0, first: Vec::new() });
        item.count += 1;
        if item.first.len() < FIRST {
            item.first.push(what.into());
        }
    }

    pub(crate) fn finish(self) -> Report {
        let items: Vec<Item> = self.items.into_values().collect();
        let verdict = if items.is_empty() {
            Verdict::Full
        } else if items.iter().all(|i| i.kind == Kind::ScriptLost) {
            Verdict::Static
        } else {
            Verdict::Partial
        };
        Report { verdict, items }
    }
}
