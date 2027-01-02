//! Installed web-screen apps on disk (SPEC `FR-L41.2`): writing an app's folder, record and OS
//! app-list entry, listing the apps and removing them.
//!
//! The texts come from [`crate::app_entry`]. Every function here takes the OS and the folders it
//! writes under ([`Place`]), so each OS's layout is written and removed in a temporary folder on
//! any OS; [`Place::current`] is the one part chosen with `cfg(target_os)`. The Windows `.lnk`
//! is written as bytes by [`shell_link`] (MS-SHLLINK), so it needs no COM.
//!
//! The record is written before the OS entry and names it, so an install cut off half way is
//! still removed in full by [`uninstall_app`].

use std::io;
use std::path::{Path, PathBuf};

use crate::app_entry::{
    desktop_entry, info_plist, mac_bundle, mac_launcher_script, os_entry_path, valid_id, windows_shortcut, InstallRecord,
    WindowsShortcut,
};
use crate::os::Os;

/// The OS an app is installed for and the folders its entry goes under: the user's home, and on
/// Windows `%APPDATA%`.
#[derive(Debug, Clone, Copy)]
pub struct Place<'a> {
    pub os: Os,
    pub home: &'a Path,
    pub appdata: Option<&'a Path>,
}

/// The home and `%APPDATA%` folders of this user, for a [`Place`] of this OS.
#[allow(clippy::needless_return)]
pub fn current_homes() -> io::Result<(PathBuf, Option<PathBuf>)> {
    let abs = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
    #[cfg(target_os = "windows")]
    {
        let appdata = abs("APPDATA").ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not set"))?;
        let home = abs("USERPROFILE").unwrap_or_default();
        return Ok((home, Some(appdata)));
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let home = abs("HOME").ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        return Ok((home, None));
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = abs;
        return Err(io::Error::new(io::ErrorKind::Unsupported, "this OS has no app list entry made here"));
    }
}

impl<'a> Place<'a> {
    /// This OS, with the folders of [`current_homes`].
    pub fn current(homes: &'a (PathBuf, Option<PathBuf>)) -> Place<'a> {
        Place { os: crate::os::current(), home: &homes.0, appdata: homes.1.as_deref() }
    }
}

/// An icon file for the app's folder: its plain file name (`icon.png`, `app.icns`, `icon.ico`)
/// and its bytes. macOS uses an `.icns`, Windows an `.ico`, Linux any image; another kind stays
/// in the app's folder and the entry shows the default icon.
#[derive(Debug, Clone, Copy)]
pub struct Icon<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
}

/// The app's folder under the apps folder (`<data dir>/ember/apps`).
pub fn app_dir_in(apps: &Path, id: &str) -> PathBuf {
    apps.join(id)
}

/// The record file of an app under the apps folder.
pub fn record_path_in(apps: &Path, id: &str) -> PathBuf {
    app_dir_in(apps, id).join("app.json")
}

/// Where a native app's program is, inside its folder.
pub fn program_path_in(apps: &Path, os: Os, id: &str) -> PathBuf {
    app_dir_in(apps, id).join(if os.is_windows() { "program.exe" } else { "program" })
}

/// Where an offline-page app's snapshot is unpacked, inside its folder.
pub fn snapshot_dir_in(apps: &Path, id: &str) -> PathBuf {
    app_dir_in(apps, id).join("snapshot")
}

fn invalid(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.into())
}

fn bad_data(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

fn ignore_missing(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Writes `content` through a temporary file beside `path`, with `mode` on Unix.
fn write_file(path: &Path, content: &[u8], #[allow(unused_variables)] mode: u32) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    }
    std::fs::rename(&tmp, path)
}

fn plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name != "app.json"
        && name != "snapshot"
        && name != "program"
        && name != "program.exe"
        && !name.chars().any(|c| c.is_control() || "/\\:*?\"<>|".contains(c))
}

fn has_ext(name: &str, ext: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case(ext))
}

