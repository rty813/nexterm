//! Windows clipboard transport shared by the RDP viewer and the Node desktop worker.
//! A Node clipboard is attached only to the current, authenticated desktop stream.
#![cfg(windows)]

use std::sync::mpsc;

use anyhow::{anyhow, Context, Result};
use ironrdp_cliprdr::backend::{ClipboardMessageProxy, CliprdrBackendFactory};
use ironrdp_cliprdr_native::WinClipboard;
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumThreadWindows, GetClassNameW, GetMessageW, PostThreadMessageW,
    SendMessageW, TranslateMessage, MSG, WM_ACTIVATEAPP, WM_CLIPBOARDUPDATE, WM_QUIT,
};

mod node;
pub use node::{sequence, Node, NodeAccess};

/// Owns a clipboard for one connection. Plain RDP can recreate a backend after
/// reconnecting. Node sessions start their worker after channel authentication.
pub struct Clipboard {
    pub factory: Box<dyn CliprdrBackendFactory + Send>,
    _worker: Option<Worker>,
}

impl Clipboard {
    pub fn rdp(proxy: impl ClipboardMessageProxy + 'static, files: bool) -> Result<Self> {
        let (worker, factory) = spawn(proxy, files, || true, |factory| factory)?;
        Ok(Self {
            factory,
            _worker: Some(worker),
        })
    }

    pub fn node(node: Node) -> Self {
        Self {
            factory: Box::new(node),
            _worker: None,
        }
    }
}

unsafe extern "system" fn deactivate_monitor(window: HWND, _: LPARAM) -> BOOL {
    let mut class = [0u16; 64];
    // SAFETY: the callback enumerates only windows created on this thread.
    let len = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    if len > 0 && String::from_utf16_lossy(&class[..len as usize]) == "IronRDPClipboardMonitor" {
        // A standalone STA never receives normal GUI activation updates. Tell the
        // native monitor to notify on local changes. It rejects its own updates.
        unsafe { SendMessageW(window, WM_ACTIVATEAPP, 0, 0) };
    }
    1
}

struct Worker(u32);
impl Drop for Worker {
    fn drop(&mut self) {
        // SAFETY: this is our hidden clipboard thread's message queue.
        unsafe { PostThreadMessageW(self.0, WM_QUIT, 0, 0) };
    }
}

struct Apartment(bool);
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balanced on the STA after WinClipboard has closed OLE.
            unsafe { CoUninitialize() };
        }
    }
}

/// Native stream objects must be created from a single-threaded apartment.
/// Pasting files then reads through COM streams, without a staging directory.
fn spawn<T: Send + 'static>(
    proxy: impl ClipboardMessageProxy + 'static,
    files: bool,
    begin_copy: impl Fn() -> bool + Send + 'static,
    initialize: impl FnOnce(Box<dyn CliprdrBackendFactory + Send>) -> T + Send + 'static,
) -> Result<(Worker, T)> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("rdp-clipboard".into())
        .spawn(move || {
            // SAFETY: a fresh thread that has not entered COM yet.
            let _apartment = Apartment(unsafe {
                CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0
            });
            let clipboard = match WinClipboard::with_file_transfer(proxy, files) {
                Ok(c) => c,
                Err(err) => {
                    let _ = tx.send(Err(anyhow!("{err}")));
                    return;
                }
            };
            let thread = unsafe { GetCurrentThreadId() };
            // SAFETY: no window on another thread is touched.
            unsafe { EnumThreadWindows(thread, Some(deactivate_monitor), 0) };
            let backend = initialize(clipboard.backend_factory());
            if tx.send(Ok((Worker(thread), backend))).is_err() {
                return;
            }
            // SAFETY: this thread owns its hidden WinClipboard window and MSG.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                    // A Node share must be active before enumerating a local
                    // folder. The proxy checks the same epoch again afterwards.
                    if msg.message == WM_CLIPBOARDUPDATE && !begin_copy() {
                        continue;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })
        .context("无法启动剪贴板线程")?;
    rx.recv().context("剪贴板线程未启动")?
}
