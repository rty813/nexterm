//! One local, user-approved restart. Only the current executable and its resolved node
//! directory are forwarded. No elevation flag is saved or exposed on the Node protocol.
use std::ffi::{OsStr, OsString};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;

use nexterm_core::node::host_store::{NodeConfig, NodeStore, CONFIG_FILE};
use tauri::{AppHandle, Manager, WebviewWindow};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, HANDLE, HWND, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::{EqualSid, GetTokenInformation, TokenElevation, TokenUser, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER},
    System::{
        Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE},
        Threading::{
            CreateEventW, GetCurrentProcess, GetExitCodeProcess, OpenEventW, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
            SetEvent, WaitForMultipleObjects, WaitForSingleObject, EVENT_MODIFY_STATE, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE,
        },
    },
    UI::{
        Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW},
        WindowsAndMessaging::{GetForegroundWindow, MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, SW_SHOWNORMAL},
    },
};

const RESTART: &str = "--nexterm-node-restart";
const FAILED: i32 = 1;
const WRONG_USER: i32 = 2;
const PROFILE_UNAVAILABLE: i32 = 3;
const TIMEOUT_MS: u32 = 15_000;
static IN_PROGRESS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Owned, non-null process, token or event handle. Never wraps a pseudo handle.
struct Handle(HANDLE);

impl Handle {
    fn new(raw: HANDLE) -> Result<Self, i32> {
        if raw == 0 {
            Err(FAILED)
        } else {
            Ok(Self(raw))
        }
    }

    fn signal(&self) -> Result<(), i32> {
        // SAFETY: called only for a live event with modify rights.
        if unsafe { SetEvent(self.0) } == 0 {
            Err(FAILED)
        } else {
            Ok(())
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: this wrapper is the sole owner.
        unsafe { CloseHandle(self.0) };
    }
}

fn token(process: HANDLE) -> Result<Handle, i32> {
    let mut raw = 0;
    // SAFETY: process is borrowed and the output pointer is valid.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) } == 0 {
        return Err(FAILED);
    }
    Handle::new(raw)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum RunLevel {
    Standard,
    Limited,
    FileLimited,
    Administrator,
}

/// An explicit executable label, including one inherited when extracting an
/// archive, can cap a child at medium even when its parent is high. Read only
/// the label. An unlabeled file is normal and should not suppress "runas".
fn executable_label(path: &Path) -> Option<u32> {
    use windows_sys::Win32::Security::{
        GetAce, GetFileSecurityW, GetSecurityDescriptorSacl, IsValidAcl, ACE_HEADER,
        INHERIT_ONLY_ACE, LABEL_SECURITY_INFORMATION,
    };
    let path = wide(path);
    let mut len = 0;
    // SAFETY: query the required size, then keep the aligned, self-relative
    // descriptor alive while reading its label ACL. No audit rights needed.
    unsafe {
        GetFileSecurityW(path.as_ptr(), LABEL_SECURITY_INFORMATION, null_mut(), 0, &mut len);
        if len == 0 || len > 128 * 1024 {
            return None;
        }
        let mut data = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
        let descriptor = data.as_mut_ptr().cast();
        if GetFileSecurityW(path.as_ptr(), LABEL_SECURITY_INFORMATION, descriptor, len, &mut len) == 0 {
            return None;
        }
        let (mut present, mut acl, mut defaulted) = (0, null_mut(), 0);
        if GetSecurityDescriptorSacl(descriptor, &mut present, &mut acl, &mut defaulted) == 0
            || present == 0 || acl.is_null() || IsValidAcl(acl) == 0
        {
            return None;
        }
        for index in 0..u32::from((*acl).AceCount) {
            let mut ptr = null_mut();
            if GetAce(acl, index, &mut ptr) == 0 || ptr.is_null() {
                return None;
            }
            let header = &*ptr.cast::<ACE_HEADER>();
            // SYSTEM_MANDATORY_LABEL_ACE: header, access mask, S-1-16-RID.
            if header.AceType == 0x11 && u32::from(header.AceFlags) & INHERIT_ONLY_ACE == 0 && header.AceSize == 20 {
                let ace = std::slice::from_raw_parts(ptr.cast::<u8>(), 20);
                if ace[8..16] == [1, 1, 0, 0, 0, 0, 0, 16] {
                    return Some(u32::from_le_bytes(ace[16..20].try_into().ok()?));
                }
            }
        }
    }
    None
}

/// Windows can return TokenIsElevated for an administrator whose process
/// integrity still prevents interaction with high-integrity windows.
fn classify(elevated: bool, high: Option<bool>, label: Option<u32>) -> Option<RunLevel> {
    match (elevated, high) {
        (true, Some(true)) => Some(RunLevel::Administrator),
        (_, Some(false)) if label.is_some_and(|rid| rid < 0x3000) => Some(RunLevel::FileLimited),
        (false, _) => Some(RunLevel::Standard),
        (true, Some(false)) => Some(RunLevel::Limited),
        (true, None) => None,
    }
}

pub(super) fn run_level() -> Option<RunLevel> {
    let token = token(unsafe { GetCurrentProcess() }).ok()?;
    let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut len = 0;
    // SAFETY: the buffer is the exact struct requested by TokenElevation.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            (&mut info as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    };
    if ok == 0 {
        return None;
    }
    let high = nexterm_node_desktop::high_integrity();
    let label = if high == Some(false) {
        std::env::current_exe().ok().and_then(|path| executable_label(&path))
    } else {
        None
    };
    classify(info.TokenIsElevated != 0, high, label)
}

fn user(process: HANDLE) -> Result<Vec<usize>, i32> {
    let token = token(process)?;
    let mut len = 0;
    // SAFETY: first ask for the byte count, then allocate aligned space for TOKEN_USER
    // and its trailing SID. Returning the Vec keeps both pointers stable.
    unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut len) };
    if (len as usize) < size_of::<TOKEN_USER>() {
        return Err(FAILED);
    }
    let mut data = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
    if unsafe { GetTokenInformation(token.0, TokenUser, data.as_mut_ptr().cast(), len, &mut len) } == 0 {
        return Err(FAILED);
    }
    Ok(data)
}

