//! VNC pane (RFB 3.3 – 3.8 through vnc-rs): None / VNC authentication, and Apple Remote
//! Desktop when the session has a user name. Encodings ZRLE, Tight (including JPEG),
//! CopyRect and Raw, plus server cursor and desktop size changes.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{anyhow, ensure, Context, Result};
use nexterm_core::node::desktop::{Quality, Tuning};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::Instant;
use vnc::{
    ClientKeyEvent, ClientMouseEvent, PixelFormat, TightPreferences, UpdateOptions, VncClient, VncConnector, VncEncoding,
    VncError, VncEvent, X11Event,
};

use super::frame::{Rect, WINDOW};
use super::{keymap, BoxFuture, Control, InputEvent, SessionCtx};

mod pacing;
mod resize;
use pacing::Pacer;

fn friendly(err: VncError) -> anyhow::Error {
    match err {
        VncError::WrongPassword => anyhow!("VNC 密码错误"),
        VncError::NoPassword => anyhow!("服务器要求密码，请在会话里填写 VNC 密码"),
        VncError::ArdAuthFailed(m) => anyhow!("macOS 屏幕共享登录失败：{m}"),
        VncError::ClientNotRunning => anyhow!("VNC 连接已断开"),
        other => anyhow!("{other}"),
    }
}

/// Mouse button bit in the RFB pointer mask (`MouseEvent.button` numbering in). Bits 3–6
/// are the wheel; "forward" (button 9) has no bit in the 8-bit mask.
fn button_bit(button: u8) -> u8 {
    match button {
        0 => 1,
        1 => 2,
        2 => 4,
        3 => 1 << 7,
        _ => 0,
    }
}

// vnc-rs futures boxed as `dyn Future + Send`: without it rustc cannot prove the
// spawned session future `Send` ("Send is not general enough").
fn recv(client: &VncClient) -> BoxFuture<'_, Result<VncEvent, VncError>> {
    Box::pin(client.recv_event())
}

fn poll(client: &VncClient) -> BoxFuture<'_, Result<Option<VncEvent>, VncError>> {
    Box::pin(client.poll_event())
}

fn input(client: &VncClient, event: X11Event) -> BoxFuture<'_, Result<(), VncError>> {
    Box::pin(client.input(event))
}

async fn request(ctx: &SessionCtx, client: &VncClient, pace: &mut Pacer, full: bool) -> Result<()> {
    // Measure before dispatch. The network task can already have received a
    // loopback or LAN response by the time the input future resumes.
    pace.requested(Instant::now(), ctx.metrics().received());
    input(client, if full { X11Event::FullRefresh } else { X11Event::Refresh }).await.map_err(friendly)
}