/// The folder the OS entries of `place` go in: the one folder [`uninstall_app`] deletes in.
pub fn entry_dir(place: &Place<'_>) -> Option<PathBuf> {
    let probe = InstallRecord {
        id: "x".into(),
        screen: String::new(),
        mode: crate::app_entry::AppMode::OnlinePage,
        title: "x".into(),
        entry: None,
        icon: None,
        paths: vec![],
        port: None,
    };
    os_entry_path(place.os, place.home, place.appdata, &probe).and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Installs an app that opens in the web screen window `exe`: makes its folder under `apps` with the icon and, for an offline page, the
/// unpacked `snapshot` (a tar, [`unpack_snapshot`]), writes the record naming the OS entry,
/// then writes the entry, which starts `exe --app <id>`. `rec.icon` and `rec.paths` are set
/// here. An id or an entry already taken is `AlreadyExists`; on any failure what was written is
/// removed again. Returns the record as written.
pub fn install_app(
    apps: &Path,
    place: &Place<'_>,
    exe: &Path,
    rec: InstallRecord,
    icon: Option<Icon<'_>>,
    snapshot: Option<&[u8]>,
) -> io::Result<InstallRecord> {
    if rec.mode == crate::app_entry::AppMode::Native {
        return Err(invalid("a native app is installed with its program"));
    }
    let unpacked = snapshot_dir_in(apps, &rec.id);
    install(apps, place, exe, rec, icon, || snapshot.map_or(Ok(()), |tar| unpack_snapshot(tar, &unpacked)))
}

/// Installs a native app (`FR-L41.5`) as [`install_app`] does, with `program` in its folder as
/// what the OS entry starts.
pub fn install_program(
    apps: &Path,
    place: &Place<'_>,
    program: &[u8],
    rec: InstallRecord,
    icon: Option<Icon<'_>>,
) -> io::Result<InstallRecord> {
    if rec.mode != crate::app_entry::AppMode::Native {
        return Err(invalid("only a native app has a program of its own"));
    }
    let path = program_path_in(apps, place.os, &rec.id);
    install(apps, place, &path, rec, icon, || write_file(&path, program, 0o755))
}

/// Installs an app on a phone (`FR-L41.6` (5)): its folder and record as [`install_app`] writes them.
/// A phone has no OS entry of a file: the shortcut is asked of the home screen afterwards
/// ([`crate::home_screen`]), and the app is installed without it too.
pub fn install_on_phone(apps: &Path, rec: InstallRecord, icon: Option<Icon<'_>>, snapshot: Option<&[u8]>) -> io::Result<InstallRecord> {
    install_app(apps, &phone(), Path::new(""), rec, icon, snapshot)
}

/// Removes an app of a phone: its folder.
pub fn uninstall_on_phone(apps: &Path, id: &str) -> io::Result<()> {
    uninstall_app(apps, &phone(), id)
}

fn phone() -> Place<'static> {
    Place { os: Os::Android, home: Path::new(""), appdata: None }
}

fn install(
    apps: &Path,
    place: &Place<'_>,
    exe: &Path,
    mut rec: InstallRecord,
    icon: Option<Icon<'_>>,
    content: impl FnOnce() -> io::Result<()>,
) -> io::Result<InstallRecord> {
    if !valid_id(&rec.id) {
        return Err(invalid(format!("{:?} is not an app id", rec.id)));
    }
    if let Some(i) = icon {
        if !plain_file_name(i.name) {
            return Err(invalid(format!("{:?} is not an icon file name", i.name)));
        }
    }
    let entry = os_entry_path(place.os, place.home, place.appdata, &rec);
    if entry.is_none() && place.os != Os::Android {
        return Err(io::Error::new(io::ErrorKind::Unsupported, format!("{:?} has no app list entry made here", place.os)));
    }
    let dir = app_dir_in(apps, &rec.id);
    if std::fs::symlink_metadata(&dir).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("the app {} is installed already", rec.id)));
    }
    if let Some(entry) = entry.as_deref().filter(|e| std::fs::symlink_metadata(e).is_ok()) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is taken by another app", entry.display()),
        ));
    }
    std::fs::create_dir_all(apps)?;
    std::fs::create_dir(&dir)?;
    rec.icon = icon.map(|i| i.name.to_string());
    rec.paths = entry.iter().map(|e| e.to_string_lossy().into_owned()).collect();
    let written = (|| {
        if let Some(i) = icon {
            write_file(&dir.join(i.name), i.bytes, 0o644)?;
        }
        content()?;
        write_file(&record_path_in(apps, &rec.id), rec.to_json().as_bytes(), 0o644)?;
        match &entry {
            Some(entry) => write_entry(place, exe, &rec, &dir, entry, icon),
            None => Ok(()),
        }
    })();
    match written {
        Ok(()) => Ok(rec),
        Err(e) => {
            if let Some(entry) = &entry {
                let _ = remove_entry_path(entry);
            }
            let _ = ignore_missing(std::fs::remove_dir_all(&dir));
            Err(e)
        }
    }
}

