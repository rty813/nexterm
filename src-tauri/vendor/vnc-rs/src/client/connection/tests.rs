use super::*;
use std::time::Duration;
use tokio::io::duplex;

#[tokio::test]
async fn tight_preferences_and_update_events_are_independent_of_decoder_capabilities() {
    use crate::{TightPreferences, UpdateOptions};

    async fn encoding_list(server: &mut tokio::io::DuplexStream) -> Vec<i32> {
        assert_eq!(server.read_u16().await.unwrap(), 0x0200);
        let count = server.read_u16().await.unwrap();
        let mut list = Vec::new();
        for _ in 0..count {
            list.push(server.read_i32().await.unwrap());
        }
        list
    }

    let (stream, mut server) = duplex(4096);
    server.write_u16(8).await.unwrap();
    server.write_u16(8).await.unwrap();
    server.write_all(&Vec::from(PixelFormat::rgba())).await.unwrap();
    server.write_u32(0).await.unwrap();
    let options = UpdateOptions {
        report_updates: true,
        tight: Some(TightPreferences {
            jpeg_quality: Some(5),
            compression: 3,
            prefer_tight: true,
        }),
    };
    let client = VncClient::new(
        stream,
        true,
        Some(PixelFormat::rgba()),
        vec![
            VncEncoding::Zrle,
            VncEncoding::Tight,
            VncEncoding::CopyRect,
            VncEncoding::Raw,
            VncEncoding::ExtendedClipboardPseudo,
            VncEncoding::LastRectPseudo,
        ],
        options,
    )
    .await
    .unwrap();
    assert_eq!(server.read_u8().await.unwrap(), 1);
    server.read_exact(&mut [0; 20]).await.unwrap();
    assert_eq!(
        encoding_list(&mut server).await,
        [7, 16, 1, 0, -1_063_131_698, -224, -253, -27]
    );
    let mut request = [0; 10];
    server.read_exact(&mut request).await.unwrap();
    assert_eq!(request, [3, 0, 0, 0, 0, 0, 0, 8, 0, 8]);

    client
        .input(X11Event::TightPreferences(TightPreferences {
            jpeg_quality: None,
            compression: 8,
            prefer_tight: false,
        }))
        .await
        .unwrap();
    assert_eq!(
        encoding_list(&mut server).await,
        [16, 7, 1, 0, -1_063_131_698, -224, -248]
    );
    let rect = Rect { x: 0, y: 1, width: 1, height: 1 };
    let mut packet = vec![0, 0, 0xff, 0xff];
    // A JPEG might already be in flight when the client withdraws the hint.
    packet.extend_from_slice(&rect_header(rect, VncEncoding::Tight.into())[4..]);
    packet.extend([0x90, 2, 0xff, 0xd8]);
    for _ in 0..2 {
        packet.extend_from_slice(&rect_header(rect, VncEncoding::Raw.into())[4..]);
        packet.extend([5, 6, 7, 255]);
    }
    packet.extend_from_slice(&rect_header(rect, VncEncoding::LastRectPseudo.into())[4..]);
    packet.extend([0, 0, 0, 0]); // empty update
    server.write_all(&packet).await.unwrap();
    let recv = || resize_tests::event(&client);
    assert!(matches!(recv().await, VncEvent::SetResolution(_)));
    assert!(matches!(recv().await, VncEvent::JpegImage(_, data) if data == [0xff, 0xd8]));
    assert!(matches!(recv().await, VncEvent::RawImage(..)));
    assert!(matches!(recv().await, VncEvent::RawImage(..)));
    assert!(matches!(
        recv().await, VncEvent::UpdateComplete(kinds)
        if kinds == [VncEncoding::Tight, VncEncoding::Raw]
    ));
    assert!(matches!(recv().await, VncEvent::UpdateComplete(kinds) if kinds.is_empty()));
    client.close().await.unwrap();
}

#[tokio::test]
async fn tight_hints_stay_in_range_and_are_not_valid_rectangles() {
    let mut bytes = Vec::new();
    ClientMsg::SetEncodings(
        vec![VncEncoding::Tight],
        Some(crate::TightPreferences {
            jpeg_quality: Some(255),
            compression: 255,
            prefer_tight: true,
        }),
    )
    .write(&mut bytes)
    .await
    .unwrap();
    assert_eq!(&bytes[..4], &[2, 0, 0, 3]);
    assert_eq!(&bytes[4..8], &7_i32.to_be_bytes());
    assert_eq!(&bytes[8..12], &(-247_i32).to_be_bytes());
    assert_eq!(&bytes[12..16], &(-23_i32).to_be_bytes());
    for code in [-256_i32, -247, -32, -23] {
        assert!(VncEncoding::from_wire(code as u32).is_err());
    }
}

