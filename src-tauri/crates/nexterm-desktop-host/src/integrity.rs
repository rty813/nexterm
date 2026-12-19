//! Read only the Windows integrity level of the worker and its input target.
//! A token may have TokenIsElevated set and still run at medium integrity.
use std::mem::size_of;
use windows::{
    core::Owned,
    Win32::{
        Foundation::{HANDLE, HWND, POINT},
        Security::{
            GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsValidSid,
            TokenIntegrityLevel, SECURITY_MAX_SID_SIZE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
        },
        System::Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        },
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, WindowFromPoint},
    },
};

// SECURITY_MANDATORY_HIGH_RID from winnt.h.
const HIGH: u32 = 0x3000;

fn level(process: HANDLE) -> Option<u32> {
    // TokenIntegrityLevel returns a label with a pointer into the same buffer.
    #[repr(C)]
    struct Label {
        header: TOKEN_MANDATORY_LABEL,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut buf = Label {
        header: Default::default(),
        sid: [0; SECURITY_MAX_SID_SIZE as usize],
    };
    let mut len = 0;
    let mut handle = HANDLE::default();
    // SAFETY: process is borrowed. Only the query handle is owned. The aligned
    // buffer and its SID stay live through the last sub-authority read.
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut handle).ok()?;
        let token = Owned::new(handle);
        GetTokenInformation(
            *token,
            TokenIntegrityLevel,
            Some(std::ptr::addr_of_mut!(buf).cast()),
            size_of::<Label>() as u32,
            &mut len,
        )
        .ok()?;
        let sid = buf.header.Label.Sid;
        if sid.0.is_null() || !IsValidSid(sid).as_bool() {
            return None;
        }
        let index = (*GetSidSubAuthorityCount(sid)).checked_sub(1)?;
        Some(*GetSidSubAuthority(sid, u32::from(index)))
    }
}

/// Used alongside TokenElevation by the Node GUI and its replacement process.
pub fn high_integrity() -> Option<bool> {
    level(unsafe { GetCurrentProcess() }).map(|rid| rid >= HIGH)
}

fn window_level(window: HWND) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: no access to the window contents. Windows may deny the query
    // or the window may have closed. Neither proves a privilege mismatch.
    unsafe {
        if window.is_invalid() || GetWindowThreadProcessId(window, Some(&mut pid)) == 0 {
            return None;
        }
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        level(*process)
    }
}

/// Window identity, PID, and integrity levels never leave the local machine.
pub(super) fn higher_target(point: Option<POINT>) -> bool {
    let Some(ours) = level(unsafe { GetCurrentProcess() }) else {
        return false;
    };
    let window = match point {
        Some(p) => unsafe { WindowFromPoint(p) },
        None => unsafe { GetForegroundWindow() },
    };
    window_level(window).is_some_and(|theirs| theirs > ours)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_process_without_changing_privileges() {
        let current = level(unsafe { GetCurrentProcess() }).unwrap();
        assert_eq!(high_integrity(), Some(current >= HIGH));
        assert_eq!(window_level(HWND::default()), None);
    }
}
