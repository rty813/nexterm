//! The node behind the window, without Tauri (so tests drive the same code path).
//!
//! Three modes, decided from the shared data directory (the one `nexterm-node` uses):
//! - `setup`: no `node.toml` yet; the first-run wizard calls [`Controller::setup`].
//! - `host`: this process holds the instance lock and runs the [`NodeHost`], plus the local
//!   control endpoint so `nexterm-node status | code | ...` keep working.
//! - `viewer`: another process (`nexterm-node run`) holds the lock; every operation goes
//!   through its control endpoint and settings are written to `node.toml`, which the running
//!   node reloads. When that process exits, the next refresh takes over as host.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexterm_core::node::control::{self, CallError, Request};
use nexterm_core::node::host::{ApprovalHook, DeviceSummary, HostStatus, NodeHost};
use nexterm_core::node::host_store::{InstanceLock, NodeConfig, NodeStore};
use serde::Serialize;
use serde_json::Value;
use tokio::task::JoinHandle;

/// What the window shows; also the `node-state` event.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// `setup` | `host` | `viewer`.
    pub mode: &'static str,
    pub data_dir: String,
    pub status: Option<HostStatus>,
    /// The current one-time password (`None`: off, or not available).
    pub code: Option<String>,
    pub config: Option<NodeConfig>,
    /// Why the last refresh could not read the node (viewer whose node stopped answering, ...).
    pub error: Option<String>,
}

struct Hosted {
    host: NodeHost,
    _lock: InstanceLock,
    ctl: JoinHandle<()>,
    runner: JoinHandle<()>,
}

enum Mode {
    Setup,
    Host(Hosted),
    Viewer,
    /// Exit is final. A queued state refresh must not reopen the data directory after
    /// shutdown has released its lock to a replacement GUI.
    Stopped,
}

pub struct Controller {
    store: NodeStore,
    mode: tokio::sync::Mutex<Mode>,
    approval: Mutex<Option<ApprovalHook>>,
}

/// Rejects relay addresses the node could not use (the CLI's `init` check).
pub fn check_relay(relay: &str) -> Result<(), String> {
    if nexterm_core::relay_link::relay_urls(relay).is_none() {
        return Err(format!("中继地址无效：{relay}（应以 https:// 或 http:// 开头）"));
    }
    Ok(())
}

/// Checks settings from the window before they are written; returns the rules that do not
/// parse (they are ignored by the node, shown as warnings). The relay may be empty (a LAN-only
/// node), but the address checks still apply.
pub fn validate_config(cfg: &NodeConfig) -> Result<Vec<String>, String> {
    if !cfg.relay.trim().is_empty() {
        check_relay(&cfg.relay)?;
    }
    if cfg.direct.enabled {
        if cfg.direct.port == 0 {
            return Err("局域网直连端口无效：0".into());
        }
        cfg.direct.listen_addr()?;
    }
    cfg.auth.rotation()?;
    let mut bad = cfg.default_policy.invalid_rules();
    if let Some(p) = &cfg.password_policy {
        for r in p.invalid_rules() {
            if !bad.contains(&r) {
                bad.push(r);
            }
        }
    }
    Ok(bad)
}

/// The last `max` lines of `node_audit.log` (newest last).
pub fn audit_tail(dir: &Path, max: usize) -> Vec<String> {
    let path = dir.join(nexterm_core::node::audit::FILE_NAME);
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(max)..].iter().map(|s| s.to_string()).collect()
}

impl Controller {
    pub fn new(dir: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(Controller { store: NodeStore::new(dir), mode: tokio::sync::Mutex::new(Mode::Setup), approval: Mutex::new(None) })
    }

    pub fn dir(&self) -> &Path {
        self.store.dir()
    }

    /// Only our own host may restart. A viewer must never stop an unrelated process or
    /// assume the GUI's privileges match that host. Idle logins can reconnect after restart.
    #[cfg(windows)]
    pub(crate) async fn can_restart(&self) -> bool {
        let mode = self.mode.lock().await;
        let Mode::Host(h) = &*mode else { return false };
        !h.host.has_active_work()
    }

