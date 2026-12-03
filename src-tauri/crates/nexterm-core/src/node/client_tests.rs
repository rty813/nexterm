//! Controller ↔ node over in-memory relay channels. The node end here is a minimal
//! responder built from `auth` + `Mux::node` (the real node host lives elsewhere).

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::node::auth::{dev_respond, hello_dev_device, reject_frame, PwNode, HELLO_DEV, HELLO_PW};
use crate::node::devices::TrustedDevices;
use crate::node::id::Identity;
use crate::node::mux::{OpenContext, OpenHandler, Opened, RpcHandler};
use crate::node::password::{verifier, PasswordKind};
use crate::node::proto::{OpenErr, OpenRequest};

const PASSWORD: &str = "correct horse";

fn node_id() -> NodeId {
    NodeId::parse("123 456 7890").unwrap()
}

/// Connects TCP opens to the real address (a local echo server).
struct TcpOpen;

impl OpenHandler for TcpOpen {
    fn open(&self, req: OpenRequest, _ctx: OpenContext) -> BoxFuture<'static, Result<Opened, OpenErr>> {
        async move {
            let OpenRequest::Tcp { host, port, .. } = req else {
                return Err(OpenErr::new(OpenErr::UNSUPPORTED, "不支持"));
            };
            let s = tokio::net::TcpStream::connect((host.as_str(), port))
                .await
                .map_err(|e| OpenErr::new(OpenErr::CONNECT_FAILED, e.to_string()))?;
            Ok(Opened { stream: Box::new(s), info: Value::Null, exit: None })
        }
        .boxed()
    }
}

struct Trust {
    devices: Arc<Mutex<TrustedDevices>>,
    password_login: bool,
}

impl RpcHandler for Trust {
    fn call(&self, op: String, args: Value) -> BoxFuture<'static, Result<Value, String>> {
        let r = if op != "device.trust" {
            Err("未知操作".to_string())
        } else if !self.password_login {
            Err("只有密码登录后才能信任设备".to_string())
        } else {
            let d = self.devices.lock().unwrap().add(
                args["name"].as_str().unwrap_or(""),
                args["os"].as_str().unwrap_or(""),
                PasswordKind::Permanent,
                0,
            );
            Ok(json!({
                "deviceId": URL_SAFE_NO_PAD.encode(d.device_id),
                "deviceKey": URL_SAFE_NO_PAD.encode(d.key),
            }))
        };
        async move { r }.boxed()
    }
}

struct TestNode {
    identity: Identity,
    w: [u8; 32],
    devices: Arc<Mutex<TrustedDevices>>,
    /// Answer every handshake with AUTH_REJECT Locked.
    locked: bool,
}

impl TestNode {
    fn new(seed: u8) -> Arc<Self> {
        Arc::new(TestNode {
            identity: Identity::from_seed(&[seed; 32]).unwrap(),
            w: verifier(PASSWORD, &node_id()),
            devices: Arc::default(),
            locked: false,
        })
    }

    /// One controller connection: what the controller sends arrives on `rx`, what we send
    /// goes out on `tx` as relay events.
    async fn serve(self: Arc<Self>, mut rx: mpsc::Receiver<Vec<u8>>, tx: mpsc::Sender<RelayEvent>) {
        let Some(hello) = rx.recv().await else { return };
        let reject = |r| RelayEvent::Data(reject_frame(r, 30));
        if self.locked {
            let _ = tx.send(reject(RejectReason::Locked)).await;
            return;
        }
        let (session, password_login) = match hello.first() {
            Some(&HELLO_PW) => {
                let (pw, reply) = PwNode::respond(&hello, &self.w, &node_id(), &self.identity, &mut SystemRng).unwrap();
                let _ = tx.send(RelayEvent::Data(reply)).await;
                let Some(done) = rx.recv().await else { return };
                match pw.on_done(&done) {
                    Ok(s) => (s, true),
                    Err(_) => return,
                }
            }
            Some(&HELLO_DEV) => {
                let devices = self.devices.clone();
                let lookup = move |id: &DeviceId| devices.lock().unwrap().key_of(id);
                match dev_respond(&hello, lookup, &self.identity, &mut SystemRng) {
                    Ok((s, accept)) => {
                        let _ = tx.send(RelayEvent::Data(accept)).await;
                        (s, false)
                    }
                    Err(_) => {
                        assert!(hello_dev_device(&hello).is_ok());
                        let _ = tx.send(reject(RejectReason::UnknownDevice)).await;
                        return;
                    }
                }
            }
            _ => return,
        };
        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>(64);
        let rpc = Arc::new(Trust { devices: self.devices.clone(), password_login });
        let (mux, _ev) = Mux::node(out_tx, in_rx, MuxConfig::default(), Arc::new(TcpOpen), Some(rpc));
        mux.send_event(&ControlEvent::Hello(Hello { proto: 1, hostname: "test-node".into(), caps: vec!["tcp".into()], ..Default::default() }))
            .unwrap();
        let mut session = session;
        loop {
            tokio::select! {
                out = out_rx.recv() => match out {
                    Some(p) => if tx.send(RelayEvent::Data(session.seal(&p))).await.is_err() { return },
                    None => return,
                },
                inc = rx.recv() => match inc.and_then(|f| session.open(&f)) {
                    Some(p) => if in_tx.send(p).await.is_err() { return },
                    None => { mux.close("closed"); return }
                },
            }
        }
    }
}

