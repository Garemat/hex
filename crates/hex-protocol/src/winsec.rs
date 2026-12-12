//! Who may use hexd's named pipe, and who is on the other end of it
//! (Windows).
//!
//! A pipe made with no security descriptor gets the default one, which
//! grants read access to Everyone and the anonymous account: another user
//! logged in to the same machine could read hexd's event stream, and the
//! pipe's name (`hexd-<USERNAME>`) is predictable, so they could also create
//! it first and have hex's programs connect to theirs. So the pipe is made
//! for its owner only, and each end checks that the process at the other end
//! runs as the same user before it sends or accepts anything.
//!
//! The pipe and the lookups are checked by the Windows CI run (the e2e tests
//! connect over a real pipe); they are not exercised on other platforms.

use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use std::{io, ptr};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, LocalFree},
    Security::{
        Authorization::ConvertSidToStringSidW, EqualSid, GetTokenInformation, PSID, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    },
    System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    },
};

/// A handle that is closed when it goes out of scope.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a handle this module opened and still owns.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// A `TOKEN_USER` and the SID it points into, in one buffer. `u64`s, so the
/// buffer is aligned for the pointer inside it.
struct UserBuf(Vec<u64>);

impl UserBuf {
    fn sid(&self) -> PSID {
        // SAFETY: filled in by GetTokenInformation(TokenUser), which puts a
        // TOKEN_USER at the start of the buffer and the SID after it.
        unsafe { (*(self.0.as_ptr().cast::<TOKEN_USER>())).User.Sid }
    }
}

fn token_user(token: HANDLE) -> io::Result<UserBuf> {
    let mut len = 0u32;
    // The first call says how big the answer is.
    // SAFETY: a null buffer of length 0 is how the size is asked for.
    unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: the buffer is at least `len` bytes.
    let ok =
        unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(UserBuf(buf))
}

fn user_of_process(process: HANDLE) -> io::Result<UserBuf> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: `token` is where the new handle goes.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Handle(token);
    token_user(token.0)
}

fn own_user() -> io::Result<UserBuf> {
    // SAFETY: the current process's pseudo-handle needs no closing.
    user_of_process(unsafe { GetCurrentProcess() })
}

/// Whether process `pid` runs as the same user as this one. An error (it
/// can't be opened, for instance) is not a yes: callers refuse the peer.
pub fn process_is_current_user(pid: u32) -> io::Result<bool> {
    // SAFETY: opens a handle the guard below closes.
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    if process.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let theirs = user_of_process(process.0)?;
    let ours = own_user()?;
    // SAFETY: both point into live buffers.
    Ok(unsafe { EqualSid(theirs.sid(), ours.sid()) } != 0)
}

/// This process's user as a string SID (`S-1-5-21-...`).
pub fn own_sid_string() -> io::Result<String> {
    let ours = own_user()?;
    let mut wide: *mut u16 = ptr::null_mut();
    // SAFETY: allocates the string, which LocalFree releases below.
    if unsafe { ConvertSidToStringSidW(ours.sid(), &mut wide) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0;
    // SAFETY: a NUL-terminated string from the call above.
    while unsafe { *wide.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` code units were just counted.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, len) });
    // SAFETY: allocated by ConvertSidToStringSidW for the caller to free.
    unsafe { LocalFree(wide.cast()) };
    Ok(text)
}

/// A security descriptor that lets only this user use the pipe: a protected
/// DACL (it inherits nothing) with one entry, full access for the user.
/// (Administrators and SYSTEM can still take ownership, as ever.)
pub fn owner_only_security_descriptor() -> io::Result<SecurityDescriptor> {
    let sddl = format!("D:P(A;;GA;;;{})", own_sid_string()?);
    let wide = widestring::U16CString::from_str(&sddl)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    SecurityDescriptor::deserialize(&wide)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_the_current_user() {
        assert!(process_is_current_user(std::process::id()).unwrap());
    }

    #[test]
    fn the_user_sid_is_a_sid_and_makes_a_descriptor() {
        let sid = own_sid_string().unwrap();
        assert!(sid.starts_with("S-1-5-"), "{sid}");
        owner_only_security_descriptor().unwrap();
    }

    #[test]
    fn a_process_that_does_not_exist_is_not_the_current_user() {
        // No process has this id (ids are multiples of 4 and this isn't one).
        assert!(process_is_current_user(0xFFFF_FFF3).is_err());
    }
}
