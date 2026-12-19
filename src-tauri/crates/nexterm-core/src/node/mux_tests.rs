use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use super::*;
use crate::node::proto::{self, Ctrl, Kind, OpenErr, OpenRequest};

const T: Duration = Duration::from_secs(10);

fn tcp(host: &str) -> OpenRequest {
    OpenRequest::Tcp { host: host.into(), port: 1, proxy: None, timeout_ms: None }
}

/// Test node: "echo" echoes, "err" fails, "slow" never answers, "sink" never reads,
/// "flood" writes forever, "half" writes "hi", closes its write side and reports what
/// it reads; "pty" answers resizes and exits with code 7.
struct TestNode {
    report: mpsc::UnboundedSender<Vec<u8>>,
}

impl OpenHandler for TestNode {
    fn open(&self, req: OpenRequest, mut ctx: OpenContext) -> BoxFuture<'static, Result<Opened, OpenErr>> {
        let report = self.report.clone();
        async move {
            let host = match &req {
                OpenRequest::Tcp { host, .. } => host.clone(),
                OpenRequest::Pty { .. } => "pty".into(),
                OpenRequest::Desktop { .. } => "flood".into(),
                _ => return Err(OpenErr::new(OpenErr::UNSUPPORTED, "不支持")),
            };
            let (local, mut remote) = tokio::io::duplex(64 * 1024);
            let mut exit = None;
            match host.as_str() {
                "err" => return Err(OpenErr::new(OpenErr::CONNECT_FAILED, "无法连接到 err:1")),
                "slow" => {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                "echo" => {
                    tokio::spawn(async move {
                        let (mut r, mut w) = tokio::io::split(remote);
                        let _ = tokio::io::copy(&mut r, &mut w).await;
                        let _ = w.shutdown().await;
                    });
                }
                "sink" => {
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(3600)).await;
                        drop(remote);
                    });
                }
                "flood" => {
                    tokio::spawn(async move {
                        let buf = vec![7u8; 32 * 1024];
                        while remote.write_all(&buf).await.is_ok() {}
                    });
                }
                "half" => {
                    tokio::spawn(async move {
                        let (mut r, mut w) = tokio::io::split(remote);
                        w.write_all(b"hi").await.unwrap();
                        w.shutdown().await.unwrap();
                        let mut got = Vec::new();
                        r.read_to_end(&mut got).await.unwrap();
                        let _ = report.send(got);
                    });
                }
                "pty" => {
                    let (code_tx, code_rx) = tokio::sync::oneshot::channel();
                    tokio::spawn(async move {
                        if let Some(Ctrl::Resize { cols, rows }) = ctx.ctrl_rx.recv().await {
                            let _ = remote.write_all(format!("{}x{}", cols, rows).as_bytes()).await;
                        }
                        drop(remote);
                        let _ = code_tx.send(7);
                    });
                    exit = Some(async move { code_rx.await.ok() }.boxed());
                }
                _ => return Err(OpenErr::new(OpenErr::BAD_REQUEST, host)),
            }
            Ok(Opened { stream: Box::new(local), info: json!({ "host": host }), exit })
        }
        .boxed()
    }
}

struct TestRpc;

impl RpcHandler for TestRpc {
    fn call(&self, op: String, args: Value) -> BoxFuture<'static, Result<Value, String>> {
        async move {
            match op.as_str() {
                "echo" => Ok(args),
                "slow" => {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Ok(Value::Null)
                }
                _ => Err(format!("未知操作 {}", op)),
            }
        }
        .boxed()
    }
}

fn cfg() -> MuxConfig {
    MuxConfig { keepalive: None, lost_message: "节点 123 456 7890 连接中断".into(), ..Default::default() }
}

struct Pair {
    ctl: Mux,
    node: Mux,
    reports: mpsc::UnboundedReceiver<Vec<u8>>,
}

fn pair_with(c: MuxConfig) -> Pair {
    let ((a_tx, a_rx), (b_tx, b_rx)) = memory_link(64);
    let (report, reports) = mpsc::unbounded_channel();
    let (ctl, _) = Mux::controller(a_tx, a_rx, c.clone());
    let (node, _) = Mux::node(b_tx, b_rx, c, Arc::new(TestNode { report }), Some(Arc::new(TestRpc)));
    Pair { ctl, node, reports }
}

