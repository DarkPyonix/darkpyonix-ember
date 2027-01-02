//! The native translator (SPEC FR-L41.1, #1243): a fixed program, not an agent, that turns a
//! web screen's snapshot into a dioxus-compose app.
//!
//! The input is the tar of `GET /api/web-snapshots/{screen}` (FR-S21 (4)) or the same folder
//! unpacked: the entry page, its stylesheets, images and scripts. The output is a Cargo project
//! ([`Translation::files`]) and a coverage report ([`Report`]) for the install sheet.
//!
//! dioxus-compose already lays out HTML with CSS (its FR-34: stylo and Taffy inside the Host),
//! so the page's CSS is not rewritten into Compose modifiers: the body becomes one `rsx!` tree
//! and the stylesheets are embedded as written, with `url()` and `src` made paths inside the
//! snapshot that the generated app's `ResourceResolver` answers from bundled bytes. No JavaScript
//! runs in the app; scripts, script-drawn and embedded content are left out and reported.
//!
//! The same snapshot gives the same project byte for byte: every map is ordered and every
//! generated name is counted in document order.
//!
//! Not here: capturing the settled DOM in the PWA window's webview (FR-L41 (2)) and building
//! the project for a device (FR-L41.1 (6)); both belong to their own processes.

mod assets;
mod css;
mod emit;
mod page;
mod report;
mod snapshot;

use std::collections::BTreeMap;
use std::path::Path;

pub use report::{Item, Kind, Report, Verdict};
pub use snapshot::Snapshot;

/// The dioxus-compose the generated project builds against: the one ember-client links
/// (`ember-units/ember-client/Cargo.toml`), so an installed app draws as Ember's own screens do.
/// A test keeps the two equal.
pub const DIOXUS_COMPOSE_GIT: &str = "https://github.com/DarkPyonix/dioxus-compose";
pub const DIOXUS_COMPOSE_REV: &str = "908972104116d922bbe00b15401eaf0b7da5e3c9";

/// The oldest Rust that builds the generated project: the `rust-version` of that dioxus-compose.
pub const RUST_VERSION: (u32, u32) = (1, 96);

/// Why a snapshot is not translated.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the snapshot is not a readable tar: {0}")]
    Tar(std::io::Error),
    #[error("cannot read {0}: {1}")]
    Io(String, std::io::Error),
    #[error("the snapshot names a path outside itself: {0}")]
    UnsafePath(String),
    #[error("the snapshot holds an entry that is not a file or a folder: {0}")]
    UnsupportedEntry(String),
    #[error("the snapshot has no entry page {0}")]
    NoEntry(String),
    #[error("{0} is not UTF-8 text")]
    NotUtf8(String),
    /// FR-L41.1 (5): a page with no `<body>` content after load is refused.
    #[error("the page has no body content")]
    EmptyBody,
    #[error("{0:?} is not a package name: lowercase letters, digits and '-', starting with a letter")]
    PackageName(String),
}

/// How a snapshot is translated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// The generated Cargo package's name, which is also the binary's.
    pub package: String,
    /// The entry page inside the snapshot; `index.html` when `None` (the screen's `entry`,
    /// FR-S21 (1)).
    pub entry: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self { package: "ember-web-app".into(), entry: None }
    }
}

/// A generated project and what it lost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Translation {
    /// The project's files by path relative to its folder, `/`-separated.
    pub files: BTreeMap<String, Vec<u8>>,
    pub report: Report,
}

impl Translation {
    /// Writes the project into `dir`, creating folders as needed.
    pub fn write_to(&self, dir: &Path) -> Result<(), Error> {
        for (path, data) in &self.files {
            let at = dir.join(path);
            if let Some(parent) = at.parent() {
                std::fs::create_dir_all(parent).map_err(|e| Error::Io(parent.display().to_string(), e))?;
            }
            std::fs::write(&at, data).map_err(|e| Error::Io(at.display().to_string(), e))?;
        }
        Ok(())
    }
}

/// Translates a snapshot tar as `GET /api/web-snapshots/{screen}` returns it.
pub fn translate_tar(tar: &[u8], options: &Options) -> Result<Translation, Error> {
    translate(&Snapshot::from_tar(tar)?, options)
}

/// Translates an unpacked snapshot folder.
pub fn translate_dir(dir: &Path, options: &Options) -> Result<Translation, Error> {
    translate(&Snapshot::from_dir(dir)?, options)
}

/// Translates a snapshot.
pub fn translate(snapshot: &Snapshot, options: &Options) -> Result<Translation, Error> {
    if !valid_package(&options.package) {
        return Err(Error::PackageName(options.package.clone()));
    }
    let entry = match &options.entry {
        Some(e) => snapshot::normalize(e)?,
        None => "index.html".to_string(),
    };
    let html = snapshot.get(&entry).ok_or_else(|| Error::NoEntry(entry.clone()))?;
    let html = std::str::from_utf8(html).map_err(|_| Error::NotUtf8(entry.clone()))?;
    let page = page::translate(snapshot, &entry, html)?;
    let files = emit::project(&options.package, &page);
    Ok(Translation { files, report: page.report })
}

fn valid_package(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('a'..='z'))
        && name.len() <= 64
        && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '-'))
        && !name.ends_with('-')
}