fn rect_header(rect: Rect, encoding: u32) -> Vec<u8> {
    let mut bytes = vec![0, 0, 0, 1];
    for value in [rect.x, rect.y, rect.width, rect.height] {
        bytes.extend(value.to_be_bytes());
    }
    bytes.extend(encoding.to_be_bytes());
    bytes
}

#[tokio::test]
async fn oversized_initialization_is_rejected_before_payload_reads() {
    for (width, height, length) in [
        (u16::MAX, 1, 0),
        (8192, 8192, 0),
        (0, 1, 0),
        (10, 10, u32::MAX),
    ] {
        let (mut client, mut server) = duplex(256);
        server.write_u16(width).await.unwrap();
        server.write_u16(height).await.unwrap();
        server
            .write_all(&Vec::<u8>::from(PixelFormat::rgba()))
            .await
            .unwrap();
        server.write_u32(length).await.unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            read_server_init(&mut client, &mut Some(PixelFormat::rgba()), &|_| async {
                Ok(())
            }),
        )
        .await
        .unwrap();
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn invalid_rectangles_and_lengths_are_rejected_before_payload_reads() {
    let rect = Rect {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
    };
    let mut copy = rect_header(rect, VncEncoding::CopyRect.into());
    copy.extend([0, 64, 0, 0]);
    let mut zrle = rect_header(rect, VncEncoding::Zrle.into());
    zrle.extend(u32::MAX.to_be_bytes());
    let mut clipboard = vec![3, 0, 0, 0];
    clipboard.extend(u32::MAX.to_be_bytes());
    for payload in [
        rect_header(rect, 12345),
        rect_header(rect, VncEncoding::Tight.into()), // not negotiated
        rect_header(Rect { x: 64, ..rect }, 0),
        rect_header(
            Rect {
                x: u16::MAX,
                ..rect
            },
            0,
        ),
        rect_header(
            Rect {
                width: u16::MAX,
                ..rect
            },
            VncEncoding::DesktopSizePseudo.into(),
        ),
        copy,
        zrle,
        clipboard,
        vec![1],
    ] {
        let (mut client, mut server) = duplex(256);
        server.write_all(&payload).await.unwrap();
        let (_stop, mut stopped) = oneshot::channel();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            asycn_vnc_read_loop(
                &mut client,
                &PixelFormat::rgba(),
                &|_| async { Ok(()) },
                &mut stopped,
                &[
                    VncEncoding::Raw,
                    VncEncoding::CopyRect,
                    VncEncoding::Zrle,
                    VncEncoding::DesktopSizePseudo,
                ],
                false,
                &AtomicU32::new(pack_screen((64, 64))),
                &DesktopState::default(),
                &ClipboardState::default(),
                None,
            ),
        )
        .await
        .unwrap();
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn raw_is_implicit_and_resize_changes_decoder_bounds() {
    let mut bytes = rect_header(
        Rect {
            x: 0,
            y: 0,
            width: 128,
            height: 96,
        },
        VncEncoding::DesktopSizePseudo.into(),
    );
    bytes.extend(rect_header(
        Rect {
            x: 127,
            y: 95,
            width: 1,
            height: 1,
        },
        0,
    ));
    bytes.extend([1, 2, 3, 255]);
    let output = std::sync::Mutex::new(Vec::new());
    let (_stop, mut stopped) = oneshot::channel();
    let result = asycn_vnc_read_loop(
        &mut bytes.as_slice(),
        &PixelFormat::rgba(),
        &|event| {
            output.lock().unwrap().push(event);
            async { Ok(()) }
        },
        &mut stopped,
        &[VncEncoding::DesktopSizePseudo],
        false,
        &AtomicU32::new(pack_screen((64, 64))),
        &DesktopState::default(),
        &ClipboardState::default(),
        None,
    )
    .await;
    assert!(matches!(result, Err(VncError::IoError(_))));
    let output = output.into_inner().unwrap();
    assert!(
        matches!(&output[0], VncEvent::SetResolution(size) if (size.width, size.height) == (128, 96))
    );
    assert!(
        matches!(&output[1], VncEvent::RawImage(rect, bytes) if (rect.x, rect.y) == (127, 95) && bytes == &[1, 2, 3, 255])
    );
}

#[tokio::test]
async fn shutdown_interrupts_a_full_event_queue() {
    let (events, mut received) = channel(OUTPUT_CHANNEL_SIZE);
    for _ in 0..OUTPUT_CHANNEL_SIZE {
        events.try_send(VncEvent::Bell).unwrap();
    }
    let calls = std::cell::Cell::new(0);
    let output = |event| {
        calls.set(calls.get() + 1);
        events.send(event)
    };
    let (stop, mut stopped) = oneshot::channel();
    let mut input = &[2_u8][..];
    let format = PixelFormat::rgba();
    let deliver = |event| {
        let send = output(event);
        async {
            send.await?;
            Ok(())
        }
    };
    let screen = AtomicU32::new(pack_screen((1, 1)));
    let desktop = DesktopState::default();
    let clip_state = ClipboardState::default();
    let task = asycn_vnc_read_loop(
        &mut input,
        &format,
        &deliver,
        &mut stopped,
        &[],
        false,
        &screen,
        &desktop,
        &clip_state,
        None,
    );
    tokio::pin!(task);
    assert!(futures::poll!(task.as_mut()).is_pending());
    assert_eq!(calls.get(), 1);
    assert_eq!(events.capacity(), 0);
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    for _ in 0..OUTPUT_CHANNEL_SIZE {
        assert!(matches!(received.try_recv(), Ok(VncEvent::Bell)));
    }
    assert!(received.try_recv().is_err());
}

#[tokio::test]
async fn full_bridge_resumes_without_unrelated_input_and_cancels_promptly() {
    for cancel in [false, true] {
        let (client, mut server) = duplex(1);
        let (_input, input) = channel(INPUT_CHANNEL_SIZE);
        let (bridge, mut packets) = channel(2);
        for _ in 0..2 {
            bridge.try_send(Ok(vec![0])).unwrap();
        }
        let (stop, stopped) = oneshot::channel();
        server.write_all(&[7]).await.unwrap();
        let task = async_connection_process_loop(client, input, bridge, stopped);
        tokio::pin!(task);
        assert!(futures::poll!(task.as_mut()).is_pending());
        // The network byte was consumed while every bridge slot remains occupied.
        assert_eq!(packets.len(), 2);
        assert!(futures::poll!(Box::pin(server.write_all(&[8]))).is_ready());
        if !cancel {
            assert_eq!(packets.recv().await.unwrap().unwrap(), [0]);
            assert!(futures::poll!(task.as_mut()).is_pending());
            assert_eq!(packets.recv().await.unwrap().unwrap(), [0]);
            assert_eq!(packets.recv().await.unwrap().unwrap(), [7]);
        }
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        let mut byte = [0];
        assert_eq!(server.read(&mut byte).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn shutdown_interrupts_a_blocked_socket_write() {
    let (client, mut server) = duplex(1);
    let (input, input_rx) = channel(INPUT_CHANNEL_SIZE);
    let (bridge, _packets) = channel(NETWORK_CHANNEL_SIZE);
    let (stop, stopped) = oneshot::channel();
    input
        .send(ClientMsg::ClientCutText("test".into()))
        .await
        .unwrap();
    let task = async_connection_process_loop(client, input_rx, bridge, stopped);
    tokio::pin!(task);
    assert!(futures::poll!(task.as_mut()).is_pending());
    assert_eq!(input.capacity(), INPUT_CHANNEL_SIZE);
    assert_eq!(server.read_u8().await.unwrap(), 6); // first byte of ClientCutText
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.read(&mut [0]).await.unwrap(), 0);
}

#[tokio::test]
async fn decoder_exit_releases_an_idle_socket() {
    let (client, mut server) = duplex(1);
    let (_input, input) = channel(INPUT_CHANNEL_SIZE);
    let (bridge, packets) = channel(NETWORK_CHANNEL_SIZE);
    let (_stop, stopped) = oneshot::channel();
    let task = async_connection_process_loop(client, input, bridge, stopped);
    tokio::pin!(task);
    assert!(futures::poll!(task.as_mut()).is_pending());
    drop(packets);
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.read(&mut [0]).await.unwrap(), 0);
}

#[tokio::test]
async fn full_input_queue_does_not_hold_the_client_lock_during_close() {
    let (input_ch, mut input) = channel(INPUT_CHANNEL_SIZE);
    for _ in 0..INPUT_CHANNEL_SIZE {
        input_ch
            .try_send(ClientMsg::ClientCutText(String::new()))
            .unwrap();
    }
    let (_events, output_ch) = channel(OUTPUT_CHANNEL_SIZE);
    let (network_stop, network_stopped) = oneshot::channel();
    let (decoder_stop, decoder_stopped) = oneshot::channel();
    let desktop = Arc::new(DesktopState::default());
    let client = VncClient {
        server_name: Arc::from(""),
        desktop: Arc::clone(&desktop),
        input_ch: input_ch.clone(),
        inner: Arc::new(Mutex::new(VncInner {
            name: String::new(),
            encodings: vec![VncEncoding::Raw],
            screen: Arc::new(AtomicU32::new(pack_screen((1, 1)))),
            desktop,
            clipboard: Arc::new(ClipboardState::default()),
            input_ch,
            output_ch,
            decoding_stop: Some(decoder_stop),
            net_conn_stop: Some(network_stop),
            closed: false,
        })),
    };
    let pending = client.input(X11Event::Refresh);
    tokio::pin!(pending);
    assert!(futures::poll!(pending.as_mut()).is_pending());
    tokio::time::timeout(Duration::from_secs(1), client.close())
        .await
        .unwrap()
        .unwrap();
    network_stopped.await.unwrap();
    decoder_stopped.await.unwrap();
    // Even if capacity becomes available during close, no stale input is queued.
    input.recv().await.unwrap();
    assert!(matches!(pending.await, Err(VncError::ClientNotRunning)));
    assert_eq!(input.len(), INPUT_CHANNEL_SIZE - 1);
}

#[tokio::test]
async fn server_name_survives_close_and_clone() {
    for name in ["", "Test workstation ÆØÅ"] {
        let (client_stream, mut server) = duplex(4096);
        let server_task = tokio::spawn(async move {
            super::resize_tests::handshake_named(&mut server, (2, 2), name).await;
            server
        });
        let client = super::resize_tests::connect(client_stream).await;
        let _server = server_task.await.unwrap();
        assert_eq!(client.server_name(), name);
        let clone = client.clone();
        client.close().await.unwrap();
        assert_eq!(clone.server_name(), name);
    }
}

#[tokio::test]
async fn extended_clipboard_end_to_end_negotiation_and_utf8_sync() {
    use crate::clipboard::{
        self, ExtendedServerClipboard, ACTION_CAPS, ACTION_NOTIFY, ACTION_PEEK, ACTION_PROVIDE,
        ACTION_REQUEST, FORMAT_UTF8,
    };

    let (client_stream, mut server) = duplex(8192);
    let server_task = tokio::spawn(async move {
        super::resize_tests::handshake_named(&mut server, (16, 16), "clip-srv").await;

        // 1. Server sends ExtendedClipboard Caps (UTF-8 limit = 0 -> notify/request flow).
        let srv_caps_flags =
            FORMAT_UTF8 | ACTION_CAPS | ACTION_REQUEST | ACTION_PEEK | ACTION_NOTIFY | ACTION_PROVIDE;
        let mut srv_caps = vec![3, 0, 0, 0];
        srv_caps.extend_from_slice(&(-8_i32 as u32).to_be_bytes());
        srv_caps.extend_from_slice(&srv_caps_flags.to_be_bytes());
        srv_caps.extend_from_slice(&0_u32.to_be_bytes());
        server.write_all(&srv_caps).await.unwrap();

        // Expect client's Caps reply (type 6, len -8).
        let mut hdr = [0_u8; 8];
        server.read_exact(&mut hdr).await.unwrap();
        assert_eq!(&hdr[..4], &[6, 0, 0, 0]);
        assert_eq!(i32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]), -8);
        let mut body = [0_u8; 8];
        server.read_exact(&mut body).await.unwrap();
        assert!(matches!(
            clipboard::decode_extended(&body).unwrap(),
            ExtendedServerClipboard::Caps { utf8_limit, .. }
                if utf8_limit == crate::limits::MAX_TEXT as u32
        ));

        // 2. Client updates local clipboard -> expect Notify(FORMAT_UTF8), then send Request, read Provide.
        server.read_exact(&mut hdr).await.unwrap();
        assert_eq!(&hdr[..4], &[6, 0, 0, 0]);
        assert_eq!(i32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]), -4);
        let mut notify_body = [0_u8; 4];
        server.read_exact(&mut notify_body).await.unwrap();
        assert_eq!(
            clipboard::decode_extended(&notify_body).unwrap(),
            ExtendedServerClipboard::Notify {
                flags: ACTION_NOTIFY | FORMAT_UTF8
            }
        );

        let mut req = vec![3, 0, 0, 0];
        req.extend_from_slice(&(-4_i32 as u32).to_be_bytes());
        req.extend_from_slice(&(ACTION_REQUEST | FORMAT_UTF8).to_be_bytes());
        server.write_all(&req).await.unwrap();

        server.read_exact(&mut hdr).await.unwrap();
        assert_eq!(&hdr[..4], &[6, 0, 0, 0]);
        let provide_len = (-i32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]])) as usize;
        let mut provide_body = vec![0_u8; provide_len];
        server.read_exact(&mut provide_body).await.unwrap();
        assert_eq!(
            clipboard::decode_extended(&provide_body).unwrap(),
            ExtendedServerClipboard::Provide {
                utf8: Some("本地中文剪贴板 123\n第二行".into())
            }
        );

        // 3. Server announces remote clipboard -> expect client Request -> send Provide.
        let mut srv_notify = vec![3, 0, 0, 0];
        srv_notify.extend_from_slice(&(-4_i32 as u32).to_be_bytes());
        srv_notify.extend_from_slice(&(ACTION_NOTIFY | FORMAT_UTF8).to_be_bytes());
        server.write_all(&srv_notify).await.unwrap();

        server.read_exact(&mut hdr).await.unwrap();
        assert_eq!(&hdr[..4], &[6, 0, 0, 0]);
        assert_eq!(i32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]), -4);
        let mut req_body = [0_u8; 4];
        server.read_exact(&mut req_body).await.unwrap();
        assert_eq!(
            clipboard::decode_extended(&req_body).unwrap(),
            ExtendedServerClipboard::Request {
                flags: ACTION_REQUEST | FORMAT_UTF8
            }
        );

        let mut srv_provide = clipboard::encode_provide_utf8("远端服务器复制的中文 ✨\r\nOK").unwrap();
        srv_provide[0] = 3; // ServerCutText message type
        server.write_all(&srv_provide).await.unwrap();

        // 4. Server sends unsolicited Provide directly (enabled by client advertising MAX_TEXT).
        let mut unsolicited = clipboard::encode_provide_utf8("直接推送 Unsolicited UTF-8").unwrap();
        unsolicited[0] = 3;
        server.write_all(&unsolicited).await.unwrap();
    });

    let client = crate::VncConnector::new(client_stream)
        .set_auth_method(async { Ok(String::new()) })
        .set_pixel_format(PixelFormat::rgba())
        .add_encoding(VncEncoding::Raw)
        .add_encoding(VncEncoding::ExtendedClipboardPseudo)
        .allow_shared(true)
        .build()
        .unwrap()
        .try_start()
        .await
        .unwrap()
        .finish()
        .unwrap();

    assert!(matches!(client.recv_event().await.unwrap(), VncEvent::SetResolution(_)));
    // Wait briefly so the decoder processes the server's initial Caps message.
    tokio::time::sleep(Duration::from_millis(30)).await;

    client
        .input(X11Event::CopyText("本地中文剪贴板 123\n第二行".into()))
        .await
        .unwrap();

    let remote = tokio::time::timeout(Duration::from_secs(2), client.recv_event())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(remote, VncEvent::Text(t) if t == "远端服务器复制的中文 ✨\nOK"));

    let direct = tokio::time::timeout(Duration::from_secs(2), client.recv_event())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(direct, VncEvent::Text(t) if t == "直接推送 Unsolicited UTF-8"));

    client.close().await.unwrap();
    server_task.await.unwrap();
}