fn image(process: HANDLE) -> Result<Vec<u16>, i32> {
    let mut len = 32_768;
    let mut path = vec![0u16; len as usize];
    // SAFETY: len is the capacity in UTF-16 code units.
    if unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) } == 0 {
        return Err(FAILED);
    }
    path.truncate(len as usize);
    Ok(path)
}

fn verify_parent(parent: HANDLE) -> Result<(), i32> {
    let this = unsafe { GetCurrentProcess() };
    let a = user(this)?;
    let b = user(parent)?;
    // SAFETY: both buffers contain a successful TokenUser result and outlive EqualSid.
    let same = unsafe {
        EqualSid(
            (*a.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            (*b.as_ptr().cast::<TOKEN_USER>()).User.Sid,
        )
    };
    if same == 0 {
        return Err(WRONG_USER);
    }
    if image(parent)? != image(this)? {
        return Err(FAILED);
    }
    Ok(())
}

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

fn parameters(dir: &Path, nonce: &str) -> Result<Vec<u16>, i32> {
    let dir = std::path::absolute(dir).map_err(|_| FAILED)?;
    let path: Vec<u16> = dir.as_os_str().encode_wide().collect();
    if path.contains(&0) || path.contains(&(b'"' as u16)) {
        return Err(FAILED);
    }
    let mut args: Vec<u16> = format!("{RESTART} {} {nonce} --data-dir \"", std::process::id())
        .encode_utf16()
        .collect();
    args.extend_from_slice(&path);
    // Windows argv parsing consumes backslashes immediately before the final quote.
    args.extend(path.iter().rev().take_while(|&&ch| ch == b'\\' as u16).copied());
    args.extend([b'"' as u16, 0]);
    Ok(args)
}

/// Two short-lived session-local signals. The child can announce readiness but cannot
/// commit the restart. The parent stays running after cancellation or preflight failure.
struct Signals {
    ready: Handle,
    commit: Handle,
}

impl Signals {
    fn connect(nonce: &str, create: bool) -> Result<Self, i32> {
        if nonce.len() != 32 || !nonce.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(FAILED);
        }
        let event = |name: &str, access| {
            let name = wide(format!("Local\\NextermNode-{nonce}-{name}"));
            // SAFETY: the name is NUL-terminated. Objects use the parent token's default
            // security descriptor. Refuse an existing object instead of reusing it.
            if create {
                let handle = Handle::new(unsafe { CreateEventW(null(), 1, 0, name.as_ptr()) })?;
                if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                    return Err(FAILED);
                }
                Ok(handle)
            } else {
                Handle::new(unsafe { OpenEventW(access, 0, name.as_ptr()) })
            }
        };
        Ok(Self {
            ready: event("ready", EVENT_MODIFY_STATE)?,
            commit: event("commit", SYNCHRONIZATION_SYNCHRONIZE)?,
        })
    }
}

