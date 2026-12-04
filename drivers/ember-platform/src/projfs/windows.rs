//! The ProjFS calls (Windows). `ProjectedFSLib.dll` is loaded from System32 at the first
//! projection, so a Windows without the `Client-ProjFS` feature still runs everything else.
//!
//! Each callback runs on a ProjFS pool thread and blocks it on the tokio runtime for the
//! filesystem call (`Handle::block_on`); the filesystem bounds its calls, so every callback
//! returns. Written against windows-sys 0.61 (`Win32::Storage::ProjectedFileSystem`, types
//! only); **not compiled** by its author.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, OnceLock};

use tokio::runtime::Handle;
use windows_sys::core::{GUID, HRESULT, PCWSTR};
use windows_sys::Win32::Storage::ProjectedFileSystem::{
    PRJ_CALLBACKS, PRJ_CALLBACK_DATA, PRJ_CB_DATA_FLAG_ENUM_RESTART_SCAN,
    PRJ_DIR_ENTRY_BUFFER_HANDLE, PRJ_EXTENDED_INFO, PRJ_EXTENDED_INFO_0, PRJ_EXTENDED_INFO_0_0,
    PRJ_EXT_INFO_TYPE_SYMLINK, PRJ_FILE_BASIC_INFO, PRJ_FLAG_NONE,
    PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT, PRJ_NOTIFICATION,
    PRJ_NOTIFICATION_FILE_HANDLE_CLOSED_FILE_MODIFIED, PRJ_NOTIFICATION_FILE_OVERWRITTEN,
    PRJ_NOTIFICATION_FILE_RENAMED, PRJ_NOTIFICATION_MAPPING, PRJ_NOTIFICATION_NEW_FILE_CREATED,
    PRJ_NOTIFICATION_PARAMETERS, PRJ_NOTIFICATION_PRE_DELETE, PRJ_NOTIFICATION_PRE_RENAME,
    PRJ_NOTIFICATION_PRE_SET_HARDLINK, PRJ_NOTIFY_FILE_HANDLE_CLOSED_FILE_MODIFIED,
    PRJ_NOTIFY_FILE_OVERWRITTEN, PRJ_NOTIFY_FILE_RENAMED, PRJ_NOTIFY_NEW_FILE_CREATED,
    PRJ_NOTIFY_PRE_DELETE, PRJ_NOTIFY_PRE_RENAME, PRJ_NOTIFY_PRE_SET_HARDLINK, PRJ_NOTIFY_TYPES,
    PRJ_PLACEHOLDER_INFO, PRJ_PLACEHOLDER_VERSION_INFO, PRJ_STARTVIRTUALIZING_OPTIONS,
    PRJ_UPDATE_ALLOW_DIRTY_DATA, PRJ_UPDATE_ALLOW_DIRTY_METADATA, PRJ_UPDATE_ALLOW_READ_ONLY,
    PRJ_UPDATE_ALLOW_TOMBSTONE, PRJ_UPDATE_FAILURE_CAUSES, PRJ_UPDATE_TYPES,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

use super::{
    components, filetime_of_ms, hresult_from_win32, hresult_of, win32, Control, Entry, Fill,
    FillError, Notice, Provider, ENABLE_HINT,
};
use crate::vfs::{Attr, Filesystem, Kind};

const S_OK: HRESULT = 0;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

/// The notifications the provider takes, for the whole root.
const MASK: PRJ_NOTIFY_TYPES = PRJ_NOTIFY_NEW_FILE_CREATED
    | PRJ_NOTIFY_FILE_OVERWRITTEN
    | PRJ_NOTIFY_FILE_HANDLE_CLOSED_FILE_MODIFIED
    | PRJ_NOTIFY_PRE_DELETE
    | PRJ_NOTIFY_PRE_RENAME
    | PRJ_NOTIFY_FILE_RENAMED
    | PRJ_NOTIFY_PRE_SET_HARDLINK;

/// The `ProjectedFSLib.dll` functions this module calls.
struct Api {
    mark_root: unsafe extern "system" fn(
        PCWSTR,
        PCWSTR,
        *const PRJ_PLACEHOLDER_VERSION_INFO,
        *const GUID,
    ) -> HRESULT,
    start: unsafe extern "system" fn(
        PCWSTR,
        *const PRJ_CALLBACKS,
        *const c_void,
        *const PRJ_STARTVIRTUALIZING_OPTIONS,
        *mut PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT,
    ) -> HRESULT,
    stop: unsafe extern "system" fn(PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT),
    write_placeholder: unsafe extern "system" fn(
        PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT,
        PCWSTR,
        *const PRJ_PLACEHOLDER_INFO,
        u32,
        *const PRJ_EXTENDED_INFO,
    ) -> HRESULT,
    fill_entry: unsafe extern "system" fn(
        PRJ_DIR_ENTRY_BUFFER_HANDLE,
        PCWSTR,
        *const PRJ_FILE_BASIC_INFO,
        *const PRJ_EXTENDED_INFO,
    ) -> HRESULT,
    name_match: unsafe extern "system" fn(PCWSTR, PCWSTR) -> bool,
    alloc: unsafe extern "system" fn(PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT, usize) -> *mut c_void,
    free: unsafe extern "system" fn(*const c_void),
    write_data: unsafe extern "system" fn(
        PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT,
        *const GUID,
        *const c_void,
        u64,
        u32,
    ) -> HRESULT,
    delete: unsafe extern "system" fn(
        PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT,
        PCWSTR,
        PRJ_UPDATE_TYPES,
        *mut PRJ_UPDATE_FAILURE_CAUSES,
    ) -> HRESULT,
}

fn load() -> Result<Api, String> {
    let dll = wide("ProjectedFSLib.dll");
    // SAFETY: a NUL-terminated name; System32 only, so no other directory is searched.
    let lib = unsafe { LoadLibraryExW(dll.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if lib.is_null() {
        return Err(format!(
            "ProjFS is not turned on here (no ProjectedFSLib.dll); {ENABLE_HINT}"
        ));
    }
    macro_rules! sym {
        ($name:literal) => {{
            // SAFETY: a NUL-terminated name in a module that stays loaded for the process.
            match unsafe { GetProcAddress(lib, concat!($name, "\0").as_ptr()) } {
                // SAFETY: the field's type is the documented signature of this export.
                Some(f) => unsafe { std::mem::transmute(f) },
                None => {
                    return Err(format!(
                        "ProjectedFSLib.dll has no {}: the project mount needs Windows 10 version 2004 or Windows Server 2022",
                        $name
                    ))
                }
            }
        }};
    }
    Ok(Api {
        mark_root: sym!("PrjMarkDirectoryAsPlaceholder"),
        start: sym!("PrjStartVirtualizing"),
        stop: sym!("PrjStopVirtualizing"),
        write_placeholder: sym!("PrjWritePlaceholderInfo2"),
        fill_entry: sym!("PrjFillDirEntryBuffer2"),
        name_match: sym!("PrjFileNameMatch"),
        alloc: sym!("PrjAllocateAlignedBuffer"),
        free: sym!("PrjFreeAlignedBuffer"),
        write_data: sym!("PrjWriteFileData"),
        delete: sym!("PrjDeleteFile"),
    })
}

fn api() -> io::Result<&'static Api> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load)
        .as_ref()
        .map_err(|e| io::Error::new(io::ErrorKind::Unsupported, e.clone()))
}

/// Whether ProjFS can be used here.
pub fn check() -> io::Result<()> {
    api().map(drop)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// A NUL-terminated wide string from ProjFS; `None` for null or for invalid UTF-16.
///
/// # Safety
/// `p` is null or points to a NUL-terminated UTF-16 string valid for the call.
unsafe fn from_wide(p: PCWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut n = 0;
    // SAFETY: the caller's contract: NUL-terminated.
    unsafe {
        while *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(p, n)).ok()
    }
}

fn guid_key(g: &GUID) -> u128 {
    (u128::from(g.data1) << 96)
        | (u128::from(g.data2) << 80)
        | (u128::from(g.data3) << 64)
        | u128::from(u64::from_be_bytes(g.data4))
}

/// A fresh instance id for a new root (unique per process and time; ProjFS only compares it).
fn new_guid() -> GUID {
    use std::sync::atomic::{AtomicU32, Ordering};
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    GUID {
        data1: std::process::id(),
        data2: (seq & 0xFFFF) as u16,
        data3: 0x4000 | ((seq >> 16) & 0x0FFF) as u16,
        data4: (now.as_nanos() as u64).to_be_bytes(),
    }
}

fn basic_info(a: &Attr) -> PRJ_FILE_BASIC_INFO {
    let dir = a.kind == Kind::Dir;
    PRJ_FILE_BASIC_INFO {
        IsDirectory: dir,
        FileSize: if dir { 0 } else { a.size as i64 },
        CreationTime: filetime_of_ms(a.ctime_ms),
        LastAccessTime: filetime_of_ms(a.atime_ms),
        LastWriteTime: filetime_of_ms(a.mtime_ms),
        ChangeTime: filetime_of_ms(a.ctime_ms),
        FileAttributes: if dir {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        },
    }
}

fn symlink_info(target: &[u16]) -> PRJ_EXTENDED_INFO {
    PRJ_EXTENDED_INFO {
        InfoType: PRJ_EXT_INFO_TYPE_SYMLINK,
        NextInfoOffset: 0,
        Anonymous: PRJ_EXTENDED_INFO_0 {
            Symlink: PRJ_EXTENDED_INFO_0_0 {
                TargetName: target.as_ptr(),
            },
        },
    }
}

/// What every callback reaches through `InstanceContext`.
struct Ctx<F: Filesystem> {
    provider: Arc<Provider<F>>,
    rt: Handle,
    api: &'static Api,
    callbacks: PRJ_CALLBACKS,
}

/// # Safety
/// `data` is the callback data ProjFS passed, whose `InstanceContext` is a live `Ctx<F>`.
unsafe fn ctx<'a, F: Filesystem>(
    data: *const PRJ_CALLBACK_DATA,
) -> (&'a Ctx<F>, &'a PRJ_CALLBACK_DATA) {
    // SAFETY: the caller's contract; the Ctx outlives the virtualization instance.
    unsafe {
        let d = &*data;
        (&*(d.InstanceContext as *const Ctx<F>), d)
    }
}

unsafe extern "system" fn start_enum<F: Filesystem>(
    data: *const PRJ_CALLBACK_DATA,
    id: *const GUID,
) -> HRESULT {
    // SAFETY: ProjFS passes valid callback data and enumeration id.
    let (c, _) = unsafe { ctx::<F>(data) };
    c.provider.enum_start(guid_key(unsafe { &*id }));
    S_OK
}

unsafe extern "system" fn end_enum<F: Filesystem>(
    data: *const PRJ_CALLBACK_DATA,
    id: *const GUID,
) -> HRESULT {
    // SAFETY: as in `start_enum`.
    let (c, _) = unsafe { ctx::<F>(data) };
    c.provider.enum_end(guid_key(unsafe { &*id }));
    S_OK
}

unsafe extern "system" fn get_enum<F: Filesystem>(
    data: *const PRJ_CALLBACK_DATA,
    id: *const GUID,
    search: PCWSTR,
    buffer: PRJ_DIR_ENTRY_BUFFER_HANDLE,
) -> HRESULT {
    // SAFETY: ProjFS passes valid callback data, id and (possibly null) search expression.
    let (c, d) = unsafe { ctx::<F>(data) };
    let key = guid_key(unsafe { &*id });
    let Some(rel) = (unsafe { from_wide(d.FilePathName) }) else {
        return hresult_from_win32(win32::INVALID_PARAMETER);
    };
    let search = unsafe { from_wide(search) };
    let restart = d.Flags & PRJ_CB_DATA_FLAG_ENUM_RESTART_SCAN != 0;
    if let Err(e) =
        c.rt.block_on(c.provider.enum_load(key, &rel, restart, search.as_deref()))
    {
        return hresult_of(e);
    }
    let api = c.api;
    let matches = |name: &str, pattern: &str| {
        let (n, p) = (wide(name), wide(pattern));
        // SAFETY: two NUL-terminated wide strings.
        unsafe { (api.name_match)(n.as_ptr(), p.as_ptr()) }
    };
    let mut fill = |e: &Entry| {
        let name = wide(&e.name);
        let info = basic_info(&e.attr);
        let target = e.link.as_deref().map(wide);
        let ext = target.as_deref().map(symlink_info);
        let ext_ptr = ext
            .as_ref()
            .map_or(null(), |x| x as *const PRJ_EXTENDED_INFO);
        // SAFETY: the buffer handle of this callback, and strings and structs that live across the call.
        match unsafe { (api.fill_entry)(buffer, name.as_ptr(), &info, ext_ptr) } {
            S_OK => Fill::Added,
            hr if hr == hresult_from_win32(win32::INSUFFICIENT_BUFFER) => Fill::Full,
            _ => Fill::Skipped,
        }
    };
    match c.provider.enum_fill(key, &matches, &mut fill) {
        Ok(_) => S_OK,
        Err(FillError::BufferTooSmall) => hresult_from_win32(win32::INSUFFICIENT_BUFFER),
        Err(FillError::Unknown) => hresult_from_win32(win32::INVALID_PARAMETER),
    }
}

unsafe extern "system" fn get_placeholder<F: Filesystem>(
    data: *const PRJ_CALLBACK_DATA,
) -> HRESULT {
    // SAFETY: ProjFS passes valid callback data.
    let (c, d) = unsafe { ctx::<F>(data) };
    let Some(rel) = (unsafe { from_wide(d.FilePathName) }) else {
        return hresult_from_win32(win32::INVALID_PARAMETER);
    };
    let p = match c.rt.block_on(c.provider.placeholder(&rel)) {
        Ok(p) => p,
        Err(e) => return hresult_of(e),
    };
    let info = PRJ_PLACEHOLDER_INFO {
        FileBasicInfo: basic_info(&p.attr),
        ..Default::default()
    };
    // The filesystem's case, so the name on disk is the computer's.
    let path = wide(&p.path);
    let target = p.link.as_deref().map(wide);
    let ext = target.as_deref().map(symlink_info);
    let ext_ptr = ext
        .as_ref()
        .map_or(null(), |x| x as *const PRJ_EXTENDED_INFO);
    // SAFETY: this callback's context; strings and structs live across the call.
    unsafe {
        (c.api.write_placeholder)(
            d.NamespaceVirtualizationContext,
            path.as_ptr(),
            &info,
            std::mem::size_of::<PRJ_PLACEHOLDER_INFO>() as u32,
            ext_ptr,
        )
    }
}

unsafe extern "system" fn get_data<F: Filesystem>(
    data: *const PRJ_CALLBACK_DATA,
    offset: u64,
    length: u32,
) -> HRESULT {
    // SAFETY: ProjFS passes valid callback data.
    let (c, d) = unsafe { ctx::<F>(data) };
    let Some(rel) = (unsafe { from_wide(d.FilePathName) }) else {
        return hresult_from_win32(win32::INVALID_PARAMETER);
    };
    let (api, instance, stream) = (c.api, d.NamespaceVirtualizationContext, d.DataStreamId);
    let mut sink = |at: u64, bytes: &[u8]| -> Result<(), crate::vfs::Errno> {
        // SAFETY: an aligned buffer of this instance, filled and handed to ProjFS, then freed.
        unsafe {
            let buf = (api.alloc)(instance, bytes.len());
            if buf.is_null() {
                return Err(libc::ENOMEM);
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
            let hr = (api.write_data)(instance, &stream, buf, at, bytes.len() as u32);
            (api.free)(buf);
            if hr < 0 {
                Err(libc::EIO)
            } else {
                Ok(())
            }
        }
    };
    match c
        .rt
        .block_on(c.provider.read(&rel, offset, length, &mut sink))
    {
        Ok(()) => S_OK,
        Err(e) => hresult_of(e),
    }
}

unsafe extern "system" fn notify<F: Filesystem>(
    data: *const PRJ_CALLBACK_DATA,
    is_dir: bool,
    notification: PRJ_NOTIFICATION,
    destination: PCWSTR,
    _params: *mut PRJ_NOTIFICATION_PARAMETERS,
) -> HRESULT {
    // SAFETY: ProjFS passes valid callback data and a (possibly null) destination.
    let (c, d) = unsafe { ctx::<F>(data) };
    let rel = unsafe { from_wide(d.FilePathName) }.unwrap_or_default();
    let dest = unsafe { from_wide(destination) }.unwrap_or_default();
    let n = match notification {
        PRJ_NOTIFICATION_NEW_FILE_CREATED => Notice::Created {
            rel: &rel,
            dir: is_dir,
        },
        PRJ_NOTIFICATION_FILE_OVERWRITTEN => Notice::Overwritten { rel: &rel },
        PRJ_NOTIFICATION_FILE_HANDLE_CLOSED_FILE_MODIFIED if !is_dir => {
            Notice::Modified { rel: &rel }
        }
        PRJ_NOTIFICATION_PRE_DELETE => Notice::PreDelete { rel: &rel },
        PRJ_NOTIFICATION_PRE_RENAME => Notice::PreRename {
            from: &rel,
            to: &dest,
        },
        PRJ_NOTIFICATION_FILE_RENAMED => Notice::Renamed {
            from: &rel,
            to: &dest,
        },
        PRJ_NOTIFICATION_PRE_SET_HARDLINK => Notice::PreHardlink { rel: &rel },
        _ => return S_OK,
    };
    match c.rt.block_on(c.provider.notify(n)) {
        Ok(()) => S_OK,
        Err(e) => hresult_of(e),
    }
}

unsafe fn free_ctx<F: Filesystem>(p: *mut c_void) {
    // SAFETY: `p` came from `Box::into_raw` of a `Ctx<F>` and the instance has stopped.
    drop(unsafe { Box::from_raw(p as *mut Ctx<F>) });
}

/// Make the new, empty directory `root` a virtualization root.
pub fn mark(root: &Path) -> io::Result<()> {
    let api = api()?;
    let (w, id) = (wide_path(root), new_guid());
    // SAFETY: a NUL-terminated path; no target, no version info.
    let hr = unsafe { (api.mark_root)(w.as_ptr(), null(), null(), &id) };
    if hr < 0 {
        return Err(io::Error::other(format!(
            "PrjMarkDirectoryAsPlaceholder {}: 0x{hr:08x}",
            root.display()
        )));
    }
    Ok(())
}

/// A running virtualization instance.
pub struct Session {
    api: &'static Api,
    instance: PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT,
    ctx: *mut c_void,
    free: unsafe fn(*mut c_void),
    control: Arc<dyn Control>,
    root: PathBuf,
    rt: Handle,
    running: bool,
}

// SAFETY: the instance handle may be used from any thread (ProjFS calls it from its pool), and
// the context is only freed after the instance stopped.
unsafe impl Send for Session {}

/// Start projecting `provider` at `root` (already a virtualization root).
pub fn start<F: Filesystem>(
    provider: Arc<Provider<F>>,
    root: &Path,
    rt: Handle,
) -> io::Result<Session> {
    let api = api()?;
    let callbacks = PRJ_CALLBACKS {
        StartDirectoryEnumerationCallback: Some(start_enum::<F>),
        EndDirectoryEnumerationCallback: Some(end_enum::<F>),
        GetDirectoryEnumerationCallback: Some(get_enum::<F>),
        GetPlaceholderInfoCallback: Some(get_placeholder::<F>),
        GetFileDataCallback: Some(get_data::<F>),
        QueryFileNameCallback: None,
        NotificationCallback: Some(notify::<F>),
        CancelCommandCallback: None,
    };
    let control: Arc<dyn Control> = provider.clone();
    let ctx = Box::into_raw(Box::new(Ctx {
        provider,
        rt: rt.clone(),
        api,
        callbacks,
    }));
    let everywhere = wide("");
    let mut mappings = [PRJ_NOTIFICATION_MAPPING {
        NotificationBitMask: MASK,
        NotificationRoot: everywhere.as_ptr(),
    }];
    let options = PRJ_STARTVIRTUALIZING_OPTIONS {
        Flags: PRJ_FLAG_NONE,
        PoolThreadCount: 0,
        ConcurrentThreadCount: 0,
        NotificationMappings: mappings.as_mut_ptr(),
        NotificationMappingsCount: mappings.len() as u32,
    };
    let w = wide_path(root);
    let mut instance: PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT = null_mut();
    // SAFETY: the callbacks table and the context live in the boxed Ctx until `free_ctx`; the
    // options and strings live across the call.
    let hr = unsafe {
        (api.start)(
            w.as_ptr(),
            &(*ctx).callbacks,
            ctx as *const c_void,
            &options,
            &mut instance,
        )
    };
    if hr < 0 {
        // SAFETY: the instance never started, so no callback holds the context.
        unsafe { free_ctx::<F>(ctx as *mut c_void) };
        return Err(io::Error::other(format!(
            "PrjStartVirtualizing {}: 0x{hr:08x}",
            root.display()
        )));
    }
    Ok(Session {
        api,
        instance,
        ctx: ctx as *mut c_void,
        free: free_ctx::<F>,
        control,
        root: root.to_path_buf(),
        rt,
        running: true,
    })
}

impl Session {
    pub fn stop(mut self) -> io::Result<()> {
        let kept = self.rt.block_on(self.control.flush());
        if !kept.is_empty() {
            self.halt();
            return Err(io::Error::other(format!(
                "{} change(s) could not reach the computer; their local copies stay in {}: {}",
                kept.len(),
                self.root.display(),
                kept.join(", ")
            )));
        }
        self.control.detach();
        let left = self.clear();
        self.halt();
        match std::fs::remove_dir(&self.root) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io::Error::new(
                e.kind(),
                format!(
                    "{} could not be removed ({e}); left inside: {}",
                    self.root.display(),
                    left.join(", ")
                ),
            )),
        }
    }

    /// Delete everything on disk under the root, deepest first, while detached (so no delete
    /// reaches the filesystem), and the tombstones of earlier deletes. Returns what stayed.
    fn clear(&self) -> Vec<String> {
        fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let Ok(name) = e.file_name().into_string() else {
                    continue;
                };
                let child = if rel.is_empty() {
                    name
                } else {
                    format!("{rel}\\{name}")
                };
                if e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) {
                    walk(&e.path(), &child, out);
                }
                out.push(child);
            }
        }
        let mut paths = Vec::new();
        walk(&self.root, "", &mut paths);
        let mut tombstones = self.control.removed();
        tombstones.sort_by_key(|p| std::cmp::Reverse(components(p).count()));
        paths.extend(tombstones);
        let flags = PRJ_UPDATE_ALLOW_DIRTY_METADATA
            | PRJ_UPDATE_ALLOW_DIRTY_DATA
            | PRJ_UPDATE_ALLOW_TOMBSTONE
            | PRJ_UPDATE_ALLOW_READ_ONLY;
        let mut left = Vec::new();
        for rel in paths {
            let w = wide(&rel);
            let mut cause: PRJ_UPDATE_FAILURE_CAUSES = 0;
            // SAFETY: the running instance and a NUL-terminated relative path.
            let hr = unsafe { (self.api.delete)(self.instance, w.as_ptr(), flags, &mut cause) };
            if hr >= 0 {
                continue;
            }
            let path = components(&rel).fold(self.root.clone(), |p, c| p.join(c));
            let gone = match std::fs::symlink_metadata(&path) {
                Err(_) => true,
                Ok(m) if m.is_dir() => std::fs::remove_dir(&path).is_ok(),
                Ok(_) => std::fs::remove_file(&path).is_ok(),
            };
            if !gone {
                left.push(rel);
            }
        }
        left
    }

    fn halt(&mut self) {
        if !self.running {
            return;
        }
        self.running = false;
        // SAFETY: the running instance; this waits for callbacks in flight, after which no
        // callback holds the context, so it can be freed.
        unsafe {
            (self.api.stop)(self.instance);
            (self.free)(self.ctx);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.halt();
    }
}
