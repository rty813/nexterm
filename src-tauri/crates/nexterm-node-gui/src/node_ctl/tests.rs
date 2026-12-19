use super::*;
use nexterm_core::node::policy::TcpMode;

fn temp_dir(tag: &str) -> PathBuf {
    let n: [u8; 8] = nexterm_core::remote_crypto::random();
    let hex: String = n.iter().map(|b| format!("{b:02x}")).collect();
    std::env::temp_dir().join(format!("nexterm-node-gui-{tag}-{hex}"))
}

#[test]
fn config_validation() {
    let mut cfg = NodeConfig { relay: "https://r.example".into(), ..Default::default() };
    assert_eq!(validate_config(&cfg), Ok(vec![]));
    cfg.default_policy.tcp = TcpMode::List;
    cfg.default_policy.tcp_allow = vec!["10.0.0.0/8:22".into(), "not a rule:".into()];
    let mut pw = cfg.default_policy.clone();
    pw.tcp_deny.push("bad:port:x".into());
    cfg.password_policy = Some(pw);
    let bad = validate_config(&cfg).unwrap();
    assert!(bad.contains(&"not a rule:".to_string()) && bad.contains(&"bad:port:x".to_string()), "{bad:?}");
    assert_eq!(bad.iter().filter(|r| *r == "not a rule:").count(), 1, "deduplicated");
    cfg.auth.one_time = "interval".into();
    cfg.auth.one_time_interval = "0".into();
    assert!(validate_config(&cfg).is_err());
    cfg.auth.one_time_interval = "15m".into();
    assert!(validate_config(&cfg).is_ok());
    cfg.relay = "relay.example".into();
    assert!(validate_config(&cfg).is_err());
    // A LAN-only node needs no relay, but its port must be usable.
    cfg.relay = String::new();
    cfg.direct.enabled = true;
    cfg.direct.port = 7590;
    assert!(validate_config(&cfg).is_ok());
    cfg.direct.port = 0;
    assert!(validate_config(&cfg).is_err());
    cfg.direct.port = 7590;
    cfg.direct.bind = "not an address".into();
    assert!(validate_config(&cfg).is_err());
}

#[test]
fn audit_tail_keeps_the_newest_lines() {
    let dir = temp_dir("audit");
    assert!(audit_tail(&dir, 5).is_empty());
    std::fs::create_dir_all(&dir).unwrap();
    let text: String = (1..=10).map(|i| format!("{{\"n\":{i}}}\n")).collect();
    std::fs::write(dir.join(nexterm_core::node::audit::FILE_NAME), text).unwrap();
    assert_eq!(audit_tail(&dir, 3), vec!["{\"n\":8}", "{\"n\":9}", "{\"n\":10}"]);
    assert_eq!(audit_tail(&dir, 50).len(), 10);
    let _ = std::fs::remove_dir_all(&dir);
}

