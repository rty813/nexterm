//! In-memory, unprivileged end-to-end tests. This module never reads the
//! interactive desktop or clipboard, and never injects system input.
use super::*;
use anyhow::Context;
use ironrdp_connector::{
    connection_activation::ConnectionActivationState, ClientConnector, Config, ConnectorResult,
    ServerName,
};
use ironrdp_dvc::DrdynvcClient;
use ironrdp_egfx::client::{GraphicsPipelineClient, GraphicsPipelineHandler};
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::rdp::{capability_sets, client_info};
use ironrdp_session::{image::DecodedImage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{FramedWrite, TokioFramed};
use x509_cert::der::Encode;

struct NoNetwork;
impl ironrdp_tokio::NetworkClient for NoNetwork {
    async fn send(
        &mut self,
        _: &ironrdp_connector::sspi::generator::NetworkRequest,
    ) -> ConnectorResult<Vec<u8>> {
        panic!("no network requests are needed to log in to the Node stream")
    }
}

struct Graphics;
impl GraphicsPipelineHandler for Graphics {}

fn connector(username: String, password: String, avc: bool) -> ClientConnector {
    #[allow(deprecated)] // Config literals still require enable_audio_playback.
    let config = Config {
        credentials: ironrdp_connector::Credentials::UsernamePassword { username, password },
        domain: None,
        enable_tls: true,
        enable_credssp: false,
        keyboard_type: ironrdp_pdu::gcc::KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: ironrdp_connector::DesktopSize {
            width: 800,
            height: 600,
        },
        monitor_layout: None,
        monitor_extended_layout: None,
        desktop_scale_factor: 100,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        relative_mouse_input: false,
        enable_standard_rdp_security: false,
        rdp_version: ironrdp_pdu::gcc::RdpVersion::V5_PLUS,
        connection_type: ironrdp_pdu::gcc::ConnectionType::Lan,
        remote_application_mode: false,
        rail_support_level: capability_sets::RailSupportLevel::empty(),
        enable_audio_capture: false,
        support_dyn_vc_gfx_protocol: true,
        bitmap: Some(ironrdp_connector::BitmapConfig {
            lossy_compression: true,
            drawing_orders: false,
            color_depth: 32,
            codecs: capability_sets::client_codecs_capabilities(&[]).unwrap(),
        }),
        client_build: 0,
        client_name: "NEXTERM".to_string(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".into(),
        platform: capability_sets::MajorPlatformType::WINDOWS,
        hardware_id: None,
        license_cache: None,
        enable_server_pointer: true,
        autologon: true,
        enable_audio_playback: false,
        audio_playback_mode: None,
        redirect_multiple_audio_devices: false,
        request_data: None,
        pointer_software_rendering: false,
        multitransport_flags: None,
        compression_type: Some(client_info::CompressionType::K64),
        performance_flags: client_info::PerformanceFlags::default(),
        timezone_info: client_info::TimezoneInfo::default(),
        dynamic_time_zone: None,
        alternate_shell: String::new(),
        work_dir: String::new(),
    };
    let channel =
        DrdynvcClient::new().with_dynamic_channel_factory(ironrdp_egfx::CHANNEL_NAME, move || {
            GraphicsPipelineClient::new(
                Box::new(Graphics),
                if avc { nexterm_video::decoder() } else { None },
            )
        });
    ClientConnector::new(config, ([127, 0, 0, 1], 0).into()).with_static_channel(channel)
}

enum Change {
    Tune(watch::Sender<Tuning>),
    Suspend(watch::Sender<bool>, watch::Receiver<Pointer>),
}

async fn client(
    stream: DuplexStream,
    fingerprint: String,
    mut connector: ClientConnector,
    mut stats: watch::Receiver<Stats>,
    sound: Option<audio::tests::Receiver>,
    mut change: Option<Change>,
) -> Result<Stats> {
    let mut framed = TokioFramed::new(stream);
    let upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector).await?;
    let (initial, leftover) = framed.into_inner();
    let hostname = "desktop.nexterm.local".to_owned();
    let (tls, cert) = ironrdp_tls::upgrade(initial, &hostname).await?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &cert.to_der()?);
    let received = digest
        .as_ref()
        .iter()
        .map(|v| format!("{v:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    ensure!(received == fingerprint, "certificate mismatch");
    let public_key = ironrdp_tls::extract_tls_server_public_key(&cert)
        .context("public key")?
        .to_vec();
    let mut framed = TokioFramed::new_with_leftover(tls, leftover);
    let upgraded = ironrdp_tokio::mark_as_upgraded(upgrade, &mut connector);
    let result = ironrdp_tokio::connect_finalize(
        upgraded,
        connector,
        &mut framed,
        &mut NoNetwork,
        ServerName::new(hostname),
        public_key,
        None,
    )
    .await?
    .into_connected()?;
    let size = result.desktop_size;
    let activation_factory = result.activation_factory;
    ensure!(
        (size.width, size.height) == (1920, 1080),
        "unexpected negotiated size"
    );
    let mut image = DecodedImage::new(PixelFormat::RgbA32, size.width, size.height);
    let mut stage = ActiveStageBuilder {
        static_channels: result.static_channels,
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: result.enable_server_pointer,
        pointer_software_rendering: result.pointer_software_rendering,
    }
    .build();
    let mut painted = false;
    let mut resize_requested = false;
    loop {
        tokio::select! {
            pdu = framed.read_pdu() => {
                let (action, payload) = pdu?;
                for output in stage.process(&mut image, action, &payload, None)? {
                    match output {
                        ActiveStageOutput::ResponseFrame(data) if !data.is_empty() => framed.write_all(&data).await?,
                        ActiveStageOutput::GraphicsUpdate(_) => {
                            painted |= image.data().as_chunks::<4>().0.iter().any(|p| p[0] > 100 && p[1] > 80);
                        }
                        ActiveStageOutput::DeactivateAll => {
                            let mut activation = activation_factory.create();
                            let mut buf = ironrdp_core::WriteBuf::new();
                            loop {
                                let out = ironrdp_tokio::single_sequence_step_read(&mut framed, &mut activation, &mut buf).await?;
                                if out.size().is_some() { framed.write_all(buf.filled()).await?; }
                                if let ConnectionActivationState::Finalized {
                                    desktop_size, share_id, static_channel_chunk_size, enable_server_pointer,
                                    pointer_software_rendering, ..
                                } = activation.connection_activation_state() {
                                    ensure!((desktop_size.width, desktop_size.height) == (1280, 720), "wrong resize");
                                    image = DecodedImage::new(PixelFormat::RgbA32, desktop_size.width, desktop_size.height);
                                    painted = false;
                                    ensure!(stage.reactivate(
                                        activation.io_channel_id(), activation.user_channel_id(), share_id,
                                        enable_server_pointer, pointer_software_rendering, static_channel_chunk_size,
                                    ), "failed to reactivate");
                                    break;
                                }
                            }
                        }
                        ActiveStageOutput::Terminate(_) => bail!("unexpected termination"),
                        _ => {}
                    }
                }
            }
            result = stats.changed() => { result?; }
        }
        let report = stats.borrow_and_update().clone();
        if painted
            && report.fps > 0
            && report.kbps > 0
            && sound.as_ref().is_none_or(|s| s.0.load(Ordering::Acquire))
        {
            if let Some(Change::Suspend(available, pointer)) = change.as_mut() {
                if *available.borrow() && pointer.borrow().media_epoch == 0 {
                    available.send_replace(false);
                    pointer.wait_for(|p| p.media_epoch == 1 && p.paused).await?;
                    ensure!(!pointer.borrow().visible, "pointer remained visible");
                    stats.wait_for(|s| s.fps == 0 && s.codec.is_empty()).await?;
                    available.send_replace(true);
                    painted = false;
                    continue;
                }
                if pointer.borrow().media_epoch != 2 || pointer.borrow().paused {
                    continue;
                }
            }
            if let Some(Change::Tune(update)) = change.as_ref() {
                if !resize_requested {
                    update.send_replace(Tuning {
                        quality: Quality::Smooth,
                        max_fps: 10,
                        max_kbps: 512,
                    });
                    resize_requested = true;
                }
                if (image.width(), image.height()) != (1280, 720) || report.target_kbps > 512 {
                    continue;
                }
            }
            return Ok(report);
        }
    }
}

async fn exercise(wrong_password: bool, avc: bool, audio: bool) -> Result<Stats> {
    let (tx, rx) = watch::channel(Stats::default());
    let mut prepared = prepare_test_pattern(Options {
        stats: Some(tx),
        hardware: false,
        ..Default::default()
    })?;
    let fingerprint = prepared.fingerprint.clone();
    let password = if wrong_password {
        "not the session key".into()
    } else {
        prepared.password.clone()
    };
    let mut connector = connector(prepared.username.clone(), password, avc);
    let sound = audio.then(audio::tests::Receiver::default);
    if let Some(receiver) = &sound {
        prepared.options.audio = true;
        connector.config.audio_playback_mode = Some(ironrdp_connector::AudioPlaybackMode::Client);
        connector.attach_static_channel(ironrdp_rdpsnd::client::Rdpsnd::new(Box::new(
            receiver.clone(),
        )));
    }
    let (server_io, client_io) = tokio::io::duplex(32 * 1024);
    let host = tokio::spawn(prepared.serve(server_io));
    let result = tokio::time::timeout(
        Duration::from_secs(15),
        client(client_io, fingerprint, connector, rx, sound, None),
    )
    .await
    .context("client timeout")?;
    let finished = tokio::time::timeout(Duration::from_secs(4), host).await??;
    if wrong_password {
        ensure!(result.is_err(), "invalid password accepted");
        let message = format!("{finished:?}");
        ensure!(
            message.contains("credential") || message.contains("validator"),
            "expected a server-side credential rejection, received {message}"
        );
        return Ok(Stats::default());
    }
    result
}

#[tokio::test]
async fn rejects_wrong_password() -> Result<()> {
    exercise(true, false, false).await?;
    Ok(())
}

#[tokio::test]
async fn no_avc_client_receives_real_bitmap_updates() -> Result<()> {
    let stats = exercise(false, false, false).await?;
    assert_eq!(stats.codec, "RDP Bitmap");
    Ok(())
}

#[tokio::test]
async fn bitmap_share_resumes_without_a_second_login() -> Result<()> {
    let (stats, rx) = watch::channel(Stats::default());
    let (pointer, notices) = watch::channel(Pointer::default());
    let (visible, visibility) = watch::channel(true);
    let mut prepared = prepare_test_pattern(Options {
        stats: Some(stats),
        pointer: Some(pointer),
        hardware: false,
        ..Default::default()
    })?;
    prepared.set_pattern_availability(visibility);
    let pin = prepared.fingerprint.clone();
    let config = connector(prepared.username.clone(), prepared.password.clone(), false);
    let (server_io, client_io) = tokio::io::duplex(32 * 1024);
    let host = tokio::spawn(prepared.serve(server_io));
    let report = tokio::time::timeout(
        Duration::from_secs(15),
        client(
            client_io,
            pin,
            config,
            rx,
            None,
            Some(Change::Suspend(visible, notices)),
        ),
    )
    .await
    .context("bitmap desktop did not resume")??;
    assert_eq!(report.codec, "RDP Bitmap");
    let _ = tokio::time::timeout(Duration::from_secs(4), host).await??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the Media Foundation H.264 encoder and decoder"]
async fn avc_client_receives_the_scrolling_fixture() -> Result<()> {
    let stats = exercise(false, true, false).await?;
    assert!(stats.codec.starts_with("H.264"), "{stats:?}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires the Media Foundation H.264 encoder and decoder"]
async fn live_tuning_changes_stream_size_without_reconnecting() -> Result<()> {
    let (stats, rx) = watch::channel(Stats::default());
    let (tune, updates) = watch::channel(Tuning {
        quality: Quality::Auto,
        max_fps: 30,
        max_kbps: 0,
    });
    let prepared = prepare_test_pattern(Options {
        stats: Some(stats),
        tuning: Some(updates),
        ..Default::default()
    })?;
    let mut client_config = connector(prepared.username.clone(), prepared.password.clone(), true);
    client_config.config.audio_playback_mode = Some(ironrdp_connector::AudioPlaybackMode::Disabled);
    let pin = prepared.fingerprint.clone();
    let (server_io, client_io) = tokio::io::duplex(32 * 1024);
    let host = tokio::spawn(prepared.serve(server_io));
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        client(
            client_io,
            pin,
            client_config,
            rx,
            None,
            Some(Change::Tune(tune)),
        ),
    )
    .await
    .context("reactivation timed out")?;
    let finished = tokio::time::timeout(Duration::from_secs(5), host).await??;
    let report = result.with_context(|| format!("server ended: {finished:?}"))?;
    assert!(report.codec.starts_with("H.264"), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn opus_negotiates_and_decodes_without_drive_redirection() -> Result<()> {
    exercise(false, false, true).await?;
    Ok(())
}

#[tokio::test]
async fn cancelling_an_unfinished_login_closes_the_stream() -> Result<()> {
    use tokio::io::AsyncReadExt;
    let (io, mut peer) = tokio::io::duplex(8192);
    let server = tokio::spawn(prepare_test_pattern(Options::default())?.serve(io));
    tokio::task::yield_now().await;
    server.abort();
    let mut buf = [0u8; 16];
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), peer.read(&mut buf)).await??,
        0
    );
    Ok(())
}

#[test]
fn every_handshake_uses_a_distinct_certificate_and_password() {
    let first = prepare_test_pattern(Options::default()).unwrap();
    let second = prepare_test_pattern(Options::default()).unwrap();
    assert_ne!(first.fingerprint, second.fingerprint);
    assert!(first.password != second.password);
    assert_eq!(first.password.len(), 64);
    assert_eq!(first.fingerprint.len(), 95);
}

#[tokio::test]
async fn cancellation_returns_only_after_a_stalled_session_has_closed() -> Result<()> {
    use tokio::io::AsyncReadExt;
    let (stream, mut peer) = tokio::io::duplex(8192);
    let (stop, cancelled) = tokio::sync::oneshot::channel();
    let session = prepare_test_pattern(Options::default())?;
    let host = tokio::spawn(session.serve_until(stream, cancelled));
    tokio::time::sleep(Duration::from_millis(40)).await;
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), host).await???;
    assert_eq!(peer.read(&mut [0u8; 1]).await?, 0);
    Ok(())
}
