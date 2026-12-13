//! The ACEs of the Windows sandbox: an inheritable allow-write ACE for a writable root's
//! capability SID, an inheritable deny-write ACE on a read-only path inside it, and for the
//! elevated backend the sandbox accounts' allow-read and deny-read ACEs and their removal.
//! Adapted from codex-rs `windows-sandbox-rs` `acl.rs` at rust-v0.167.0 (Apache-2.0,
//! <https://github.com/openai/codex>): `ensure_allow_write_aces`, `ensure_allow_mask_aces`,
//! `dacl_allow_mask_needs_refresh`, `add_deny_write_ace`, `add_deny_read_ace`,
//! `dacl_has_write_deny_for_sid`, `dacl_has_read_deny_for_sid` and `revoke_ace`.

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    GetSecurityInfo, SetEntriesInAclW, SetSecurityInfo, DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE,
    SET_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    AclSizeInformation, DeleteAce, EqualSid, GetAce, GetAclInformation, MapGenericMask, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION, GENERIC_MAPPING, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ALL_ACCESS, FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_EXECUTE,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
    FILE_WRITE_DATA, FILE_WRITE_EA, READ_CONTROL, WRITE_DAC,
};

const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const INHERIT_ONLY_ACE: u8 = 0x08;
const INHERITED_ACE: u8 = 0x10;
const GENERIC_WRITE_MASK: u32 = 0x4000_0000;
const GENERIC_READ_MASK: u32 = 0x8000_0000;

/// What a sandbox account may do on a path it may read (codex-rs `ensure_allow_mask_aces` with
/// read and execute).
const READ_ALLOW_MASK: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;

/// What a capability SID may do on the null device (codex-rs `allow_null_device`).
const NULL_DEVICE_MASK: u32 = FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE;

/// The null device, `NUL`.
const NULL_DEVICE: &str = r"\\.\NUL";

/// codex-rs `DenyAceKind::Read`.
const DENY_READ_MASK: u32 = FILE_GENERIC_READ | GENERIC_READ_MASK;

/// codex-rs `WRITE_ALLOW_MASK`: `DELETE` on each inheriting descendant instead of
/// `FILE_DELETE_CHILD` on its parent, which would bypass a deny-write ACE on a child.
const WRITE_ALLOW_MASK: u32 = FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE;

/// codex-rs `DenyAceKind::Write`.
const DENY_WRITE_MASK: u32 = FILE_GENERIC_WRITE
    | FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | GENERIC_WRITE_MASK
    | DELETE
    | FILE_DELETE_CHILD;

fn win32(code: u32, what: &str, path: &Path) -> io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::new(io::Error::from_raw_os_error(code as i32).kind(), format!("{what} {}: error {code}", path.display())))
    }
}

/// The DACL of an open file and the descriptor that owns it (freed on drop).
struct Dacl {
    acl: *mut ACL,
    descriptor: *mut c_void,
}

impl Drop for Dacl {
    fn drop(&mut self) {
        if !self.descriptor.is_null() {
            // SAFETY: allocated by GetSecurityInfo.
            unsafe { LocalFree(self.descriptor as HLOCAL) };
        }
    }
}

fn open(path: &Path, access: u32) -> io::Result<std::fs::File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

fn read_dacl(file: &std::fs::File, path: &Path) -> io::Result<Dacl> {
    let mut dacl = Dacl { acl: std::ptr::null_mut(), descriptor: std::ptr::null_mut() };
    // SAFETY: a file handle with READ_CONTROL and out pointers.
    let code = unsafe {
        GetSecurityInfo(
            file.as_raw_handle() as _,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl.acl,
            std::ptr::null_mut(),
            &mut dacl.descriptor,
        )
    };
    win32(code, "read the ACL of", path)?;
    Ok(dacl)
}

/// Each ACE of `acl` with its header, mask and SID.
///
/// # Safety
/// `acl` must be null or a valid ACL that outlives the returned values.
unsafe fn aces(acl: *mut ACL) -> Vec<(ACE_HEADER, u32, *mut c_void)> {
    if acl.is_null() {
        return Vec::new();
    }
    let mut info: ACL_SIZE_INFORMATION = std::mem::zeroed();
    if GetAclInformation(acl, (&mut info as *mut ACL_SIZE_INFORMATION).cast(), std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32, AclSizeInformation) == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..info.AceCount {
        let mut ace: *mut c_void = std::ptr::null_mut();
        if GetAce(acl, i, &mut ace) == 0 {
            continue;
        }
        let header = *(ace as *const ACE_HEADER);
        // ACCESS_ALLOWED_ACE and ACCESS_DENIED_ACE share the layout: header, mask, SID.
        let allowed = &*(ace as *const ACCESS_ALLOWED_ACE);
        let sid = std::ptr::addr_of!(allowed.SidStart) as *mut c_void;
        out.push((header, allowed.Mask, sid));
    }
    out
}

