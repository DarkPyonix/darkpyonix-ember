//! The private window station and desktop a sandboxed command runs on, so it cannot send input
//! or messages to the node's or the user's windows. Adapted from codex-rs `windows-sandbox-rs`
//! `desktop.rs` at rust-v0.167.0 (Apache-2.0, <https://github.com/openai/codex>):
//! `PrivateDesktop::create`, `grant_desktop_access` and its access masks. codex-rs makes the
//! desktop on the caller's window station and grants it to the logon SID, which its token
//! restricts with; this token does not carry the logon SID among its restricting SIDs, so the
//! window station is private too and both grant the logon SID (the normal access check) and the
//! run's session SID (the restricted one).

use std::ffi::c_void;
use std::io;

use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, SE_WINDOW_OBJECT, TRUSTEE_IS_SID,
    TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{ACL, DACL_SECURITY_INFORMATION};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CloseWindowStation, CreateDesktopW, CreateWindowStationW, GetProcessWindowStation, SetProcessWindowStation,
    DESKTOP_CREATEMENU, DESKTOP_CREATEWINDOW, DESKTOP_DELETE, DESKTOP_ENUMERATE, DESKTOP_HOOKCONTROL, DESKTOP_JOURNALPLAYBACK,
    DESKTOP_JOURNALRECORD, DESKTOP_READOBJECTS, DESKTOP_READ_CONTROL, DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS,
    DESKTOP_WRITE_DAC, DESKTOP_WRITE_OWNER, HDESK, HWINSTA,
};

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
const DESKTOP_PARTICIPANT_ACCESS: u32 = DESKTOP_ALL_ACCESS & !(DESKTOP_WRITE_DAC | DESKTOP_WRITE_OWNER | DESKTOP_DELETE);

/// `WINSTA_ALL_ACCESS` (`0x37F`) with the standard rights.
const WINSTA_ALL_ACCESS: u32 = 0x37F | 0x000F_0000;
/// The same without `DELETE`, `WRITE_DAC` and `WRITE_OWNER`.
const WINSTA_PARTICIPANT_ACCESS: u32 = 0x37F | 0x0002_0000;

/// A window station and a desktop on it, closed on drop.
pub struct PrivateStation {
    station: HWINSTA,
    desktop: HDESK,
    /// `<station>\<desktop>` for `STARTUPINFOW::lpDesktop`, NUL-terminated.
    startup: Vec<u16>,
}

impl PrivateStation {
    /// Creates both, granting `logon` full access and `session` participant access.
    pub fn create(logon: *mut c_void, session: *mut c_void) -> io::Result<PrivateStation> {
        let suffix = super::sid::random_sid_string().replace('-', "");
        let station_name = format!("EmberSandbox{suffix}");
        let desktop_name = "EmberSandboxDesktop".to_string();
        // SAFETY: a NUL-terminated name and no security attributes; the DACL is set below.
        let station = unsafe { CreateWindowStationW(wide(&station_name).as_ptr(), 0, WINSTA_ALL_ACCESS, std::ptr::null()) };
        if station.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut made = PrivateStation { station, desktop: std::ptr::null_mut(), startup: Vec::new() };
        grant(station, logon, WINSTA_ALL_ACCESS, session, WINSTA_PARTICIPANT_ACCESS)?;
        // CreateDesktopW makes the desktop on this process's window station: switch to the new
        // one for the call, then back.
        // SAFETY: plain window station calls on handles this process holds.
        let previous = unsafe { GetProcessWindowStation() };
        if unsafe { SetProcessWindowStation(station) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a NUL-terminated name, no device or mode, no security attributes.
        let desktop =
            unsafe { CreateDesktopW(wide(&desktop_name).as_ptr(), std::ptr::null(), std::ptr::null(), 0, DESKTOP_ALL_ACCESS, std::ptr::null()) };
        let error = io::Error::last_os_error();
        // SAFETY: the window station this process had.
        unsafe { SetProcessWindowStation(previous) };
        if desktop.is_null() {
            return Err(error);
        }
        made.desktop = desktop;
        grant(desktop, logon, DESKTOP_ALL_ACCESS, session, DESKTOP_PARTICIPANT_ACCESS)?;
        made.startup = wide(&format!("{station_name}\\{desktop_name}"));
        Ok(made)
    }

    /// The `lpDesktop` value that starts a process on this desktop.
    pub fn startup_name(&mut self) -> *mut u16 {
        self.startup.as_mut_ptr()
    }
}

impl Drop for PrivateStation {
    fn drop(&mut self) {
        // SAFETY: handles this value created; closing fails harmlessly while in use.
        unsafe {
            if !self.desktop.is_null() {
                CloseDesktop(self.desktop);
            }
            if !self.station.is_null() {
                CloseWindowStation(self.station);
            }
        }
    }
}

/// Replaces the DACL of a window station or desktop with two grants (codex-rs
/// `grant_desktop_access`).
fn grant(object: *mut c_void, owner: *mut c_void, owner_access: u32, session: *mut c_void, session_access: u32) -> io::Result<()> {
    let entry = |sid: *mut c_void, access: u32| EXPLICIT_ACCESS_W {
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
    };
    let entries = [entry(owner, owner_access), entry(session, session_access)];
    let mut acl: *mut ACL = std::ptr::null_mut();
    // SAFETY: two entries and an out pointer.
    let code = unsafe { SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), std::ptr::null(), &mut acl) };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    // SAFETY: a window object handle this process created and the ACL above.
    let code = unsafe {
        SetSecurityInfo(object as HANDLE, SE_WINDOW_OBJECT, DACL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), acl, std::ptr::null())
    };
    // SAFETY: allocated by SetEntriesInAclW.
    unsafe { LocalFree(acl as HLOCAL) };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(())
}
