use super::*;
use crate::{manager::TerminalSink, models::SessionConfig, ssh_conn::connect_link};
use russh::{server, ChannelId};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Sink;
impl TerminalSink for Sink {
    fn emit_output(&self, _: &str, _: &[u8]) {}
    fn emit_state(&self, _: &str, _: &str, _: Option<String>) {}
}

#[derive(Default)]
struct Counts {
    launches: AtomicUsize,
    requests: AtomicUsize,
    stops: AtomicUsize,
    delay_open: std::sync::atomic::AtomicBool,
    opening: tokio::sync::Notify,
    confirm: tokio::sync::Notify,
    closed: tokio::sync::Notify,
}

struct Fixture(Arc<Counts>);
impl server::Handler for Fixture {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.0.delay_open.swap(false, Ordering::SeqCst) {
            self.0.opening.notify_one();
            self.0.confirm.notified().await;
        }
        reply.accept().await;
        Ok(())
    }

    async fn channel_close(
        &mut self,
        _: ChannelId,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.0.closed.notify_one();
        Ok(())
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        cmd: &[u8],
        s: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.0.launches.fetch_add(1, Ordering::SeqCst);
        s.channel_success(id)?;
        for code in [0, 124] {
            if cmd == command(&format!("exit {code}"), DETAIL).as_bytes() {
                s.data(id, b"detail".to_vec())?;
                s.exit_status_request(id, code)?;
                s.eof(id)?;
                s.close(id)?;
            }
        }
        Ok(())
    }

    async fn data(
        &mut self,
        id: ChannelId,
        data: &[u8],
        s: &mut server::Session,
    ) -> Result<(), Self::Error> {
        assert_eq!(data, b"sample\n");
        match self.0.requests.fetch_add(1, Ordering::SeqCst) {
            2 => s.data(id, FAILED.to_vec())?,
            3 => (), // Silent command until cancellation.
            n => {
                s.data(id, format!("sample {n}\n@@nexterm-").into_bytes())?;
                s.data(id, b"done\n".to_vec())?;
            }
        }
        Ok(())
    }

    async fn signal(
        &mut self,
        _: ChannelId,
        sig: Sig,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        assert!(matches!(sig, Sig::TERM));
        self.0.stops.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

async fn fixture() -> (SshLink, Arc<Counts>, tokio::task::JoinHandle<()>) {
    use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};
    let key = russh::keys::PrivateKey::new(
        KeypairData::Ed25519(Ed25519Keypair::from_seed(&[7; 32])),
        "monitor fixture",
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let counts = Arc::new(Counts::default());
    let fixture = Fixture(counts.clone());
    let server = tokio::spawn(async move {
        let config = Arc::new(server::Config {
            keys: vec![key],
            ..Default::default()
        });
        let (stream, _) = listener.accept().await.unwrap();
        let _ = server::run_stream(config, stream, fixture)
            .await
            .unwrap()
            .await;
    });
    let session = SessionConfig {
        host: "127.0.0.1".into(),
        port,
        username: "monitor".into(),
        password: Some("fixture".into()),
        skip_host_key_check: true,
        ..Default::default()
    };
    let sink: Arc<dyn TerminalSink> = Arc::new(Sink);
    let link = connect_link("test", &session, &sink).await.unwrap();
    (link, counts, server)
}

#[tokio::test]
async fn shared_channel_recovers_from_failed_frame_and_cancellation() {
    let (link, counts, server) = fixture().await;
    assert_eq!(overview(&link, "a", "true").await.unwrap(), "sample 0");
    assert_eq!(overview(&link, "b", "true").await.unwrap(), "sample 1");
    link.monitor.stop("a", true).await;
    assert!(link.monitor.overview.channel.lock().await.is_some());
    assert!(overview(&link, "b", "true").await.is_err());
    assert_eq!(counts.launches.load(Ordering::SeqCst), 1);
    let pending = tokio::spawn({
        let link = link.clone();
        async move { overview(&link, "b", "true").await }
    });
    timeout(Duration::from_secs(3), async {
        while counts.requests.load(Ordering::SeqCst) < 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        link.monitor.stop("b", true).await;
    })
    .await
    .unwrap();
    assert!(pending.await.unwrap().is_err());
    assert_eq!(overview(&link, "b", "true").await.unwrap(), "sample 4");
    assert_eq!(counts.launches.load(Ordering::SeqCst), 3);
    assert_eq!(counts.stops.load(Ordering::SeqCst), 2);
    link.monitor.stop("b", true).await;
    assert!(link.monitor.overview.channel.lock().await.is_none());
    server.abort();
}

#[test]
fn login_shell_sees_one_line_and_each_driver_uses_its_own_limit() {
    for limits in [OVERVIEW, DETAIL] {
        let secs = limits.remote_secs;
        let cmd = command("echo 'first'\necho second\n", limits);
        assert_eq!(cmd.lines().count(), 1);
        let encoded = cmd
            .split_once("echo ")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap();
        let body = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body.contains("read -r request"), limits.persistent);
        assert!(body.contains(&format!("timeout -k 1 {secs}")));
        assert!(body.contains(&format!("sleep {secs} &")));
        assert!(body.contains(") </dev/null >/dev/null 2>&1 &"));
    }
    assert_eq!(OVERVIEW.remote_secs, 12);
    assert!(DETAIL.remote_secs > 7 * 6);
    assert!(DETAIL.execution.as_secs() > DETAIL.remote_secs);
}