fn confirm(owner: HWND, en: bool) -> bool {
    let text = if en {
        "Restart Nexterm Node as administrator? Connections will close. Allowed terminal, file and desktop operations will also run as administrator."
    } else {
        "以管理员身份重启 Nexterm Node？当前连接将断开，已授权的终端、文件和桌面操作也将使用管理员权限。"
    };
    // SAFETY: the owner is the visible GUI requesting this operation. Default to No.
    unsafe {
        GetForegroundWindow() == owner
            && MessageBoxW(
                owner,
                wide(text).as_ptr(),
                wide("Nexterm Node").as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) == IDYES
    }
}

struct Pending {
    child: Handle,
    signals: Signals,
}

impl Pending {
    fn commit(self) -> Result<(), i32> {
        // SAFETY: our process handle is live and supports synchronization.
        if unsafe { WaitForSingleObject(self.child.0, 0) } != WAIT_TIMEOUT {
            return Err(FAILED);
        }
        self.signals.commit.signal()
    }
}

/// Run on a blocking worker, keeping the old node operational while Windows asks for
/// consent. The WebView never supplies a path, command line or shell verb.
fn launch(owner: HWND, dir: &Path) -> Result<Option<Pending>, i32> {
    let nonce = format!("{:032x}", u128::from_le_bytes(nexterm_core::remote_crypto::random()));
    let signals = Signals::connect(&nonce, true)?;
    let args = parameters(dir, &nonce)?;
    let exe = wide(std::env::current_exe().map_err(|_| FAILED)?);
    let verb = wide("runas");
    // SAFETY: all string buffers live through the synchronous shell call. Ask for
    // ownership of the new process handle, with no automatic retries on cancellation.
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: owner,
        lpVerb: verb.as_ptr(),
        lpFile: exe.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..unsafe { std::mem::zeroed() }
    };
    let init = unsafe { CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
    let ok = unsafe { ShellExecuteExW(&mut info) };
    let error = unsafe { GetLastError() };
    if init >= 0 {
        unsafe { CoUninitialize() };
    }
    if ok == 0 {
        return if error == ERROR_CANCELLED { Ok(None) } else { Err(FAILED) };
    }
    let child = Handle::new(info.hProcess)?;
    let handles = [child.0, signals.ready.0];
    // SAFETY: both owned handles remain live throughout this bounded wait.
    match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, TIMEOUT_MS) } {
        WAIT_OBJECT_0 => {
            let mut code = FAILED as u32;
            unsafe { GetExitCodeProcess(child.0, &mut code) };
            Err(code as i32)
        }
        x if x == WAIT_OBJECT_0 + 1 => Ok(Some(Pending { child, signals })),
        _ => Err(FAILED),
    }
}

pub(super) fn profile_readable(dir: &Path) -> bool {
    // No creating or migrating data while the original GUI still owns the directory.
    let store = NodeStore::new(dir);
    std::fs::read_to_string(store.path(CONFIG_FILE)).is_ok_and(|s| NodeConfig::parse(&s).is_ok())
        && matches!(store.load_identity(), Ok(Some(_)))
        && store.load_node_id().is_ok()
        && store.load_devices().is_ok()
        && store.load_permanent().is_ok()
}

pub(super) fn before_start() -> Result<(), i32> {
    let args = std::env::args_os().skip(1).collect::<Vec<OsString>>();
    if args.first().is_none_or(|a| a != RESTART) {
        return Ok(());
    }
    if args.len() != 5 || args[3] != "--data-dir" || run_level() != Some(RunLevel::Administrator) {
        return Err(FAILED);
    }
    let pid = args[1].to_str().and_then(|s| s.parse::<u32>().ok()).ok_or(FAILED)?;
    let nonce = args[2].to_str().ok_or(FAILED)?;
    let dir = Path::new(&args[4]);
    if !dir.is_absolute() || pid == std::process::id() {
        return Err(FAILED);
    }
    // SAFETY: query and wait only. Holding this handle prevents reuse of the PID.
    let parent = Handle::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) })?;
    verify_parent(parent.0)?;
    let signals = Signals::connect(nonce, false)?;
    if !profile_readable(dir) {
        return Err(PROFILE_UNAVAILABLE);
    }
    signals.ready.signal()?;
    let handles = [signals.commit.0, parent.0];
    // SAFETY: wait for explicit commit AND shutdown. Neither a parent crash nor an
    // expired reply alone can launch a replacement or compete for the instance lock.
    if unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 1, TIMEOUT_MS) } != WAIT_OBJECT_0 {
        return Err(FAILED);
    }
    Ok(())
}