fn generic_mapped(mut mask: u32) -> u32 {
    let mapping = GENERIC_MAPPING {
        GenericRead: FILE_GENERIC_READ,
        GenericWrite: FILE_GENERIC_WRITE,
        GenericExecute: FILE_GENERIC_EXECUTE,
        GenericAll: FILE_ALL_ACCESS,
    };
    // SAFETY: plain value conversion.
    unsafe { MapGenericMask(&mut mask, &mapping) };
    mask
}

/// codex-rs `dacl_allow_mask_needs_refresh`: no effective allow ACE for `sid` has every bit of
/// `wanted`, or an explicit one still grants `FILE_DELETE_CHILD`.
unsafe fn allow_needs_refresh(acl: *mut ACL, sid: *mut c_void, wanted: u32) -> bool {
    let list = aces(acl);
    let full = list.iter().any(|(h, mask, s)| {
        h.AceType == ACCESS_ALLOWED_ACE_TYPE
            && h.AceFlags & INHERIT_ONLY_ACE == 0
            && EqualSid(*s, sid) != 0
            && generic_mapped(*mask) & wanted == wanted
    });
    let stale = list.iter().any(|(h, mask, s)| {
        h.AceType == ACCESS_ALLOWED_ACE_TYPE
            && h.AceFlags & (INHERIT_ONLY_ACE | INHERITED_ACE) == 0
            && EqualSid(*s, sid) != 0
            && generic_mapped(*mask) & FILE_DELETE_CHILD != 0
    });
    !full || stale
}

/// codex-rs `dacl_has_write_deny_for_sid` and `dacl_has_read_deny_for_sid`: an effective deny
/// ACE for `sid` with a bit of `denied`.
unsafe fn has_deny(acl: *mut ACL, sid: *mut c_void, denied: u32) -> bool {
    aces(acl).iter().any(|(h, mask, s)| {
        h.AceType == ACCESS_DENIED_ACE_TYPE && h.AceFlags & INHERIT_ONLY_ACE == 0 && EqualSid(*s, sid) != 0 && mask & denied != 0
    })
}

fn explicit(sid: *mut c_void, mask: u32, mode: i32) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: mask,
        grfAccessMode: mode,
        grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sid as *mut u16,
        },
    }
}

/// Merges `entry` into `old` and writes the result to `file`.
fn write_entry(file: &std::fs::File, path: &Path, old: *mut ACL, entry: &EXPLICIT_ACCESS_W) -> io::Result<()> {
    let mut new: *mut ACL = std::ptr::null_mut();
    // SAFETY: one explicit entry, an existing ACL (or null) and an out pointer.
    let code = unsafe { SetEntriesInAclW(1, entry, old, &mut new) };
    win32(code, "build the ACL of", path)?;
    let set = set_dacl(file, path, new);
    if !new.is_null() {
        // SAFETY: allocated by SetEntriesInAclW.
        unsafe { LocalFree(new as HLOCAL) };
    }
    set
}

/// Writes `acl` as the DACL of the open `file`.
fn set_dacl(file: &std::fs::File, path: &Path, acl: *mut ACL) -> io::Result<()> {
    // SAFETY: a handle with WRITE_DAC and a valid ACL.
    let code = unsafe {
        SetSecurityInfo(
            file.as_raw_handle() as _,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            acl,
            std::ptr::null(),
        )
    };
    win32(code, "set the ACL of", path)
}

/// Grants `sid` write on `path` and everything below it (codex-rs `ensure_allow_write_aces`);
/// a path that already has the grant is left as it is.
pub fn allow_write(path: &Path, sid: *mut c_void) -> io::Result<()> {
    let file = open(path, READ_CONTROL)?;
    let dacl = read_dacl(&file, path)?;
    // SAFETY: the ACL lives as long as `dacl`.
    if !unsafe { allow_needs_refresh(dacl.acl, sid, WRITE_ALLOW_MASK) } {
        return Ok(());
    }
    let file = open(path, READ_CONTROL | WRITE_DAC)?;
    write_entry(&file, path, dacl.acl, &explicit(sid, WRITE_ALLOW_MASK, SET_ACCESS))
}