#[tokio::test]
async fn legacy_fallback_skips_non_latin1_and_sends_latin1() {
    let (client_stream, mut server) = duplex(8192);
    let server_task = tokio::spawn(async move {
        super::resize_tests::handshake_named(&mut server, (16, 16), "legacy-srv").await;

        // Only the Latin-1 CopyText ("café\n") must arrive; the earlier Chinese CopyText is skipped.
        let mut hdr = [0_u8; 8];
        server.read_exact(&mut hdr).await.unwrap();
        assert_eq!(&hdr[..4], &[6, 0, 0, 0]);
        let len = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let mut text = vec![0_u8; len];
        server.read_exact(&mut text).await.unwrap();
        assert_eq!(text, b"caf\xe9\n");

        // Send Bell back so the client knows the server read its message before closing.
        server.write_all(&[2]).await.unwrap();
        let mut eof = [0_u8; 1];
        assert_eq!(server.read(&mut eof).await.unwrap(), 0);
    });

    let client = super::resize_tests::connect(client_stream).await;
    assert!(matches!(client.recv_event().await.unwrap(), VncEvent::SetResolution(_)));

    // Non-Latin-1 text on a legacy server must send nothing instead of overwriting remote with "??".
    client
        .input(X11Event::CopyText("中文剪贴板".into()))
        .await
        .unwrap();
    client
        .input(X11Event::CopyText("café\r\n".into()))
        .await
        .unwrap();

    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), client.recv_event())
            .await
            .unwrap()
            .unwrap(),
        VncEvent::Bell
    ));

    client.close().await.unwrap();
    server_task.await.unwrap();
}