fn pair() -> Pair {
    pair_with(cfg())
}

#[tokio::test]
async fn desktop_budget_preserves_interactive_traffic_and_credit() {
    use crate::node::desktop::{Access, DesktopRequest, Stats};
    let p = pair();
    let req = OpenRequest::Desktop {
        request: DesktopRequest {
            initial_monitor: None,
            local_priority: true,
            access: Access { view_only: true, clipboard: false, clipboard_files: false, audio: false },
            tuning: Default::default(),
            hardware_encoding: true,
        },
    };
    let (mut video, _) = p.ctl.open(req).await.unwrap();
    let id = video.id();
    eventually(|| p.node.stats().link_inflight == 16 * 1024).await;
    let ctrl = CtrlSender::new(p.node.shared.clone(), id);
    ctrl.send(&Ctrl::DesktopStats {
        stats: Stats { target_kbps: 1450, rtt_ms: 0, ..Default::default() },
    }).unwrap();
    assert_eq!(p.node.shared.lock().streams[&id].desktop_budget, 16 * 1024);
    ctrl.send(&Ctrl::DesktopStats {
        stats: Stats { target_kbps: 256, rtt_ms: 80, ..Default::default() },
    }).unwrap();
    let mut buffer = vec![0; 16 * 1024];
    video.read_exact(&mut buffer).await.unwrap();
    assert!(buffer.iter().all(|b| *b == 7));
    eventually(|| p.node.stats().link_inflight == 8 * 1024).await;
    ctrl.send(&Ctrl::DesktopStats {
        stats: Stats { target_kbps: 5000, rtt_ms: 100, ..Default::default() },
    }).unwrap();
    eventually(|| p.node.stats().link_inflight == 100_000).await;
    let (mut echo, _) = p.ctl.open(tcp("echo")).await.unwrap();
    echo.write_all(b"input").await.unwrap();
    tokio::time::timeout(T, echo.read_exact(&mut buffer[..5])).await.unwrap().unwrap();
    assert_eq!(&buffer[..5], b"input");
    drop(video);
    eventually(|| p.node.stats().link_inflight == 0).await;
    assert_eq!(p.node.shared.lock().desktop_id, None);
    drop(echo);
    p.ctl.close("done");
}

