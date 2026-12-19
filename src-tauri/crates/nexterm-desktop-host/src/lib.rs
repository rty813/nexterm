//! Share a single interactive Windows desktop inside one authorized Node stream.
#![cfg(windows)]

use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Quality {
    #[default]
    Auto,
    Smooth,
    Sharp,
    Text,
    Custom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tuning {
    pub quality: Quality,
    pub max_fps: u32,
    pub max_kbps: u32,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub initial_monitor: Option<u32>,
    pub view_only: bool,
    pub clipboard: bool,
    pub clipboard_files: bool,
    pub audio: bool,
    pub max_fps: u32,
    pub max_kbps: u32,
    pub quality: Quality,
    pub hardware: bool,
    pub stats: Option<watch::Sender<Stats>>,
    pub pointer: Option<watch::Sender<Pointer>>,
    pub tuning: Option<watch::Receiver<Tuning>>,
    pub monitors: Option<watch::Sender<MonitorLayout>>,
    pub selection: Option<watch::Receiver<MonitorChoice>>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            initial_monitor: None,
            view_only: true,
            clipboard: false,
            clipboard_files: false,
            audio: false,
            max_fps: 30,
            max_kbps: 0,
            quality: Quality::Auto,
            hardware: true,
            stats: None,
            pointer: None,
            tuning: None,
            monitors: None,
            selection: None,
        }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub codec: String,
    pub fps: u32,
    pub kbps: u32,
    pub rtt_ms: u32,
    pub encode_ms: u32,
    pub queued_frames: u32,
    pub target_kbps: u32,
}

mod actions;
pub use actions::{ActionChannel, ActionRequest, ActionState};
mod audio;
mod capture;
mod clipboard;
mod display;
mod feedback;
mod input;
mod integrity;
pub use integrity::high_integrity;
mod monitors;
mod network;
pub use monitors::{Monitor, MonitorChoice, MonitorLayout};
mod priority;
mod privacy;
#[cfg(feature = "test-pattern")]
pub use priority::verify_input_origin;
pub use priority::Pointer;
mod quality;
mod resize;
mod surface;
mod win;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Result};
use ironrdp_server::{
    CredentialDecision, CredentialValidationError, CredentialValidator, Credentials, RdpServer,
};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::io::DuplexStream;
use tokio_rustls::{rustls, TlsAcceptor};

/// Holds an in-memory server identity and a one-use password. The caller shares
/// these only over the already authenticated and encrypted Node connection.
pub struct Prepared {
    pub fingerprint: String,
    pub username: String,
    pub password: String,
    tls: TlsAcceptor,
    options: Options,
    desktop: monitors::Layout,
    lease: Option<DesktopLease>,
    actions: Option<actions::Host>,
    #[cfg(any(test, feature = "test-pattern"))]
    availability: Option<watch::Receiver<bool>>,
}

static IN_USE: AtomicBool = AtomicBool::new(false);

struct DesktopLease;

impl DesktopLease {
    fn acquire() -> Result<Self> {
        ensure!(
            !IN_USE.swap(true, Ordering::AcqRel),
            "节点桌面正在使用中，请先断开已有桌面会话"
        );
        Ok(Self)
    }
}

impl Drop for DesktopLease {
    fn drop(&mut self) {
        IN_USE.store(false, Ordering::Release);
    }
}

/// No network listener, no access to the secure desktop and no changes to
/// Windows Remote Desktop settings. Call only after Node policy approval.
pub fn prepare(options: Options) -> Result<Prepared> {
    let lease = DesktopLease::acquire()?;
    ensure!(
        win::interactive(),
        "请在已登录并解锁的 Windows 用户桌面中运行 Nexterm Node"
    );
    Prepared::new(options, monitors::Layout::current()?, Some(lease))
}

