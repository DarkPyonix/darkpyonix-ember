//! The provider logic against an in-memory filesystem (every OS), and a real projection on
//! Windows (ProjFS turned on, as in CI's Windows job).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::*;
use crate::vfs::{Attr, Errno, Filesystem, Kind, SetAttr, ROOT};

#[derive(Debug, Clone)]
enum Node {
    File(Vec<u8>),
    Dir,
    Link(PathBuf),
}

/// An in-memory filesystem keyed by `/`-joined path (`""` is the root), case-sensitive like a
/// Unix node. `refuse` makes a change to a path fail with an errno; `calls` counts every call.
#[derive(Default)]
struct FakeFs {
    tree: Mutex<BTreeMap<String, (u64, Node)>>,
    next: Mutex<u64>,
    refuse: Mutex<BTreeMap<String, Errno>>,
    calls: Mutex<usize>,
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

impl FakeFs {
    fn new() -> Arc<FakeFs> {
        let fs = FakeFs::default();
        fs.tree
            .lock()
            .unwrap()
            .insert(String::new(), (ROOT, Node::Dir));
        *fs.next.lock().unwrap() = ROOT + 1;
        Arc::new(fs)
    }

    fn put(&self, path: &str, node: Node) {
        let id = {
            let mut n = self.next.lock().unwrap();
            *n += 1;
            *n
        };
        self.tree
            .lock()
            .unwrap()
            .insert(path.to_string(), (id, node));
    }

    fn file(&self, path: &str, data: &[u8]) {
        self.put(path, Node::File(data.to_vec()));
    }

    fn dir(&self, path: &str) {
        self.put(path, Node::Dir);
    }

    fn link(&self, path: &str, target: &str) {
        self.put(path, Node::Link(target.into()));
    }

    fn get(&self, path: &str) -> Option<Node> {
        self.tree.lock().unwrap().get(path).map(|(_, n)| n.clone())
    }

    fn data(&self, path: &str) -> Option<Vec<u8>> {
        match self.get(path)? {
            Node::File(d) => Some(d),
            _ => None,
        }
    }

    fn refuse(&self, path: &str, e: Errno) {
        self.refuse.lock().unwrap().insert(path.to_string(), e);
    }

    fn allow(&self, path: &str) {
        self.refuse.lock().unwrap().remove(path);
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap()
    }

    fn tick(&self) {
        *self.calls.lock().unwrap() += 1;
    }

    fn check(&self, path: &str) -> Result<(), Errno> {
        match self.refuse.lock().unwrap().get(path) {
            Some(e) => Err(*e),
            None => Ok(()),
        }
    }

    fn path_of(&self, id: u64) -> Result<String, Errno> {
        self.tree
            .lock()
            .unwrap()
            .iter()
            .find(|(_, (i, _))| *i == id)
            .map(|(p, _)| p.clone())
            .ok_or(libc::ENOENT)
    }

    fn attr(id: u64, node: &Node) -> Attr {
        let (kind, size) = match node {
            Node::File(d) => (Kind::File, d.len() as u64),
            Node::Dir => (Kind::Dir, 0),
            Node::Link(t) => (Kind::Symlink, t.as_os_str().len() as u64),
        };
        Attr {
            id,
            kind,
            size,
            perm: 0o644,
            nlink: 1,
            atime_ms: 1_000,
            mtime_ms: 2_000,
            ctime_ms: 3_000,
        }
    }

    fn attr_at(&self, path: &str) -> Result<Attr, Errno> {
        let tree = self.tree.lock().unwrap();
        let (id, node) = tree.get(path).ok_or(libc::ENOENT)?;
        Ok(Self::attr(*id, node))
    }

    fn child(&self, parent: u64, name: &OsStr) -> Result<String, Errno> {
        let dir = self.path_of(parent)?;
        match self.get(&dir) {
            Some(Node::Dir) => Ok(join(&dir, name.to_str().ok_or(libc::EINVAL)?)),
            Some(_) => Err(libc::ENOTDIR),
            None => Err(libc::ENOENT),
        }
    }
}

impl Filesystem for FakeFs {
    fn label(&self) -> String {
        "fake".into()
    }

    async fn lookup(&self, parent: u64, name: &OsStr) -> Result<Attr, Errno> {
        self.tick();
        let path = self.child(parent, name)?;
        self.attr_at(&path)
    }