/// Starts `node` on fresh channels and runs the controller handshake against it.
async fn run(node: Arc<TestNode>, auth: Auth, pinned: Option<[u8; 32]>) -> Result<Connected, ClientError> {
    let (c_tx, n_rx) = mpsc::channel(64);
    let (n_tx, c_rx) = mpsc::channel(64);
    tokio::spawn(node.serve(n_rx, n_tx));
    handshake(c_tx, c_rx, &node_id(), auth, pinned, ClientConfig::default()).await
}

async fn echo_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

async fn echo_through(mux: &Mux, port: u16) {
    let (mut s, _) = mux
        .open(OpenRequest::Tcp { host: "127.0.0.1".into(), port, proxy: None, timeout_ms: None })
        .await
        .unwrap();
    s.write_all(b"hello node").await.unwrap();
    let mut buf = [0u8; 10];
    s.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hello node");
}

#[tokio::test]
async fn password_login_trust_then_device_login() {
    let node = TestNode::new(7);
    let port = echo_server().await;
    let c = run(node.clone(), Auth::Password(PASSWORD.into()), None).await.unwrap();
    assert_eq!(c.hello.hostname, "test-node");
    assert_eq!(c.identity_pub, node.identity.public_key());
    echo_through(&c.mux, port).await;
    let (id, key) = request_trust(&c.mux, "pc", "windows").await.unwrap();
    assert_eq!(node.devices.lock().unwrap().key_of(&id), Some(key));
    c.mux.close("done");

    // Trusted device with the pinned identity: no password.
    let d = run(node.clone(), Auth::Device { id, key }, Some(c.identity_pub)).await.unwrap();
    echo_through(&d.mux, port).await;
    // Trust is only granted after a password login.
    assert!(request_trust(&d.mux, "pc", "windows").await.unwrap_err().contains("密码"));

    // A device login without a pinned identity cannot verify the node.
    let e = run(node.clone(), Auth::Device { id, key }, None).await.err().unwrap();
    assert!(e.to_string().contains("身份"));
}

#[tokio::test]
async fn wrong_password_and_rejections() {
    let node = TestNode::new(7);
    let e = run(node.clone(), Auth::Password("wrong password".into()), None).await.err().unwrap();
    assert_eq!(e, ClientError::Auth(AuthError::BadPassword));
    assert_eq!(e.to_string(), "密码错误");

    let e = run(node.clone(), Auth::Device { id: [1; 16], key: [2; 32] }, Some(node.identity.public_key()))
        .await
        .err()
        .unwrap();
    assert!(e.to_string().contains("不信任此设备"), "{e}");

    let locked = Arc::new(TestNode { locked: true, ..Arc::try_unwrap(TestNode::new(7)).ok().unwrap() });
    let e = run(locked, Auth::Password(PASSWORD.into()), None).await.err().unwrap();
    assert_eq!(e.to_string(), "密码尝试次数过多，请 30 秒后再试");

    let e = run(node, Auth::Password("short".into()), None).await.err().unwrap();
    assert!(e.to_string().contains("6 位"), "{e}");
}

