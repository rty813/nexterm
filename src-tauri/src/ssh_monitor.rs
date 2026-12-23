//! Bounded read-only monitor commands. Each SSH transport owns one demand-driven
//! overview channel and one shared refreshable-detail channel, even across split panes.
use crate::ssh_conn::SshLink;
use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use russh::{client, Channel, ChannelMsg, Sig};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::{timeout, Instant};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod tests;

type Exec = Channel<client::Msg>;
#[derive(Clone, Copy)]
struct Limits {
    remote_secs: u64,
    execution: Duration,
    queue: Duration,
    output_limit: usize,
}

const OVERVIEW: Limits = Limits {
    remote_secs: 12,
    execution: Duration::from_secs(15),
    queue: Duration::from_secs(17),
    output_limit: OVERVIEW_LIMIT,
};
// Docker can run seven separate 6s commands. Leave room for their combined
// runtime, plus one preceding reader.
const DETAIL: Limits = Limits {
    remote_secs: 45,
    execution: Duration::from_secs(50),
    queue: Duration::from_secs(52),
    output_limit: SNAPSHOT_LIMIT,
};
// Longer than the slowest selectable refresh (30s), including one full request.
const IDLE: Duration = Duration::from_secs(60);
const OVERVIEW_LIMIT: usize = 2 * 1024 * 1024;
const SNAPSHOT_LIMIT: usize = 8 * 1024 * 1024;
const FRAME_TAIL_LIMIT: usize = 64;

#[derive(Default)]
pub(crate) struct Monitor {
    overview: Lane,
    details: Lane,
}

#[derive(Default)]
struct Lane {
    // A new request from the same pane supersedes any that survived a remount.
    readers: Mutex<HashMap<String, Arc<CancellationToken>>>,
    channel: AsyncMutex<Option<Exec>>,
    late_open: AsyncMutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for Lane {
    fn drop(&mut self) {
        if let Some(task) = self.late_open.get_mut().take() {
            task.abort();
        }
    }
}

impl Lane {
    // Dropping russh's channel_open_session future loses the receiver, but the
    // server can still confirm that channel later. Drain one outstanding open
    // before allowing another, without holding a reference to the pane.
    async fn open(
        &self,
        link: &SshLink,
        token: &CancellationToken,
        deadline: Instant,
    ) -> Result<Exec> {
        let mut late_open = self.late_open.lock().await;
        if let Some(task) = late_open.as_mut() {
            if !task.is_finished() {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => bail!("已取消监控"),
                    _ = tokio::time::sleep_until(deadline) => bail!("监控通道打开超时"),
                    _ = &mut *task => {},
                }
            }
            late_open.take();
        }
        drop(late_open);
        let mut open = Box::pin(link.open_command_channel());
        let reason = tokio::select! {
            biased;
            ch = &mut open => return ch,
            _ = token.cancelled() => "已取消监控",
            _ = tokio::time::sleep_until(deadline) => "监控通道打开超时",
        };
        let drain = tokio::spawn(async move {
            if let Ok(ch) = open.await {
                close(&ch, false).await;
            }
        });
        *self.late_open.lock().await = Some(drain);
        bail!("{reason}")
    }

    fn register(&self, pane: &str) -> Arc<CancellationToken> {
        let token = Arc::new(CancellationToken::new());
        let mut readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = readers.insert(pane.to_owned(), token.clone()) {
            old.cancel();
        }
        token
    }

    fn remove(&self, pane: &str, expected: Option<&Arc<CancellationToken>>) -> bool {
        let mut readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(current) = readers.get(pane) {
            if expected.is_none_or(|t| Arc::ptr_eq(current, t)) {
                current.cancel();
                readers.remove(pane);
            }
        }
        readers.is_empty()
    }

    async fn close_if_unused(&self) {
        let mut channel = self.channel.lock().await;
        if self
            .readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            if let Some(ch) = channel.take() {
                close(&ch, false).await;
            }
        }
    }
}