#[tokio::test]
async fn copy_text_before_caps_is_announced_after_caps() {
    use crate::clipboard::{
        self, ExtendedServerClipboard, ACTION_CAPS, ACTION_NOTIFY, ACTION_PEEK, ACTION_PROVIDE,
        ACTION_REQUEST, FORMAT_UTF8,
    };

    for (utf8_limit, initial_text) in [
        (1024 * 1024_u32, "连接建立瞬间的中文剪贴板"),
        (0_u32, "连接建立瞬间的中文（需 notify/request）"),
        (1024 * 1024_u32, "café"),
    ] {
        let (client_stream, mut server) = duplex(8192);
        let (pre_caps_tx, pre_caps_rx) = oneshot::channel();
        let server_task = tokio::spawn(async move {
            super::resize_tests::handshake_named(&mut server, (16, 16), "race-srv").await;
            pre_caps_rx.await.unwrap();

            // If initial_text was Latin-1 ("café"), legacy ClientCutText went out before caps.
            if initial_text.chars().all(|c| (c as u32) < 0x100) {
                let mut legacy_hdr = [0_u8; 8];
                server.read_exact(&mut legacy_hdr).await.unwrap();
                assert_eq!(&legacy_hdr[..4], &[6, 0, 0, 0]);
                let len = u32::from_be_bytes([
                    legacy_hdr[4],
                    legacy_hdr[5],
                    legacy_hdr[6],
                    legacy_hdr[7],
                ]) as usize;
                let mut legacy_body = vec![0_u8; len];
                server.read_exact(&mut legacy_body).await.unwrap();
                assert_eq!(legacy_body, clipboard::encode_latin1(initial_text));
            }

            // Now server sends ExtendedClipboard Caps.
            let srv_caps_flags = FORMAT_UTF8
                | ACTION_CAPS
                | ACTION_REQUEST
                | ACTION_PEEK
                | ACTION_NOTIFY
                | ACTION_PROVIDE;
            let mut srv_caps = vec![3, 0, 0, 0];
            srv_caps.extend_from_slice(&(-8_i32 as u32).to_be_bytes());
            srv_caps.extend_from_slice(&srv_caps_flags.to_be_bytes());
            srv_caps.extend_from_slice(&utf8_limit.to_be_bytes());
            server.write_all(&srv_caps).await.unwrap();

            // 1) Client replies with its own Caps.
            let mut hdr = [0_u8; 8];
            server.read_exact(&mut hdr).await.unwrap();
            assert_eq!(&hdr[..4], &[6, 0, 0, 0]);
            assert_eq!(i32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]), -8);
            let mut caps_body = [0_u8; 8];
            server.read_exact(&mut caps_body).await.unwrap();
            assert!(matches!(
                clipboard::decode_extended(&caps_body).unwrap(),
                ExtendedServerClipboard::Caps { .. }
            ));

            // 2) Client immediately announces/provides the pre-caps CopyText!
            server.read_exact(&mut hdr).await.unwrap();
            assert_eq!(&hdr[..4], &[6, 0, 0, 0]);
            let ext_len = (-i32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]])) as usize;
            let mut ext_body = vec![0_u8; ext_len];
            server.read_exact(&mut ext_body).await.unwrap();

            if utf8_limit > 0 {
                assert_eq!(
                    clipboard::decode_extended(&ext_body).unwrap(),
                    ExtendedServerClipboard::Provide {
                        utf8: Some(initial_text.into()),
                    }
                );
            } else {
                assert_eq!(
                    clipboard::decode_extended(&ext_body).unwrap(),
                    ExtendedServerClipboard::Notify {
                        flags: ACTION_NOTIFY | FORMAT_UTF8,
                    }
                );
                let mut req = vec![3, 0, 0, 0];
                req.extend_from_slice(&(-4_i32 as u32).to_be_bytes());
                req.extend_from_slice(&(ACTION_REQUEST | FORMAT_UTF8).to_be_bytes());
                server.write_all(&req).await.unwrap();

                server.read_exact(&mut hdr).await.unwrap();
                let provide_len = (-i32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]])) as usize;
                let mut provide_body = vec![0_u8; provide_len];
                server.read_exact(&mut provide_body).await.unwrap();
                assert_eq!(
                    clipboard::decode_extended(&provide_body).unwrap(),
                    ExtendedServerClipboard::Provide {
                        utf8: Some(initial_text.into()),
                    }
                );
            }
        });

        let client = crate::VncConnector::new(client_stream)
            .set_auth_method(async { Ok(String::new()) })
            .set_pixel_format(PixelFormat::rgba())
            .add_encoding(VncEncoding::Raw)
            .add_encoding(VncEncoding::ExtendedClipboardPseudo)
            .allow_shared(true)
            .build()
            .unwrap()
            .try_start()
            .await
            .unwrap()
            .finish()
            .unwrap();

        assert!(matches!(client.recv_event().await.unwrap(), VncEvent::SetResolution(_)));
        // Send CopyText BEFORE server sends Caps.
        client
            .input(X11Event::CopyText(initial_text.into()))
            .await
            .unwrap();
        pre_caps_tx.send(()).unwrap();

        tokio::time::timeout(Duration::from_secs(2), server_task)
            .await
            .unwrap()
            .unwrap();
        client.close().await.unwrap();
    }
}

