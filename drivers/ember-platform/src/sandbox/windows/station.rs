//! The private desktop a sandboxed command runs on, so it cannot send input or messages to the
//! node's or the user's windows. Adapted from codex-rs `windows-sandbox-rs` `desktop.rs` at
//! rust-v0.167.0 (Apache-2.0, <https://github.com/openai/codex>): `PrivateDesktop::create`,
//! `grant_desktop_access`, `shared_private_desktop_for_user` and its access masks. As codex-rs
//! does, the desktop is made on the node's own window station: a process cannot load `user32`
//! on a window station the node made for it (CI run 47242993711: `STATUS_DLL_INIT_FAILED`), and
//! a sandbox account may not create one.
//!
//! codex-rs grants its non-elevated desktop to the logon SID, which its token restricts with;
//! this token does not carry the logon SID among its restricting SIDs, so the desktop grants the
//! logon SID (the normal access check) and the run's session SID (the restricted one). For the
//! elevated backend the node makes the desktop, as codex-rs does, granting the node's user SID
//! full access and the sandbox account participant access. The window station grants
//! `RESTRICTED`, which every sandbox token restricts with, participant access, so the restricted
//! access check passes on it too; for an elevated run it also grants the account's SID, whose
//! own token carries no `RESTRICTED`.

use std::ffi::c_void;
use std::io;

use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    GetSecurityInfo, SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, GRANT_ACCESS,
    NO_MULTIPLE_TRUSTEE, SE_WINDOW_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{ACL, DACL_SECURITY_INFORMATION};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, GetProcessWindowStation, GetUserObjectInformationW,
    DESKTOP_CREATEMENU, DESKTOP_CREATEWINDOW, DESKTOP_DELETE, DESKTOP_ENUMERATE,
    DESKTOP_HOOKCONTROL, DESKTOP_JOURNALPLAYBACK, DESKTOP_JOURNALRECORD, DESKTOP_READOBJECTS,
    DESKTOP_READ_CONTROL, DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS, DESKTOP_WRITE_DAC,
    DESKTOP_WRITE_OWNER, HDESK, UOI_NAME,
};

use super::sid::{LocalSid, RESTRICTED};
use super::wide;

const DESKTOP_ALL_ACCESS: u32 = DESKTOP_READOBJECTS
    | DESKTOP_CREATEWINDOW
    | DESKTOP_CREATEMENU
    | DESKTOP_HOOKCONTROL
    | DESKTOP_JOURNALRECORD
    | DESKTOP_JOURNALPLAYBACK
    | DESKTOP_ENUMERATE
    | DESKTOP_WRITEOBJECTS
    | DESKTOP_SWITCHDESKTOP
    | DESKTOP_DELETE
    | DESKTOP_READ_CONTROL
    | DESKTOP_WRITE_DAC
    | DESKTOP_WRITE_OWNER;

/// codex-rs `DESKTOP_PARTICIPANT_ACCESS`: everything but changing or deleting the object.
const DESKTOP_PARTICIPANT_ACCESS: u32 =
    DESKTOP_ALL_ACCESS & !(DESKTOP_WRITE_DAC | DESKTOP_WRITE_OWNER | DESKTOP_DELETE);

/// `WINSTA_ALL_ACCESS` (`0x37F`) with `READ_CONTROL`, without `DELETE`, `WRITE_DAC` and
/// `WRITE_OWNER`.
const WINSTA_PARTICIPANT_ACCESS: u32 = 0x37F | 0x0002_0000;

/// A desktop on the node's window station, closed on drop.
pub struct PrivateDesktop {
    desktop: HDESK,
    /// `<station>\<desktop>`.
    name: String,
}

impl PrivateDesktop {
    /// A non-elevated run's desktop: `logon` gets full access and `session` participant access.
    pub fn for_run(logon: *mut c_void, session: *mut c_void) -> io::Result<PrivateDesktop> {
        PrivateDesktop::create(logon, session)
    }

    /// An elevated run's desktop, made by the node: `owner` (the node's user SID) gets full
    /// access and `account` (the sandbox account's SID) participant access.
    pub fn for_account(owner: *mut c_void, account: *mut c_void) -> io::Result<PrivateDesktop> {
        PrivateDesktop::create(owner, account)
    }

