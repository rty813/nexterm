//! Opt-in Windows rendering check, one WebView2 event loop per test process.
//! The Node peer supplies generated pixels. Only this test page can receive them.

use std::{
    borrow::Cow,
    sync::{mpsc, Arc, OnceLock, Weak},
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use tauri::{
    ipc::{Channel, InvokeResponseBody},
    utils::{
        assets::{AssetKey, AssetsIter, CspHash},
        config::AppDirectoriesOverride,
    },
    Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

use super::super::ChannelSink;
use super::{FrameOut, Quality};

const HTML: &str = concat!(
    r#"<!doctype html><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src ipc: http://ipc.localhost https://ipc.localhost">
<style>body{margin:0}canvas{display:block;width:100vw;height:100vh;object-fit:contain}</style>
<canvas></canvas><script>"#,
    include_str!("webview_test.js"),
    "</script>"
);

struct Page;
impl tauri::Assets<tauri::Wry> for Page {
    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        (key.as_ref() == "/index.html").then_some(Cow::Borrowed(HTML.as_bytes()))
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::once((
            Cow::Borrowed("/index.html"),
            Cow::Borrowed(HTML.as_bytes()),
        )))
    }

    fn csp_hashes(&self, _: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

enum Event {
    Ready(Arc<FrameOut>),
    Report(Value),
}

struct Lab {
    shared: bool,
    events: mpsc::Sender<Event>,
    // Drop the channel as soon as the driver and final pending ACK have
    // finished. A strong reference in the app state would keep the page alive.
    frames: OnceLock<Weak<FrameOut>>,
}

#[tauri::command]
fn lab_open(
    window: WebviewWindow,
    lab: State<'_, Lab>,
    channel: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    let sink = ChannelSink::new(window, channel, lab.shared);
    let frames = Arc::new(FrameOut::new(Box::new(sink)));
    lab.frames
        .set(Arc::downgrade(&frames))
        .map_err(|_| "duplicate renderer")?;
    lab.events
        .send(Event::Ready(frames))
        .map_err(|_| "driver stopped".to_string())
}

#[tauri::command(async)]
fn lab_ack(lab: State<'_, Lab>, seq: u32) {
    if let Some(frames) = lab.frames.get().and_then(Weak::upgrade) {
        frames.ack(seq);
    }
}

#[tauri::command(async)]
fn lab_buffer_ready(window: WebviewWindow, lab: State<'_, Lab>, buffer_id: u32) -> bool {
    lab.frames
        .get()
        .and_then(Weak::upgrade)
        .is_some_and(|frames| frames.buffer_ready(window.label(), buffer_id))
}

#[tauri::command]
fn lab_report(lab: State<'_, Lab>, data: Value) {
    let _ = lab.events.send(Event::Report(data));
}

fn per_second(samples: &[f64], seconds: u64) -> Vec<u32> {
    let mut buckets = vec![0; seconds as usize];
    for ms in samples {
        if let Some(count) = buckets.get_mut((*ms / 1000.) as usize) {
            *count += 1;
        }
    }
    buckets
}

fn drive(rx: mpsc::Receiver<Event>, quality: Quality, shared: bool) -> Result<()> {
    let recovery = std::env::var("NEXTERM_WEBVIEW_RECOVERY").as_deref() == Ok("1");
    let seconds = if recovery { 20 } else { 8 };
    let frames = match rx
        .recv_timeout(Duration::from_secs(30))
        .context("WebView2 did not load")?
    {
        Event::Ready(frames) => frames,
        Event::Report(data) => bail!("renderer startup: {data}"),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    let result = runtime.block_on(super::webview_run(frames.clone(), seconds, quality));
    runtime.shutdown_timeout(Duration::from_secs(3));
    if let Ok(Event::Report(data)) = rx.try_recv() {
        bail!("renderer ended while the stream was active: {data}");
    }
    result?;
    let deadline = Instant::now() + Duration::from_secs(6);
    while frames.in_flight() != 0 {
        ensure!(
            Instant::now() < deadline,
            "timed out draining WebView2 ACKs"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let issued = frames.issued();
    let size = frames.size();
    drop(frames); // retire the mappings, then end the ordered channel
    let Event::Report(mut data) = rx
        .recv_timeout(Duration::from_secs(10))
        .context("missing WebView2 report")?
    else {
        bail!("unexpected second renderer");
    };
    ensure!(data.get("error").is_none(), "renderer: {data}");
    let arrivals: Vec<f64> = serde_json::from_value(data["arrivals"].take())?;
    let draws: Vec<f64> = serde_json::from_value(data["draws"].take())?;
    let mut put: Vec<f64> = serde_json::from_value(data["putMs"].take())?;
    ensure!(
        !put.is_empty() && put.len() == arrivals.len(),
        "no canvas writes"
    );
    put.sort_by(f64::total_cmp);
    let arrived = per_second(&arrivals, seconds);
    let displayed = per_second(&draws, seconds);
    let fps = |samples: &[u32]| f64::from(samples.iter().sum::<u32>()) / seconds as f64;
    let missed = issued.saturating_sub(arrivals.len() as u32);
    let report = json!({
        "quality":quality, "transport":if shared {"shared"} else {"raw"}, "seconds":seconds,
        "arrivalFps":fps(&arrived), "renderFps":fps(&displayed),
        "arrivalsPerSecond":arrived, "renderedPerSecond":displayed,
        "issued":issued, "missingBatches":missed,
        "putMeanMs":put.iter().sum::<f64>() / put.len() as f64,
        "putP95Ms":put[(put.len()-1)*95/100],
    });
    let fields = data.as_object_mut().context("unexpected renderer result")?;
    fields.retain(|_, v| !v.is_null());
    fields.extend(report.as_object().unwrap().clone());
    eprintln!("WEBVIEW_RENDER {data}");
    if recovery && quality == Quality::Auto {
        ensure!(size == (3440, 1440), "idle desktop did not return to native size");
    }
    ensure!(
        data["nonBlack"] == true && data["canvas"] == json!(size),
        "blank or mismatched surface"
    );
    ensure!(
        arrivals.len() == issued as usize && data["lastSeq"] == issued,
        "channel lost a batch"
    );
    ensure!(
        data["liveSlots"] == 0 && data["retired"] == data["posted"],
        "buffer not retired"
    );
    if shared {
        ensure!(
            data["shared"].as_u64().unwrap_or_default() > 0,
            "no shared buffer reached the canvas"
        );
    } else {
        ensure!(
            data["shared"] == 0 && data["posted"] == 0,
            "unexpected shared buffer"
        );
    }
    ensure!(!draws.is_empty(), "WebView2 supplied no animation frames");
    Ok(())
}

#[test]
#[ignore = "Windows WebView2, synthetic local Node, run in a separate test process"]
fn node_webview2() -> Result<()> {
    let shared = std::env::var("NEXTERM_WEBVIEW_SHARED").as_deref() == Ok("1");
    let quality = match std::env::var("NEXTERM_WEBVIEW_QUALITY").as_deref() {
        Ok("speed") => Quality::Speed,
        Ok("quality") => Quality::Quality,
        _ => Quality::Auto,
    };
    let profile = tempfile::Builder::new()
        .prefix("webview-lab-")
        .tempdir_in(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target"))?;
    let browser_path = profile.path().join("browser");
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    context.config_mut().build.dev_url = None;
    context.config_mut().app.app_directories_override =
        Some(AppDirectoriesOverride::Root(profile.path().into()));
    context.set_assets(Box::new(Page));

    let (events, rx) = mpsc::channel();
    let app = tauri::Builder::default().any_thread()
        .manage(Lab { shared, events, frames: OnceLock::new() })
        .invoke_handler(tauri::generate_handler![lab_open, lab_ack, lab_buffer_ready, lab_report])
        .setup(move |app| {
            let left = app.available_monitors()?.iter().map(|m| m.position().x).min().unwrap_or(0);
            // Keep the compositor active without showing UI on any monitor.
            WebviewWindowBuilder::new(app, "desktop-lab", WebviewUrl::App("index.html".into()))
                .title("Nexterm WebView2 rendering test")
                .inner_size(1280., 720.)
                .position(f64::from(left.min(0)) - 2000., -2000.)
                .focused(false).focusable(false).skip_taskbar(true).decorations(false)
                .disable_drag_drop_handler()
                .data_directory(browser_path)
                .additional_browser_args("--disable-background-networking --disable-component-update --disable-backgrounding-occluded-windows --disable-renderer-backgrounding --disable-background-timer-throttling --disable-features=CalculateNativeWinOcclusion")
                .on_navigation(|url| url.host_str() == Some("tauri.localhost") && matches!(url.scheme(), "http" | "https"))
                .build()?;
            Ok(())
        })
        .build(context)?;
    let handle = app.handle().clone();
    let driver = thread::spawn(move || {
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drive(rx, quality, shared)));
        if let Some(window) = handle.get_webview_window("desktop-lab") {
            let _ = window.destroy();
        }
        handle.exit(0);
        outcome
    });
    let code = app.run_return(|_, _| {});
    let result = driver.join().expect("renderer driver panicked");
    ensure!(code == 0, "WebView2 exited with {code}");
    // The browser subprocess may keep its profile open briefly after the
    // final HWND is destroyed. Retry only within our own temporary profile.
    for _ in 0..50 {
        if !profile.path().exists() || std::fs::remove_dir_all(profile.path()).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    result.unwrap_or_else(|e| std::panic::resume_unwind(e))
}