fn write_entry(place: &Place<'_>, exe: &Path, rec: &InstallRecord, dir: &Path, entry: &Path, icon: Option<Icon<'_>>) -> io::Result<()> {
    match place.os {
        Os::MacOs => {
            let b = mac_bundle(entry);
            let icns = icon.filter(|i| has_ext(i.name, "icns"));
            if let Some(i) = icns {
                write_file(&b.icon, i.bytes, 0o644)?;
            }
            write_file(&b.info_plist, info_plist(rec, icns.is_some()).as_bytes(), 0o644)?;
            write_file(&b.launcher, mac_launcher_script(rec, exe).as_bytes(), 0o755)
        }
        Os::Windows => {
            let ico = icon.filter(|i| has_ext(i.name, "ico")).map(|i| dir.join(i.name));
            write_file(entry, &shell_link(&windows_shortcut(rec, exe, ico.as_deref())), 0o644)
        }
        Os::Linux => {
            let img = icon.map(|i| dir.join(i.name));
            write_file(entry, desktop_entry(rec, exe, img.as_deref()).as_bytes(), 0o644)
        }
        os => Err(io::Error::new(io::ErrorKind::Unsupported, format!("{os:?} has no app list entry made here"))),
    }
}

/// Keeps `port` in the record of the installed app `id` (`FR-L41.6` (4)).
pub fn keep_port(apps: &Path, id: &str, port: u16) -> io::Result<()> {
    if !valid_id(id) {
        return Err(invalid(format!("{id:?} is not an app id")));
    }
    let path = record_path_in(apps, id);
    let mut rec = InstallRecord::from_json(&std::fs::read_to_string(&path)?).map_err(|e| bad_data(format!("{}: {e:?}", path.display())))?;
    rec.port = Some(port);
    write_file(&path, rec.to_json().as_bytes(), 0o644)
}

/// Deletes a file or a folder (a macOS bundle); gone already is no error.
fn remove_entry_path(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => ignore_missing(std::fs::remove_dir_all(path)),
        Ok(_) => ignore_missing(std::fs::remove_file(path)),
    }
}

/// Removes an app: each path of its record, then its folder. A path already gone, or an app
/// with no folder, is no error. A record path that is not directly inside the OS entry folder
/// ([`entry_dir`]) is `InvalidData`, and then nothing is deleted, so a changed record cannot
/// delete other files. A folder with no readable record is removed on its own.
pub fn uninstall_app(apps: &Path, place: &Place<'_>, id: &str) -> io::Result<()> {
    if !valid_id(id) {
        return Err(invalid(format!("{id:?} is not an app id")));
    }
    let dir = app_dir_in(apps, id);
    let paths = match std::fs::read_to_string(record_path_in(apps, id)) {
        Ok(text) => InstallRecord::from_json(&text).map(|r| r.paths).unwrap_or_default(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e),
    };
    let allowed = entry_dir(place);
    let mut doomed = Vec::new();
    for p in &paths {
        let p = PathBuf::from(p);
        let inside = allowed.as_deref().is_some_and(|d| p.parent() == Some(d))
            && p.file_name().is_some_and(|n| n != "." && n != "..");
        if !inside {
            return Err(bad_data(format!("{} is not an app list entry", p.display())));
        }
        doomed.push(p);
    }
    for p in &doomed {
        remove_entry_path(p)?;
    }
    ignore_missing(std::fs::remove_dir_all(&dir))?;
    // The shared "Ember Apps" folder of macOS and Windows goes with its last app.
    if matches!(place.os, Os::MacOs | Os::Windows) {
        if let Some(d) = &allowed {
            let _ = std::fs::remove_dir(d);
        }
    }
    Ok(())
}

