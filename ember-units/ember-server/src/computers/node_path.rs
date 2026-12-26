//! A path on a computer, as that computer writes it (SPEC `FR-X2a`, #1237).
//!
//! The project mount keys on the node's project path. That path is the node's, not this
//! server's: `/Users/a/proj` from a Mac, `C:\work\proj` or `\\fs\share\proj` from a Windows
//! node. `std::path::Path` reads a path by the server's own rules, so `C:\work` is not even
//! absolute on a Unix server and `Path::starts_with` is case-sensitive on a Windows one.
//! [`NodePath`] reads a path by the rules of the computer it came from and answers "is this
//! inside that" the way that computer would.
//!
//! This module only parses and compares. It rewrites no path the agent sees, so it does not
//! take sides in INTENT D63.

use std::fmt;

/// Which family of path rules a node path follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `/a/b`: separator `/`, names compared exactly.
    Unix,
    /// `C:\a\b`: separators `\` and `/`, names compared without case.
    WindowsDrive,
    /// `\\server\share\a`: as `WindowsDrive`, the root is `\\server\share`.
    WindowsUnc,
}

#[derive(Debug, PartialEq, Eq)]
pub enum NodePathError {
    /// No root: `rel/x`, `C:x` (relative to a drive's current directory), `\x`, the empty string.
    NotAbsolute,
    /// A `..` component. A path is not resolved here, so it is refused, not guessed.
    Dotdot,
    /// `\\.\` device paths, and `\\server` with no share.
    Unsupported,
}

impl fmt::Display for NodePathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NodePathError::NotAbsolute => "not an absolute path on the computer",
            NodePathError::Dotdot => "contains a `..` component",
            NodePathError::Unsupported => "a device path or a UNC path without a share",
        })
    }
}

impl std::error::Error for NodePathError {}

/// An absolute path on a computer, normalized: separators fixed, `.` dropped, repeated
/// separators collapsed, trailing separator dropped, a drive letter upper-cased, a `\\?\`
/// prefix removed.
#[derive(Clone, Debug)]
pub struct NodePath {
    kind: Kind,
    /// `/`, `C:` or `\\server\share`.
    root: String,
    names: Vec<String>,
}

