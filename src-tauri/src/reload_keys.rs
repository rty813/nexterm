//! Stops WebView2 from reloading the page on its browser shortcuts (F5, Ctrl+R, the keyboard's
//! Refresh key). A reload restarts the whole frontend, so every open session would be gone
//! without a word (#55).
//!
//! Only the browser's own action is turned off: the key still reaches the page, where F5
//! refreshes a file list, runs a query or goes to the terminal. Doing it here rather than in a
//! page `keydown` listener also covers plugin iframes and components that stop propagation.

use tauri::{
    plugin::{Builder, TauriPlugin},
    Runtime,
};

const VK_BROWSER_REFRESH: u32 = 0xA8;
const VK_F5: u32 = 0x74;
const VK_R: u32 = 0x52;

/// Whether the browser would reload the page on this key (with or without Shift).
fn reloads(key: u32, ctrl: bool) -> bool {
    matches!(key, VK_F5 | VK_BROWSER_REFRESH) || (key == VK_R && ctrl)
}

/// Applies to every window showing the app. The OAuth login window shows a web page, where
/// reloading is useful and loses nothing.
fn applies_to(label: &str) -> bool {
    !label.starts_with("oauth-")
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("reload-keys")
        .on_webview_ready(|webview| {
            if !applies_to(webview.label()) {
                return;
            }
            #[cfg(windows)]
            let _ = webview.with_webview(|webview| {
                if let Err(e) = win::block(&webview.controller()) {
                    eprintln!("could not turn off the page reload shortcuts: {e}");
                }
            });
        })
        .build()
}

#[cfg(windows)]
mod win {
    use webview2_com::{
        AcceleratorKeyPressedEventHandler,
        Microsoft::Web::WebView2::Win32::{
            ICoreWebView2AcceleratorKeyPressedEventArgs2, ICoreWebView2Controller,
        },
    };
    use windows::core::{Interface, Result};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};

    pub fn block(controller: &ICoreWebView2Controller) -> Result<()> {
        let handler = AcceleratorKeyPressedEventHandler::create(Box::new(|_, args| {
            let Some(args) = args else { return Ok(()) };
            let mut key = 0;
            // SAFETY: called by WebView2 on the window's thread with live event arguments.
            unsafe {
                args.VirtualKey(&mut key)?;
                if super::reloads(key, GetKeyState(VK_CONTROL as i32) < 0) {
                    args.cast::<ICoreWebView2AcceleratorKeyPressedEventArgs2>()?
                        .SetIsBrowserAcceleratorKeyEnabled(false)?;
                }
            }
            Ok(())
        }));
        let mut token = 0;
        // SAFETY: `with_webview` runs this on the window's thread; WebView2 keeps the handler.
        unsafe { controller.add_AcceleratorKeyPressed(&handler, &mut token) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reload_keys() {
        assert!(reloads(VK_F5, false));
        assert!(reloads(VK_F5, true));
        assert!(reloads(VK_BROWSER_REFRESH, false));
        assert!(reloads(VK_R, true));
        assert!(!reloads(VK_R, false));
        assert!(!reloads(0x75, false)); // F6
        assert!(!reloads(0x46, true)); // Ctrl+F
    }

    #[test]
    fn app_windows_only() {
        for label in ["main", "term-1", "ctxmenu"] {
            assert!(applies_to(label));
        }
        assert!(!applies_to("oauth-0123"));
    }
}
