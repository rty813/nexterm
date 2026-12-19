//! Exercise the ordinary RDP client's real TLS, Display Control and reactivation
//! paths. The peer owns only synthetic geometry, and has no input handler.
use ironrdp_server::{
    DesktopSize, DisplayContext, DisplayUpdate, RdpServer, RdpServerDisplay,
    RdpServerDisplayUpdates, ServerResult,
};
use server_displaycontrol::pdu::DisplayControlMonitorLayout;
use tokio_rustls::{rustls, TlsAcceptor};

use super::super::{certs, PaneSize};
use super::*;

struct Screen {
    current: DesktopSize,
    dynamic: bool,
    requests: mpsc::UnboundedSender<PaneSize>,
    changes: Option<mpsc::UnboundedSender<DesktopSize>>,
}

struct Updates(mpsc::UnboundedReceiver<DesktopSize>);

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        Ok(self.0.recv().await.map(DisplayUpdate::Resize))
    }
}

#[async_trait::async_trait]
impl RdpServerDisplay for Screen {
    async fn size(&mut self) -> DesktopSize {
        self.current
    }

    async fn request_initial_size(&mut self, size: DesktopSize) -> DesktopSize {
        self.current = size;
        size
    }

    async fn offers_display_control(&mut self) -> bool {
        self.dynamic
    }

    async fn updates(
        &mut self,
        _: DisplayContext,
    ) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.changes = Some(tx);
        Ok(Box::new(Updates(rx)))
    }

    fn request_layout(&mut self, layout: DisplayControlMonitorLayout) {
        assert_eq!(layout.monitors().len(), 1);
        let monitor = &layout.monitors()[0];
        let (w, h) = monitor.dimensions();
        let (width, height) = (w as u16, h as u16);
        let scale = monitor.desktop_scale_factor().unwrap_or_default();
        self.current = DesktopSize { width, height };
        self.requests
            .send(PaneSize {
                width,
                height,
                scale,
            })
            .unwrap();
        self.changes.as_ref().unwrap().send(self.current).unwrap();
    }
}

async fn display_control(dynamic: bool) -> Result<()> {
    let identity = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
    let pin = certs::fingerprint(identity.cert.der());
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(vec![identity.cert.der().clone()], key.into())?;
    let (requests, mut seen) = mpsc::unbounded_channel();
    let screen = Screen {
        current: DesktopSize {
            width: 1280,
            height: 720,
        },
        dynamic,
        requests,
        changes: None,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut peer = RdpServer::builder()
        .with_addr(listener.local_addr()?)
        .with_tls(TlsAcceptor::from(Arc::new(tls)))
        .with_no_input()
        .with_display_handler(screen)
        .with_honor_client_desktop_size(Some(DesktopSize {
            width: 1920,
            height: 1080,
        }))
        .build();
    let mut s = session();
    s.port = listener.local_addr()?.port();
    let probe = Arc::new(Probe {
        pin: Some(pin),
        ..Default::default()
    });
    let mut ctx = context(s, probe);
    let frames = ctx.frames.clone();
    let (tx, rx) = mpsc::unbounded_channel();
    let server = async {
        let (socket, _) = listener.accept().await?;
        peer.run_connection(socket).await?;
        Ok::<_, anyhow::Error>(())
    };
    let check = async {
        let wait = async |size| {
            timeout(Duration::from_secs(6), async {
                while frames.size() != size {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .context("expected RDP surface")
        };
        wait((1280, 720)).await?;
        let first = frames.generation();
        let update = |target| tx.send(Control::Resize(target)).unwrap();
        let a = PaneSize {
            width: 1024,
            height: 768,
            scale: 125,
        };
        let b = PaneSize {
            width: 1440,
            height: 900,
            scale: 150,
        };
        update(Some(a));
        sleep(Duration::from_millis(70)).await;
        update(None);
        sleep(Duration::from_millis(525)).await;
        assert!(seen.is_empty());
        assert_eq!(frames.generation(), first);
        if dynamic {
            // The legacy fixed profile must follow the pane after handoff.
            update(Some(a));
            update(Some(b));
            assert_eq!(timeout(Duration::from_secs(5), seen.recv()).await?, Some(b));
            wait((1440, 900)).await?;
            update(None);
            let fixed = frames.generation();
            sleep(Duration::from_millis(510)).await;
            assert_eq!(frames.generation(), fixed);
            update(Some(a));
            assert_eq!(timeout(Duration::from_secs(5), seen.recv()).await?, Some(a));
            wait((1024, 768)).await?;
        } else {
            update(Some(b));
            sleep(Duration::from_millis(650)).await;
            update(None);
            // A stale timer would reconnect after five retries. There is
            // deliberately only one accept, so any reconnect fails this check.
            sleep(Duration::from_secs(6)).await;
            assert_eq!(frames.generation(), first);
            assert!(seen.is_empty());
        }
        tx.send(Control::Close).unwrap();
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(23), async {
        tokio::try_join!(server, rdp::run(&mut ctx, rx), check)
    })
    .await??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "ordinary RDP TLS loopback with live resize, debounce and retry cancellation"]
async fn rdp_dynamic_resolution_switches_without_relogin() -> Result<()> {
    for dynamic in [true, false] {
        display_control(dynamic).await?;
    }
    Ok(())
}