    /// Sets the hook that confirms new connections (installed on the host now and whenever
    /// this process becomes the host). A node run by `nexterm-node` never asks.
    pub fn set_approval(&self, hook: Option<ApprovalHook>) {
        *self.approval.lock().unwrap_or_else(|e| e.into_inner()) = hook.clone();
        if let Ok(mode) = self.mode.try_lock() {
            if let Mode::Host(h) = &*mode {
                h.host.set_approval(hook);
            }
        }
    }

    /// Hosts the node when possible, else watches the process that does. Idempotent.
    pub async fn start(&self) -> Result<(), String> {
        let mut mode = self.mode.lock().await;
        self.start_locked(&mut mode).await
    }

    async fn start_locked(&self, mode: &mut Mode) -> Result<(), String> {
        if matches!(mode, Mode::Host(_) | Mode::Stopped) {
            return Ok(());
        }
        if !self.store.config_exists() {
            *mode = Mode::Setup;
            return Ok(());
        }
        match self.store.lock() {
            Ok(lock) => {
                *mode = Mode::Host(self.host_with(lock).await?);
                Ok(())
            }
            Err(_) => {
                *mode = Mode::Viewer;
                Ok(())
            }
        }
    }

    async fn host_with(&self, lock: InstanceLock) -> Result<Hosted, String> {
        let host = NodeHost::open(self.store.clone())?;
        #[cfg(windows)]
        host.install_desktop(nexterm_node_desktop::open);
        host.set_approval(self.approval.lock().unwrap_or_else(|e| e.into_inner()).clone());
        let ctl = control::serve(host.clone(), self.store.dir()).await?;
        let runner = {
            let h = host.clone();
            tokio::spawn(async move { h.run().await })
        };
        Ok(Hosted { host, _lock: lock, ctl, runner })
    }

