//! Ordinary VNC with a loopback-only, fixed synthetic RFB 3.8 server.
//! Exercise the real network stream counter, WebView batch ACKs, JPEG decoder,
//! mid-session SetEncodings and lossless repaint, without a display server.
use super::*;
use base64::Engine as _;

const SIZE: (u16, u16) = (160, 100);
const PACKET: usize = 6260;

async fn encodings(s: &mut TcpStream) -> Result<Vec<i32>> {
    assert_eq!(s.read_u16().await?, 0x0200);
    let count = s.read_u16().await?;
    assert!((4..64).contains(&count));
    let mut list = Vec::new();
    for _ in 0..count {
        list.push(s.read_i32().await?);
    }
    Ok(list)
}

async fn begin(s: &mut TcpStream) -> Result<()> {
    s.set_nodelay(true)?;
    s.write_all(b"RFB 003.008\n").await?;
    let mut version = [0; 12];
    s.read_exact(&mut version).await?;
    assert_eq!(&version, b"RFB 003.008\n");
    s.write_all(&[1, 1]).await?;
    assert_eq!(s.read_u8().await?, 1);
    s.write_u32(0).await?;
    assert_eq!(s.read_u8().await?, 1);
    s.write_u16(SIZE.0).await?;
    s.write_u16(SIZE.1).await?;
    s.write_all(&Vec::from(vnc::PixelFormat::rgba())).await?;
    s.write_u32(0).await?;
    let mut format = [0; 20];
    s.read_exact(&mut format).await?;
    assert_eq!(format[0], 0);
    let init = encodings(s).await?;
    assert_eq!(&init[..4], &[7, 16, 1, 0]);
    assert!(init.contains(&-30) && init.contains(&-248));
    assert!(init.contains(&-223) && init.contains(&-308));
    Ok(())
}

async fn refresh(s: &mut TcpStream) -> Result<bool> {
    let mut r = [0; 10];
    s.read_exact(&mut r).await?;
    assert_eq!(r[0], 3);
    assert_eq!(&r[2..], &[0, 0, 0, 0, 0, 160, 0, 100]);
    Ok(r[1] == 0)
}

fn jpeg_frame() -> Vec<u8> {
    // A solid RGB (237,19,69) image produced with Pillow at quality=95.
    // COM padding gives the pacing clock a fixed, reproducible byte cost.
    let jpeg = base64::engine::general_purpose::STANDARD
        .decode(concat!(
            "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAIBAQEBAQIBAQECAgICAgQDAgICAgUEBAMEBgUGBgYF",
            "BgYGBwkIBgcJBwYGCAsICQoKCgoKBggLDAsKDAkKCgr/2wBDAQICAgICAgUDAwUKBwYHCgoKCgoK",
            "CgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgr/wAARCABkAKADASIA",
            "AhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAj/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFgEB",
            "AQEAAAAAAAAAAAAAAAAAAAYJ/8QAFBEBAAAAAAAAAAAAAAAAAAAAAP/aAAwDAQACEQMRAD8AmcBH",
            "tpAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAH//Z",
        ))
        .unwrap();
    let mut wire = vec![0, 0, 0, 1, 0, 0, 0, 0, 0, 160, 0, 100, 0, 0, 0, 7, 0x90];
    let len = PACKET - wire.len() - 2;
    let padding = len - jpeg.len() - 4;
    wire.extend_from_slice(&[(len as u8 & 0x7f) | 0x80, (len >> 7) as u8]);
    wire.extend_from_slice(&[0xff, 0xd8, 0xff, 0xfe]);
    wire.extend_from_slice(&((padding + 2) as u16).to_be_bytes());
    wire.resize(wire.len() + padding, 0x20);
    wire.extend_from_slice(&jpeg[2..]);
    assert_eq!(wire.len(), PACKET);
    wire
}