/// The installed apps: every folder under `apps` with a readable record whose id is the
/// folder's name, sorted by title, then id. No apps folder is an empty list.
pub fn list_apps(apps: &Path) -> Vec<InstallRecord> {
    let Ok(rd) = std::fs::read_dir(apps) else { return vec![] };
    let mut out: Vec<InstallRecord> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let text = std::fs::read_to_string(e.path().join("app.json")).ok()?;
            InstallRecord::from_json(&text).ok().filter(|r| r.id == name)
        })
        .collect();
    out.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
    out
}

// ---- The offline-page snapshot ----

/// The relative path of a tar entry as parts, or `None` when it would leave the folder: an
/// absolute path, a `..` part, or a part with `\` or `:` (a Windows separator or drive).
fn safe_parts(name: &str) -> Option<Vec<&str>> {
    if name.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.iter().any(|p| *p == ".." || p.contains('\\') || p.contains(':')) {
        return None;
    }
    Some(parts)
}

fn octal(field: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(field).ok()?;
    let s = s.trim_matches(|c: char| c == '\0' || c == ' ');
    if s.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(s, 8).ok()
}

fn cstr(field: &[u8]) -> &[u8] {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    &field[..end]
}

/// The `path` of a pax extended header body (`"<len> path=<value>\n"` records).
fn pax_path(body: &[u8]) -> Option<String> {
    let mut rest = body;
    let mut path = None;
    while !rest.is_empty() {
        let sp = rest.iter().position(|b| *b == b' ')?;
        let len: usize = std::str::from_utf8(&rest[..sp]).ok()?.parse().ok()?;
        if len <= sp + 1 || len > rest.len() {
            return None;
        }
        let rec = &rest[sp + 1..len];
        let rec = rec.strip_suffix(b"\n").unwrap_or(rec);
        if let Some(v) = rec.strip_prefix(b"path=") {
            path = Some(String::from_utf8(v.to_vec()).ok()?);
        }
        rest = &rest[len..];
    }
    path
}