    fn create(owner: *mut c_void, participant: *mut c_void) -> io::Result<PrivateDesktop> {
        let station = station_name()?;
        let desktop_name = format!(
            "EmberSandboxDesktop{}",
            super::sid::random_sid_string().replace('-', "")
        );
        // SAFETY: a NUL-terminated name, no device or mode, no security attributes; the DACL is
        // set below. The desktop is made on this process's window station.
        let desktop = unsafe {
            CreateDesktopW(
                wide(&desktop_name).as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                DESKTOP_ALL_ACCESS,
                std::ptr::null(),
            )
        };
        if desktop.is_null() {
            return Err(io::Error::last_os_error());
        }
        let made = PrivateDesktop {
            desktop,
            name: format!("{station}\\{desktop_name}"),
        };
        let entries = [
            entry(owner, DESKTOP_ALL_ACCESS),
            entry(participant, DESKTOP_PARTICIPANT_ACCESS),
        ];
        set_dacl(desktop as HANDLE, &entries, std::ptr::null_mut())?;
        Ok(made)
    }

    /// `<station>\<desktop>`, as `STARTUPINFOW::lpDesktop` names it.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for PrivateDesktop {
    fn drop(&mut self) {
        // SAFETY: a handle this value created; closing fails harmlessly while in use.
        unsafe { CloseDesktop(self.desktop) };
    }
}

/// The name of this process's window station.
fn station_name() -> io::Result<String> {
    // SAFETY: a pseudo handle that needs no closing.
    let station = unsafe { GetProcessWindowStation() };
    if station.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = [0u16; 256];
    let mut needed = 0u32;
    // SAFETY: a window station handle and a buffer of the given size in bytes.
    let ok = unsafe {
        GetUserObjectInformationW(
            station as HANDLE,
            UOI_NAME,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 2) as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Ok(String::from_utf16_lossy(&buffer[..len]))
}

/// Grants `RESTRICTED` participant access on this process's window station, keeping its other
/// ACEs; a station that already grants it keeps one ACE (`GRANT_ACCESS` merges).
pub fn allow_restricted_on_station() -> io::Result<()> {
    let restricted = LocalSid::from_string(RESTRICTED)?;
    allow_on_station(&[restricted.as_ptr()])
}

/// Grants an elevated run's sandbox account and `RESTRICTED` participant access on this
/// process's window station. `CreateProcessWithLogonW` grants the new logon session only the
/// default station and desktop, when `lpDesktop` is empty; the account's own token, which the
/// second supervisor runs with, carries no `RESTRICTED`, so without its own ACE it cannot open
/// the station and `user32` fails to load (CI run 47261659599: `STATUS_DLL_INIT_FAILED`).
pub fn allow_account_on_station(account: *mut c_void) -> io::Result<()> {
    let restricted = LocalSid::from_string(RESTRICTED)?;
    allow_on_station(&[account, restricted.as_ptr()])
}

fn allow_on_station(sids: &[*mut c_void]) -> io::Result<()> {
    // SAFETY: a pseudo handle that needs no closing.
    let station = unsafe { GetProcessWindowStation() };
    if station.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut old: *mut ACL = std::ptr::null_mut();
    let mut descriptor: *mut c_void = std::ptr::null_mut();
    // SAFETY: a window station handle and out pointers.
    let code = unsafe {
        GetSecurityInfo(
            station as HANDLE,
            SE_WINDOW_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut old,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let entries: Vec<EXPLICIT_ACCESS_W> = sids
        .iter()
        .map(|&sid| entry(sid, WINSTA_PARTICIPANT_ACCESS))
        .collect();
    let result = set_dacl(station as HANDLE, &entries, old);
    // SAFETY: allocated by GetSecurityInfo; `old` points into it and is no longer used.
    unsafe { LocalFree(descriptor as HLOCAL) };
    result
}

fn entry(sid: *mut c_void, access: u32) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: access,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: 0,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sid as *mut u16,
        },
    }
}

/// Sets the DACL of a window station or desktop to `old` (or nothing) merged with `entries`
/// (codex-rs `grant_desktop_access`).
fn set_dacl(object: HANDLE, entries: &[EXPLICIT_ACCESS_W], old: *mut ACL) -> io::Result<()> {
    let mut acl: *mut ACL = std::ptr::null_mut();
    // SAFETY: the entries, an existing ACL or null, and an out pointer.
    let code = unsafe { SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), old, &mut acl) };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    // SAFETY: a window object handle this process holds and the ACL above.
    let code = unsafe {
        SetSecurityInfo(
            object,
            SE_WINDOW_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            acl,
            std::ptr::null(),
        )
    };
    // SAFETY: allocated by SetEntriesInAclW.
    unsafe { LocalFree(acl as HLOCAL) };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(())
}