/// For integration tests only. Never captures the host's pixels, clipboard,
/// or audio, and never injects input. There is no on-wire switch for this.
#[cfg(any(test, feature = "test-pattern"))]
pub fn prepare_test_pattern(mut options: Options) -> Result<Prepared> {
    // The test worker can exercise the priority handshake. Its dispatcher
    // only models input in memory, even when the requested grant is control.
    options.clipboard = false;
    options.clipboard_files = false;
    options.audio = false;
    Prepared::new(options, monitors::Layout::fixture(), None)
}

/// Continuous ultrawide motion for the opt-in WebView2 loopback. The
/// production worker has no route to this fixture.
#[cfg(feature = "test-pattern")]
pub fn prepare_wide_pattern(mut options: Options) -> Result<Prepared> {
    options.clipboard = false;
    options.clipboard_files = false;
    options.audio = false;
    Prepared::new(options, monitors::Layout::wide_fixture(), None)
}

struct Gate {
    projection_epoch: std::sync::atomic::AtomicU64,
    priority: priority::Priority,
    authenticated: AtomicBool,
    started: AtomicBool,
    synthetic: bool,
    viewport: std::sync::Mutex<surface::Surface>,
}

struct Revoke(Arc<Gate>);

impl Drop for Revoke {
    fn drop(&mut self) {
        self.0.authenticated.store(false, Ordering::Release);
    }
}

struct VerifySession {
    gate: Arc<Gate>,
    expected: Credentials,
}

#[async_trait::async_trait]
impl CredentialValidator for VerifySession {
    async fn validate(
        &self,
        supplied: &Credentials,
    ) -> Result<CredentialDecision, CredentialValidationError> {
        let valid = self.expected.username == supplied.username
            && self.expected.password == supplied.password
            && supplied.domain.as_deref().is_none_or(str::is_empty);
        self.gate.authenticated.store(valid, Ordering::Release);
        Ok(if valid {
            CredentialDecision::Accept
        } else {
            CredentialDecision::Reject
        })
    }
}