pub(super) async fn run(ctx: &SessionCtx, mut rx: UnboundedReceiver<Control>) -> Result<()> {
    let settings = super::metrics::settings(&ctx.desktop);
    settings.validate()?;
    let mut pace = Pacer::new(settings, Instant::now(), 0);
    let mut hints = pace.preferences();
    let (stream, _jump) = super::open_stream(ctx).await?;
    let password = ctx.session.password.clone().unwrap_or_default();
    let auth_password = password.clone();
    let mut connector = VncConnector::new(stream)
        .set_auth_method(async move { Ok(auth_password) })
        .add_encoding(VncEncoding::Zrle)
        .add_encoding(VncEncoding::Tight)
        .add_encoding(VncEncoding::CopyRect)
        .add_encoding(VncEncoding::Raw)
        .add_encoding(VncEncoding::CursorPseudo)
        .add_encoding(VncEncoding::DesktopSizePseudo)
        .add_encoding(VncEncoding::ExtendedDesktopSizePseudo)
        .add_encoding(VncEncoding::LastRectPseudo)
        .set_update_options(UpdateOptions { report_updates: true, tight: Some(hints) })
        .allow_shared(true)
        .set_pixel_format(PixelFormat::rgba());
    if ctx.desktop.clipboard {
        connector = connector.add_encoding(VncEncoding::ExtendedClipboardPseudo);
    }
    let user = ctx.session.username.trim();
    if !user.is_empty() {
        // macOS screen sharing signs in with the account; other servers ignore it.
        connector = connector.set_ard_credentials(user, password);
    }
    let client = tokio::time::timeout(Duration::from_secs(30), async {
        connector.build()?.try_start().await?.finish()
    })
    .await
    .map_err(|_| anyhow!("VNC 握手超时"))?
    .map_err(friendly)?;
    pace.requested(Instant::now(), ctx.metrics().received());
    report(ctx, &pace);
    ctx.state("connected", None);

    let view_only = ctx.desktop.view_only;
    let clipboard_on = ctx.desktop.clipboard;
    // The server owns the initial desktop. Resizing is an explicit choice
    // made on this connection after the peer advertises a compatible layout.
    let mut resize = resize::Controller::default();
    let mut sample = tokio::time::interval(Duration::from_secs(1));
    sample.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut jpeg = false;
    let mut need_repaint = false;
    let mut mask: u8 = 0;
    let mut pos = (0u16, 0u16);
    // Keysym sent for each held key, so its release matches even if Shift changed.
    let mut held: HashMap<String, u32> = HashMap::new();
    let mut last_clip = String::new();

    loop {
        tokio::select! {
            event = recv(&client) => {
                let mut next = Some(event.map_err(friendly)?);
                while let Some(event) = next {
                    match event {
                        VncEvent::UpdateComplete(encodings) => {
                            if !encodings.is_empty() {
                                ctx.metrics().set_codec(&codec_name(&encodings, jpeg));
                            }
                            jpeg = false;
                            pace.complete(Instant::now(), ctx.metrics().received(), !encodings.is_empty());
                            report(ctx, &pace);
                            if std::mem::take(&mut need_repaint) {
                                request(ctx, &client, &mut pace, true).await?;
                            }
                            // Yield to keyboard and pointer events between updates.
                            break;
                        }
                        VncEvent::JpegImage(r, data) => {
                            jpeg = true;
                            // Decode in wire order, since a following CopyRect
                            // can refer directly to this rectangle.
                            let pixels = if u32::from(r.width) * u32::from(r.height) >= 256 * 256 {
                                tokio::task::spawn_blocking(move || decode_jpeg(r, &data)).await??
                            } else {
                                decode_jpeg(r, &data)?
                            };
                            handle(ctx, VncEvent::RawImage(r, pixels), &mut last_clip)?;
                        }
                        VncEvent::DesktopUpdate(update) => {
                            // Accept only confirmed changes. A same-size layout
                            // announcement must preserve the current pixels.
                            resize.observe(ctx, update.layout.as_ref());
                            if let Some(layout) = update.layout {
                                let size = (u32::from(layout.width), u32::from(layout.height));
                                if ctx.frames.size() != size {
                                    ctx.frames.resize(size.0, size.1);
                                    need_repaint = true;
                                }
                            }
                        }
                        VncEvent::SetResolution(screen) => {
                            // ServerInit and legacy DesktopSize do not grant
                            // SetDesktopSize, even after an extended layout.
                            resize.observe(ctx, None);
                            let size = (u32::from(screen.width), u32::from(screen.height));
                            let old = ctx.frames.size();
                            if old != size {
                                ctx.frames.resize(size.0, size.1);
                                need_repaint |= old != (0, 0);
                            }
                        }
                        other => handle(ctx, other, &mut last_clip)?,
                    }
                    next = poll(&client).await.map_err(friendly)?;
                }
                ctx.frames.flush();
            }
            _ = sample.tick() => {
                pace.sample(Instant::now(), ctx.metrics().received());
                if hints != pace.preferences() {
                    hints = pace.preferences();
                    input(&client, X11Event::TightPreferences(hints)).await.map_err(friendly)?;
                }
                report(ctx, &pace);
            }
            _ = tokio::time::sleep_until(pace.deadline()) => {
                // Backpressure also applies to the retry for a silent server.
                if ctx.frames.in_flight() < WINDOW {
                    request(ctx, &client, &mut pace, false).await?;
                } else {
                    pace.defer(Instant::now());
                }
            }
            // Drain a queued cancellation or newer size before dispatching.
            // Keep processing acknowledgements even with a busy input queue.
            _ = resize.advance(ctx, &client), if rx.is_empty() || resize.in_flight() => {}
            control = rx.recv() => match control {
                None | Some(Control::Close) => {
                    let _ = client.close().await;
                    return Ok(());
                }
                Some(Control::Resize(target)) => resize.request(ctx, target),
                Some(Control::Refresh { full }) => {
                    // Not paced by the pane: an MCP screenshot needs the current picture
                    // even while the pane is hidden and acknowledges nothing.
                    request(ctx, &client, &mut pace, full).await?;
                }
                Some(Control::NodeInput { .. }) => {}
                Some(Control::Tune(settings)) => {
                    settings.validate()?;
                    pace = Pacer::new(settings, Instant::now(), ctx.metrics().received());
                    let old = hints;
                    hints = pace.preferences();
                    if hints != old {
                        input(&client, X11Event::TightPreferences(hints)).await.map_err(friendly)?;
                    }
                    // Repaint stale JPEG blocks for a deliberate switch to
                    // lossless or higher quality. Automatic changes never
                    // force expensive full-frame refreshes.
                    let repaint = old.jpeg_quality.is_some()
                        && (hints.jpeg_quality.is_none() || hints.jpeg_quality > old.jpeg_quality);
                    request(ctx, &client, &mut pace, repaint).await?;
                    ctx.metrics().set_tuning(settings);
                    report(ctx, &pace);
                }
                Some(Control::Input(events)) => {
                    if view_only {
                        continue;
                    }
                    for x in to_x11(events, &mut mask, &mut pos, &mut held, clipboard_on, &mut last_clip) {
                        input(&client, x).await.map_err(friendly)?;
                    }
                }
            },
        }
    }
}