impl Monitor {
    pub(crate) async fn stop(&self, pane: &str, overview: bool) {
        let lane = if overview {
            &self.overview
        } else {
            &self.details
        };
        if lane.remove(pane, None) {
            lane.close_if_unused().await;
        }
    }
}

/// The SSH stdin is the request stream, never the script's stdin. Even the
/// driver must reach the login shell on one line (csh rejects multiline quotes).
/// A separate status line covers early exits (unsupported OS) and prevents a
/// partial sample from being accepted when a child times out.
fn command(limits: Limits) -> String {
    let remote_secs = limits.remote_secs;
    let driver = r#"while IFS=' ' read -r request request_id encoded; do
  [ "$request" = sample ] || exit 0
  script=$(echo "$encoded" | base64 -d) || exit 1
  if collect "$script"; then status=0; else status=$?; fi
  printf '\n@@nexterm-result-%s:%s\n' "$request_id" "$status"
done"#;
    let body = format!(
        r#"if command -v timeout >/dev/null 2>&1 && timeout -k 1 1 true 2>/dev/null; then
  runner="timeout -k 1 {remote_secs}"
elif command -v setsid >/dev/null 2>&1; then
  runner=setsid
else
  runner=
fi
stop() {{
  kill -TERM "$target" 2>/dev/null
  if [ -n "$watch" ]; then kill "$watch" 2>/dev/null; fi
  exit 1
}}
collect() {{
  script=$1
  $runner sh -c "$script" </dev/null &
  child=$!
  target=$child
  watch=
  case "$runner" in
    timeout*) ;;
    *)
      if [ "$runner" = setsid ]; then target=-$child; fi
      (
        timer=
        stopped=
        trap 'stopped=1; if [ -n "$timer" ]; then kill "$timer"; fi' TERM
        sleep {remote_secs} &
        timer=$!
        if [ -n "$stopped" ]; then kill "$timer"; else wait "$timer" && kill -KILL "$target"; fi
      ) </dev/null >/dev/null 2>&1 &
      watch=$!
      ;;
  esac
  trap stop HUP TERM INT
  wait "$child"
  status=$?
  if [ -n "$watch" ]; then kill "$watch" 2>/dev/null; wait "$watch" 2>/dev/null; fi
  trap - HUP TERM INT
  return "$status"
}}
{driver}"#
    );
    // A pipeline into sh would take stdin away from the persistent reader.
    let body = base64::engine::general_purpose::STANDARD.encode(body.replace('\r', ""));
    format!(r#"sh -c 'exec sh -c "$(echo {body} | base64 -d)"'"#)
}

async fn close(ch: &Exec, terminate: bool) {
    let _ = timeout(Duration::from_secs(1), async {
        if terminate {
            let _ = ch.signal(Sig::TERM).await;
        }
        let _ = ch.eof().await;
        let _ = ch.close().await;
    })
    .await;
}