/// Unpacks a snapshot tar (ustar with pax `path` records, as the server writes it, `FR-S21`
/// (4)) into `dest`: folders and regular files only; links and other kinds are skipped. A
/// damaged header, a body past the end, or a path that leaves `dest` is `InvalidData`; every
/// entry is checked before anything is written.
pub fn unpack_snapshot(tar: &[u8], dest: &Path) -> io::Result<()> {
    enum Item<'t> {
        Dir(Vec<&'t str>),
        File(Vec<&'t str>, &'t [u8]),
    }
    // First pass: parse and check every header. Names are owned (a pax record), so they are
    // kept and borrowed after.
    let mut names: Vec<String> = Vec::new();
    struct Raw {
        name: usize,
        kind: u8,
        start: usize,
        size: usize,
    }
    let mut raws = Vec::new();
    let mut at = 0usize;
    let mut next_name: Option<String> = None;
    loop {
        if at + 512 > tar.len() {
            return Err(bad_data("the snapshot ends inside a header"));
        }
        let h = &tar[at..at + 512];
        if h.iter().all(|b| *b == 0) {
            break;
        }
        let want = octal(&h[148..156]).ok_or_else(|| bad_data("a damaged tar header"))?;
        let sum: u64 = h.iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { *b as u64 }).sum();
        if sum != want {
            return Err(bad_data("a tar header checksum does not match"));
        }
        let size = octal(&h[124..136]).ok_or_else(|| bad_data("a damaged tar size"))? as usize;
        let start = at + 512;
        let end = start.checked_add(size).filter(|e| *e <= tar.len()).ok_or_else(|| bad_data("a tar entry runs past the end"))?;
        let kind = h[156];
        match kind {
            b'x' => {
                next_name = pax_path(&tar[start..end]).or(next_name);
            }
            b'g' => {}
            _ => {
                let name = match next_name.take() {
                    Some(n) => n,
                    None => {
                        let base = String::from_utf8_lossy(cstr(&h[0..100])).into_owned();
                        let prefix = if &h[257..262] == b"ustar" { String::from_utf8_lossy(cstr(&h[345..500])).into_owned() } else { String::new() };
                        if prefix.is_empty() { base } else { format!("{prefix}/{base}") }
                    }
                };
                if safe_parts(&name).is_none() {
                    return Err(bad_data(format!("{name:?} leaves the snapshot folder")));
                }
                names.push(name);
                raws.push(Raw { name: names.len() - 1, kind, start, size });
            }
        }
        at = start + size.div_ceil(512) * 512;
    }
    let mut items = Vec::new();
    for r in &raws {
        let parts = safe_parts(&names[r.name]).expect("checked above");
        match r.kind {
            b'5' => items.push(Item::Dir(parts)),
            b'0' | 0 | b'7' if !parts.is_empty() => items.push(Item::File(parts, &tar[r.start..r.start + r.size])),
            _ => {}
        }
    }
    std::fs::create_dir_all(dest)?;
    for item in items {
        match item {
            Item::Dir(parts) => std::fs::create_dir_all(parts.iter().fold(dest.to_path_buf(), |p, s| p.join(s)))?,
            Item::File(parts, body) => write_file(&parts.iter().fold(dest.to_path_buf(), |p, s| p.join(s)), body, 0o644)?,
        }
    }
    Ok(())
}

// ---- The Windows shell link (MS-SHLLINK) ----

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn string_data(out: &mut Vec<u8>, s: &str) {
    let w: Vec<u16> = wide(s).into_iter().take(u16::MAX as usize).collect();
    push_u16(out, w.len() as u16);
    for c in w {
        push_u16(out, c);
    }
}

/// The folder part of a Windows path, by its last `\` or `/` (a `Path` on another OS does not
/// split at `\`).
fn win_parent(path: &str) -> &str {
    match path.rfind(['\\', '/']) {
        Some(0) => &path[..1],
        Some(i) if i == 2 && path.as_bytes().get(1) == Some(&b':') => &path[..3],
        Some(i) => &path[..i],
        None => "",
    }
}

/// `{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}`, the format id of `PKEY_AppUserModel_ID` (pid 5).
const APP_USER_MODEL: [u8; 16] = [0x55, 0x28, 0x4C, 0x9F, 0x79, 0x9F, 0x39, 0x4B, 0xA8, 0xD0, 0xE1, 0xD4, 0x2D, 0xE1, 0xD5, 0xF3];