async fn eventually(mut f: impl FnMut() -> bool) {
    tokio::time::timeout(T, async {
        while !f() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition not reached");
}

#[tokio::test]
async fn many_concurrent_streams_echo() {
    let p = pair();
    let mut tasks = Vec::new();
    for i in 0..40u32 {
        let ctl = p.ctl.clone();
        tasks.push(tokio::spawn(async move {
            let (s, info) = ctl.open(tcp("echo")).await.unwrap();
            assert_eq!(info.info["host"], "echo");
            assert_eq!(s.id() % 2, 1);
            let data: Vec<u8> = (0..(300 * 1024 + i as usize * 997)).map(|k| (k as u32 * 31 + i) as u8).collect();
            let (mut r, mut w) = tokio::io::split(s);
            let expect = data.clone();
            let writer = tokio::spawn(async move {
                w.write_all(&data).await.unwrap();
                w.shutdown().await.unwrap();
                w
            });
            let mut got = Vec::new();
            r.read_to_end(&mut got).await.unwrap();
            assert_eq!(got.len(), expect.len());
            assert!(got == expect, "stream {} corrupted", i);
            drop(writer.await.unwrap());
        }));
    }
    for t in tasks {
        tokio::time::timeout(T, t).await.unwrap().unwrap();
    }
    let (ctl, node) = (p.ctl.clone(), p.node.clone());
    eventually(|| ctl.stats().streams == 0 && node.stats().streams == 0).await;
    assert_eq!(p.ctl.stats().link_inflight, 0);
    assert!(p.ctl.stats().peak_stream_inflight <= 256 * 1024);
}

#[tokio::test]
async fn stream_ids_are_odd_and_increasing() {
    let p = pair();
    let mut last = 0;
    for _ in 0..5 {
        let (s, _) = p.ctl.open(tcp("echo")).await.unwrap();
        assert!(s.id() > last && s.id() % 2 == 1);
        last = s.id();
    }
    assert_eq!(last, 9);
}

#[tokio::test]
async fn backpressure_limits_per_stream_and_link() {
    let p = pair();
    // 20 streams whose node side never reads: 20 × 256 KB would exceed the 4 MB cap.
    let mut streams = Vec::new();
    for _ in 0..20 {
        streams.push(p.ctl.open(tcp("sink")).await.unwrap().0);
    }
    let chunk = vec![1u8; 100 * 1024];
    let mut written = 0usize;
    for s in streams.iter_mut() {
        // Each stream can take at most its window plus what the node bridge buffered
        // locally; after that writes must pend.
        loop {
            match tokio::time::timeout(Duration::from_millis(100), s.write(&chunk)).await {
                Ok(Ok(n)) => written += n,
                Ok(Err(e)) => panic!("{e}"),
                Err(_) => break,
            }
        }
    }
    let st = p.ctl.stats();
    assert!(st.peak_stream_inflight <= 256 * 1024, "{st:?}");
    assert!(st.peak_link_inflight <= 4 * 1024 * 1024, "{st:?}");
    assert!(st.link_inflight >= 4 * 1024 * 1024 - 64 * 1024, "link cap should be reached: {st:?}");
    // The node's bridges absorb at most a local duplex buffer + a read buffer per stream.
    assert!(written <= 4 * 1024 * 1024 + 20 * 192 * 1024, "{written}");
}

#[tokio::test]
async fn backpressure_from_node_to_unread_controller_stream() {
    let p = pair();
    let (s, _) = p.ctl.open(tcp("flood")).await.unwrap();
    let node = p.node.clone();
    eventually(|| node.stats().link_inflight == 256 * 1024).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let st = p.node.stats();
    assert_eq!(st.link_inflight, 256 * 1024, "{st:?}");
    assert!(st.peak_stream_inflight <= 256 * 1024);
    // Reading releases credit and the flood continues.
    let mut s = s;
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0;
    while total < 2 * 1024 * 1024 {
        total += s.read(&mut buf).await.unwrap();
    }
    assert!(p.node.stats().peak_stream_inflight <= 256 * 1024);
}

#[tokio::test]
async fn stalled_stream_does_not_block_others() {
    let p = pair();
    let mut stalled = Vec::new();
    for _ in 0..3 {
        let (mut s, _) = p.ctl.open(tcp("sink")).await.unwrap();
        let chunk = vec![0u8; 64 * 1024];
        // Fill the window.
        while tokio::time::timeout(Duration::from_millis(100), s.write(&chunk)).await.is_ok() {}
        stalled.push(s);
    }
    let (mut s, _) = p.ctl.open(tcp("echo")).await.unwrap();
    for i in 0..50u8 {
        let msg = vec![i; 1000];
        s.write_all(&msg).await.unwrap();
        let mut got = vec![0; 1000];
        tokio::time::timeout(T, s.read_exact(&mut got)).await.unwrap().unwrap();
        assert_eq!(got, msg);
    }
}

#[tokio::test]
async fn eof_half_close_both_ways() {
    let mut p = pair();
    let (mut s, _) = p.ctl.open(tcp("half")).await.unwrap();
    // Node → controller EOF: we read "hi" then end of stream, and can still write.
    let mut got = Vec::new();
    s.read_to_end(&mut got).await.unwrap();
    assert_eq!(got, b"hi");
    s.write_all(b"after eof").await.unwrap();
    // Controller → node EOF.
    s.shutdown().await.unwrap();
    assert!(s.write(b"x").await.is_err());
    let reported = tokio::time::timeout(T, p.reports.recv()).await.unwrap().unwrap();
    assert_eq!(reported, b"after eof");
}

#[tokio::test]
async fn drop_sends_close_and_cleans_up() {
    let p = pair();
    let (mut s, _) = p.ctl.open(tcp("sink")).await.unwrap();
    s.write_all(&[1; 1000]).await.unwrap();
    let node = p.node.clone();
    eventually(|| node.stats().streams == 1).await;
    drop(s);
    let (ctl, node) = (p.ctl.clone(), p.node.clone());
    eventually(|| ctl.stats().streams == 0 && node.stats().streams == 0).await;
    assert_eq!(p.ctl.stats().link_inflight, 0);
    assert_eq!(p.node.stats().link_inflight, 0);
}

#[tokio::test]
async fn abort_reaches_the_peer_as_an_error() {
    let p = pair();
    let (mut s, _) = p.ctl.open(tcp("sink")).await.unwrap();
    let ctrl = s.ctrl();
    // Abort from the controller side: our own handle reports the stream as gone.
    ctrl.abort("用户取消");
    assert!(s.write(b"x").await.is_err());
    let node = p.node.clone();
    eventually(|| node.stats().streams == 0).await;

    // Close with a message from the peer: reads fail with that message.
    let (mut s, _) = p.ctl.open(tcp("echo")).await.unwrap();
    let id = s.id();
    // Inject a CLOSE as the node would send it.
    p.node.shared.abort(id, "节点关闭了这个流");
    let e = tokio::time::timeout(T, s.read(&mut [0u8; 10])).await.unwrap().unwrap_err();
    assert!(e.to_string().contains("节点关闭了这个流"), "{e}");
    assert!(s.write(b"x").await.is_err());
}

#[tokio::test]
async fn open_err_propagates() {
    let p = pair();
    match p.ctl.open(tcp("err")).await {
        Err(MuxError::Open(e)) => {
            assert_eq!(e.code, OpenErr::CONNECT_FAILED);
            assert_eq!(e.message, "无法连接到 err:1");
        }
        other => panic!("{:?}", other.map(|_| ())),
    }
    match p.ctl.open(OpenRequest::Adb).await {
        Err(MuxError::Open(e)) => assert_eq!(e.code, OpenErr::UNSUPPORTED),
        other => panic!("{:?}", other.map(|_| ())),
    }
    // Rejected locally before sending.
    let bad = OpenRequest::Tcp {
        host: "h".into(),
        port: 22,
        proxy: Some(crate::models::ProxyConfig { kind: "command".into(), ..Default::default() }),
        timeout_ms: None,
    };
    assert!(matches!(p.ctl.open(bad).await, Err(MuxError::Open(e)) if e.code == OpenErr::BAD_REQUEST));
    assert_eq!(p.ctl.stats().streams, 0);
    // The link still works.
    assert!(p.ctl.open(tcp("echo")).await.is_ok());
}

#[tokio::test]
async fn open_timeout_cancels_on_the_node() {
    let p = pair_with(MuxConfig { open_timeout: Duration::from_millis(50), ..cfg() });
    assert_eq!(p.ctl.open(tcp("slow")).await.unwrap_err(), MuxError::Timeout("打开流"));
    assert_eq!(p.ctl.stats().streams, 0);
    let node = p.node.clone();
    eventually(|| node.stats().streams == 0).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(p.node.stats().streams, 0);
    assert_eq!(p.ctl.stats().streams, 0);
}

#[tokio::test]
async fn link_drop_fails_every_stream() {
    let p = pair();
    let (mut a, _) = p.ctl.open(tcp("echo")).await.unwrap();
    let (mut b, _) = p.ctl.open(tcp("sink")).await.unwrap();
    let ctl = p.ctl.clone();
    let pending_open = tokio::spawn(async move { ctl.open(tcp("slow")).await.map(|_| ()) });
    let ctl = p.ctl.clone();
    let pending_rpc = tokio::spawn(async move { ctl.rpc("slow", Value::Null).await });
    let ctl = p.ctl.clone();
    let reader = tokio::spawn(async move {
        let mut buf = [0u8; 10];
        b.read(&mut buf).await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    p.node.close("测试");
    let msg = tokio::time::timeout(T, ctl.closed()).await.unwrap();
    assert!(msg.starts_with("节点 123 456 7890 连接中断"), "{msg}");

    let e = reader.await.unwrap().unwrap_err();
    assert!(e.to_string().contains("连接中断"), "{e}");
    assert_eq!(e.kind(), std::io::ErrorKind::ConnectionAborted);
    assert!(a.write(b"x").await.unwrap_err().to_string().contains("连接中断"));
    assert!(a.read(&mut [0u8; 4]).await.is_err());
    assert!(matches!(pending_open.await.unwrap(), Err(MuxError::LinkLost(_))));
    assert!(matches!(pending_rpc.await.unwrap(), Err(MuxError::LinkLost(_))));
    assert!(matches!(p.ctl.open(tcp("echo")).await, Err(MuxError::LinkLost(m)) if m.contains("连接中断")));
    assert!(p.ctl.is_closed() && p.node.is_closed());
}

#[tokio::test]
async fn transport_closing_fails_the_link() {
    let ((a_tx, a_rx), (b_tx, b_rx)) = memory_link(8);
    let (ctl, _) = Mux::controller(a_tx, a_rx, cfg());
    drop((b_tx, b_rx));
    let msg = tokio::time::timeout(T, ctl.closed()).await.unwrap();
    assert!(msg.contains("连接中断"));
}

#[tokio::test]
async fn protocol_errors_fail_the_link() {
    let ((a_tx, a_rx), (b_tx, _b_rx)) = memory_link(8);
    let (report, _r) = mpsc::unbounded_channel();
    let (node, _) = Mux::node(a_tx, a_rx, cfg(), Arc::new(TestNode { report }), None);
    b_tx.send(vec![0x7f, 0, 0, 0, 0]).await.unwrap();
    let msg = tokio::time::timeout(T, node.closed()).await.unwrap();
    assert!(msg.contains("协议错误"), "{msg}");

    // DATA beyond the window is a protocol error too.
    let ((a_tx, a_rx), (b_tx, mut b_rx)) = memory_link(8);
    let (report, _r) = mpsc::unbounded_channel();
    let (node, _) = Mux::node(a_tx, a_rx, cfg(), Arc::new(TestNode { report }), None);
    b_tx.send(proto::encode_json(Kind::Open, 1, &tcp("sink"))).await.unwrap();
    let ok = proto::decode(b_rx.recv().await.unwrap()).unwrap();
    assert_eq!(ok.kind, Kind::OpenOk);
    for _ in 0..5 {
        b_tx.send(proto::encode(Kind::Data, 1, &vec![0u8; 64 * 1024])).await.unwrap();
    }
    let msg = tokio::time::timeout(T, node.closed()).await.unwrap();
    assert!(msg.contains("流控窗口"), "{msg}");
}

#[tokio::test]
async fn node_rejects_bad_open_frames() {
    let ((a_tx, a_rx), (b_tx, mut b_rx)) = memory_link(8);
    let (report, _r) = mpsc::unbounded_channel();
    let (_node, _) = Mux::node(a_tx, a_rx, cfg(), Arc::new(TestNode { report }), None);
    let cases: Vec<(u32, Vec<u8>, &str)> = vec![
        (1, br#"{"type":"tcp","host":"h","port":1,"proxy":{"kind":"command"}}"#.to_vec(), OpenErr::BAD_REQUEST),
        (2, serde_json::to_vec(&tcp("echo")).unwrap(), OpenErr::PROTOCOL),
        (3, b"garbage".to_vec(), OpenErr::BAD_REQUEST),
    ];
    for (id, body, code) in cases {
        b_tx.send(proto::encode(Kind::Open, id, &body)).await.unwrap();
        let f = proto::decode(b_rx.recv().await.unwrap()).unwrap();
        assert_eq!((f.kind, f.stream), (Kind::OpenErr, id));
        let e: OpenErr = proto::parse_json(Kind::OpenErr, &f.payload).unwrap();
        assert_eq!(e.code, code);
        if id == 1 {
            assert!(e.message.contains("ProxyCommand"));
        }
    }
}

#[tokio::test]
async fn rpc_round_trip_errors_and_timeout() {
    let p = pair();
    assert_eq!(p.ctl.rpc("echo", json!({"a": [1, 2]})).await.unwrap(), json!({"a": [1, 2]}));
    assert_eq!(p.ctl.rpc("nope", Value::Null).await.unwrap_err(), MuxError::Rpc("未知操作 nope".into()));
    assert_eq!(
        p.ctl.rpc_with_timeout("slow", Value::Null, Duration::from_millis(50)).await.unwrap_err(),
        MuxError::Timeout("RPC")
    );
    // Concurrent calls are matched by request id.
    let calls = (0..20).map(|i| {
        let ctl = p.ctl.clone();
        async move { ctl.rpc("echo", json!(i)).await.unwrap() }
    });
    let results = futures_util::future::join_all(calls).await;
    for (i, r) in results.into_iter().enumerate() {
        assert_eq!(r, json!(i));
    }
    // The node can call the controller too; without a handler it gets an error.
    assert!(matches!(p.node.rpc("echo", Value::Null).await, Err(MuxError::Rpc(e)) if e.contains("echo")));
}

#[tokio::test]
async fn ping_measures_rtt() {
    // A link that delays every frame from the node by 40 ms.
    let ((a_tx, a_rx), (b_tx, b_rx_from_ctl)) = memory_link(64);
    let (delayed_tx, mut delayed_rx) = mpsc::channel::<Vec<u8>>(64);
    tokio::spawn(async move {
        while let Some(f) = delayed_rx.recv().await {
            tokio::time::sleep(Duration::from_millis(40)).await;
            if b_tx.send(f).await.is_err() {
                break;
            }
        }
    });
    let (report, _r) = mpsc::unbounded_channel();
    let (ctl, _) = Mux::controller(a_tx, a_rx, cfg());
    let (_node, _) = Mux::node(delayed_tx, b_rx_from_ctl, cfg(), Arc::new(TestNode { report }), None);
    assert_eq!(ctl.last_rtt(), None);
    let rtt = ctl.ping(T).await.unwrap();
    assert!(rtt >= Duration::from_millis(40) && rtt < Duration::from_secs(5), "{rtt:?}");
    assert_eq!(ctl.last_rtt(), Some(rtt));
}

#[tokio::test]
async fn ping_timeout_and_keepalive_failure() {
    // The peer never answers.
    let ((a_tx, a_rx), (_b_tx, _b_rx)) = memory_link(1024);
    let c = MuxConfig { keepalive: Some((Duration::from_millis(20), Duration::from_millis(100))), ..cfg() };
    let (ctl, _) = Mux::controller(a_tx, a_rx, c);
    assert_eq!(ctl.ping(Duration::from_millis(30)).await.unwrap_err(), MuxError::Timeout("PING"));
    let msg = tokio::time::timeout(T, ctl.closed()).await.unwrap();
    assert!(msg.contains("心跳超时"), "{msg}");
}

#[tokio::test]
async fn keepalive_keeps_a_live_link_up() {
    let c = MuxConfig { keepalive: Some((Duration::from_millis(20), Duration::from_millis(100))), ..cfg() };
    let p = pair_with(c);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!p.ctl.is_closed() && !p.node.is_closed());
    assert!(p.ctl.last_rtt().is_some());
}

#[tokio::test]
async fn ctrl_resize_and_exit() {
    let p = pair();
    let req = OpenRequest::Pty {
        shell: "bash".into(),
        command: None,
        cwd: None,
        startup_command: None,
        env: vec![],
        cols: 80,
        rows: 24,
        shell_integration: false,
    };
    let (mut s, _) = p.ctl.open(req).await.unwrap();
    let mut ctrl_rx = s.take_ctrl_rx().unwrap();
    assert!(s.take_ctrl_rx().is_none());
    s.ctrl().resize(132, 43).unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(T, s.read_to_end(&mut out)).await.unwrap().unwrap();
    assert_eq!(out, b"132x43");
    // The exit code arrives before EOF, so it is already queued.
    assert_eq!(ctrl_rx.try_recv().unwrap(), Ctrl::Exit { code: 7 });
}

#[tokio::test]
async fn control_events_are_delivered() {
    let ((a_tx, a_rx), (b_tx, b_rx)) = memory_link(8);
    let (report, _r) = mpsc::unbounded_channel();
    let (_ctl, mut ctl_events) = Mux::controller(a_tx, a_rx, cfg());
    let (node, _) = Mux::node(b_tx, b_rx, cfg(), Arc::new(TestNode { report }), None);
    let hello = proto::Hello { proto: 1, hostname: "box".into(), ..Default::default() };
    node.send_event(&ControlEvent::Hello(hello.clone())).unwrap();
    let trust = proto::Trust { device_id: "d".into(), device_key: "k".into() };
    node.send_event(&ControlEvent::Trust(trust.clone())).unwrap();
    assert_eq!(ctl_events.recv().await.unwrap(), ControlEvent::Hello(hello));
    assert_eq!(ctl_events.recv().await.unwrap(), ControlEvent::Trust(trust));
}

#[tokio::test]
async fn node_stream_is_a_boxed_stream() {
    let p = pair();
    let (s, _) = p.ctl.open(tcp("echo")).await.unwrap();
    let mut b: crate::net::BoxedStream = Box::new(s);
    b.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    b.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ping");
}