#[tokio::test]
async fn malformed_or_oversized_extended_clipboard_is_ignored_without_disconnecting() {
    let (client_stream, mut server) = duplex(65536);
    let server_task = tokio::spawn(async move {
        super::resize_tests::handshake_named(&mut server, (16, 16), "robust-srv").await;

        // 1. Corrupt zlib payload in Provide -> must be ignored without closing the session.
        let mut bad = vec![3, 0, 0, 0];
        bad.extend_from_slice(&(-8_i32 as u32).to_be_bytes());
        bad.extend_from_slice(&(crate::clipboard::ACTION_PROVIDE | crate::clipboard::FORMAT_UTF8).to_be_bytes());
        bad.extend_from_slice(&[0xff, 0x00, 0xaa, 0x55]);
        server.write_all(&bad).await.unwrap();

        // 2. Oversized extended clipboard (> MAX_TEXT + 64) -> drained cleanly without disconnecting.
        let big_len = crate::limits::MAX_TEXT + 128;
        let mut hdr = vec![3, 0, 0, 0];
        hdr.extend_from_slice(&(-(big_len as i32) as u32).to_be_bytes());
        server.write_all(&hdr).await.unwrap();
        server.write_all(&vec![0_u8; big_len]).await.unwrap();

        // 3. Subsequent Bell still arrives intact (stream framing preserved).
        server.write_all(&[2]).await.unwrap();
        let mut eof = [0_u8; 1];
        assert_eq!(server.read(&mut eof).await.unwrap(), 0);
    });

    let client = crate::VncConnector::new(client_stream)
        .set_auth_method(async { Ok(String::new()) })
        .set_pixel_format(PixelFormat::rgba())
        .add_encoding(VncEncoding::Raw)
        .add_encoding(VncEncoding::ExtendedClipboardPseudo)
        .allow_shared(true)
        .build()
        .unwrap()
        .try_start()
        .await
        .unwrap()
        .finish()
        .unwrap();

    assert!(matches!(client.recv_event().await.unwrap(), VncEvent::SetResolution(_)));
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), client.recv_event())
            .await
            .unwrap()
            .unwrap(),
        VncEvent::Bell
    ));
    client.close().await.unwrap();
    server_task.await.unwrap();
}
