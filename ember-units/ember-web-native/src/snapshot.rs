//! A web screen's snapshot: its files by path inside the screen's folder.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::Error;

/// The files of a snapshot, keyed by their `/`-separated path inside it. Paths never start
/// with `/` and hold no `.` or `..` segment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    files: BTreeMap<String, Vec<u8>>,
}

impl Snapshot {
    /// Reads the tar of `GET /api/web-snapshots/{screen}`. Folders are implied by the files in
    /// them; a link or device entry, which the server never writes, is refused.
    pub fn from_tar(bytes: &[u8]) -> Result<Self, Error> {
        let mut archive = tar::Archive::new(bytes);
        let mut files = BTreeMap::new();
        for entry in archive.entries().map_err(Error::Tar)? {
            let mut entry = entry.map_err(Error::Tar)?;
            let kind = entry.header().entry_type();
            if kind.is_dir()
                || kind.is_pax_global_extensions()
                || kind.is_pax_local_extensions()
                || kind.is_gnu_longname()
                || kind.is_gnu_longlink()
            {
                continue;
            }
            let raw = entry.path_bytes().into_owned();
            let name = String::from_utf8(raw).map_err(|e| Error::UnsafePath(String::from_utf8_lossy(e.as_bytes()).into_owned()))?;
            if !kind.is_file() {
                return Err(Error::UnsupportedEntry(name));
            }
            let path = normalize(&name)?;
            let mut data = Vec::new();
            entry.read_to_end(&mut data).map_err(Error::Tar)?;
            files.insert(path, data);
        }
        Ok(Self { files })
    }

    /// Reads an unpacked snapshot folder. Symbolic links are not followed, as the server's
    /// snapshot keeps nothing from outside the folder.
    pub fn from_dir(root: &Path) -> Result<Self, Error> {
        let mut files = BTreeMap::new();
        let mut folders: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
        let io = |p: &Path| {
            let p = p.display().to_string();
            move |e| Error::Io(p, e)
        };
        while let Some((dir, rel)) = folders.pop() {
            for entry in std::fs::read_dir(&dir).map_err(io(&dir))? {
                let entry = entry.map_err(io(&dir))?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|n| Error::UnsafePath(n.to_string_lossy().into_owned()))?;
                let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
                let kind = entry.file_type().map_err(io(&entry.path()))?;
                if kind.is_dir() {
                    folders.push((entry.path(), child));
                } else if kind.is_file() {
                    let data = std::fs::read(entry.path()).map_err(io(&entry.path()))?;
                    files.insert(normalize(&child)?, data);
                }
            }
        }
        Ok(Self { files })
    }

    /// A snapshot from files already in memory, keyed as in a tar.
    pub fn from_files(files: BTreeMap<String, Vec<u8>>) -> Result<Self, Error> {
        let mut out = BTreeMap::new();
        for (path, data) in files {
            out.insert(normalize(&path)?, data);
        }
        Ok(Self { files: out })
    }

    pub fn get(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(Vec::as_slice)
    }

    pub fn contains(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    /// Every path, in order.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }
}

/// A path inside the snapshot in its one spelling, or [`Error::UnsafePath`] when it would
/// leave the snapshot.
pub(crate) fn normalize(name: &str) -> Result<String, Error> {
    let unsafe_path = || Error::UnsafePath(name.to_string());
    if name.starts_with('/') || name.contains(['\\', '\0']) {
        return Err(unsafe_path());
    }
    let mut parts = Vec::new();
    for seg in name.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err(unsafe_path()),
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return Err(unsafe_path());
    }
    Ok(parts.join("/"))
}

/// The folder part of a snapshot path: `css` for `css/site.css`, empty at the top.
pub(crate) fn dir_of(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// A reference written in the page (an `href`, a `src`, a CSS `url()`), resolved against the
/// folder `base` as a browser resolves it against the page's URL: the query and fragment are
/// dropped, `%` escapes decoded, a leading `/` starts at the snapshot's top. `None` when it
/// climbs out of the snapshot or does not decode.
pub(crate) fn resolve(base: &str, reference: &str) -> Option<String> {
    let path = reference.split(['?', '#']).next().unwrap_or("");
    let path = percent_decode(path)?;
    if path.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = if path.starts_with('/') { Vec::new() } else { base.split('/').filter(|s| !s.is_empty()).collect() };
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// `%XX` escapes decoded into UTF-8 text; `None` for a broken escape or bytes that are not
/// UTF-8.
pub(crate) fn percent_decode(s: &str) -> Option<String> {
    String::from_utf8(percent_decode_bytes(s)?).ok()
}

pub(crate) fn percent_decode_bytes(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = b.get(i + 1..i + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l41_1_paths_stay_inside() {
        assert_eq!(normalize("./a//b.css").unwrap(), "a/b.css");
        assert!(normalize("../a").is_err());
        assert!(normalize("/a").is_err());
        assert!(normalize("a\\b").is_err());
        assert_eq!(resolve("css", "../img/a.png?v=2#x").as_deref(), Some("img/a.png"));
        assert_eq!(resolve("css/deep", "/img/a%20b.png").as_deref(), Some("img/a b.png"));
        assert_eq!(resolve("", "../a.png"), None);
        assert_eq!(resolve("", "#top"), None);
        assert_eq!(resolve("", "bad%2"), None);
        assert_eq!(dir_of("css/site.css"), "css");
        assert_eq!(dir_of("index.html"), "");
    }
}
