//! Owner-only named pipes on Windows: a security descriptor with one access entry, the user this
//! process runs as (SDDL `D:P(A;;GA;;;<user SID>)`, a protected DACL, so nothing is inherited),
//! and every instance refusing remote clients. The server's claim door and exec bridge and the
//! node's per-work server CLI pipes are made with it.
//!
//! Every call is checked against the sources of windows-sys 0.61.2 and tokio 1.53.1; the Windows
//! CI job builds and runs it.

use std::ffi::c_void;
use std::io;
use std::ptr::null_mut;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// A buffer `LocalFree` releases on drop (what the SDDL conversions allocate).
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer was allocated by a call documented to need LocalFree.
            unsafe { LocalFree(self.0 as HLOCAL) };
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The SID of the user this process runs as, as a string (`S-1-5-21-...`).
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the pseudo handle of this process needs no closing; `token` is written on success.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: opened above and closed once, here.
            unsafe { CloseHandle(self.0) };
        }
    }
    let token = Handle(token);
    let mut len = 0u32;
    // SAFETY: a size query: no buffer, `len` receives the size needed.
    unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: the buffer holds at least `len` bytes, aligned to 8.
    if unsafe { GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the buffer holds the TOKEN_USER written above.
    let sid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
    let mut s: *mut u16 = null_mut();
    // SAFETY: `sid` is valid while `buf` lives; `s` is LocalFree'd below.
    if unsafe { ConvertSidToStringSidW(sid, &mut s) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _free = Local(s.cast());
    let mut n = 0;
    // SAFETY: ConvertSidToStringSidW wrote a NUL-terminated string.
    while unsafe { *s.add(n) } != 0 {
        n += 1;
    }
    // SAFETY: the `n` units before the NUL are readable.
    Ok(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s, n) }))
}

/// A pipe's security descriptor: the current user only. Kept for the life of the pipe, as every
/// instance is created with it.
pub struct PipeSecurity(PSECURITY_DESCRIPTOR);

// SAFETY: the descriptor is read only, by CreateNamedPipeW, after it is built.
unsafe impl Send for PipeSecurity {}
// SAFETY: as above.
unsafe impl Sync for PipeSecurity {}

impl PipeSecurity {
    /// The descriptor that lets in the user this process runs as, and no one else.
    pub fn current_user() -> io::Result<PipeSecurity> {
        // P: protected, nothing inherited. One entry: generic all for this user.
        let sddl = wide(&format!("D:P(A;;GA;;;{})", current_user_sid()?));
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `sddl` is NUL-terminated; `sd` is LocalFree'd in Drop.
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(PipeSecurity(sd))
    }

    /// One pipe instance that refuses remote clients. `first`: fail if the pipe exists already.
    pub fn create(&self, name: &str, first: bool) -> io::Result<NamedPipeServer> {
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        };
        let mut opts = ServerOptions::new();
        opts.first_pipe_instance(first).reject_remote_clients(true);
        // SAFETY: `sa` is a valid SECURITY_ATTRIBUTES for the call, and its descriptor lives
        // in `self`.
        unsafe { opts.create_with_security_attributes_raw(name, (&mut sa as *mut SECURITY_ATTRIBUTES).cast::<c_void>()) }
    }
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.0 as HLOCAL) };
    }
}
