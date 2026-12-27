//! Opt-in check against a real WebView2, with its own windows and a temporary profile:
//! `NEXTERM_WEBVIEW_LAB=1 cargo test --lib drop_paths::lab -- --ignored`.
//! DevTools drops real files on a window made by Rust, one made by the page, and one that
//! must not get paths.

use std::{borrow::Cow, sync::mpsc, thread, time::Duration};

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use tauri::{
    utils::{
        assets::{AssetKey, AssetsIter, CspHash},
        config::AppDirectoriesOverride,
    },
    AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder,
};
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
use windows::core::HSTRING;

const HTML: &str = concat!(
    r#"<!doctype html><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'">
<body style="height:100vh"><script>"#,
    include_str!("lab.js"),
    "</script>"
);

struct Page;
impl tauri::Assets<tauri::Wry> for Page {
    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        (key.as_ref() == "/index.html").then_some(Cow::Borrowed(HTML.as_bytes()))
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::once((Cow::Borrowed("/index.html"), Cow::Borrowed(HTML.as_bytes()))))
    }

    fn csp_hashes(&self, _: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

struct Lab(mpsc::Sender<Value>);

#[tauri::command]
fn lab_report(lab: State<'_, Lab>, data: Value) {
    let _ = lab.0.send(data);
}

fn next(rx: &mpsc::Receiver<Value>) -> Result<Value> {
    rx.recv_timeout(Duration::from_secs(20)).context("the page did not answer")
}

/// A drop as the browser process delivers it: trusted events with real files.
fn drop_files(app: &AppHandle, label: &str, files: &[String]) -> Result<()> {
    let window = app.get_webview_window(label).context("no window")?;
    for kind in ["dragEnter", "dragOver", "drop"] {
        let params = json!({ "type": kind, "x": 100, "y": 100, "data": { "items": [], "files": files, "dragOperationsMask": 1 } }).to_string();
        let (tx, rx) = mpsc::channel();
        window.with_webview(move |w| unsafe {
            let done = tx.clone();
            let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, _| {
                let _ = done.send(result);
                Ok(())
            }));
            let call = w.controller().CoreWebView2().and_then(|core| {
                core.CallDevToolsProtocolMethod(&HSTRING::from("Input.dispatchDragEvent"), &HSTRING::from(params), &handler)
            });
            if call.is_err() {
                let _ = tx.send(call);
            }
        })?;
        rx.recv_timeout(Duration::from_secs(10)).context(kind)??;
    }
    Ok(())
}

fn drive(app: &AppHandle, rx: &mpsc::Receiver<Value>, files: &[String]) -> Result<()> {
    ensure!(next(rx)? == json!({ "label": "main", "ready": true }));
    let main = app.get_webview_window("main").context("main")?;
    for label in ["term-lab", "ctx-menu"] {
        let options = json!({
            "label": label, "url": "index.html", "x": -4000, "y": -4000, "width": 400, "height": 300,
            "dragDropEnabled": false, "focus": false, "skipTaskbar": true, "decorations": false,
        });
        main.eval(format!("openOther({options})"))?;
        ensure!(next(rx)? == json!({ "label": label, "ready": true }));
    }
    for (label, paths) in [("main", json!(files)), ("term-lab", json!(files)), ("ctx-menu", json!("no answer"))] {
        drop_files(app, label, files)?;
        let report = next(rx)?;
        eprintln!("DROP {report}");
        ensure!(report["label"] == label && report["paths"] == paths, "{label}: {report}");
        ensure!(report["heads"][0] == "SQLite format 3\0" && report["types"] == json!(["Files"]) && report["madeUp"] == "TypeError", "{label}: {report}");
    }
    // Answers stay in the frame that asked, and nothing upset wry's or Tauri's IPC.
    for label in ["main", "term-lab", "ctx-menu"] {
        app.get_webview_window(label).context(label)?.eval("summary()")?;
        let report = next(rx)?;
        eprintln!("SUMMARY {report}");
        ensure!(report == json!({ "label": label, "messages": 0, "errors": [] }), "{report}");
    }
    Ok(())
}

#[test]
#[ignore = "Windows WebView2, run in a separate test process"]
fn paths_of_dropped_files() -> Result<()> {
    let profile = tempfile::Builder::new().prefix("nexterm-drop-lab-").tempdir()?;
    let root = profile.path().to_path_buf();
    let mut files = Vec::new();
    for name in ["app.db", "数据 100%.sqlite"] {
        let path = root.join(name);
        std::fs::write(&path, b"SQLite format 3\0rest")?;
        files.push(path.to_string_lossy().into_owned());
    }

    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    context.config_mut().build.dev_url = None;
    context.config_mut().app.app_directories_override = Some(AppDirectoriesOverride::Root(root.clone()));
    context.set_assets(Box::new(Page));

    let (tx, rx) = mpsc::channel();
    let app = tauri::Builder::default()
        .any_thread()
        .plugin(super::init())
        .manage(Lab(tx))
        .invoke_handler(tauri::generate_handler![lab_report])
        .setup(move |app| {
            // Never the user's own WebView2 profile.
            if !app.path().app_local_data_dir()?.starts_with(&root) {
                return Err("the profile is not in the temporary folder".into());
            }
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .inner_size(400., 300.)
                .position(-4000., -4000.)
                .focused(false)
                .skip_taskbar(true)
                .decorations(false)
                .disable_drag_drop_handler()
                .build()?;
            Ok(())
        })
        .build(context)?;
    let handle = app.handle().clone();
    let driver = thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drive(&handle, &rx, &files)));
        if !matches!(outcome, Ok(Ok(()))) {
            for (label, window) in handle.webview_windows() {
                let (tx, rx) = mpsc::channel();
                let _ = window.eval_with_callback("[location.href, document.readyState, typeof messages, typeof errors == 'undefined' ? '' : errors.join()].join(' | ')", move |state| {
                    let _ = tx.send(state);
                });
                eprintln!("PAGE {label}: {:?}", rx.recv_timeout(Duration::from_secs(3)));
            }
        }
        for window in handle.webview_windows().values() {
            let _ = window.destroy();
        }
        handle.exit(0);
        outcome
    });
    app.run_return(|_, _| {});
    let result = driver.join().expect("driver panicked");
    // The browser process keeps its profile open for a moment.
    for _ in 0..50 {
        if std::fs::remove_dir_all(profile.path()).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    result.unwrap_or_else(|e| std::panic::resume_unwind(e))
}