/// Grants `sid` read and execute on `path` and everything below it, keeping its other ACEs
/// (`GRANT_ACCESS`); a path that already grants it is left as it is.
pub fn allow_read(path: &Path, sid: *mut c_void) -> io::Result<()> {
    let file = open(path, READ_CONTROL)?;
    let dacl = read_dacl(&file, path)?;
    // SAFETY: the ACL lives as long as `dacl`.
    if !unsafe { allow_needs_refresh(dacl.acl, sid, READ_ALLOW_MASK) } {
        return Ok(());
    }
    let file = open(path, READ_CONTROL | WRITE_DAC)?;
    write_entry(&file, path, dacl.acl, &explicit(sid, READ_ALLOW_MASK, GRANT_ACCESS))
}

/// Denies `sid` every read of `path` and everything below it (codex-rs `add_deny_read_ace`);
/// a path that already has the deny is left as it is. A drive root is refused, as codex-rs
/// refuses it.
pub fn deny_read(path: &Path, sid: *mut c_void) -> io::Result<()> {
    if path.parent().is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("refusing to deny reads of the drive root {}", path.display())));
    }
    let file = open(path, READ_CONTROL | WRITE_DAC)?;
    let dacl = read_dacl(&file, path)?;
    // SAFETY: the ACL lives as long as `dacl`.
    if unsafe { has_deny(dacl.acl, sid, DENY_READ_MASK) } {
        return Ok(());
    }
    write_entry(&file, path, dacl.acl, &explicit(sid, DENY_READ_MASK, DENY_ACCESS))
}

/// Removes every explicit ACE for `sid` on `path` (codex-rs `revoke_ace`); a path without one,
/// or a missing path, is left as it is.
pub fn revoke(path: &Path, sid: *mut c_void) -> io::Result<()> {
    let file = match open(path, READ_CONTROL | WRITE_DAC) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let dacl = read_dacl(&file, path)?;
    // SetEntriesInAclW's REVOKE_ACCESS drops only allow entries, so a deny entry is deleted here
    // by index, last first so the earlier indices stay valid.
    // SAFETY: the ACL lives as long as `dacl`.
    let own: Vec<u32> = unsafe { aces(dacl.acl) }
        .iter()
        .enumerate()
        .filter(|(_, (h, _, s))| h.AceFlags & INHERITED_ACE == 0 && unsafe { EqualSid(*s, sid) } != 0)
        .map(|(i, _)| i as u32)
        .collect();
    if own.is_empty() {
        return Ok(());
    }
    for index in own.into_iter().rev() {
        // SAFETY: `index` names an ACE of this ACL, which the descriptor in `dacl` owns.
        if unsafe { DeleteAce(dacl.acl, index) } == 0 {
            return Err(io::Error::other(format!("could not remove an entry from the ACL of {}: {}", path.display(), io::Error::last_os_error())));
        }
    }
    set_dacl(&file, path, dacl.acl)
}

/// Denies `sid` every write to `path` and everything below it (codex-rs `add_deny_write_ace`);
/// a path that already has the deny is left as it is.
pub fn deny_write(path: &Path, sid: *mut c_void) -> io::Result<()> {
    let file = open(path, READ_CONTROL | WRITE_DAC)?;
    let dacl = read_dacl(&file, path)?;
    // SAFETY: the ACL lives as long as `dacl`.
    if unsafe { has_deny(dacl.acl, sid, DENY_WRITE_MASK) } {
        return Ok(());
    }
    write_entry(&file, path, dacl.acl, &explicit(sid, DENY_WRITE_MASK, DENY_ACCESS))
}

/// Grants `sid` read and write on the null device (codex-rs `allow_null_device`), whose DACL
/// does not let a `WRITE_RESTRICTED` token write through `RESTRICTED` alone; a device that
/// already grants it is left as it is. The ACE lives until the machine restarts.
pub fn allow_null_device(sid: *mut c_void) -> io::Result<()> {
    let path = Path::new(NULL_DEVICE);
    let file = open(path, READ_CONTROL)?;
    let dacl = read_dacl(&file, path)?;
    // SAFETY: the ACL lives as long as `dacl`.
    if !unsafe { allow_needs_refresh(dacl.acl, sid, NULL_DEVICE_MASK) } {
        return Ok(());
    }
    let file = open(path, READ_CONTROL | WRITE_DAC)?;
    let mut entry = explicit(sid, NULL_DEVICE_MASK, GRANT_ACCESS);
    // A device has no children.
    entry.grfInheritance = 0;
    write_entry(&file, path, dacl.acl, &entry)
}
