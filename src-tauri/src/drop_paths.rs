//! Real paths of files dropped on a window.
//!
//! Windows use `dragDropEnabled: false` (HTML5 tab dragging needs it), so a drop gives the page
//! `File` objects without their path. WebView2 can tell it: script posts the files with
//! `chrome.webview.postMessageWithAdditionalObjects` and they arrive as `ICoreWebView2File`.
//!
//! The page's own message event is taken: wry's IPC handler fails on anything but a string, and
//! WebView2 then does not call the handlers after it. A child frame has a message event of its
//! own that wry does not use, so the page posts through a hidden, empty frame named `FRAME`, and
//! the paths go back to that frame, which no other window can see. The page's side is
//! `src/services/dropPaths.ts`.

use tauri::plugin::{Builder, TauriPlugin};
use tauri::Wry;

#[cfg(all(test, nexterm_webview_lab))]
mod lab;

/// Hooks every app window as its webview is created, whichever side created it.
pub fn init() -> TauriPlugin<Wry> {
    Builder::new("drop-paths")
        .on_webview_ready(|webview| {
            #[cfg(windows)]
            if takes_drops(webview.label()) {
                use tauri::Manager;
                let origins = page_origins(webview.app_handle().config().build.dev_url.as_ref().filter(|_| tauri::is_dev()));
                let hooked = webview.with_webview(move |platform| {
                    if let Err(e) = win::hook(&platform, origins) {
                        eprintln!("drop paths: {e}");
                    }
                });
                if let Err(e) = hooked {
                    eprintln!("drop paths: {e}");
                }
            }
            #[cfg(not(windows))]
            let _ = webview;
        })
        .build()
}

/// Windows that show the app itself. Others (OAuth pages, the menu host) never get paths.
#[cfg(windows)]
fn takes_drops(label: &str) -> bool {
    label == "main" || label.starts_with("term-")
}

/// Origins of the app's own page: Tauri's asset host, and the Vite server in development.
#[cfg(windows)]
fn page_origins(dev_url: Option<&tauri::Url>) -> Vec<tauri::Url> {
    let own = tauri::Url::parse("http://tauri.localhost").expect("valid URL");
    std::iter::once(own).chain(dev_url.cloned()).collect()
}

#[cfg(windows)]
fn from_app(source: &str, origins: &[tauri::Url]) -> bool {
    tauri::Url::parse(source).is_ok_and(|url| origins.iter().any(|o| o.origin() == url.origin()))
}

#[cfg(windows)]
mod win {
    use serde::Deserialize;
    use serde_json::json;
    use tauri::webview::PlatformWebview;
    use webview2_com::{
        take_pwstr,
        Microsoft::Web::WebView2::Win32::{
            ICoreWebView2, ICoreWebView2File, ICoreWebView2Frame, ICoreWebView2Frame2, ICoreWebView2WebMessageReceivedEventArgs,
            ICoreWebView2WebMessageReceivedEventArgs2, ICoreWebView2_4,
        },
        FrameCreatedEventHandler, FrameWebMessageReceivedEventHandler,
    };
    use windows::core::{Interface, Result, HSTRING, PWSTR};

    const FRAME: &str = "nexterm-drop-paths";
    const MAX_FILES: u32 = 256;

    #[derive(Deserialize)]
    struct Request {
        id: u32,
    }

    pub(super) fn hook(webview: &PlatformWebview, origins: Vec<tauri::Url>) -> Result<()> {
        // SAFETY: called on the window's thread. The handler lives as long as the webview.
        unsafe {
            let core: ICoreWebView2_4 = webview.controller().CoreWebView2()?.cast()?;
            let mut token = Default::default();
            core.add_FrameCreated(
                &FrameCreatedEventHandler::create(Box::new(move |core, args| {
                    if let (Some(core), Some(args)) = (core, args) {
                        let _ = watch(&core, &args.Frame()?, &origins);
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
    }

    /// Listens to the page's frame. Plugin views are frames too: they have another name.
    unsafe fn watch(core: &ICoreWebView2, frame: &ICoreWebView2Frame, origins: &[tauri::Url]) -> Result<()> {
        let mut name = PWSTR::null();
        frame.Name(&mut name)?;
        let mut page = PWSTR::null();
        core.Source(&mut page)?;
        let (name, page) = (take_pwstr(name), take_pwstr(page));
        if name != FRAME || !super::from_app(&page, origins) {
            return Ok(());
        }
        let mut token = Default::default();
        frame.cast::<ICoreWebView2Frame2>()?.add_WebMessageReceived(
            &FrameWebMessageReceivedEventHandler::create(Box::new(|frame, args| {
                if let (Some(frame), Some(args)) = (frame, args) {
                    let _ = answer(&frame, &args);
                }
                Ok(())
            })),
            &mut token,
        )
    }

    unsafe fn answer(frame: &ICoreWebView2Frame, args: &ICoreWebView2WebMessageReceivedEventArgs) -> Result<()> {
        let mut message = PWSTR::null();
        args.WebMessageAsJson(&mut message)?;
        let Ok(request) = serde_json::from_str::<Request>(&take_pwstr(message)) else {
            return Ok(());
        };
        let objects = args.cast::<ICoreWebView2WebMessageReceivedEventArgs2>()?.AdditionalObjects()?;
        let mut count = 0;
        objects.Count(&mut count)?;
        let paths: Vec<Option<String>> =
            (0..count.min(MAX_FILES)).map(|i| objects.GetValueAtIndex(i).and_then(|o| path_of(&o)).ok().flatten()).collect();
        let reply = json!({ "id": request.id, "paths": paths });
        frame.cast::<ICoreWebView2Frame2>()?.PostWebMessageAsJson(&HSTRING::from(reply.to_string()))
    }

    /// None for a file made by a script, which has no path.
    unsafe fn path_of(object: &windows::core::IUnknown) -> Result<Option<String>> {
        let mut path = PWSTR::null();
        object.cast::<ICoreWebView2File>()?.Path(&mut path)?;
        Ok(Some(take_pwstr(path)).filter(|p| !p.is_empty()))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn only_app_windows() {
        assert!(takes_drops("main") && takes_drops("term-abc"));
        assert!(!takes_drops("ctx-menu") && !takes_drops("oauth-1") && !takes_drops("mainx"));
    }

    #[test]
    fn only_the_apps_page() {
        let own = page_origins(None);
        assert!(from_app("http://tauri.localhost/index.html#window", &own));
        for other in ["http://localhost:1420/", "https://example.com/", "http://tauri.localhost.example.com/", "http://tauri.localhost:81/", "about:blank", ""] {
            assert!(!from_app(other, &own), "{other}");
        }
        let dev = page_origins(Some(&tauri::Url::parse("http://localhost:1420").unwrap()));
        assert!(from_app("http://localhost:1420/#window", &dev));
        assert!(!from_app("http://localhost:1421/", &dev));
    }
}