impl Prepared {
    fn new(
        options: Options,
        mut desktop: monitors::Layout,
        lease: Option<DesktopLease>,
    ) -> Result<Self> {
        desktop.restore(options.initial_monitor);
        let mut secret = [0; 32];
        SystemRandom::new()
            .fill(&mut secret)
            .map_err(|_| anyhow::anyhow!("无法生成单次桌面会话凭据"))?;
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["desktop.nexterm.local".into()])?;
        let fingerprint = ring::digest::digest(&ring::digest::SHA256, cert.der())
            .as_ref()
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        // IronRDP's server and the client app may select different rustls
        // providers. Don't mutate the process default or depend on it.
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der());
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key.into())?;
        Ok(Self {
            fingerprint,
            username: "Nexterm".into(),
            password: secret.iter().map(|b| format!("{b:02x}")).collect(),
            tls: TlsAcceptor::from(Arc::new(config)),
            options,
            desktop,
            lease,
            actions: None,
            #[cfg(any(test, feature = "test-pattern"))]
            availability: None,
        })
    }

    /// Simulate a change in desktop availability only on the pixel fixture.
    /// There is no network message or CLI argument for this.
    #[cfg(any(test, feature = "test-pattern"))]
    pub fn set_pattern_availability(&mut self, availability: watch::Receiver<bool>) {
        assert!(self.lease.is_none());
        self.availability = Some(availability);
    }

    /// Only an approved control share gets an action channel. The worker
    /// checks the actual RDP login and input epoch again at execution time.
    pub fn actions(&mut self) -> Option<ActionChannel> {
        if self.options.view_only || self.actions.is_some() {
            return None;
        }
        let (host, channel) = actions::channel();
        self.actions = Some(host);
        Some(channel)
    }

    /// Serve one Node stream. Dropping this future closes the server and
    /// revokes the host workers' access even during negotiation or backpressure.
    pub async fn serve(self, stream: DuplexStream) -> Result<()> {
        let (_hold, cancel) = tokio::sync::oneshot::channel();
        self.serve_until(stream, cancel).await
    }

    /// Cancel from the owning Node process and wait until the capture thread,
    /// clipboard watcher, audio stream and injected input state are released.
    /// Both sending and dropping the cancellation sender request shutdown.
    pub async fn serve_until(
        self,
        stream: DuplexStream,
        cancel: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<()> {
        // IronRDP's display-update receiver is deliberately !Send. Isolate
        // its reactor so callers can cancel or spawn this future on Tokio.
        // Closing the reply channel also interrupts a stalled TLS write.
        let (mut result, wait) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("node-desktop-rdp".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let session = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let outcome = match session {
                    Ok(runtime) => runtime.block_on(async move {
                        let done = tokio::select! {
                            biased;
                            _ = result.closed() => None,
                            _ = cancel => Some(Ok(())),
                            done = self.run(stream) => Some(done),
                        };
                        done.map(|value| (result, value))
                    }),
                    Err(error) => Some((result, Err(error.into()))),
                };
                if let Some((result, done)) = outcome {
                    let _ = result.send(done);
                }
            })?;
        wait.await?
    }

    async fn run(self, stream: DuplexStream) -> Result<()> {
        let _lease = self.lease;
        let gate = Arc::new(Gate {
            projection_epoch: Default::default(),
            priority: priority::Priority::new(!self.options.view_only),
            authenticated: AtomicBool::new(false),
            started: AtomicBool::new(false),
            synthetic: _lease.is_none(),
            viewport: Default::default(),
        });
        #[cfg(any(test, feature = "test-pattern"))]
        if gate.synthetic {
            gate.surface().availability = self.availability;
        }
        let validator = VerifySession {
            gate: gate.clone(),
            expected: Credentials {
                username: self.username,
                password: self.password,
                domain: None,
            },
        };
        let meter = Arc::new(network::Meter::new(self.options.max_kbps));
        let input = priority::Dispatcher::start(
            gate.clone(),
            self.options.view_only,
            self.options.pointer.clone(),
            self.actions,
        )?;
        let sound = self
            .options
            .audio
            .then(|| audio::factory(gate.clone(), meter.clone()));
        let clipboard = (self.options.clipboard && !self.options.view_only && !gate.synthetic)
            .then(|| clipboard::factory(gate.clone(), self.options.clipboard_files));
        gate.surface().clipboard = clipboard.is_some();
        let display =
            display::Display::new(self.desktop, gate.clone(), self.options, meter.clone());
        let gfx = display.gfx_factory();
        let mut server = RdpServer::builder()
            // The upstream builder requires an address, but only run_connection
            // is used. It consumes our in-memory duplex; it never binds a socket.
            .with_addr(([127, 0, 0, 1], 0))
            .with_tls(self.tls)
            .with_input_handler(input)
            .with_display_handler(display)
            .with_static_channel_factory(Box::new(priority::Factory(gate.clone())))
            .with_credential_validator(Some(Arc::new(validator)))
            .with_sound_factory(sound)
            .with_cliprdr_factory(clipboard)
            .with_gfx_factory(Some(Box::new(gfx)))
            .build();

        // Drop in reverse order: deny operations before joining workers.
        let _revoke = Revoke(gate.clone());
        server.enable_autodetect();
        let watch_session = async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if !gate.started.load(Ordering::Acquire) && tokio::time::Instant::now() >= deadline
                {
                    bail!("节点桌面登录超时");
                }
                if gate.started.load(Ordering::Acquire) {
                    // This independent check also covers blocked output or a
                    // hidden viewer. A locked desktop is never a capture target.
                    gate.observe_desktop();
                } else if !gate.synthetic && !win::interactive() {
                    bail!("请在已登录并解锁的 Windows 用户桌面中运行 Nexterm Node");
                }
            }
        };
        let stream = network::Paced::new(stream, meter);
        tokio::select! {
            result = server.run_connection(stream) => result.map_err(Into::into),
            result = watch_session => result,
        }
    }
}
#[cfg(any(test, feature = "test-pattern"))]
pub use capture::pattern::TestPattern;

#[cfg(test)]
mod tests;
