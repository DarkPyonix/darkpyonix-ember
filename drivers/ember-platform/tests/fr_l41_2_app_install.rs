//! SPEC FR-L41.2: writing an installed app's record and OS entry, listing the apps and removing
//! them, in temporary folders. Every OS's layout is written on any OS: the entry texts are
//! pure, and the files are plain files.

use std::io;
use std::path::{Path, PathBuf};

use ember_platform::app_entry::*;
use ember_platform::app_install::*;
use ember_platform::os::Os;

fn scratch() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(&root).unwrap()
}

struct Env {
    _dir: tempfile::TempDir,
    apps: PathBuf,
    home: PathBuf,
    appdata: PathBuf,
}

fn env() -> Env {
    let dir = scratch();
    let apps = dir.path().join("data/ember/apps");
    let home = dir.path().join("home");
    let appdata = dir.path().join("appdata");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&appdata).unwrap();
    Env { apps, home, appdata, _dir: dir }
}

impl Env {
    fn place(&self, os: Os) -> Place<'_> {
        Place { os, home: &self.home, appdata: Some(&self.appdata) }
    }
}

fn rec(id: &str, title: &str, mode: AppMode) -> InstallRecord {
    InstallRecord { id: id.into(), screen: "scr_01".into(), mode, title: title.into(), entry: None, icon: None, paths: vec![], port: None }
}

const EXE: &str = "/opt/Ember/ember-web-window";

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            out.push(e.path());
            if e.path().is_dir() {
                out.extend(files_under(&e.path()));
            }
        }
    }
    out
}

#[test]
fn install_lists_and_uninstall_removes_both_on_each_os() {
    for os in [Os::MacOs, Os::Windows, Os::Linux] {
        let e = env();
        let place = e.place(os);
        let r = install_app(&e.apps, &place, Path::new(EXE), rec("sales-board", "Sales Board", AppMode::OnlinePage), None, None)
            .unwrap_or_else(|err| panic!("{os:?}: {err}"));
        let entry = os_entry_path(os, &e.home, Some(&e.appdata), &r).unwrap();
        assert_eq!(r.paths, vec![entry.to_string_lossy().into_owned()], "{os:?}: the record names its OS entry");
        assert!(entry.exists(), "{os:?}: {entry:?}");

        // The record on disk is the one returned, and the list shows it.
        let on_disk = std::fs::read_to_string(record_path_in(&e.apps, "sales-board")).unwrap();
        assert_eq!(InstallRecord::from_json(&on_disk).unwrap(), r);
        assert_eq!(list_apps(&e.apps), vec![r.clone()]);

        match os {
            Os::MacOs => {
                let b = mac_bundle(&entry);
                let plist = std::fs::read_to_string(&b.info_plist).unwrap();
                assert!(plist.contains("dev.darkpyonix.ember.app.sales-board"));
                assert!(!plist.contains("CFBundleIconFile"), "no icon was given");
                let script = std::fs::read_to_string(&b.launcher).unwrap();
                assert_eq!(script, "#!/bin/sh\nexec '/opt/Ember/ember-web-window' '--app' 'sales-board'\n");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = std::fs::metadata(&b.launcher).unwrap().permissions().mode();
                    assert_eq!(mode & 0o777, 0o755, "the launcher is executable");
                }
            }
            Os::Windows => {
                let bytes = std::fs::read(&entry).unwrap();
                assert_eq!(&bytes[..4], &[0x4C, 0, 0, 0], "a shell link header");
                assert!(contains(&bytes, &utf16("--app sales-board")));
                assert!(contains(&bytes, &utf16("dev.darkpyonix.ember.app.sales-board")));
            }
            Os::Linux => {
                let text = std::fs::read_to_string(&entry).unwrap();
                assert!(text.contains("Exec=/opt/Ember/ember-web-window --app sales-board\n"), "{text}");
            }
            _ => unreachable!(),
        }

        uninstall_app(&e.apps, &place, "sales-board").unwrap();
        assert!(!entry.exists(), "{os:?}: the OS entry is gone");
        assert!(!e.apps.join("sales-board").exists(), "{os:?}: the app's folder is gone");
        assert!(list_apps(&e.apps).is_empty());
        let left: Vec<_> = files_under(&e.home).into_iter().chain(files_under(&e.appdata)).filter(|p| p.is_file()).collect();
        assert!(left.is_empty(), "{os:?}: no file is left: {left:?}");
        if matches!(os, Os::MacOs | Os::Windows) {
            assert!(!entry.parent().unwrap().exists(), "{os:?}: the empty Ember Apps folder goes too");
        }
    }
}