    async fn getattr(&self, id: u64) -> Result<Attr, Errno> {
        self.tick();
        let path = self.path_of(id)?;
        self.attr_at(&path)
    }

    async fn setattr(&self, id: u64, set: SetAttr) -> Result<Attr, Errno> {
        self.tick();
        let path = self.path_of(id)?;
        self.check(&path)?;
        if let Some(size) = set.size {
            let mut tree = self.tree.lock().unwrap();
            match tree.get_mut(&path) {
                Some((_, Node::File(d))) => d.resize(size as usize, 0),
                _ => return Err(libc::EISDIR),
            }
        }
        self.attr_at(&path)
    }

    async fn readlink(&self, id: u64) -> Result<PathBuf, Errno> {
        self.tick();
        match self.get(&self.path_of(id)?) {
            Some(Node::Link(t)) => Ok(t),
            _ => Err(libc::EINVAL),
        }
    }

    async fn mkdir(&self, parent: u64, name: &OsStr, _perm: Option<u32>) -> Result<Attr, Errno> {
        self.tick();
        let path = self.child(parent, name)?;
        self.check(&path)?;
        if self.get(&path).is_some() {
            return Err(libc::EEXIST);
        }
        self.dir(&path);
        self.attr_at(&path)
    }

    async fn remove(&self, parent: u64, name: &OsStr) -> Result<(), Errno> {
        self.tick();
        let path = self.child(parent, name)?;
        self.check(&path)?;
        let mut tree = self.tree.lock().unwrap();
        if !tree.contains_key(&path) {
            return Err(libc::ENOENT);
        }
        let prefix = format!("{path}/");
        if tree.keys().any(|k| k.starts_with(&prefix)) {
            return Err(libc::ENOTEMPTY);
        }
        tree.remove(&path);
        Ok(())
    }

    async fn symlink(&self, parent: u64, name: &OsStr, target: &Path) -> Result<Attr, Errno> {
        self.tick();
        let path = self.child(parent, name)?;
        self.check(&path)?;
        if self.get(&path).is_some() {
            return Err(libc::EEXIST);
        }
        self.link(&path, target.to_str().unwrap());
        self.attr_at(&path)
    }

