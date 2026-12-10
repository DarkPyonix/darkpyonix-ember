//! SIDs for the Windows sandbox: owned SIDs from their string form, random capability SIDs and
//! the node's logon SID. Adapted from codex-rs `windows-sandbox-rs` at rust-v0.167.0
//! (Apache-2.0, <https://github.com/openai/codex>): `token.rs` (`LocalSid`,
//! `get_logon_sid_bytes`) and `cap.rs` (`make_random_cap_sid_string`).

use std::ffi::c_void;
use std::hash::{BuildHasher, Hasher};
use std::io;

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::{
    CopySid, GetLengthSid, GetTokenInformation, TokenGroups, TokenLinkedToken, TokenUser, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS,
    TOKEN_LINKED_TOKEN, TOKEN_USER,
};

use super::wide;

/// The well-known `RESTRICTED` SID.
pub const RESTRICTED: &str = "S-1-5-12";
/// Everyone. `\Device\CNG` and `\Device\KsecDD` grant it write and `RESTRICTED` only read, and
/// `bcrypt.dll` opens them for writing when it loads (D67).
pub const EVERYONE: &str = "S-1-1-0";
/// `OWNER RIGHTS`: an ACE for it replaces the owner's implicit rights.
pub const OWNER_RIGHTS: &str = "S-1-3-4";

/// `SE_GROUP_LOGON_ID`.
const SE_GROUP_LOGON_ID: u32 = 0xC000_0000;

/// A SID allocated by `ConvertStringSidToSidW`, released with `LocalFree`.
pub struct LocalSid(*mut c_void);

// SAFETY: the SID is an immutable buffer this value owns.
unsafe impl Send for LocalSid {}

impl LocalSid {
    pub fn from_string(sid: &str) -> io::Result<LocalSid> {
        let mut psid: *mut c_void = std::ptr::null_mut();
        // SAFETY: a NUL-terminated wide string and an out pointer.
        if unsafe { ConvertStringSidToSidW(wide(sid).as_ptr(), &mut psid) } == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("invalid SID {sid}: {}", io::Error::last_os_error())));
        }
        Ok(LocalSid(psid))
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for LocalSid {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: allocated by ConvertStringSidToSidW.
            unsafe { LocalFree(self.0 as HLOCAL) };
        }
    }
}

/// A random SID in the local-authority shape codex-rs uses for capabilities
/// (`S-1-5-21-<a>-<b>-<c>-<d>`). The four numbers come from the standard library's per-process
/// random hash keys, which the OS seeds.
pub fn random_sid_string() -> String {
    let mut words = [0u32; 4];
    for pair in words.chunks_mut(2) {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(std::process::id() as u64);
        let value = hasher.finish();
        pair[0] = value as u32;
        pair[1] = (value >> 32) as u32;
    }
    format!("S-1-5-21-{}-{}-{}-{}", words[0], words[1], words[2], words[3])
}

/// A token information class read into an 8-byte aligned buffer.
///
/// # Safety
/// `token` must be a token handle with `TOKEN_QUERY` access.
pub unsafe fn token_information(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut needed = 0u32;
    GetTokenInformation(token, class, std::ptr::null_mut(), 0, &mut needed);
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    if GetTokenInformation(token, class, buffer.as_mut_ptr().cast(), needed, &mut needed) == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(buffer)
}

/// A copy of the SID at `sid`.
///
/// # Safety
/// `sid` must point to a valid SID.
pub unsafe fn copy_sid(sid: *mut c_void) -> io::Result<Vec<u8>> {
    let len = GetLengthSid(sid);
    let mut out = vec![0u8; len as usize];
    if CopySid(len, out.as_mut_ptr().cast(), sid) == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(out)
}

/// The user SID of `token` (codex-rs `get_user_sid_bytes`).
///
/// # Safety
/// `token` must be a token handle with `TOKEN_QUERY` access.
pub unsafe fn user_sid(token: HANDLE) -> io::Result<Vec<u8>> {
    let buffer = token_information(token, TokenUser)?;
    let user = &*(buffer.as_ptr() as *const TOKEN_USER);
    copy_sid(user.User.Sid)
}

/// The logon SID of `token`, or of its linked token (codex-rs `get_logon_sid_bytes`).
///
/// # Safety
/// `token` must be a token handle with `TOKEN_QUERY` access.
pub unsafe fn logon_sid(token: HANDLE) -> io::Result<Vec<u8>> {
    unsafe fn scan(token: HANDLE) -> Option<Vec<u8>> {
        let buffer = token_information(token, TokenGroups).ok()?;
        let groups = &*(buffer.as_ptr() as *const TOKEN_GROUPS);
        let list = std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize);
        list.iter().find(|g| g.Attributes & SE_GROUP_LOGON_ID == SE_GROUP_LOGON_ID).and_then(|g| copy_sid(g.Sid).ok())
    }
    if let Some(sid) = scan(token) {
        return Ok(sid);
    }
    if let Ok(buffer) = token_information(token, TokenLinkedToken) {
        let linked = (*(buffer.as_ptr() as *const TOKEN_LINKED_TOKEN)).LinkedToken;
        if !linked.is_null() {
            let found = scan(linked);
            CloseHandle(linked);
            if let Some(sid) = found {
                return Ok(sid);
            }
        }
    }
    Err(io::Error::new(io::ErrorKind::NotFound, "the node's token has no logon SID"))
}