#[tauri::command]
pub(super) async fn restart_as_admin(window: WebviewWindow, app: AppHandle) -> Result<(), String> {
    let state = app.state::<super::AppState>();
    let en = super::lock(&state.prefs).english();
    let busy = if en {
        "Finish active sessions and connection requests first."
    } else {
        "请先结束当前会话并处理连接请求。"
    };
    let failed = if en {
        "Could not restart Nexterm Node as administrator."
    } else {
        "无法以管理员身份重启 Nexterm Node。"
    };
    let _guard = IN_PROGRESS.try_lock().map_err(|_| failed)?;
    if window.label() != "main" || !matches!(run_level(), Some(RunLevel::Standard | RunLevel::Limited)) || state.quitting.load(Ordering::Acquire) {
        return Err(failed.into());
    }
    if !state.ctl.can_restart().await {
        return Err(busy.into());
    }
    let owner = window.hwnd().map_err(|_| failed)?.0 as isize;
    if !tauri::async_runtime::spawn_blocking(move || confirm(owner, en))
        .await
        .map_err(|_| failed)?
    {
        return Ok(());
    }
    if state.quitting.load(Ordering::Acquire) || !state.ctl.can_restart().await {
        return Err(busy.into());
    }
    let dir = state.ctl.dir().to_owned();
    let result = tauri::async_runtime::spawn_blocking(move || launch(owner, &dir))
        .await
        .map_err(|_| failed)?;
    let child = match result {
        Ok(None) => return Ok(()),
        Ok(Some(child)) => child,
        Err(WRONG_USER) => {
            return Err(if en {
                "Use the same Windows account."
            } else {
                "请使用当前 Windows 账户。"
            }
            .into())
        }
        Err(PROFILE_UNAVAILABLE) => {
            return Err(if en {
                "Cannot read this node's data."
            } else {
                "无法读取当前节点数据。"
            }
            .into())
        }
        Err(_) => return Err(failed.into()),
    };
    if state.quitting.load(Ordering::Acquire) || !state.ctl.can_restart().await {
        return Err(busy.into());
    }
    child.commit().map_err(|_| failed)?;
    super::quit(&app);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};

    #[test]
    fn medium_integrity_administrator_cannot_be_reported_as_fully_elevated() {
        assert_eq!(classify(true, Some(false), None), Some(RunLevel::Limited));
        assert_eq!(classify(true, Some(true), None), Some(RunLevel::Administrator));
        assert_eq!(classify(false, Some(false), None), Some(RunLevel::Standard));
        assert_eq!(classify(false, Some(true), None), Some(RunLevel::Standard));
        assert_eq!(classify(true, None, None), None);
    }

    #[test]
    fn a_file_label_below_high_makes_restarting_the_same_exe_ineffective() {
        for elevated in [false, true] {
            assert_eq!(classify(elevated, Some(false), Some(8192)), Some(RunLevel::FileLimited));
            assert_ne!(classify(elevated, Some(false), Some(12288)), Some(RunLevel::FileLimited));
        }
        assert_eq!(classify(true, Some(true), Some(8192)), Some(RunLevel::Administrator));
        let path = std::env::current_exe().unwrap();
        let label = executable_label(&path);
        eprintln!("Node executable label: {label:?}, running level: {:?}", run_level());
        assert_eq!(executable_label(&path.join("absent")), None);
        if nexterm_node_desktop::high_integrity() == Some(false) && label == Some(8192) {
            assert_eq!(run_level(), Some(RunLevel::FileLimited));
        }
    }

    #[test]
    fn queries_this_process_without_prompting() {
        assert!(run_level().is_some());
        let process =
            Handle::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, std::process::id()) }).unwrap();
        assert_eq!(verify_parent(process.0), Ok(()));
    }

    #[test]
    fn command_line_round_trips_one_absolute_data_directory() {
        for dir in [r"C:\", r"C:\资料 & Node (test)\", r"local data\节点"] {
            let dir = Path::new(dir);
            let args = parameters(dir, "test").unwrap();
            let line: Vec<u16> = "node.exe ".encode_utf16().chain(args).collect();
            let mut n = 0;
            // SAFETY: CommandLineToArgvW returns n NUL-terminated strings. Free its
            // single allocation only after copying the arguments.
            let values = unsafe {
                let raw = CommandLineToArgvW(line.as_ptr(), &mut n);
                assert!(!raw.is_null());
                let args: Vec<String> = std::slice::from_raw_parts(raw, n as usize)
                    .iter()
                    .map(|s| {
                        let mut len = 0;
                        while *s.add(len) != 0 {
                            len += 1;
                        }
                        String::from_utf16(std::slice::from_raw_parts(*s, len)).unwrap()
                    })
                    .collect();
                LocalFree(raw.cast());
                args
            };
            assert_eq!(values.len(), 6);
            assert_eq!(values[1], RESTART);
            assert_eq!(values[2], std::process::id().to_string());
            assert_eq!(values[3], "test");
            assert_eq!(values[4], "--data-dir");
            assert_eq!(values[5], std::path::absolute(dir).unwrap().to_str().unwrap());
        }
        assert!(parameters(Path::new("C:\\invalid\" --extra"), "test").is_err());
    }

    #[test]
    fn handoff_requires_ready_and_separate_parent_commit() {
        let nonce = format!("{:032x}", u128::from_le_bytes(nexterm_core::remote_crypto::random()));
        assert!(Signals::connect("invalid", true).is_err());
        assert!(Signals::connect(&nonce, false).is_err());
        let parent = Signals::connect(&nonce, true).unwrap();
        assert!(Signals::connect(&nonce, true).is_err());
        let child = Signals::connect(&nonce, false).unwrap();
        assert_eq!(unsafe { WaitForSingleObject(parent.ready.0, 0) }, WAIT_TIMEOUT);
        child.ready.signal().unwrap();
        assert_eq!(unsafe { WaitForSingleObject(parent.ready.0, 0) }, WAIT_OBJECT_0);
        assert!(child.commit.signal().is_err(), "child cannot commit its own restart");
        assert_eq!(unsafe { WaitForSingleObject(child.commit.0, 0) }, WAIT_TIMEOUT);
        parent.commit.signal().unwrap();
        assert_eq!(unsafe { WaitForSingleObject(child.commit.0, 0) }, WAIT_OBJECT_0);
        drop((parent, child));
        assert!(Signals::connect(&nonce, false).is_err());
    }

    #[test]
    fn two_process_handoff_without_prompt_or_privilege_change() {
        use std::os::windows::process::CommandExt;
        const CHILD: &str = "NEXTERM_TEST_GUI_HANDOFF";
        if let Ok(value) = std::env::var(CHILD) {
            let (pid, nonce) = value.split_once('/').unwrap();
            let parent =
                Handle::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid.parse().unwrap()) })
                    .unwrap();
            verify_parent(parent.0).unwrap();
            let signals = Signals::connect(nonce, false).unwrap();
            assert_eq!(unsafe { WaitForSingleObject(signals.commit.0, 0) }, WAIT_TIMEOUT);
            signals.ready.signal().unwrap();
            assert_eq!(unsafe { WaitForSingleObject(signals.commit.0, TIMEOUT_MS) }, WAIT_OBJECT_0);
            return;
        }
        let nonce = format!("{:032x}", u128::from_le_bytes(nexterm_core::remote_crypto::random()));
        let signals = Signals::connect(&nonce, true).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "elevation::tests::two_process_handoff_without_prompt_or_privilege_change",
            ])
            .env(CHILD, format!("{}/{nonce}", std::process::id()))
            .creation_flags(0x0800_0000)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let ready = unsafe { WaitForSingleObject(signals.ready.0, TIMEOUT_MS) };
        signals.commit.signal().unwrap();
        let outcome = child.wait().unwrap();
        assert_eq!(ready, WAIT_OBJECT_0);
        assert!(outcome.success());
    }
}