#[tokio::test]
async fn detail_queue_does_not_consume_execution_time_and_124_reports_timeout() {
    let (link, _, server) = fixture().await;
    let lane = &link.monitor.details;
    let token = CancellationToken::new();
    let held = lane.channel.lock().await;
    let limits = Limits {
        execution: Duration::from_millis(500),
        ..DETAIL
    };
    let (result, ()) = tokio::join!(request(&link, lane, &token, "exit 0", limits), async {
        tokio::time::sleep(Duration::from_millis(600)).await;
        drop(held);
    });
    assert_eq!(result.unwrap(), "detail");
    let err = snapshot(&link, "b", "exit 124").await.unwrap_err();
    assert!(err.to_string().contains("超时"), "{err:#}");
    assert!(lane.channel.lock().await.is_none());
    server.abort();
}

#[tokio::test]
async fn cancelled_open_is_drained_without_launching_a_command() {
    let (link, counts, server) = fixture().await;
    counts.delay_open.store(true, Ordering::SeqCst);
    let pending = tokio::spawn({
        let link = link.clone();
        async move { overview(&link, "p", "true").await }
    });
    timeout(Duration::from_secs(3), async {
        counts.opening.notified().await;
        link.monitor.stop("p", true).await;
        assert!(pending.await.unwrap().is_err());
        counts.confirm.notify_one();
        counts.closed.notified().await;
    })
    .await
    .unwrap();
    assert_eq!(counts.launches.load(Ordering::SeqCst), 0);
    server.abort();
}

#[test]
fn old_reader_cannot_unregister_a_reopened_pane() {
    let lane = Lane::default();
    let first = lane.register("p");
    let second = lane.register("p");
    assert!(first.is_cancelled());
    assert!(!lane.remove("p", Some(&first)));
    assert!(!second.is_cancelled());
    assert!(lane.remove("p", Some(&second)));
}

/// Opt-in, isolated Linux sshd on loopback. Same WT_SI_* variables as ssh_conn::ssh_e2e.
#[tokio::test]
#[ignore]
async fn openssh_monitor_lifecycle() {
    use crate::models::AuthType;
    let session = SessionConfig {
        host: "127.0.0.1".into(),
        port: std::env::var("WT_SI_PORT").unwrap().parse().unwrap(),
        username: std::env::var("WT_SI_USER").unwrap(),
        auth_type: AuthType::PrivateKey,
        private_key_path: Some(std::env::var("WT_SI_KEY").unwrap()),
        skip_host_key_check: true,
        ..Default::default()
    };
    let sink: Arc<dyn TerminalSink> = Arc::new(Sink);
    let link = connect_link("local", &session, &sink).await.unwrap();
    let term = link.open_command_channel().await.unwrap();
    term.request_shell(true).await.unwrap();
    let mut first_id = None;
    for _ in 0..100 {
        let text = crate::server_stats::sample(&link, "p").await.unwrap();
        assert!(text.contains("@@cpu") && text.contains("@@mem") && text.ends_with("@@end\n"));
        let id = link
            .monitor
            .overview
            .channel
            .lock()
            .await
            .as_ref()
            .unwrap()
            .id();
        assert_eq!(*first_id.get_or_insert(id), id);
    }
    assert_eq!(
        snapshot(&link, "p", "echo detail").await.unwrap().trim(),
        "detail"
    );
    // Two windows on one transport may each need longer than the old 12s cap.
    let (first, second) = tokio::join!(
        snapshot(&link, "p", "sleep 13; echo slow"),
        snapshot(&link, "other", "sleep 8; echo queued")
    );
    assert_eq!(first.unwrap().trim(), "slow");
    assert_eq!(second.unwrap().trim(), "queued");
    link.monitor.stop("p", true).await;
    let slow = format!("ss() {{ sleep 44; }}\n{}", crate::server_stats::script());
    let started = Instant::now();
    assert!(overview(&link, "p", &slow).await.is_err());
    assert!(started.elapsed() < Duration::from_secs(17));
    let pending = tokio::spawn({
        let link = link.clone();
        async move { overview(&link, "p", &slow).await }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    link.monitor.stop("p", true).await;
    assert!(pending.await.unwrap().is_err());
    let err = overview(&link, "p", "head -c 2200000 /dev/zero")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("输出过大"), "{err:#}");
    assert!(crate::server_stats::sample(&link, "p")
        .await
        .unwrap()
        .contains("@@mem"));
    // Simulate a webview destroyed without a final unsubscribe. The overview
    // must be reaped without taking the terminal or shared transport down.
    tokio::time::sleep(IDLE + Duration::from_secs(1)).await;
    assert!(link.monitor.overview.channel.lock().await.is_none());
    assert!(link.monitor.overview.readers.lock().unwrap().is_empty());
    assert!(!link.is_closed());
    term.close().await.unwrap();
}