fn report(ctx: &SessionCtx, pace: &Pacer) {
    let p = pace.preferences();
    ctx.metrics().set_vnc(pace.fps(), p.jpeg_quality, Some(p.compression), pace.latency_ms());
}

fn codec_name(encodings: &[VncEncoding], jpeg: bool) -> String {
    encodings
        .iter()
        .filter_map(|encoding| match encoding {
            VncEncoding::Tight if jpeg => Some("Tight JPEG"),
            VncEncoding::Tight => Some("Tight"),
            VncEncoding::Zrle => Some("ZRLE"),
            VncEncoding::Trle => Some("TRLE"),
            VncEncoding::Raw => Some("Raw"),
            VncEncoding::CopyRect => Some("CopyRect"),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

fn decode_jpeg(rect: vnc::Rect, data: &[u8]) -> Result<Vec<u8>> {
    use zune_jpeg::{
        zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
        JpegDecoder,
    };
    // The RFB decoder already checked bounds against the current framebuffer.
    // Do not let a conflicting JPEG header allocate a different-sized image.
    let (width, height) = (usize::from(rect.width), usize::from(rect.height));
    ensure!(width > 0 && height > 0 && width * height <= 8_294_400, "VNC JPEG 更新区域过大或无效");
    let options = DecoderOptions::default()
        .set_max_width(width)
        .set_max_height(height)
        .set_strict_mode(true)
        .jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data), options);
    decoder.decode_headers().context("VNC JPEG 图像头无效")?;
    let info = decoder.info().context("VNC JPEG 图像缺少尺寸")?;
    ensure!(
        (info.width, info.height) == (rect.width, rect.height)
            && decoder.output_buffer_size() == Some(width * height * 4),
        "VNC JPEG 图像尺寸与更新区域不符"
    );
    let mut pixels = vec![0; width * height * 4];
    decoder.decode_into(&mut pixels).context("VNC JPEG 解码失败")?;
    Ok(pixels)
}

fn handle(ctx: &SessionCtx, event: VncEvent, last_clip: &mut String) -> Result<()> {
    match event {
        VncEvent::RawImage(r, data) => {
            let rect = Rect::new(u32::from(r.x), u32::from(r.y), u32::from(r.width), u32::from(r.height));
            ctx.frames.put(rect, &data, usize::from(r.width) * 4, rect.x, rect.y);
        }
        VncEvent::Copy(dst, src) => {
            let src = Rect::new(u32::from(src.x), u32::from(src.y), u32::from(src.width), u32::from(src.height));
            ctx.frames.copy_within(src, u32::from(dst.x), u32::from(dst.y));
        }
        VncEvent::SetCursor(r, data) => {
            if data.is_empty() {
                ctx.frames.cursor_hidden();
            } else {
                ctx.frames.cursor(u32::from(r.x), u32::from(r.y), u32::from(r.width), u32::from(r.height), &data);
            }
        }
        VncEvent::Text(text) => {
            if ctx.desktop.clipboard {
                *last_clip = text.clone();
                ctx.sink.emit_event(
                    "desktop-clipboard",
                    serde_json::json!({ "instanceId": ctx.instance_id, "text": text }),
                );
            }
        }
        VncEvent::Error(message) => return Err(anyhow!("{message}")).context("VNC 服务器报错"),
        _ => {}
    }
    Ok(())
}

/// Pane input as RFB key / pointer events.
fn to_x11(
    events: Vec<InputEvent>,
    mask: &mut u8,
    pos: &mut (u16, u16),
    held: &mut HashMap<String, u32>,
    clipboard_on: bool,
    last_clip: &mut String,
) -> Vec<X11Event> {
    let key = |keycode: u32, down: bool| X11Event::KeyEvent(ClientKeyEvent { keycode, down });
    let pointer = |x: u16, y: u16, mask: u8| X11Event::PointerEvent(ClientMouseEvent { position_x: x, position_y: y, bottons: mask });
    let mut out = Vec::new();
    for event in events {
        match event {
            InputEvent::Key { code, key: k, down } => {
                if down {
                    if let Some(sym) = keymap::keysym(&code, &k) {
                        held.insert(code, sym);
                        out.push(key(sym, true));
                    }
                } else if let Some(sym) = held.remove(&code).or_else(|| keymap::keysym(&code, &k)) {
                    out.push(key(sym, false));
                }
            }
            InputEvent::Text { text } => {
                for sym in text.chars().filter_map(keymap::char_keysym) {
                    out.push(key(sym, true));
                    out.push(key(sym, false));
                }
            }
            InputEvent::Move { x, y } => {
                *pos = (x, y);
                out.push(pointer(x, y, *mask));
            }
            InputEvent::Button { x, y, button, down } => {
                *pos = (x, y);
                let bit = button_bit(button);
                if down {
                    *mask |= bit;
                } else {
                    *mask &= !bit;
                }
                out.push(pointer(x, y, *mask));
            }
            InputEvent::Wheel { x, y, dx, dy } => {
                *pos = (x, y);
                // Buttons 4 / 5 (up / down) and 6 / 7 (left / right), one click per notch.
                let mut clicks = |units: i16, plus: u8, minus: u8| {
                    if units == 0 {
                        return;
                    }
                    let bit = if units > 0 { plus } else { minus };
                    let n = (i32::from(units).abs() / 120).clamp(1, 10);
                    for _ in 0..n {
                        out.push(pointer(x, y, *mask | bit));
                        out.push(pointer(x, y, *mask));
                    }
                };
                clicks(dy, 1 << 3, 1 << 4);
                clicks(dx, 1 << 6, 1 << 5);
            }
            InputEvent::ReleaseAll => {
                for (_, sym) in held.drain() {
                    out.push(key(sym, false));
                }
                if *mask != 0 {
                    *mask = 0;
                    out.push(pointer(pos.0, pos.1, 0));
                }
            }
            InputEvent::CtrlAltDel => {
                for (sym, down) in [
                    (keymap::KEYSYM_CONTROL_L, true),
                    (keymap::KEYSYM_ALT_L, true),
                    (keymap::KEYSYM_DELETE, true),
                    (keymap::KEYSYM_DELETE, false),
                    (keymap::KEYSYM_ALT_L, false),
                    (keymap::KEYSYM_CONTROL_L, false),
                ] {
                    out.push(key(sym, down));
                }
            }
            InputEvent::Clipboard { text } => {
                // ExtendedClipboard carries full UTF-8; legacy servers only accept Latin-1 (filtered in vnc-rs).
                if clipboard_on && !text.is_empty() && text != *last_clip {
                    *last_clip = text.clone();
                    out.push(X11Event::CopyText(text));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tight_jpeg_decodes_to_exact_rectangle_rgba() {
        use base64::Engine;
        // Generated with Pillow: RGB (4,3), (237,19,69), quality=95, optimize=True.
        let b64 = concat!(
            "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAIBAQEBAQIBAQECAgICAgQDAgICAgUEBAMEBgUGBgYFBgYG",
            "BwkIBgcJBwYGCAsICQoKCgoKBggLDAsKDAkKCgr/2wBDAQICAgICAgUDAwUKBwYHCgoKCgoKCgoKCgoK",
            "CgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgr/wAARCAADAAQDASIAAhEBAxEB/8QA",
            "FQABAQAAAAAAAAAAAAAAAAAAAAj/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFQEBAQAAAAAAAAAAAAAA",
            "AAAABgn/xAAUEQEAAAAAAAAAAAAAAAAAAAAA/9oADAMBAAIRAxEAPwCZwA9aR//Z"
        );
        let data = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        let rect = vnc::Rect { x: 800, y: 120, width: 4, height: 3 };
        let pixels = decode_jpeg(rect, &data).unwrap();
        assert_eq!(pixels.len(), 4 * 3 * 4);
        for pixel in pixels.as_chunks::<4>().0 {
            for (value, expected) in pixel.iter().zip([237, 19, 69, 255]) {
                assert!(value.abs_diff(expected) <= 3, "unexpected colour {pixel:?}");
            }
        }
        for width in [0, 3, 5] {
            assert!(decode_jpeg(vnc::Rect { width, ..rect }, &data).is_err());
        }
        assert!(decode_jpeg(rect, &data[..80]).is_err());
        assert!(decode_jpeg(rect, b"").is_err());
    }

    #[test]
    fn reports_only_received_encodings_not_the_requested_preference() {
        use VncEncoding::*;
        assert_eq!(codec_name(&[Tight], false), "Tight");
        assert_eq!(codec_name(&[Tight, CopyRect, Raw], true), "Tight JPEG + CopyRect + Raw");
        assert_eq!(codec_name(&[Zrle, CursorPseudo], false), "ZRLE");
        assert_eq!(codec_name(&[], false), "");
    }

    fn keys(events: &[X11Event]) -> Vec<(u32, bool)> {
        events
            .iter()
            .filter_map(|e| match e {
                X11Event::KeyEvent(k) => Some((k.keycode, k.down)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn key_release_matches_the_pressed_keysym() {
        let (mut mask, mut pos, mut held, mut clip) = (0, (0, 0), HashMap::new(), String::new());
        let down = to_x11(vec![InputEvent::Key { code: "KeyA".into(), key: "A".into(), down: true }], &mut mask, &mut pos, &mut held, true, &mut clip);
        // Shift was released before the letter: the page now reports "a".
        let up = to_x11(vec![InputEvent::Key { code: "KeyA".into(), key: "a".into(), down: false }], &mut mask, &mut pos, &mut held, true, &mut clip);
        assert_eq!(keys(&down), vec![(0x41, true)]);
        assert_eq!(keys(&up), vec![(0x41, false)]);
    }

    #[test]
    fn buttons_wheel_and_release_all() {
        let (mut mask, mut pos, mut held, mut clip) = (0, (0, 0), HashMap::new(), String::new());
        to_x11(vec![InputEvent::Button { x: 1, y: 2, button: 2, down: true }], &mut mask, &mut pos, &mut held, true, &mut clip);
        assert_eq!(mask, 4);
        let wheel = to_x11(vec![InputEvent::Wheel { x: 1, y: 2, dx: 0, dy: -240 }], &mut mask, &mut pos, &mut held, true, &mut clip);
        assert_eq!(wheel.len(), 4, "two notches down: press + release each");
        assert!(matches!(&wheel[0], X11Event::PointerEvent(p) if p.bottons == 4 | 16));
        let released = to_x11(vec![InputEvent::ReleaseAll], &mut mask, &mut pos, &mut held, true, &mut clip);
        assert_eq!(mask, 0);
        assert!(matches!(&released[0], X11Event::PointerEvent(p) if p.bottons == 0 && p.position_x == 1));
    }

    #[test]
    fn clipboard_forwards_utf8_and_deduplicates_echoes() {
        let (mut mask, mut pos, mut held, mut clip) = (0, (0, 0), HashMap::new(), String::new());
        let ok = to_x11(vec![InputEvent::Clipboard { text: "café 中文".into() }], &mut mask, &mut pos, &mut held, true, &mut clip);
        let dup = to_x11(vec![InputEvent::Clipboard { text: "café 中文".into() }], &mut mask, &mut pos, &mut held, true, &mut clip);
        let off = to_x11(vec![InputEvent::Clipboard { text: "other".into() }], &mut mask, &mut pos, &mut held, false, &mut clip);
        assert_eq!(ok.len(), 1);
        assert!(dup.is_empty());
        assert!(off.is_empty());
    }
}
