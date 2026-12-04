//! The restricted token a sandboxed command runs with. Adapted from codex-rs
//! `windows-sandbox-rs` `token.rs` at rust-v0.167.0 (Apache-2.0,
//! <https://github.com/openai/codex>): `get_current_token_for_restriction`,
//! `create_token_with_caps_from`, `set_default_dacl` and `enable_single_privilege`.
//!
//! One difference, on purpose (SPEC `FR-X9l`): codex-rs adds the logon SID and Everyone to the
//! restricting SIDs, so its command may write wherever Everyone or the logon session may. Here
//! the restricting SIDs are only the run's capability SIDs, its session SID and `RESTRICTED`
//! (`S-1-5-12`), so a `WRITE_RESTRICTED` write needs a grant to one of those; the null device
//! gets one for each capability SID ([`super::acl::allow_null_device`]).

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{
    GetLastError, LocalFree, ERROR_SUCCESS, GENERIC_ALL, HANDLE, HLOCAL, LUID,
};
use windows_sys::Win32::Security::Authorization::{
    SetEntriesInAclW, EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, TRUSTEE_IS_SID,
    TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, CreateRestrictedToken, LookupPrivilegeValueW, SetTokenInformation,
    TokenDefaultDacl, ACL, DISABLE_MAX_PRIVILEGE, LUA_TOKEN, LUID_AND_ATTRIBUTES,
    SE_PRIVILEGE_ENABLED, SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE,
    TOKEN_PRIVILEGES, TOKEN_QUERY, WRITE_RESTRICTED,
};
use windows_sys::Win32::Storage::FileSystem::READ_CONTROL;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::sid::{LocalSid, OWNER_RIGHTS};
use super::wide;

/// This process's token, opened to derive a restricted token from it.
pub fn current() -> io::Result<OwnedHandle> {
    let desired = TOKEN_DUPLICATE
        | TOKEN_QUERY
        | TOKEN_ASSIGN_PRIMARY
        | TOKEN_ADJUST_DEFAULT
        | TOKEN_ADJUST_SESSIONID
        | TOKEN_ADJUST_PRIVILEGES;
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: the current process pseudo handle and an out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), desired, &mut handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a token handle this function owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// A primary `WRITE_RESTRICTED` token from `base` whose restricting SIDs are `restricting`,
/// with every privilege but `SeChangeNotifyPrivilege` removed, and a default DACL that grants
/// only `owners` (the node's logon SID and the run's session SID).
pub fn restricted(
    base: &OwnedHandle,
    restricting: &[&LocalSid],
    owners: &[*mut c_void],
) -> io::Result<OwnedHandle> {
    if restricting.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a restricted token needs a restricting SID",
        ));
    }
    let entries: Vec<SID_AND_ATTRIBUTES> = restricting
        .iter()
        .map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid.as_ptr(),
            Attributes: 0,
        })
        .collect();
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: a primary token handle, the SID list above and an out pointer.
    let ok = unsafe {
        CreateRestrictedToken(
            base.as_raw_handle() as HANDLE,
            DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            entries.len() as u32,
            entries.as_ptr(),
            &mut token,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a token handle this function owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    set_default_dacl(&token, owners)?;
    enable_change_notify(&token)?;
    Ok(token)
}

/// codex-rs `set_default_dacl`: objects the command creates grant `owners` full access and the
/// owner only `READ_CONTROL` (an `OWNER RIGHTS` ACE), so another run cannot open them.
fn set_default_dacl(token: &OwnedHandle, owners: &[*mut c_void]) -> io::Result<()> {
    let owner_rights = LocalSid::from_string(OWNER_RIGHTS)?;
    let trustee = |sid: *mut c_void| TRUSTEE_W {
        pMultipleTrustee: std::ptr::null_mut(),
        MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
        TrusteeForm: TRUSTEE_IS_SID,
        TrusteeType: TRUSTEE_IS_UNKNOWN,
        ptstrName: sid as *mut u16,
    };
    let mut entries: Vec<EXPLICIT_ACCESS_W> = owners
        .iter()
        .map(|sid| EXPLICIT_ACCESS_W {
            grfAccessPermissions: GENERIC_ALL,
            grfAccessMode: GRANT_ACCESS,
            grfInheritance: 0,
            Trustee: trustee(*sid),
        })
        .collect();
    entries.push(EXPLICIT_ACCESS_W {
        grfAccessPermissions: READ_CONTROL,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: 0,
        Trustee: trustee(owner_rights.as_ptr()),
    });
    let mut acl: *mut ACL = std::ptr::null_mut();
    // SAFETY: the entries above and an out pointer.
    let code = unsafe {
        SetEntriesInAclW(
            entries.len() as u32,
            entries.as_ptr(),
            std::ptr::null(),
            &mut acl,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let info = TOKEN_DEFAULT_DACL { DefaultDacl: acl };
    // SAFETY: a token with TOKEN_ADJUST_DEFAULT and the ACL built above.
    let ok = unsafe {
        SetTokenInformation(
            token.as_raw_handle() as HANDLE,
            TokenDefaultDacl,
            (&info as *const TOKEN_DEFAULT_DACL).cast(),
            std::mem::size_of::<TOKEN_DEFAULT_DACL>() as u32,
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: allocated by SetEntriesInAclW; the token keeps its own copy.
    unsafe { LocalFree(acl as HLOCAL) };
    if ok == 0 {
        return Err(error);
    }
    Ok(())
}

/// codex-rs `enable_single_privilege(.., "SeChangeNotifyPrivilege")`: the one privilege
/// `DISABLE_MAX_PRIVILEGE` keeps, enabled so path traversal checks are skipped as usual.
fn enable_change_notify(token: &OwnedHandle) -> io::Result<()> {
    let mut luid = LUID {
        LowPart: 0,
        HighPart: 0,
    };
    // SAFETY: a NUL-terminated privilege name and an out pointer.
    if unsafe {
        LookupPrivilegeValueW(
            std::ptr::null(),
            wide("SeChangeNotifyPrivilege").as_ptr(),
            &mut luid,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: a token with TOKEN_ADJUST_PRIVILEGES and one privilege.
    let ok = unsafe {
        AdjustTokenPrivileges(
            token.as_raw_handle() as HANDLE,
            0,
            &privileges,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    // SAFETY: reads this thread's last error, which AdjustTokenPrivileges sets on success too.
    let last = unsafe { GetLastError() };
    if ok == 0 || last != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(last as i32));
    }
    Ok(())
}