/// No `node.toml`: setup. Lock held by another "process": viewer. Lock released: host, with the
/// control endpoint the CLI uses. Shutdown removes the endpoint and releases the lock.
#[tokio::test]
async fn modes_follow_the_data_directory() {
    let dir = temp_dir("modes");
    let ctl = Controller::new(&dir);
    ctl.start().await.unwrap();
    assert_eq!(ctl.snapshot().await.mode, "setup");
    #[cfg(windows)]
    assert!(!ctl.can_restart().await);
    assert!(ctl.command(Request::new("status")).await.is_err());

    // Like `nexterm-node init` + `run` holding the lock (nothing listening on its endpoint).
    let store = NodeStore::new(&dir);
    // Port 9 (discard) on loopback: the relay stays unreachable, which is fine here.
    store.save_config(&NodeConfig { relay: "http://127.0.0.1:9".into(), ..Default::default() }).unwrap();
    let other = store.lock().unwrap();
    let snap = ctl.snapshot().await;
    assert_eq!(snap.mode, "viewer");
    #[cfg(windows)]
    {
        assert!(!ctl.can_restart().await);
        assert!(!crate::elevation::profile_readable(&dir), "preflight must not create an identity");
    }
    assert!(snap.error.is_some());
    assert_eq!(snap.config.unwrap().relay, "http://127.0.0.1:9");
    // Settings from a viewer go to node.toml for the running node to reload.
    let mut cfg = store.load_config().unwrap();
    cfg.name = "from-gui".into();
    assert_eq!(ctl.save_config(cfg).await, Ok(vec![]));
    assert_eq!(store.load_config().unwrap().name, "from-gui");

    // The other process exits: the next refresh hosts the node.
    drop(other);
    let snap = ctl.snapshot().await;
    assert_eq!(snap.mode, "host");
    #[cfg(windows)]
    {
        assert!(ctl.can_restart().await);
        assert!(crate::elevation::profile_readable(&dir));
    }
    let status = snap.status.unwrap();
    assert_eq!(status.name, "from-gui");
    assert!(snap.code.is_some());
    assert!(store.lock().is_err(), "the GUI holds the lock");
    let v = control::call(&dir, Request::new("code")).await.ok().unwrap();
    assert_eq!(v["code"].as_str(), snap.code.as_deref());
    let new = ctl.command(Request::new("code_new")).await.unwrap();
    assert_ne!(new["code"].as_str(), snap.code.as_deref());
    assert!(ctl.devices().await.unwrap().is_empty());

    ctl.shutdown().await;
    assert!(ctl.snapshot().await.status.is_none(), "late refresh cannot restart a departing GUI");
    assert!(matches!(control::call(&dir, Request::new("status")).await, Err(CallError::NotRunning)));
    assert!(store.lock().is_ok(), "lock released");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn setup_rejects_bad_relay_and_second_setup() {
    let dir = temp_dir("setup");
    let ctl = Controller::new(&dir);
    assert!(ctl.setup("relay.example", "", "", None).await.is_err());
    assert!(!NodeStore::new(&dir).config_exists());
    // Without either a relay or a LAN port there is nothing to serve.
    assert!(ctl.setup("", "", "", None).await.is_err());
    assert!(!NodeStore::new(&dir).config_exists());
    // Unreachable relay: settings are saved and the host keeps trying; the wizard gets the error.
    let e = ctl.setup("http://127.0.0.1:9", "tok", " lab ", None).await.unwrap_err();
    assert!(e.contains("设置已保存"), "{e}");
    let cfg = NodeStore::new(&dir).load_config().unwrap();
    assert_eq!((cfg.token.as_str(), cfg.name.as_str()), ("tok", "lab"));
    assert_eq!(ctl.snapshot().await.mode, "host");
    assert!(ctl.setup("http://127.0.0.1:9", "", "", None).await.is_err());
    ctl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// A node used only on the LAN: no relay, an address-derived ID, and the listener up.
#[tokio::test]
async fn setup_lan_only_without_relay() {
    use nexterm_core::node::host::DirectState;
    let dir = temp_dir("lan");
    let ctl = Controller::new(&dir);
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let id = ctl.setup("", "", "lan", Some(port)).await.unwrap();
    assert_eq!(id.replace(' ', "").len(), 10);
    let snap = ctl.snapshot().await;
    assert_eq!(snap.mode, "host");
    assert!(matches!(snap.status.unwrap().direct, DirectState::Listening { .. }));
    ctl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Live check against a real relay, through the same code path as the window:
/// `NEXTERM_NODE_RELAY=http://127.0.0.1:8080 [NEXTERM_NODE_DIR=<data dir>] [NEXTERM_NODE_HOLD=<secs>]
///  cargo test -p nexterm-node-gui --lib live_gui_host -- --ignored --nocapture`
/// Sets the node up, logs in with the one-time password, echoes over TCP, trusts the device,
/// revokes it from the host API, then (with HOLD) keeps hosting so `nexterm-node --data-dir <dir>
/// status | code` can be run against it.
#[tokio::test]
#[ignore]
async fn live_gui_host() {
    use nexterm_core::node::client::{self, Auth, ClientConfig, NodeClient};
    use nexterm_core::node::proto::OpenRequest;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let relay = std::env::var("NEXTERM_NODE_RELAY").expect("set NEXTERM_NODE_RELAY");
    let dir = std::env::var("NEXTERM_NODE_DIR").map(PathBuf::from).unwrap_or_else(|_| temp_dir("live"));
    let ctl = Controller::new(&dir);
    ctl.start().await.unwrap();
    let id = match ctl.snapshot().await.mode {
        "setup" => ctl.setup(&relay, "", "live-gui", None).await.unwrap(),
        _ => loop {
            if let Some(id) = ctl.snapshot().await.status.and_then(|s| s.node_id) {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        },
    };
    eprintln!("data dir {}; node ID {id}", dir.display());
    loop {
        let s = ctl.snapshot().await;
        if s.status.as_ref().map(|st| st.relay_state == nexterm_core::node::host::RelayState::Online).unwrap_or(false) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let node_id = nexterm_core::node::id::NodeId::parse(&id.replace(' ', "")).unwrap();
    let code = ctl.snapshot().await.code.expect("one-time password");
    eprintln!("one-time password {code}");

    let echo = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = echo.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = echo.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });

    let c = NodeClient::connect(&relay, "", &node_id, Auth::Password(code.clone()), None, ClientConfig::default()).await.unwrap();
    eprintln!("one-time login ok; HELLO hostname={} caps={:?}", c.hello.hostname, c.hello.caps);
    let (mut s, _) = c.mux.open(OpenRequest::Tcp { host: "127.0.0.1".into(), port, proxy: None, timeout_ms: None }).await.unwrap();
    s.write_all(b"echo through the GUI-hosted node").await.unwrap();
    let mut buf = vec![0u8; 32];
    s.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"echo through the GUI-hosted node");
    eprintln!("tcp echo ok");
    drop(s);
    let after = ctl.snapshot().await.code;
    eprintln!("one-time password rotated after use: {}", after.as_deref() != Some(code.as_str()));
    let (dev_id, _key) = client::request_trust(&c.mux, "live-controller", client::os_name()).await.unwrap();
    let devices = ctl.devices().await.unwrap();
    eprintln!("trusted devices: {:?}", devices.iter().map(|d| (&d.id, &d.name)).collect::<Vec<_>>());
    let hex: String = dev_id.iter().map(|b| format!("{b:02x}")).collect();
    let status = ctl.snapshot().await.status.unwrap();
    eprintln!("sessions: {:?}", status.sessions.iter().map(|s| (s.id, s.auth, &s.device_name)).collect::<Vec<_>>());
    ctl.command(Request { arg: Some(hex.clone()), ..Request::new("revoke") }).await.unwrap();
    let why = tokio::time::timeout(Duration::from_secs(10), c.mux.closed()).await.unwrap();
    eprintln!("revoked {hex}; controller link ended: {why}");
    assert!(ctl.devices().await.unwrap().is_empty());

    if let Ok(secs) = std::env::var("NEXTERM_NODE_HOLD") {
        eprintln!("hosting for {secs} s; try `nexterm-node --data-dir \"{}\" status`", dir.display());
        tokio::time::sleep(Duration::from_secs(secs.parse().unwrap())).await;
    }
    ctl.shutdown().await;
}