impl NodePath {
    pub fn parse(s: &str) -> Result<NodePath, NodePathError> {
        let upper_prefix = |p: &str| s.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p));
        if upper_prefix("\\\\?\\UNC\\") {
            return Self::unc(&s[8..]);
        }
        if let Some(rest) = s.strip_prefix("\\\\?\\") {
            // `\\?\C:\a`: the drive form; anything else after the prefix is not one.
            return match Self::drive(rest) {
                Err(NodePathError::NotAbsolute) => Err(NodePathError::Unsupported),
                other => other,
            };
        }
        if s.starts_with("\\\\.\\") {
            return Err(NodePathError::Unsupported);
        }
        if let Some(rest) = s.strip_prefix("\\\\") {
            return Self::unc(rest);
        }
        if s.starts_with('/') {
            let names = Self::names_of(s, false)?;
            return Ok(NodePath { kind: Kind::Unix, root: "/".into(), names });
        }
        Self::drive(s)
    }

    fn drive(s: &str) -> Result<NodePath, NodePathError> {
        let b = s.as_bytes();
        if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || !matches!(b[2], b'\\' | b'/') {
            return Err(NodePathError::NotAbsolute);
        }
        let names = Self::names_of(&s[3..], true)?;
        Ok(NodePath { kind: Kind::WindowsDrive, root: format!("{}:", (b[0] as char).to_ascii_uppercase()), names })
    }

    /// `rest` is what follows the leading two backslashes: `server\share\names`.
    fn unc(rest: &str) -> Result<NodePath, NodePathError> {
        let mut parts = rest.splitn(3, ['\\', '/']);
        let (server, share) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if server.is_empty() || share.is_empty() {
            return Err(NodePathError::Unsupported);
        }
        let names = Self::names_of(parts.next().unwrap_or(""), true)?;
        Ok(NodePath { kind: Kind::WindowsUnc, root: format!("\\\\{server}\\{share}"), names })
    }

    fn names_of(s: &str, windows: bool) -> Result<Vec<String>, NodePathError> {
        let mut out = Vec::new();
        for n in s.split(|c| c == '/' || (windows && c == '\\')) {
            match n {
                "" | "." => {}
                ".." => return Err(NodePathError::Dotdot),
                n => out.push(n.to_string()),
            }
        }
        Ok(out)
    }

    fn windows(&self) -> bool {
        self.kind != Kind::Unix
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The normalized text, in the computer's own separator.
    pub fn to_native(&self) -> String {
        match self.kind {
            Kind::Unix => format!("/{}", self.names.join("/")),
            Kind::WindowsDrive => format!("{}\\{}", self.root, self.names.join("\\")),
            Kind::WindowsUnc if self.names.is_empty() => self.root.clone(),
            Kind::WindowsUnc => format!("{}\\{}", self.root, self.names.join("\\")),
        }
    }

    /// The names below the root.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Whether `self` is `other` or below it, by the computer's own case rule. A path of
    /// another kind never is: `C:\a` and `/a` are not the same place.
    pub fn starts_with(&self, other: &NodePath) -> bool {
        self.strip_prefix(other).is_some()
    }

    /// The names of `self` below `base`, or `None` when `self` is not under it.
    pub fn strip_prefix(&self, base: &NodePath) -> Option<Vec<String>> {
        if self.kind != base.kind || base.names.len() > self.names.len() {
            return None;
        }
        let same = |a: &str, b: &str| if self.windows() { a.to_uppercase() == b.to_uppercase() } else { a == b };
        if !same(&self.root, &base.root) || !self.names.iter().zip(&base.names).all(|(a, b)| same(a, b)) {
            return None;
        }
        Some(self.names[base.names.len()..].to_vec())
    }

    /// Whether the two are the same place.
    pub fn same_as(&self, other: &NodePath) -> bool {
        self.starts_with(other) && other.starts_with(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> NodePath {
        NodePath::parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    // FR-X2a (1): which rules a path follows.
    #[test]
    fn fr_x2a_kind_follows_the_shape_of_the_path() {
        assert_eq!(p("/Users/a/proj").kind(), Kind::Unix);
        assert_eq!(p("C:\\work\\proj").kind(), Kind::WindowsDrive);
        assert_eq!(p("c:/work/proj").kind(), Kind::WindowsDrive);
        assert_eq!(p("\\\\fs\\share\\proj").kind(), Kind::WindowsUnc);
        assert_eq!(p("//fs/share/proj").kind(), Kind::Unix, "two slashes are a Unix path with a doubled separator");
    }

    // FR-X2a (2): a Windows path is absolute whatever the server runs on.
    #[test]
    fn fr_x2a_absolute_paths_are_judged_by_the_nodes_rules() {
        for s in ["", "rel/x", "x", "C:", "C:x", "C:x\\y", ".\\x", "\\x"] {
            assert_eq!(NodePath::parse(s).unwrap_err(), NodePathError::NotAbsolute, "{s:?}");
        }
        assert!(NodePath::parse("C:\\").is_ok());
        assert!(NodePath::parse("/").is_ok());
    }

    // FR-X2a (3): drive letters.
    #[test]
    fn fr_x2a_drive_letters_are_normalized_and_compared_without_case() {
        assert_eq!(p("c:\\Work\\Proj").to_native(), "C:\\Work\\Proj");
        assert_eq!(p("C:/Work//Proj/").to_native(), "C:\\Work\\Proj");
        assert_eq!(p("C:\\").to_native(), "C:\\");
        assert_eq!(p("C:\\a\\.\\b").to_native(), "C:\\a\\b");
        assert!(p("c:\\work\\proj\\src").starts_with(&p("C:\\WORK\\Proj")));
        assert!(!p("D:\\work\\proj").starts_with(&p("C:\\work\\proj")), "another drive is another place");
        assert!(!p("C:\\work\\project").starts_with(&p("C:\\work\\proj")), "a name prefix is not a path prefix");
    }

    // FR-X2a (4): UNC paths and the verbatim prefix.
    #[test]
    fn fr_x2a_unc_paths_keep_server_and_share_as_the_root() {
        let u = p("\\\\Fs\\Share\\proj\\src");
        assert_eq!(u.to_native(), "\\\\Fs\\Share\\proj\\src");
        assert_eq!(u.names(), ["proj", "src"]);
        assert!(u.starts_with(&p("\\\\fs\\SHARE\\proj")), "server and share compare without case");
        assert!(!u.starts_with(&p("\\\\fs\\other\\proj")));
        assert!(!u.starts_with(&p("C:\\proj")), "a UNC path is not under a drive");
        assert_eq!(p("\\\\fs/share/x").to_native(), "\\\\fs\\share\\x", "either separator after the prefix");
        assert_eq!(p("\\\\?\\C:\\work\\proj").to_native(), "C:\\work\\proj");
        assert_eq!(p("\\\\?\\UNC\\fs\\share\\proj").to_native(), "\\\\fs\\share\\proj");
        assert_eq!(NodePath::parse("\\\\fs").unwrap_err(), NodePathError::Unsupported);
        assert_eq!(NodePath::parse("\\\\fs\\").unwrap_err(), NodePathError::Unsupported);
        assert_eq!(NodePath::parse("\\\\.\\COM1").unwrap_err(), NodePathError::Unsupported);
    }

    // FR-X2a (5): case.
    #[test]
    fn fr_x2a_unix_names_are_case_sensitive_windows_names_are_not() {
        assert!(!p("/home/a/Proj").starts_with(&p("/home/a/proj")));
        assert!(p("/home/a/proj/x").starts_with(&p("/home/a/proj")));
        assert!(p("C:\\Users\\A\\proj").same_as(&p("c:\\users\\a\\PROJ")));
        assert!(!p("C:\\a").same_as(&p("C:\\b")));
    }

    // FR-X2a (6): Unix specifics.
    #[test]
    fn fr_x2a_unix_paths_collapse_separators_and_keep_backslashes_as_name_characters() {
        assert_eq!(p("/a//b/./c/").to_native(), "/a/b/c");
        assert_eq!(p("/").to_native(), "/");
        assert_eq!(p("/a\\b").names(), ["a\\b"], "a backslash is part of a Unix name");
        assert!(p("/a/b").starts_with(&p("/")));
    }

    #[test]
    fn fr_x2a_dotdot_is_refused() {
        for s in ["/a/../b", "C:\\a\\..\\b", "\\\\fs\\share\\..\\x", "/.."] {
            assert_eq!(NodePath::parse(s).unwrap_err(), NodePathError::Dotdot, "{s}");
        }
    }

    #[test]
    fn fr_x2a_strip_prefix_returns_the_names_below() {
        assert_eq!(p("C:\\W\\proj\\a\\b").strip_prefix(&p("c:\\w\\PROJ")).unwrap(), ["a", "b"]);
        assert_eq!(p("/w/proj").strip_prefix(&p("/w/proj")).unwrap(), Vec::<String>::new());
        assert!(p("/w/proj").strip_prefix(&p("/w/proj/a")).is_none());
        assert!(p("/w/proj").strip_prefix(&p("C:\\w\\proj")).is_none());
    }
}