#[tokio::test]
async fn identity_change_is_rejected() {
    let node = TestNode::new(7);
    let other = TestNode::new(9).identity.public_key();
    let e = run(node.clone(), Auth::Password(PASSWORD.into()), Some(other)).await.err().unwrap();
    assert!(matches!(e, ClientError::Auth(AuthError::IdentityChanged { .. })));

    // Device login against a node whose identity is not the pinned one: signature fails.
    node.devices.lock().unwrap().add("pc", "windows", PasswordKind::Permanent, 0);
    let dev = node.devices.lock().unwrap().devices[0].clone();
    let e = run(node, Auth::Device { id: dev.device_id, key: dev.key }, Some(other)).await.err().unwrap();
    assert_eq!(e, ClientError::Auth(AuthError::BadSignature));
}

#[tokio::test]
async fn host_down_before_handshake() {
    let (c_tx, _n_rx) = mpsc::channel(4);
    let (n_tx, c_rx) = mpsc::channel(4);
    n_tx.send(RelayEvent::HostDown).await.unwrap();
    let e = handshake(c_tx, c_rx, &node_id(), Auth::Device { id: [0; 16], key: [0; 32] }, Some([1; 32]), ClientConfig::default())
        .await
        .err()
        .unwrap();
    assert_eq!(e.to_string(), "节点 123 456 7890 不在线");
}

#[tokio::test]
async fn host_down_after_handshake_fails_the_link() {
    let node = TestNode::new(7);
    let (c_tx, n_rx) = mpsc::channel(64);
    let (n_tx, c_rx) = mpsc::channel(64);
    let relay = n_tx.clone();
    tokio::spawn(node.serve(n_rx, n_tx));
    let c = handshake(c_tx, c_rx, &node_id(), Auth::Password(PASSWORD.into()), None, ClientConfig::default()).await.unwrap();
    relay.send(RelayEvent::HostDown).await.unwrap();
    let why = c.mux.closed().await;
    assert!(why.starts_with("节点 123 456 7890 连接中断") && why.contains("不在线"), "{why}");
}

#[tokio::test]
async fn handshake_times_out() {
    let (c_tx, _n_rx) = mpsc::channel(4);
    let (_n_tx, c_rx) = mpsc::channel(4);
    let cfg = ClientConfig { handshake_timeout: Duration::from_millis(100), ..Default::default() };
    let e = handshake(c_tx, c_rx, &node_id(), Auth::Device { id: [0; 16], key: [0; 32] }, Some([1; 32]), cfg)
        .await
        .err()
        .unwrap();
    assert_eq!(e, ClientError::Timeout);
}

#[test]
fn relay_messages() {
    assert_eq!(http_error_message(404), "节点 ID 不存在");
    assert_eq!(http_error_message(429), "连接过于频繁，请稍后再试");
    assert_eq!(http_error_message(500), "中继返回 HTTP 500");
    assert_eq!(parse_relay_text(r#"{"t":"host-up"}"#), Some(RelayEvent::HostUp));
    assert_eq!(parse_relay_text(r#"{"t":"host-down"}"#), Some(RelayEvent::HostDown));
    assert_eq!(parse_relay_text(r#"{"t":"other"}"#), None);
    assert_eq!(parse_relay_text("nope"), None);
    assert_eq!(
        client_url("https://relay.example.com/", &node_id()).unwrap(),
        "wss://relay.example.com/ws?role=client&node=1234567890"
    );
    assert!(client_url("relay", &node_id()).is_err());
    assert_eq!(lost_message(&node_id()), "节点 123 456 7890 连接中断");
    let e = AuthError::Rejected { reason: RejectReason::KindDisabled, retry_after_secs: 0 };
    assert_eq!(auth_message(&e), "节点未启用这种密码");
    let e = AuthError::Rejected { reason: RejectReason::Other, retry_after_secs: 5 };
    assert_eq!(auth_message(&e), "节点拒绝了连接，请 5 秒后再试");
}

#[test]
fn trust_reply() {
    let ok = json!({"deviceId": URL_SAFE_NO_PAD.encode([3u8; 16]), "deviceKey": URL_SAFE_NO_PAD.encode([4u8; 32])});
    assert_eq!(parse_trust(&ok).unwrap(), ([3; 16], [4; 32]));
    assert!(parse_trust(&json!({"deviceId": "AA"})).is_err());
}