async fn rfb_test() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut config = session();
    config.protocol = ProtocolType::Vnc;
    config.port = listener.local_addr()?.port();
    config.username.clear();
    let desk = config.desktop.as_mut().unwrap();
    desk.bandwidth_kbps = 256;
    desk.view_only = true;
    let probe = Arc::new(Probe::default());
    let ctx = context(config, probe.clone());
    lock(&ctx.live).view_only = true;
    let (tx, rx) = mpsc::unbounded_channel();
    let connection = super::super::vnc::run(&ctx, rx);
    let stats = super::super::metrics::reporter(&ctx);
    let render = async {
        loop {
            ctx.frames.ack(probe.sequence.load(Ordering::Relaxed));
            sleep(Duration::from_millis(8)).await;
        }
    };
    let client = async {
        tokio::select! {
            result=connection=>result,
            _=stats=>unreachable!(),
            _=render=>unreachable!(),
        }
    };
    let server = async {
        let (mut sock, _) = listener.accept().await?;
        begin(&mut sock).await?;
        assert!(refresh(&mut sock).await?);
        let jpeg = jpeg_frame();
        let start = Instant::now();
        for _ in 0..12 {
            sock.write_all(&jpeg).await?;
            assert!(!refresh(&mut sock).await?);
        }
        let elapsed = start.elapsed();
        let kbps = (12 * PACKET * 8) as f64 / elapsed.as_secs_f64() / 1000.0;
        assert!(kbps <= 280.0, "requests not paced: {kbps}");
        let pixels = ctx.frames.snapshot(None).unwrap();
        assert_eq!((pixels.width, pixels.height), (160, 100));
        assert!(
            pixels.rgba[0].abs_diff(237) < 5
                && pixels.rgba[1].abs_diff(19) < 5
                && pixels.rgba[2].abs_diff(69) < 5
                && pixels.rgba[3] == 255
        );
        let samples = lock(&probe.events).clone();
        assert!(samples.iter().any(|e| e["protocol"] == "vnc"
            && e["codec"] == "Tight JPEG"
            && e["fps"].as_u64().unwrap_or_default() > 0
            && e["kbps"].as_u64().unwrap_or_default() > 0
            && e["viewOnly"] == true
            && e["jpegQuality"] == 2));
        eprintln!(
            "VNC_MEASURE 12 x {PACKET} bytes in {} ms, {kbps:.1} kbps, samples={}",
            elapsed.as_millis(),
            serde_json::to_string(&samples)?
        );
        // Keep the socket open across the change. The new mode must withdraw
        // JPEG and paint a fresh, lossless frame even with a request pending.
        tx.send(Control::Tune(Tuning {
            quality: Quality::Text,
            max_fps: 8,
            bandwidth_kbps: 512,
        }))
        .unwrap();
        let list = encodings(&mut sock).await?;
        assert_eq!(&list[..4], &[16, 7, 1, 0]);
        assert!(!list.iter().any(|n| (-32..=-23).contains(n)));
        assert!(refresh(&mut sock).await?);
        let raw_and_copy = [
            0, 0, 0, 2, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 29, 31, 43, 255, 0, 1, 0, 0, 0, 1, 0,
            1, 0, 0, 0, 1, 0, 0, 0, 0,
        ];
        sock.write_all(&raw_and_copy).await?;
        let _ = refresh(&mut sock).await?;
        let pixels = ctx.frames.snapshot(None).unwrap();
        assert_eq!(&pixels.rgba[..8], &[29, 31, 43, 255, 29, 31, 43, 255]);
        timeout(Duration::from_secs(4), async {
            while !lock(&probe.events).iter().any(|e| {
                e["quality"] == "text"
                    && e["codec"] == "Raw + CopyRect"
                    && e["jpegQuality"].is_null()
                    && e["maxFps"] == 8
                    && e["bandwidthKbps"] == 512
            }) {
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .context("missing text-mode telemetry")?;
        eprintln!("VNC_REPAINT latest={}", lock(&probe.events).last().unwrap());
        tx.send(Control::Close).unwrap();
        // Keep the server socket alive until the client's local close wins.
        timeout(Duration::from_secs(3), sock.read_u8()).await.ok();
        Ok::<(), anyhow::Error>(())
    };
    tokio::try_join!(client, server)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "real-time RFB 3.8 pacing, local loopback only"]
async fn vnc_ordinary_tight_jpeg_to_text() -> Result<()> {
    timeout(Duration::from_secs(20), rfb_test()).await?
}

/// RFB ExtendedDesktopSize. Preserve the server's screen ID and flags
/// through requests, and use undefined dimensions on a rejected reply.
fn layout(reason: u16, status: u16, w: u16, h: u16, count: u8) -> Vec<u8> {
    let mut packet = vec![0, 0, 0, 1];
    for n in [reason, status, w, h] {
        packet.extend(n.to_be_bytes());
    }
    packet.extend((-308i32).to_be_bytes());
    packet.extend([count, 0, 0, 0]);
    for i in 0..count {
        let width = w / u16::from(count);
        packet.extend((42 + u32::from(i)).to_be_bytes());
        for n in [width * u16::from(i), 0, width, h] {
            packet.extend(n.to_be_bytes());
        }
        packet.extend(1u32.to_be_bytes());
    }
    packet
}

/// Ignore the normal update requests while watching for client SetDesktopSize.
async fn next_resize(sock: &mut TcpStream, wait_ms: u64) -> Result<Option<(u16, u16)>> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    while let Ok(tag) = tokio::time::timeout_at(deadline, sock.read_u8()).await {
        match tag? {
            2 => {
                assert_eq!(sock.read_u8().await?, 0);
                let count = sock.read_u16().await?;
                for _ in 0..count {
                    sock.read_i32().await?;
                }
            }
            3 => {
                sock.read_exact(&mut [0; 9]).await?;
            }
            251 => {
                assert_eq!(sock.read_u8().await?, 0);
                let size = (sock.read_u16().await?, sock.read_u16().await?);
                assert_eq!(sock.read_u16().await?, 0x0100);
                assert_eq!(sock.read_u32().await?, 42);
                assert_eq!(sock.read_u32().await?, 0);
                assert_eq!((sock.read_u16().await?, sock.read_u16().await?), size);
                assert_eq!(sock.read_u32().await?, 1);
                return Ok(Some(size));
            }
            other => anyhow::bail!("unexpected RFB client message {other}"),
        }
    }
    Ok(None)
}

async fn vnc_resize(view_only: bool, deny: bool) -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut config = session();
    config.protocol = ProtocolType::Vnc;
    config.port = listener.local_addr()?.port();
    config.username.clear();
    let d = config.desktop.as_mut().unwrap();
    // Even a legacy profile that used to follow the pane starts in local Fit.
    d.resize = "fit-window".into();
    d.view_only = view_only;
    d.bandwidth_kbps = 256;
    let probe = Arc::new(Probe::default());
    let ctx = context(config, probe.clone());
    lock(&ctx.live).view_only = view_only;
    let (tx, rx) = mpsc::unbounded_channel();
    let connection = super::super::vnc::run(&ctx, rx);
    let stats = super::super::metrics::reporter(&ctx);
    let client = async {
        tokio::select! {
            result = connection => result,
            _ = stats => unreachable!(),
        }
    };
    let server = async {
        let (mut sock, _) = listener.accept().await?;
        begin(&mut sock).await?;
        assert!(refresh(&mut sock).await?);
        let follow = |width, height| {
            tx.send(Control::Resize(Some(super::super::PaneSize {
                width,
                height,
                scale: 100,
            })))
            .unwrap();
        };
        let ctx = &ctx;
        let expect = |size, dynamic| async move {
            while ctx.frames.size() != size || ctx.metrics().dynamic_resize() != dynamic {
                sleep(Duration::from_millis(5)).await;
            }
        };
        expect((160, 100), false).await;
        sock.write_all(&layout(0, 0, 640, 360, 2)).await?;
        expect((640, 360), false).await;
        follow(700, 400);
        assert_eq!(next_resize(&mut sock, 550).await?, None);
        sock.write_all(&layout(0, 0, 320, 240, 1)).await?;
        expect((320, 240), !view_only).await;
        if view_only {
            follow(720, 480);
            assert_eq!(next_resize(&mut sock, 550).await?, None);
        } else {
            // No follow on connection, no mutation from a cancelled drag.
            assert_eq!(next_resize(&mut sock, 520).await?, None);
            follow(512, 360);
            tx.send(Control::Resize(None)).unwrap();
            assert_eq!(next_resize(&mut sock, 520).await?, None);
            assert!(lock(&probe.events)
                .iter()
                .any(|e| e["dynamicResize"] == true));
            follow(600, 400);
            follow(800, 480);
            assert_eq!(next_resize(&mut sock, 150).await?, None);
            assert_eq!(next_resize(&mut sock, 2000).await?, Some((800, 480)));
            assert_eq!(ctx.frames.size(), (320, 240));
            // A slow server receives only the latest size after confirmation.
            follow(960, 540);
            follow(1024, 600);
            assert_eq!(next_resize(&mut sock, 520).await?, None);
            sock.write_all(&layout(1, 0, 800, 480, 1)).await?;
            expect((800, 480), true).await;
            assert_eq!(next_resize(&mut sock, 2000).await?, Some((1024, 600)));
            // Keep the actual server result if a sent request completes after
            // leaving Dynamic. Never dispatch another queued request.
            follow(1280, 720);
            tx.send(Control::Resize(None)).unwrap();
            sock.write_all(&layout(1, 0, 1024, 600, 1)).await?;
            expect((1024, 600), true).await;
            assert_eq!(next_resize(&mut sock, 520).await?, None);
            // A legacy DesktopSize update withdraws the extended capability.
            let mut legacy = vec![0, 0, 0, 1, 0, 0, 0, 0, 1, 64, 0, 240];
            legacy.extend((-223i32).to_be_bytes());
            sock.write_all(&legacy).await?;
            expect((320, 240), false).await;
            sock.write_all(&layout(0, 0, 320, 240, 1)).await?;
            expect((320, 240), true).await;
            follow(400, 240);
            assert_eq!(next_resize(&mut sock, 2000).await?, Some((400, 240)));
            follow(420, 260);
            if deny {
                sock.write_all(&layout(1, 1, 0, u16::MAX, 0)).await?;
            }
            // Both refusal and a timeout are local fallbacks, not disconnects.
            expect((320, 240), false).await;
            let old = ctx.frames.generation();
            sock.write_all(&layout(0, 0, 320, 240, 1)).await?;
            sock.write_all(&[
                0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 17, 31, 67, 255,
            ])
            .await?;
            follow(640, 480);
            assert_eq!(next_resize(&mut sock, 550).await?, None);
            assert!(!ctx.metrics().dynamic_resize());
            assert_eq!(ctx.frames.generation(), old);
            assert_eq!(
                &ctx.frames.snapshot(None).unwrap().rgba[..4],
                &[17, 31, 67, 255]
            );
        }
        tx.send(Control::Close).unwrap();
        let _ = timeout(Duration::from_secs(2), sock.read_u8()).await;
        Ok::<(), anyhow::Error>(())
    };
    tokio::try_join!(client, server)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "RFB 3.8 loopback with real debounce and server timeout"]
async fn vnc_dynamic_resize_is_opt_in_and_server_confirmed() -> Result<()> {
    for (view_only, deny) in [(true, false), (false, true), (false, false)] {
        timeout(Duration::from_secs(24), vnc_resize(view_only, deny)).await??;
    }
    Ok(())
}