/// The bytes of a `.lnk` file for `sc` (MS-SHLLINK): the header, a LinkInfo with the target as
/// a local path (ANSI and Unicode), the name, working folder (the target's), arguments and
/// icon, and a property store holding the AppUserModelID.
pub fn shell_link(sc: &WindowsShortcut) -> Vec<u8> {
    const HAS_LINK_INFO: u32 = 0x2;
    const HAS_NAME: u32 = 0x4;
    const HAS_WORKING_DIR: u32 = 0x10;
    const HAS_ARGUMENTS: u32 = 0x20;
    const HAS_ICON_LOCATION: u32 = 0x40;
    const IS_UNICODE: u32 = 0x80;

    let target = sc.target.to_string_lossy().into_owned();
    let workdir = win_parent(&target).to_string();
    let icon = sc.icon.as_ref().map(|p| p.to_string_lossy().into_owned());

    let mut out = Vec::new();
    // ShellLinkHeader (76 bytes).
    push_u32(&mut out, 0x4C);
    out.extend_from_slice(&[0x01, 0x14, 0x02, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
    let mut flags = HAS_LINK_INFO | HAS_NAME | HAS_WORKING_DIR | HAS_ARGUMENTS | IS_UNICODE;
    if icon.is_some() {
        flags |= HAS_ICON_LOCATION;
    }
    push_u32(&mut out, flags);
    push_u32(&mut out, 0x20); // FILE_ATTRIBUTE_ARCHIVE
    out.extend_from_slice(&[0; 24]); // creation, access and write times
    push_u32(&mut out, 0); // file size
    push_u32(&mut out, 0); // icon index
    push_u32(&mut out, 1); // SW_SHOWNORMAL
    push_u16(&mut out, 0); // hot key
    out.extend_from_slice(&[0; 10]); // reserved
    debug_assert_eq!(out.len(), 0x4C);

    // LinkInfo, header 0x24 bytes so the Unicode path offsets are there.
    let mut volume = Vec::new();
    push_u32(&mut volume, 0x11);
    push_u32(&mut volume, 3); // DRIVE_FIXED
    push_u32(&mut volume, 0); // serial number
    push_u32(&mut volume, 0x10); // the label right after
    volume.push(0);
    let mut ansi: Vec<u8> = target.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).collect();
    ansi.push(0);
    let volume_off = 0x24usize;
    let base_off = volume_off + volume.len();
    let suffix_off = base_off + ansi.len();
    let mut base_uni_off = suffix_off + 1;
    let pad = base_uni_off % 2;
    base_uni_off += pad;
    let uni: Vec<u16> = wide(&target).into_iter().chain([0]).collect();
    let suffix_uni_off = base_uni_off + uni.len() * 2;
    let total = suffix_uni_off + 2;
    push_u32(&mut out, total as u32);
    push_u32(&mut out, 0x24);
    push_u32(&mut out, 1); // VolumeIDAndLocalBasePath
    push_u32(&mut out, volume_off as u32);
    push_u32(&mut out, base_off as u32);
    push_u32(&mut out, 0); // no network path
    push_u32(&mut out, suffix_off as u32);
    push_u32(&mut out, base_uni_off as u32);
    push_u32(&mut out, suffix_uni_off as u32);
    out.extend_from_slice(&volume);
    out.extend_from_slice(&ansi);
    out.push(0); // the empty common path suffix
    out.extend(std::iter::repeat_n(0u8, pad));
    for c in uni {
        push_u16(&mut out, c);
    }
    push_u16(&mut out, 0); // the empty Unicode suffix

    // StringData, in the order the format fixes.
    string_data(&mut out, &sc.description);
    string_data(&mut out, &workdir);
    string_data(&mut out, &sc.arguments);
    if let Some(i) = &icon {
        string_data(&mut out, i);
    }

    // PropertyStoreDataBlock with one serialized property storage.
    let value: Vec<u16> = wide(&sc.app_user_model_id).into_iter().chain([0]).collect();
    let mut typed = Vec::new();
    push_u16(&mut typed, 0x1F); // VT_LPWSTR
    push_u16(&mut typed, 0);
    push_u32(&mut typed, value.len() as u32);
    for c in &value {
        push_u16(&mut typed, *c);
    }
    while typed.len() % 4 != 0 {
        typed.push(0);
    }
    let mut storage = Vec::new();
    push_u32(&mut storage, (4 + 4 + 1 + typed.len()) as u32);
    push_u32(&mut storage, 5); // pid of PKEY_AppUserModel_ID
    storage.push(0);
    storage.extend_from_slice(&typed);
    push_u32(&mut storage, 0); // end of the values
    let mut store = Vec::new();
    push_u32(&mut store, (4 + 4 + 16 + storage.len()) as u32);
    push_u32(&mut store, 0x5350_5331); // "1SPS"
    store.extend_from_slice(&APP_USER_MODEL);
    store.extend_from_slice(&storage);
    push_u32(&mut store, 0); // end of the storages
    push_u32(&mut out, (8 + store.len()) as u32);
    push_u32(&mut out, 0xA000_0009);
    out.extend_from_slice(&store);
    push_u32(&mut out, 0); // TerminalBlock
    out
}