    async fn rename(
        &self,
        parent: u64,
        name: &OsStr,
        new_parent: u64,
        new_name: &OsStr,
    ) -> Result<(), Errno> {
        self.tick();
        let (from, to) = (self.child(parent, name)?, self.child(new_parent, new_name)?);
        self.check(&from)?;
        let mut tree = self.tree.lock().unwrap();
        if !tree.contains_key(&from) {
            return Err(libc::ENOENT);
        }
        tree.remove(&to);
        let prefix = format!("{from}/");
        let moving: Vec<String> = tree
            .keys()
            .filter(|k| **k == from || k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in moving {
            let v = tree.remove(&k).unwrap();
            tree.insert(format!("{to}{}", &k[from.len()..]), v);
        }
        Ok(())
    }

    async fn read(&self, id: u64, offset: u64, size: u32) -> Result<Vec<u8>, Errno> {
        self.tick();
        let d = self.data(&self.path_of(id)?).ok_or(libc::EISDIR)?;
        let start = (offset as usize).min(d.len());
        let end = start.saturating_add(size as usize).min(d.len());
        Ok(d[start..end].to_vec())
    }

    async fn write(&self, id: u64, offset: u64, data: &[u8]) -> Result<(), Errno> {
        self.tick();
        let path = self.path_of(id)?;
        self.check(&path)?;
        let mut tree = self.tree.lock().unwrap();
        let Some((_, Node::File(d))) = tree.get_mut(&path) else {
            return Err(libc::EISDIR);
        };
        let end = offset as usize + data.len();
        if d.len() < end {
            d.resize(end, 0);
        }
        d[offset as usize..end].copy_from_slice(data);
        Ok(())
    }

    async fn readdir(&self, id: u64) -> Result<Vec<(OsString, Attr)>, Errno> {
        self.tick();
        let dir = self.path_of(id)?;
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let tree = self.tree.lock().unwrap();
        Ok(tree
            .iter()
            .filter(|(k, _)| {
                !k.is_empty() && k.starts_with(&prefix) && !k[prefix.len()..].contains('/')
            })
            .map(|(k, (i, n))| (OsString::from(&k[prefix.len()..]), FakeFs::attr(*i, n)))
            .collect())
    }

    async fn create(
        &self,
        parent: u64,
        name: &OsStr,
        _set: SetAttr,
        exclusive: bool,
    ) -> Result<Attr, Errno> {
        self.tick();
        let path = self.child(parent, name)?;
        self.check(&path)?;
        match self.get(&path) {
            Some(_) if exclusive => return Err(libc::EEXIST),
            Some(_) => {}
            None => self.file(&path, b""),
        }
        self.attr_at(&path)
    }
}

/// A provider over a fake filesystem, with a temp directory as the virtualization root on disk.
struct Fx {
    fs: Arc<FakeFs>,
    p: Provider<FakeFs>,
    dir: tempfile::TempDir,
}

fn fx() -> Fx {
    let fs = FakeFs::new();
    fs.dir("src");
    fs.file("src/Main.rs", b"fn main() {}");
    fs.file("README.md", b"# proj");
    fs.dir(".git");
    let dir = tempfile::tempdir().unwrap();
    let p = Provider::new(fs.clone(), dir.path().to_path_buf());
    Fx { fs, p, dir }
}

impl Fx {
    /// What the process wrote at `rel` on disk.
    fn write_local(&self, rel: &str, data: &[u8]) {
        let path = self.p.local_path(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    fn mkdir_local(&self, rel: &str) {
        std::fs::create_dir_all(self.p.local_path(rel)).unwrap();
    }
}

fn names(
    p: &Provider<FakeFs>,
    id: u128,
    matches: &dyn Fn(&str, &str) -> bool,
    room: usize,
) -> Result<Vec<String>, FillError> {
    let mut out = Vec::new();
    let mut fill = |e: &Entry| {
        if out.len() == room {
            Fill::Full
        } else {
            out.push(e.name.clone());
            Fill::Added
        }
    };
    p.enum_fill(id, matches, &mut fill)?;
    Ok(out)
}

fn all(_: &str, _: &str) -> bool {
    true
}

/// `*` and `?` wildcards, case-insensitive (what `PrjFileNameMatch` does for these).
fn glob(name: &str, pattern: &str) -> bool {
    fn m(n: &[char], p: &[char]) -> bool {
        match p.split_first() {
            None => n.is_empty(),
            Some(('*', rest)) => (0..=n.len()).any(|i| m(&n[i..], rest)),
            Some(('?', rest)) => !n.is_empty() && m(&n[1..], rest),
            Some((c, rest)) => {
                n.first()
                    .is_some_and(|x| x.to_ascii_uppercase() == c.to_ascii_uppercase())
                    && m(&n[1..], rest)
            }
        }
    }
    let (n, p): (Vec<char>, Vec<char>) = (name.chars().collect(), pattern.chars().collect());
    m(&n, &p)
}

#[test]
fn fr_x8_projfs_errors_map_to_win32_and_times_to_filetime() {
    assert_eq!(hresult_of(libc::ENOENT), 0x8007_0002_u32 as i32);
    assert_eq!(win32_of(libc::ENOTEMPTY), win32::DIR_NOT_EMPTY);
    assert_eq!(win32_of(libc::EACCES), win32::ACCESS_DENIED);
    assert_eq!(win32_of(libc::EXDEV), win32::NOT_SAME_DEVICE);
    assert_eq!(
        win32_of(libc::EIO),
        win32::UNEXP_NET_ERR,
        "an unreachable computer is a network error"
    );
    assert_eq!(hresult_from_win32(0), 0);
    // 2001-09-09T01:46:40Z: (1_000_000_000 s + 11_644_473_600 s) * 10_000_000.
    assert_eq!(filetime_of_ms(1_000_000_000_000), 126_444_736_000_000_000);
    assert_eq!(filetime_of_ms(0), 116_444_736_000_000_000);
}

#[test]
fn fr_x8_projfs_names_and_paths() {
    for ok in ["main.rs", ".git", "a b", "CONSOLE", "COM0", "näme"] {
        assert!(windows_name_ok(ok), "{ok}");
    }
    for bad in [
        "a:b", "a\\b", "q?", "t.", "t ", "CON", "nul.txt", "COM1", "lpt9.log", "\u{1}x", "",
    ] {
        assert!(!windows_name_ok(bad), "{bad}");
    }
    assert_eq!(split_parent("src\\main.rs"), ("src", "main.rs"));
    assert_eq!(split_parent("top"), ("", "top"));
    assert_eq!(components("a\\b/c").collect::<Vec<_>>(), ["a", "b", "c"]);
    assert_eq!(components("").count(), 0);
    assert!(same_name("README.md", "readme.MD"));
    assert_eq!(link_target_for_windows(Path::new("../lib/x")), "..\\lib\\x");
    assert_eq!(
        link_target_for_node(Path::new("..\\lib\\x")),
        PathBuf::from("../lib/x")
    );
    assert!(is_under("src\\a\\b", "SRC\\a") && !is_under("srcx\\a", "src"));
    assert_eq!(moved("old\\a\\b", "old", "new\\n"), "new\\n\\a\\b");
}

#[tokio::test]
async fn fr_x8_projfs_placeholders_are_found_case_insensitively_with_the_computers_case() {
    let f = fx();
    let p = f.p.placeholder("SRC\\main.RS").await.unwrap();
    assert_eq!(p.path, "src\\Main.rs");
    assert_eq!((p.attr.kind, p.attr.size), (Kind::File, 12));
    assert_eq!(p.link, None);
    assert_eq!(
        f.p.placeholder("").await.unwrap().attr.kind,
        Kind::Dir,
        "the root"
    );
    assert_eq!(f.p.placeholder("nope").await.unwrap_err(), libc::ENOENT);
    assert_eq!(
        f.p.placeholder("README.md\\x").await.unwrap_err(),
        libc::ENOTDIR
    );
    f.fs.link("src/lib", "../shared/lib");
    let l = f.p.placeholder("src\\lib").await.unwrap();
    assert_eq!(
        (l.attr.kind, l.link.as_deref()),
        (Kind::Symlink, Some("..\\shared\\lib"))
    );
}

#[tokio::test]
async fn fr_x8_projfs_listings_are_sorted_filtered_and_resume_where_the_buffer_filled() {
    let f = fx();
    for n in ["b.txt", "A.txt", "c:d", "aux", "x?", "Readme.md"] {
        f.fs.file(n, b"");
    }
    f.p.enum_start(7);
    f.p.enum_load(7, "", false, None).await.unwrap();
    // Two fit per call; the next call continues.
    assert_eq!(names(&f.p, 7, &all, 2).unwrap(), [".git", "A.txt"]);
    assert_eq!(
        names(&f.p, 7, &all, 2).unwrap(),
        ["b.txt", "README.md"],
        "Readme.md and README.md are one name: the first in byte order stays"
    );
    assert_eq!(names(&f.p, 7, &all, 2).unwrap(), ["src"]);
    assert_eq!(
        names(&f.p, 7, &all, 2).unwrap(),
        Vec::<String>::new(),
        "the end"
    );
    // Not even one entry fits.
    f.p.enum_load(7, "", true, None).await.unwrap();
    assert_eq!(
        names(&f.p, 7, &all, 0).unwrap_err(),
        FillError::BufferTooSmall
    );
    f.p.enum_end(7);
    assert_eq!(names(&f.p, 7, &all, 2).unwrap_err(), FillError::Unknown);
}

#[tokio::test]
async fn fr_x8_projfs_the_search_expression_holds_until_a_restart_which_lists_again() {
    let f = fx();
    f.p.enum_start(1);
    f.p.enum_load(1, "", false, Some("*.MD")).await.unwrap();
    assert_eq!(names(&f.p, 1, &glob, 10).unwrap(), ["README.md"]);
    // Later calls of the same enumeration keep the first expression.
    f.fs.file("NOTES.md", b"");
    f.p.enum_load(1, "", false, Some("*")).await.unwrap();
    assert_eq!(names(&f.p, 1, &glob, 10).unwrap(), Vec::<String>::new());
    // A restart lists again (the new name shows) with the expression given then.
    f.p.enum_load(1, "", true, Some("*")).await.unwrap();
    assert_eq!(
        names(&f.p, 1, &glob, 10).unwrap(),
        [".git", "NOTES.md", "README.md", "src"]
    );
    f.p.enum_start(2);
    assert_eq!(
        f.p.enum_load(2, "README.md", false, None)
            .await
            .unwrap_err(),
        libc::ENOTDIR
    );
    assert_eq!(
        f.p.enum_load(99, "", false, None).await.unwrap_err(),
        libc::EINVAL
    );
}

#[tokio::test]
async fn fr_x8_projfs_reads_go_to_the_sink_in_chunks_at_their_offsets() {
    let f = fx();
    let big: Vec<u8> = (0..(CHUNK + 300)).map(|i| (i % 251) as u8).collect();
    f.fs.file("big.bin", &big);
    let mut got: Vec<(u64, usize)> = Vec::new();
    let mut whole = Vec::new();
    let mut sink = |at: u64, b: &[u8]| -> Result<(), Errno> {
        got.push((at, b.len()));
        whole.extend_from_slice(b);
        Ok(())
    };
    f.p.read("BIG.bin", 0, big.len() as u32, &mut sink)
        .await
        .unwrap();
    assert_eq!(got, [(0, CHUNK), (CHUNK as u64, 300)]);
    assert_eq!(whole, big);
    let mut part = Vec::new();
    f.p.read("src\\Main.rs", 3, 4, &mut |at: u64,
                                         b: &[u8]|
     -> Result<(), Errno> {
        assert_eq!(at, 3);
        part.extend_from_slice(b);
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(part, b"main");
    let mut none = |_: u64, _: &[u8]| -> Result<(), Errno> { Ok(()) };
    assert_eq!(
        f.p.read("README.md", 0, 100, &mut none).await.unwrap_err(),
        libc::EIO,
        "shorter than its placeholder"
    );
    assert_eq!(
        f.p.read("src", 0, 1, &mut none).await.unwrap_err(),
        libc::EISDIR
    );
    let mut refuse = |_: u64, _: &[u8]| -> Result<(), Errno> { Err(libc::ENOMEM) };
    assert_eq!(
        f.p.read("README.md", 0, 6, &mut refuse).await.unwrap_err(),
        libc::ENOMEM
    );
}

#[tokio::test]
async fn fr_x8_projfs_created_and_written_files_and_directories_reach_the_filesystem() {
    let f = fx();
    f.mkdir_local("src\\new");
    f.p.notify(Notice::Created {
        rel: "src\\new",
        dir: true,
    })
    .await
    .unwrap();
    assert!(matches!(f.fs.get("src/new"), Some(Node::Dir)));
    f.write_local("src\\new\\a.rs", b"");
    f.p.notify(Notice::Created {
        rel: "src\\new\\a.rs",
        dir: false,
    })
    .await
    .unwrap();
    assert_eq!(f.fs.data("src/new/a.rs").unwrap(), b"");
    f.write_local("src\\new\\a.rs", b"pub fn a() {}");
    f.p.notify(Notice::Modified {
        rel: "src\\new\\a.rs",
    })
    .await
    .unwrap();
    assert_eq!(f.fs.data("src/new/a.rs").unwrap(), b"pub fn a() {}");
    // A shorter rewrite truncates; the computer's case is kept.
    f.write_local("SRC\\main.rs", b"fn m(){}");
    f.p.notify(Notice::Modified {
        rel: "SRC\\main.rs",
    })
    .await
    .unwrap();
    assert_eq!(f.fs.data("src/Main.rs").unwrap(), b"fn m(){}");
    assert!(f.fs.get("SRC/main.rs").is_none());
    // An overwrite (CREATE_ALWAYS) is sent at once.
    f.write_local("README.md", b"");
    f.p.notify(Notice::Overwritten { rel: "README.md" })
        .await
        .unwrap();
    assert_eq!(f.fs.data("README.md").unwrap(), b"");
    // A file closed modified that the filesystem lacks is created.
    f.write_local("late.txt", b"x");
    f.p.notify(Notice::Modified { rel: "late.txt" })
        .await
        .unwrap();
    assert_eq!(f.fs.data("late.txt").unwrap(), b"x");
    assert!(f.p.dirty().is_empty());
}

#[tokio::test]
async fn fr_x8_projfs_deletes_reach_the_filesystem_first_and_a_refusal_vetoes_them() {
    let f = fx();
    f.p.notify(Notice::PreDelete { rel: "readme.md" })
        .await
        .unwrap();
    assert!(f.fs.get("README.md").is_none());
    assert_eq!(f.p.removed(), ["readme.md"]);
    assert_eq!(
        f.p.notify(Notice::PreDelete { rel: "src" })
            .await
            .unwrap_err(),
        libc::ENOTEMPTY
    );
    f.fs.refuse("src/Main.rs", libc::EACCES);
    assert_eq!(
        f.p.notify(Notice::PreDelete {
            rel: "src\\Main.rs"
        })
        .await
        .unwrap_err(),
        libc::EACCES
    );
    assert!(f.fs.get("src/Main.rs").is_some(), "vetoed: still there");
    // Gone already (or never sent): the delete goes ahead.
    f.p.notify(Notice::PreDelete { rel: "nope" }).await.unwrap();
    assert_eq!(
        f.p.notify(Notice::PreDelete { rel: "" }).await.unwrap_err(),
        libc::EACCES,
        "never the root"
    );
}

#[tokio::test]
async fn fr_x8_projfs_renames_inside_go_first_out_is_another_volume_in_is_sent_after() {
    let f = fx();
    f.p.notify(Notice::PreRename {
        from: "SRC\\main.rs",
        to: "src\\lib.rs",
    })
    .await
    .unwrap();
    assert_eq!(f.fs.data("src/lib.rs").unwrap(), b"fn main() {}");
    assert!(f.fs.get("src/Main.rs").is_none());
    // The post notification of a rename inside changes nothing more.
    let before = f.fs.calls();
    f.p.notify(Notice::Renamed {
        from: "SRC\\main.rs",
        to: "src\\lib.rs",
    })
    .await
    .unwrap();
    assert_eq!(f.fs.calls(), before);
    // A directory rename moves what is under it.
    f.p.notify(Notice::PreRename {
        from: "src",
        to: "lib",
    })
    .await
    .unwrap();
    assert!(f.fs.data("lib/lib.rs").is_some());
    // Out of the root: refused as across volumes, nothing changes.
    assert_eq!(
        f.p.notify(Notice::PreRename {
            from: "README.md",
            to: ""
        })
        .await
        .unwrap_err(),
        libc::EXDEV
    );
    assert!(f.fs.get("README.md").is_some());
    // Into the root: allowed before, the tree is sent after it landed.
    f.p.notify(Notice::PreRename {
        from: "",
        to: "vendor",
    })
    .await
    .unwrap();
    f.write_local("vendor\\x\\y.txt", b"yy");
    f.write_local("vendor\\z.txt", b"z");
    f.p.notify(Notice::Renamed {
        from: "",
        to: "vendor",
    })
    .await
    .unwrap();
    assert!(matches!(f.fs.get("vendor/x"), Some(Node::Dir)));
    assert_eq!(f.fs.data("vendor/x/y.txt").unwrap(), b"yy");
    assert_eq!(f.fs.data("vendor/z.txt").unwrap(), b"z");
    // A refused rename is vetoed.
    f.fs.refuse("README.md", libc::EBUSY);
    assert_eq!(
        f.p.notify(Notice::PreRename {
            from: "README.md",
            to: "R.md"
        })
        .await
        .unwrap_err(),
        libc::EBUSY
    );
    assert_eq!(
        f.p.notify(Notice::PreHardlink { rel: "README.md" })
            .await
            .unwrap_err(),
        libc::EPERM
    );
}

#[tokio::test]
async fn fr_x8_projfs_a_change_that_fails_after_the_fact_stays_dirty_until_it_is_sent() {
    let f = fx();
    f.fs.refuse("notes.txt", libc::EIO);
    f.write_local("notes.txt", b"draft");
    assert_eq!(
        f.p.notify(Notice::Created {
            rel: "notes.txt",
            dir: false
        })
        .await
        .unwrap_err(),
        libc::EIO
    );
    f.write_local("notes.txt", b"final");
    assert!(f
        .p
        .notify(Notice::Modified { rel: "notes.txt" })
        .await
        .is_err());
    assert_eq!(f.p.dirty(), ["notes.txt"]);
    // Renamed before it reached the filesystem: the mark follows it.
    f.p.notify(Notice::PreRename {
        from: "notes.txt",
        to: "NOTES.txt",
    })
    .await
    .unwrap();
    std::fs::rename(f.p.local_path("notes.txt"), f.p.local_path("NOTES.txt")).unwrap();
    assert_eq!(f.p.dirty(), ["NOTES.txt"]);
    assert_eq!(
        f.p.flush().await,
        Vec::<String>::new(),
        "NOTES.txt is not refused"
    );
    assert_eq!(f.fs.data("NOTES.txt").unwrap(), b"final");
    assert!(f.p.dirty().is_empty());

    // Still refused at the end: kept and named.
    f.fs.refuse("keep.txt", libc::EIO);
    f.write_local("keep.txt", b"k");
    let _ =
        f.p.notify(Notice::Created {
            rel: "keep.txt",
            dir: false,
        })
        .await;
    assert_eq!(f.p.flush().await, ["keep.txt"]);
    f.fs.allow("keep.txt");
    assert_eq!(f.p.flush().await, Vec::<String>::new());
    assert_eq!(f.fs.data("keep.txt").unwrap(), b"k");

    // Deleted after it failed: dropped.
    f.fs.refuse("gone.txt", libc::EIO);
    f.write_local("gone.txt", b"g");
    let _ =
        f.p.notify(Notice::Created {
            rel: "gone.txt",
            dir: false,
        })
        .await;
    f.p.notify(Notice::PreDelete { rel: "gone.txt" })
        .await
        .unwrap();
    assert!(f.p.dirty().is_empty());
    drop(f.dir);
}

#[tokio::test]
async fn fr_x8_projfs_detached_nothing_reaches_the_filesystem() {
    let f = fx();
    f.p.detach();
    let before = f.fs.calls();
    f.p.enum_start(3);
    f.p.enum_load(3, "", false, None).await.unwrap();
    assert_eq!(names(&f.p, 3, &all, 10).unwrap(), Vec::<String>::new());
    assert_eq!(
        f.p.placeholder("README.md").await.unwrap_err(),
        libc::ENOENT
    );
    f.p.notify(Notice::PreDelete { rel: "README.md" })
        .await
        .unwrap();
    f.p.notify(Notice::PreRename {
        from: "src",
        to: "x",
    })
    .await
    .unwrap();
    assert_eq!(f.fs.calls(), before);
    assert!(f.fs.get("README.md").is_some());
}

#[cfg(not(windows))]
#[test]
fn fr_x8_projfs_is_unsupported_off_windows() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mount");
    let e = Projection::start(FakeFs::new(), &root, rt.handle().clone())
        .err()
        .unwrap();
    assert_eq!(e.kind(), io::ErrorKind::Unsupported);
    assert!(!root.exists(), "nothing is created");
    assert!(!AVAILABLE);
}

/// A real projection: ProjFS must be on (`Enable-WindowsOptionalFeature -Online -FeatureName
/// Client-ProjFS`), as CI's Windows job turns it on.
#[cfg(windows)]
mod windows_projection {
    use super::*;

    struct Live {
        fs: Arc<FakeFs>,
        root: PathBuf,
        projection: Option<Projection>,
        rt: tokio::runtime::Runtime,
        _dir: tempfile::TempDir,
    }

    fn live() -> Live {
        let fs = FakeFs::new();
        fs.dir("src");
        fs.file("src/Main.rs", b"fn main() {}");
        fs.file("README.md", b"# proj");
        fs.link("docs", "src/Main.rs");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        let projection =
            Projection::start(fs.clone(), &root, rt.handle().clone()).expect("ProjFS is on");
        Live {
            fs,
            root,
            projection: Some(projection),
            rt,
            _dir: dir,
        }
    }

    impl Live {
        fn stop(&mut self) -> io::Result<()> {
            self.projection.take().unwrap().stop()
        }
    }

    #[test]
    fn fr_x8_projfs_windows_lists_reads_and_finds_names_case_insensitively() {
        let mut l = live();
        let mut names: Vec<String> = std::fs::read_dir(&l.root)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["README.md", "docs", "src"]);
        assert_eq!(
            std::fs::read(l.root.join("src").join("main.RS")).unwrap(),
            b"fn main() {}"
        );
        assert_eq!(
            std::fs::read_link(l.root.join("docs")).unwrap(),
            PathBuf::from("src\\Main.rs")
        );
        assert!(std::fs::metadata(l.root.join("nope")).is_err());
        l.stop().unwrap();
        assert!(!l.root.exists(), "the root is removed");
        assert!(
            l.fs.get("README.md").is_some(),
            "and nothing was deleted on the computer"
        );
    }

    /// Runs `script` in a separate PowerShell process and says whether it succeeded. The file
    /// operations of the write test come from another process, as an editor's or a shell's do:
    /// ProjFS calls the provider back for reads and listings of its own process (the test above),
    /// but its notifications (new file, overwritten, handle closed, delete, rename) were never
    /// delivered for I/O of the provider's process (run 46592698657), so an in-process write
    /// proves nothing about the mount.
    fn other_process(script: &str) -> bool {
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("$ErrorActionPreference = 'Stop'; {script}"),
            ])
            .status()
            .expect("start powershell")
            .success()
    }

