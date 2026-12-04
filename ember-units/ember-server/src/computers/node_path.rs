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
    pub fn parse(_s: &str) -> Result<NodePath, NodePathError> {
        unimplemented!("#1237")
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The normalized text, in the computer's own separator.
    pub fn to_native(&self) -> String {
        unimplemented!("#1237")
    }

    /// The names below the root.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Whether `self` is `other` or below it, by the computer's own case rule. A path of
    /// another kind never is: `C:\a` and `/a` are not the same place.
    pub fn starts_with(&self, _other: &NodePath) -> bool {
        unimplemented!("#1237")
    }

    /// The names of `self` below `base`, or `None` when `self` is not under it.
    pub fn strip_prefix(&self, _base: &NodePath) -> Option<Vec<String>> {
        unimplemented!("#1237")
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