async fn read(ch: &mut Exec, request_id: &str, output_limit: usize) -> Result<String> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut status = None;
    let prefix = format!("\n@@nexterm-result-{request_id}:");
    while let Some(msg) = ch.wait().await {
        match msg {
            ChannelMsg::Data { data } => {
                ensure!(out.len() + data.len() <= output_limit, "监控输出过大");
                out.extend_from_slice(&data);
                if out.ends_with(b"\n") {
                    let tail_start = out.len().saturating_sub(FRAME_TAIL_LIMIT);
                    if let Some(offset) = out[tail_start..]
                        .windows(prefix.len())
                        .rposition(|window| window == prefix.as_bytes())
                    {
                        let at = tail_start + offset;
                        let code = std::str::from_utf8(&out[at + prefix.len()..out.len() - 1])
                            .context("monitor response status malformed")?
                            .to_owned();
                        out.truncate(at);
                        if matches!(code.as_str(), "124" | "137" | "143") {
                            bail!("远程采样超时");
                        }
                        ensure!(code == "0", "监控通道异常退出（退出码 {code}）");
                        return Ok(String::from_utf8_lossy(&out).into_owned());
                    }
                }
            }
            ChannelMsg::ExtendedData { data, .. } => {
                ensure!(err.len() + data.len() <= 64 * 1024, "监控错误输出过大");
                err.extend_from_slice(&data);
            }
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            ChannelMsg::Failure | ChannelMsg::ExitSignal { .. } => bail!("远程采样失败"),
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    if matches!(status, Some(124 | 137 | 143)) {
        bail!("远程采样超时");
    }
    let stderr = String::from_utf8_lossy(&err);
    if !stderr.trim().is_empty() {
        bail!("监控通道异常退出：{}", stderr.trim());
    }
    if let Some(code) = status {
        bail!("监控通道异常退出（退出码 {code}，缺少采样结果帧）");
    }
    bail!("监控通道异常关闭（缺少采样结果帧）")
}

async fn request(
    link: &SshLink,
    lane: &Lane,
    token: &CancellationToken,
    script: &str,
    limits: Limits,
) -> Result<String> {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let request_id = NEXT_ID
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .to_string();
    let payload = format!(
        "sample {request_id} {}\n",
        base64::engine::general_purpose::STANDARD.encode(script)
    );
    // Sharing the connection must not consume the next reader's execution time.
    let mut slot = tokio::select! {
        biased;
        _ = token.cancelled() => bail!("已取消监控"),
        guard = timeout(limits.queue, lane.channel.lock()) => guard.context("监控通道排队超时")?,
    };
    // Opening, sending and reading all messages share one absolute deadline.
    let deadline = Instant::now() + limits.execution;
    let fresh = slot.is_none();
    if fresh {
        *slot = Some(lane.open(link, token, deadline).await?);
    }
    let ch = slot.as_mut().unwrap();
    let result = tokio::select! {
        biased;
        _ = token.cancelled() => Err(anyhow::anyhow!("已取消监控")),
        _ = tokio::time::sleep_until(deadline) => Err(anyhow::anyhow!("远程采样超时")),
        result = async {
            if fresh {
                ch.exec(true, command(limits)).await?;
            }
            ch.data(&payload.as_bytes()[..]).await?;
            read(ch, &request_id, limits.output_limit).await
        } => result,
    };
    if result.is_err() {
        close(ch, result.is_err()).await;
        *slot = None;
    }
    result
}

pub(crate) async fn overview(link: &SshLink, pane: &str, script: &str) -> Result<String> {
    let lane = &link.monitor.overview;
    let token = lane.register(pane);
    let result = request(link, lane, &token, script, OVERVIEW).await;
    if result.is_err() {
        lane.remove(pane, Some(&token));
    } else {
        // A destroyed webview cannot send its last unsubscribe. Neither the
        // idle timer nor the channel owns a strong reference to the SSH login.
        let weak = Arc::downgrade(link);
        let pane = pane.to_owned();
        tokio::spawn(async move {
            tokio::select! {
                _ = token.cancelled() => (),
                _ = tokio::time::sleep(IDLE) => {
                    if let Some(link) = weak.upgrade() {
                        let lane = &link.monitor.overview;
                        if lane.remove(&pane, Some(&token)) {
                            lane.close_if_unused().await;
                        }
                    }
                }
            }
        });
    }
    result
}

pub(crate) async fn snapshot(link: &SshLink, pane: &str, script: &str) -> Result<String> {
    let lane = &link.monitor.details;
    let token = lane.register(pane);
    let result = request(link, lane, &token, script, DETAIL).await;
    if result.is_err() {
        lane.remove(pane, Some(&token));
    } else {
        let weak = Arc::downgrade(link);
        let pane = pane.to_owned();
        tokio::spawn(async move {
            tokio::select! {
                _ = token.cancelled() => (),
                _ = tokio::time::sleep(IDLE) => {
                    if let Some(link) = weak.upgrade() {
                        let lane = &link.monitor.details;
                        if lane.remove(&pane, Some(&token)) {
                            lane.close_if_unused().await;
                        }
                    }
                }
            }
        });
    }
    result
}