    /// `path` as a single-quoted PowerShell string.
    fn ps(path: &std::path::Path) -> String {
        format!("'{}'", path.display().to_string().replace('\'', "''"))
    }

    /// A rename from another process the way `std::fs::rename` does it on Windows: `MoveFileExW`
    /// with `MOVEFILE_REPLACE_EXISTING` and no copy fallback (.NET's `File.Move` would copy and
    /// delete across volumes instead).
    fn rename_elsewhere(from: &std::path::Path, to: &std::path::Path) -> bool {
        other_process(&format!(
            "Add-Type -Namespace Ember -Name K -MemberDefinition '[DllImport(\"kernel32.dll\", CharSet = CharSet.Unicode, SetLastError = true)] public static extern bool MoveFileExW(string a, string b, int f);'; if (-not [Ember.K]::MoveFileExW({}, {}, 1)) {{ exit 1 }}",
            ps(from),
            ps(to)
        ))
    }

    fn write_elsewhere(path: &std::path::Path, text: &str) -> bool {
        other_process(&format!(
            "[IO.File]::WriteAllBytes({}, [Text.Encoding]::ASCII.GetBytes('{text}'))",
            ps(path)
        ))
    }

    /// Post-operation notifications (created, overwritten, handle closed) report what already
    /// happened and may reach the provider after the writing process returns, so wait for their
    /// effect for a bounded time.
    fn eventually(what: &str, ok: impl Fn() -> bool) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !ok() {
            assert!(
                std::time::Instant::now() < end,
                "{what} did not reach the computer"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn fr_x8_projfs_windows_writes_creates_renames_and_deletes_reach_the_computer() {
        let mut l = live();
        let new = l.root.join("new");
        assert!(write_elsewhere(&l.root.join("README.md"), "# changed"));
        eventually("README.md", || {
            l.fs.data("README.md").as_deref() == Some(b"# changed".as_slice())
        });
        assert!(other_process(&format!(
            "[IO.Directory]::CreateDirectory({}) | Out-Null",
            ps(&new)
        )));
        assert!(write_elsewhere(&new.join("a.txt"), "a"));
        eventually("new/a.txt", || {
            l.fs.data("new/a.txt").as_deref() == Some(b"a".as_slice())
        });
        // Rename and delete are pre-operation notifications: the provider has answered before
        // the other process's call returns.
        assert!(rename_elsewhere(&new.join("a.txt"), &new.join("b.txt")));
        assert!(l.fs.get("new/a.txt").is_none() && l.fs.data("new/b.txt").unwrap() == b"a");
        assert!(other_process(&format!(
            "[IO.File]::Delete({})",
            ps(&new.join("b.txt"))
        )));
        assert!(l.fs.get("new/b.txt").is_none());
        // A refused delete fails on Windows too.
        l.fs.refuse("src/Main.rs", libc::EACCES);
        assert!(!other_process(&format!(
            "[IO.File]::Delete({})",
            ps(&l.root.join("src").join("Main.rs"))
        )));
        assert!(l.root.join("src").join("Main.rs").exists());
        // Out of the root is another volume.
        let outside = l.root.parent().unwrap().join("out.md");
        assert!(!rename_elsewhere(&l.root.join("README.md"), &outside));
        l.stop().unwrap();
        assert!(!l.root.exists());
        assert_eq!(
            l.fs.data("README.md").unwrap(),
            b"# changed",
            "stopping deletes nothing on the computer"
        );
    }

    #[test]
    fn fr_x8_projfs_windows_a_leftover_root_is_discarded_without_touching_a_filesystem() {
        let mut l = live();
        let _ = std::fs::read(l.root.join("README.md")).unwrap();
        // Stop without clearing, as a crash would leave it.
        drop(l.projection.take());
        assert!(l.root.exists());
        discard(&l.root, l.rt.handle().clone()).unwrap();
        assert!(!l.root.exists());
        assert!(l.fs.get("README.md").is_some());
    }
}