#[test]
fn icons_go_where_each_os_reads_them() {
    let e = env();
    let r = install_app(
        &e.apps,
        &e.place(Os::MacOs),
        Path::new(EXE),
        rec("a1", "A", AppMode::OnlinePage),
        Some(Icon { name: "app.icns", bytes: b"icns" }),
        None,
    )
    .unwrap();
    assert_eq!(r.icon.as_deref(), Some("app.icns"));
    assert_eq!(std::fs::read(e.apps.join("a1/app.icns")).unwrap(), b"icns");
    let b = mac_bundle(&os_entry_path(Os::MacOs, &e.home, None, &r).unwrap());
    assert_eq!(std::fs::read(&b.icon).unwrap(), b"icns");
    assert!(std::fs::read_to_string(&b.info_plist).unwrap().contains("CFBundleIconFile"));

    // A PNG is no macOS bundle icon, but Linux shows it.
    let e = env();
    let r = install_app(
        &e.apps,
        &e.place(Os::Linux),
        Path::new(EXE),
        rec("a2", "B", AppMode::OnlinePage),
        Some(Icon { name: "icon.png", bytes: b"png" }),
        None,
    )
    .unwrap();
    let text = std::fs::read_to_string(os_entry_path(Os::Linux, &e.home, None, &r).unwrap()).unwrap();
    let icon = e.apps.join("a2/icon.png");
    assert!(text.contains(&format!("Icon={}\n", icon.display())), "{text}");

    // An icon name that is not a plain file name is refused before anything is written.
    let e = env();
    let err = install_app(
        &e.apps,
        &e.place(Os::Linux),
        Path::new(EXE),
        rec("a3", "C", AppMode::OnlinePage),
        Some(Icon { name: "../x.png", bytes: b"png" }),
        None,
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(!e.apps.join("a3").exists());
}

#[test]
fn a_taken_id_or_entry_is_refused_and_the_first_app_stays() {
    for os in [Os::MacOs, Os::Windows, Os::Linux] {
        let e = env();
        let place = e.place(os);
        let first = install_app(&e.apps, &place, Path::new(EXE), rec("one", "Board", AppMode::OnlinePage), None, None).unwrap();
        let err = install_app(&e.apps, &place, Path::new(EXE), rec("one", "Other", AppMode::OnlinePage), None, None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{os:?}: same id");
        if matches!(os, Os::MacOs | Os::Windows) {
            // The entry is named by the title there, so a second app of the same title would
            // take the first one's entry.
            let err = install_app(&e.apps, &place, Path::new(EXE), rec("two", "Board", AppMode::OnlinePage), None, None).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{os:?}: same entry");
            assert!(!e.apps.join("two").exists(), "{os:?}: nothing of the refused app is left");
        }
        assert_eq!(list_apps(&e.apps), vec![first.clone()]);
        assert!(os_entry_path(os, &e.home, Some(&e.appdata), &first).unwrap().exists());
    }
}

#[test]
fn a_bad_id_is_refused() {
    let e = env();
    let err = install_app(&e.apps, &e.place(Os::Linux), Path::new(EXE), rec("../x", "X", AppMode::OnlinePage), None, None)
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(uninstall_app(&e.apps, &e.place(Os::Linux), "../x").unwrap_err().kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn uninstall_of_a_path_already_gone_is_no_error() {
    let e = env();
    let place = e.place(Os::Linux);
    let r = install_app(&e.apps, &place, Path::new(EXE), rec("g", "G", AppMode::OnlinePage), None, None).unwrap();
    std::fs::remove_file(&r.paths[0]).unwrap();
    uninstall_app(&e.apps, &place, "g").unwrap();
    assert!(!e.apps.join("g").exists());
    // An app that is not there at all is no error either.
    uninstall_app(&e.apps, &place, "g").unwrap();
}

#[test]
fn uninstall_refuses_a_record_path_outside_the_entry_folder() {
    let e = env();
    let place = e.place(Os::Linux);
    let mut r = install_app(&e.apps, &place, Path::new(EXE), rec("evil", "E", AppMode::OnlinePage), None, None).unwrap();
    let victim = e.home.join("keep.txt");
    std::fs::write(&victim, "keep").unwrap();
    r.paths.push(victim.to_string_lossy().into_owned());
    std::fs::write(record_path_in(&e.apps, "evil"), r.to_json()).unwrap();

    let err = uninstall_app(&e.apps, &place, "evil").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(victim.exists(), "a path outside the OS entry folder is never deleted");
    assert!(Path::new(&r.paths[0]).exists(), "nothing is deleted when one path is refused");
    assert!(e.apps.join("evil").exists());
}

#[test]
fn list_skips_folders_without_a_readable_record() {
    let e = env();
    let place = e.place(Os::Linux);
    let b = install_app(&e.apps, &place, Path::new(EXE), rec("b", "Beta", AppMode::OnlinePage), None, None).unwrap();
    let a = install_app(&e.apps, &place, Path::new(EXE), rec("a", "Alpha", AppMode::OnlinePage), None, None).unwrap();
    std::fs::create_dir_all(e.apps.join("empty")).unwrap();
    std::fs::create_dir_all(e.apps.join("broken")).unwrap();
    std::fs::write(e.apps.join("broken/app.json"), "{").unwrap();
    // A record copied under another folder's name does not list: the id names the folder.
    std::fs::create_dir_all(e.apps.join("copy")).unwrap();
    std::fs::write(e.apps.join("copy/app.json"), a.to_json()).unwrap();
    std::fs::write(e.apps.join("stray.json"), "{}").unwrap();
    assert_eq!(list_apps(&e.apps), vec![a, b], "sorted by title");
    assert!(list_apps(&e.dir_missing()).is_empty());
}

impl Env {
    fn dir_missing(&self) -> PathBuf {
        self.apps.join("no-such-folder")
    }
}

#[test]
fn an_offline_app_carries_its_snapshot() {
    let e = env();
    let mut tar = TarBuilder::default();
    tar.dir("assets");
    tar.file("index.html", b"<h1>hi</h1>");
    tar.file("assets/app.js", b"go()");
    let r = install_app(
        &e.apps,
        &e.place(Os::Linux),
        Path::new(EXE),
        rec("off", "Off", AppMode::OfflinePage),
        None,
        Some(&tar.finish()),
    )
    .unwrap();
    let snap = snapshot_dir_in(&e.apps, &r.id);
    assert_eq!(std::fs::read(snap.join("index.html")).unwrap(), b"<h1>hi</h1>");
    assert_eq!(std::fs::read(snap.join("assets/app.js")).unwrap(), b"go()");
    uninstall_app(&e.apps, &e.place(Os::Linux), "off").unwrap();
    assert!(!snap.exists());
}

#[test]
fn a_bad_snapshot_leaves_nothing_behind() {
    let e = env();
    let mut tar = TarBuilder::default();
    tar.file("../escape.html", b"x");
    let err = install_app(
        &e.apps,
        &e.place(Os::Linux),
        Path::new(EXE),
        rec("bad", "Bad", AppMode::OfflinePage),
        None,
        Some(&tar.finish()),
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(!e.apps.join("bad").exists());
    assert!(!e.apps.join("escape.html").exists());
    let linux_entry = e.home.join(".local/share/applications/dev.darkpyonix.ember.app.bad.desktop");
    assert!(!linux_entry.exists());
}

#[test]
fn snapshot_unpacking_reads_ustar_and_pax_and_refuses_escapes() {
    let dir = scratch();
    let long = format!("{}/page.html", "d".repeat(120));
    let mut tar = TarBuilder::default();
    tar.dir("a");
    tar.file("a/b.css", b"body{}");
    tar.file(&long, b"long");
    tar.link("a/link", "/etc/passwd");
    unpack_snapshot(&tar.finish(), dir.path()).unwrap();
    assert_eq!(std::fs::read(dir.path().join("a/b.css")).unwrap(), b"body{}");
    assert_eq!(std::fs::read(dir.path().join(&long)).unwrap(), b"long");
    assert!(std::fs::symlink_metadata(dir.path().join("a/link")).is_err(), "links are not unpacked");

    for bad in ["../x", "/abs", "a/../../x", "c:\\x", "a\\..\\x"] {
        let d = scratch();
        let mut tar = TarBuilder::default();
        tar.file(bad, b"x");
        let err = unpack_snapshot(&tar.finish(), &d.path().join("in")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{bad}");
    }

    // A damaged header is refused.
    let mut tar = TarBuilder::default();
    tar.file("x", b"x");
    let mut bytes = tar.finish();
    bytes[0] = b'y';
    assert_eq!(unpack_snapshot(&bytes, &scratch().path().join("in")).unwrap_err().kind(), io::ErrorKind::InvalidData);
    // A body that runs past the end is refused.
    let mut tar = TarBuilder::default();
    tar.file("x", &[7u8; 600]);
    let bytes = tar.finish();
    assert_eq!(unpack_snapshot(&bytes[..700], &scratch().path().join("in")).unwrap_err().kind(), io::ErrorKind::InvalidData);
}

#[test]
fn shell_link_bytes_hold_the_target_arguments_and_app_id() {
    let r = rec("sales-board", "Sales 보드", AppMode::OnlinePage);
    let sc = windows_shortcut(&r, Path::new(r"C:\Users\김\Ember\ember-web-window.exe"), Some(Path::new(r"C:\d\icon.ico")));
    let b = shell_link(&sc);
    // ShellLinkHeader: size, the CLSID 00021401-0000-0000-C000-000000000046.
    assert_eq!(u32le(&b, 0), 0x4C);
    assert_eq!(&b[4..20], &[0x01, 0x14, 0x02, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
    let flags = u32le(&b, 20);
    for (bit, name) in [(0x2, "HasLinkInfo"), (0x4, "HasName"), (0x10, "HasWorkingDir"), (0x20, "HasArguments"), (0x40, "HasIconLocation"), (0x80, "IsUnicode")] {
        assert!(flags & bit != 0, "{name}");
    }
    assert_eq!(u32le(&b, 60), 1, "SW_SHOWNORMAL");
    // LinkInfo right after the header (no IDList): VolumeIDAndLocalBasePath, Unicode offsets.
    let li = 0x4C;
    let li_size = u32le(&b, li) as usize;
    assert_eq!(u32le(&b, li + 4), 0x24);
    assert_eq!(u32le(&b, li + 8), 1);
    let uni = li + u32le(&b, li + 28) as usize;
    let target = utf16(r"C:\Users\김\Ember\ember-web-window.exe");
    assert_eq!(&b[uni..uni + target.len()], &target[..]);
    // StringData follows LinkInfo: NAME, WORKING_DIR, ARGUMENTS, ICON_LOCATION, each counted.
    let mut at = li + li_size;
    let mut strings = Vec::new();
    for _ in 0..4 {
        let n = u16::from_le_bytes([b[at], b[at + 1]]) as usize;
        let units: Vec<u16> = (0..n).map(|i| u16::from_le_bytes([b[at + 2 + 2 * i], b[at + 3 + 2 * i]])).collect();
        strings.push(String::from_utf16(&units).unwrap());
        at += 2 + 2 * n;
    }
    assert_eq!(strings, vec!["Sales 보드".to_string(), r"C:\Users\김\Ember".into(), "--app sales-board".into(), r"C:\d\icon.ico".into()]);
    // ExtraData: a PropertyStoreDataBlock with PKEY_AppUserModel_ID, then the terminal block.
    assert_eq!(u32le(&b, at + 4), 0xA000_0009);
    let block = u32le(&b, at) as usize;
    let store = &b[at..at + block];
    assert!(contains(store, &[0x55, 0x28, 0x4C, 0x9F, 0x79, 0x9F, 0x39, 0x4B, 0xA8, 0xD0, 0xE1, 0xD4, 0x2D, 0xE1, 0xD5, 0xF3]));
    assert!(contains(store, &utf16("dev.darkpyonix.ember.app.sales-board")));
    assert_eq!(&b[at + block..], &[0, 0, 0, 0], "the terminal block ends the file");

    // No icon: no HasIconLocation and three strings.
    let sc = windows_shortcut(&r, Path::new(r"C:\E\w.exe"), None);
    assert_eq!(u32le(&shell_link(&sc), 20) & 0x40, 0);
}

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// A ustar writer like the server's snapshot (`ember-server` `api/web/tar.rs`): a pax `path`
/// record for a name over 100 bytes.
#[derive(Default)]
struct TarBuilder {
    data: Vec<u8>,
}

impl TarBuilder {
    fn dir(&mut self, path: &str) {
        self.entry(&format!("{path}/"), b'5', &[], "");
    }
    fn file(&mut self, path: &str, content: &[u8]) {
        self.entry(path, b'0', content, "");
    }
    fn link(&mut self, path: &str, target: &str) {
        self.entry(path, b'2', &[], target);
    }
    fn finish(mut self) -> Vec<u8> {
        self.data.extend_from_slice(&[0; 1024]);
        self.data
    }
    fn entry(&mut self, path: &str, kind: u8, content: &[u8], link: &str) {
        if path.len() > 100 {
            let body = format!("path={path}\n");
            let mut len = body.len() + 2;
            while format!("{len} {body}").len() != len {
                len += 1;
            }
            let rec = format!("{len} {body}");
            self.header("PaxHeader", b'x', rec.len() as u64, "");
            self.body(rec.as_bytes());
        }
        let name = &path[..path.len().min(100)];
        self.header(name, kind, content.len() as u64, link);
        self.body(content);
    }
    fn header(&mut self, name: &str, kind: u8, size: u64, link: &str) {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000644");
        h[108..115].copy_from_slice(b"0000000");
        h[116..123].copy_from_slice(b"0000000");
        h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        h[136..147].copy_from_slice(b"00000000000");
        h[148..156].copy_from_slice(b"        ");
        h[156] = kind;
        h[157..157 + link.len()].copy_from_slice(link.as_bytes());
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        let sum: u32 = h.iter().map(|b| *b as u32).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        self.data.extend_from_slice(&h);
    }
    fn body(&mut self, content: &[u8]) {
        self.data.extend_from_slice(content);
        let pad = (512 - content.len() % 512) % 512;
        self.data.extend(std::iter::repeat_n(0u8, pad));
    }
}

/// SPEC FR-L41.5 (5): a native app's program is in its folder, its OS entry starts that program
/// with no argument, and removing the app removes it.
#[test]
fn fr_l41_5_a_native_app_starts_its_own_program() {
    for os in [Os::MacOs, Os::Windows, Os::Linux] {
        let e = env();
        let place = e.place(os);
        let r = install_program(&e.apps, &place, b"program", rec("board", "Board", AppMode::Native), None).unwrap();
        let program = program_path_in(&e.apps, os, "board");
        assert_eq!(std::fs::read(&program).unwrap(), b"program");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&program).unwrap().permissions().mode() & 0o777, 0o755);
        }
        assert!(r.args().is_empty());
        let entry = os_entry_path(os, &e.home, Some(&e.appdata), &r).unwrap();
        let at = program.to_string_lossy();
        match os {
            Os::MacOs => {
                let script = std::fs::read_to_string(mac_bundle(&entry).launcher).unwrap();
                assert!(script.contains(&*at) && !script.contains("--app"), "{script}");
            }
            Os::Windows => {
                let bytes = std::fs::read(&entry).unwrap();
                assert!(contains(&bytes, &utf16(&at)) && !contains(&bytes, &utf16("--app")));
            }
            _ => {
                let text = std::fs::read_to_string(&entry).unwrap();
                assert!(text.contains(&*at) && !text.contains("--app"), "{text}");
            }
        }
        uninstall_app(&e.apps, &place, "board").unwrap();
        assert!(!program.exists() && !entry.exists(), "{os:?}");
    }
    // Each kind of app has its own install.
    let e = env();
    let place = e.place(Os::Linux);
    assert!(install_app(&e.apps, &place, Path::new(EXE), rec("n", "N", AppMode::Native), None, None).is_err());
    assert!(install_program(&e.apps, &place, b"p", rec("o", "O", AppMode::OnlinePage), None).is_err());
    assert!(list_apps(&e.apps).is_empty());
}

/// SPEC FR-L41.6 (4): a phone's app keeps the port of its page in its record.
#[test]
fn fr_l41_6_the_record_keeps_the_port() {
    let e = env();
    let first = install_app(&e.apps, &e.place(Os::Linux), Path::new(EXE), rec("one", "One", AppMode::OnlinePage), None, None).unwrap();
    assert_eq!(first.port, None);
    keep_port(&e.apps, "one", 20_123).unwrap();
    assert_eq!(list_apps(&e.apps), vec![InstallRecord { port: Some(20_123), ..first }]);
    assert_eq!(keep_port(&e.apps, "none", 20_123).unwrap_err().kind(), io::ErrorKind::NotFound);
    assert_eq!(keep_port(&e.apps, "../one", 20_123).unwrap_err().kind(), io::ErrorKind::InvalidInput);
}