    /// First run: writes `node.toml`, registers at the relay (when given) and starts hosting.
    /// `direct` is the LAN port (`None`: off) for a node used without a relay. The settings stay
    /// saved when the relay cannot be reached; the host keeps trying in the background and the
    /// error is returned for the wizard.
    pub async fn setup(&self, relay: &str, token: &str, name: &str, direct: Option<u16>) -> Result<String, String> {
        if relay.trim().is_empty() && direct.is_none() {
            return Err("请填写中继地址，或开启局域网直连".into());
        }
        if !relay.trim().is_empty() {
            check_relay(relay)?;
        }
        let mut mode = self.mode.lock().await;
        if matches!(*mode, Mode::Stopped) {
            return Err("节点正在退出".into());
        }
        if self.store.config_exists() {
            return Err("节点已经设置过".into());
        }
        let lock = self.store.lock()?;
        let mut cfg = NodeConfig::default();
        cfg.relay = relay.trim().to_string();
        cfg.token = token.trim().to_string();
        cfg.name = name.trim().to_string();
        if let Some(port) = direct {
            cfg.direct.enabled = true;
            cfg.direct.port = port;
        }
        validate_config(&cfg)?;
        self.store.save_config(&cfg)?;
        let hosted = self.host_with(lock).await?;
        let host = hosted.host.clone();
        *mode = Mode::Host(hosted);
        drop(mode);
        // The relay loop registers too; this waits for the ID so the wizard can show it.
        let wait = async {
            loop {
                if let Some(id) = host.node_id() {
                    return Ok(id.display());
                }
                if let nexterm_core::node::host::RelayState::Offline { error } = host.status().relay_state {
                    return Err(format!("向中继登记失败：{error}（设置已保存，会在后台继续重试）"));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), wait)
            .await
            .unwrap_or_else(|_| Err("向中继登记超时（设置已保存，会在后台继续重试）".into()))
    }

    /// Reads the current state; a viewer whose node went away becomes the host.
    pub async fn snapshot(&self) -> Snapshot {
        let mut mode = self.mode.lock().await;
        let data_dir = self.store.dir().display().to_string();
        if let Mode::Viewer = &*mode {
            match self.viewer_state().await {
                Ok((status, code)) => {
                    return Snapshot {
                        mode: "viewer",
                        data_dir,
                        status: Some(status),
                        code,
                        config: self.store.load_config().ok(),
                        error: None,
                    }
                }
                Err(CallError::NotRunning) => {
                    // The other process is gone (or not serving yet): try to take over.
                    let _ = self.start_locked(&mut mode).await;
                }
                Err(CallError::Failed(e)) => {
                    return Snapshot { mode: "viewer", data_dir, status: None, code: None, config: self.store.load_config().ok(), error: Some(e) }
                }
            }
        } else if let Mode::Setup = &*mode {
            if self.store.config_exists() {
                let _ = self.start_locked(&mut mode).await;
            }
        }
        match &*mode {
            Mode::Host(h) => {
                // A hook set while the mode was busy is installed here.
                h.host.set_approval(self.approval.lock().unwrap_or_else(|e| e.into_inner()).clone());
                Snapshot {
                mode: "host",
                data_dir,
                status: Some(h.host.status()),
                code: h.host.one_time_code(),
                config: Some(h.host.config()),
                error: None,
                }
            }
            Mode::Viewer => Snapshot {
                mode: "viewer",
                data_dir,
                status: None,
                code: None,
                config: self.store.load_config().ok(),
                error: Some("另一个节点进程正在使用数据目录，但没有响应".into()),
            },
            Mode::Setup | Mode::Stopped => Snapshot { mode: "setup", data_dir, status: None, code: None, config: None, error: None },
        }
    }

    async fn viewer_state(&self) -> Result<(HostStatus, Option<String>), CallError> {
        let st = control::call(self.store.dir(), Request::new("status")).await?;
        let status: HostStatus = serde_json::from_value(st).map_err(|e| CallError::Failed(format!("状态格式无效：{e}")))?;
        let code = control::call(self.store.dir(), Request::new("code")).await?;
        Ok((status, code.get("code").and_then(Value::as_str).map(str::to_string)))
    }

    /// Runs one control command (`code_new`, `password_set`, `devices`, `revoke`, `revoke_all`,
    /// `kill`, `id_reset`, ...) on the hosted node, or through the running node's endpoint.
    pub async fn command(&self, req: Request) -> Result<Value, String> {
        let mode = self.mode.lock().await;
        match &*mode {
            Mode::Host(h) => control::dispatch(&h.host, &req),
            Mode::Viewer => match control::call(self.store.dir(), req).await {
                Ok(v) => Ok(v),
                Err(CallError::Failed(e)) => Err(e),
                Err(CallError::NotRunning) => Err("节点进程没有响应".into()),
            },
            Mode::Setup => Err("节点还没有设置".into()),
            Mode::Stopped => Err("节点正在退出".into()),
        }
    }

    pub async fn devices(&self) -> Result<Vec<DeviceSummary>, String> {
        let v = self.command(Request::new("devices")).await?;
        serde_json::from_value(v).map_err(|e| format!("设备列表格式无效：{e}"))
    }

    /// Saves settings from the window: applied right away when hosting; a node run by
    /// `nexterm-node` picks up `node.toml` within a few seconds. Returns the ignored rules.
    pub async fn save_config(&self, cfg: NodeConfig) -> Result<Vec<String>, String> {
        let warnings = validate_config(&cfg)?;
        let mode = self.mode.lock().await;
        if matches!(*mode, Mode::Setup | Mode::Stopped) {
            return Err("节点还没有设置".into());
        }
        self.store.save_config(&cfg)?;
        if let Mode::Host(h) = &*mode {
            h.host.apply_config(cfg);
        }
        Ok(warnings)
    }

    /// Stops hosting (app exit): the relay link and the control endpoint end, the lock is released.
    pub async fn shutdown(&self) {
        let mut mode = self.mode.lock().await;
        if let Mode::Host(h) = std::mem::replace(&mut *mode, Mode::Stopped) {
            h.host.shutdown();
            let _ = tokio::time::timeout(Duration::from_secs(3), h.runner).await;
            h.ctl.abort();
            control::remove_endpoint(self.store.dir());
        }
    }
}

#[cfg(test)]
mod tests;
