//! Where a connection's output goes, and how its owner drives it (write, resize, close).
//! The app's `TerminalSink` (manager.rs) adds host key prompts and UI events on top.

use std::sync::mpsc as std_mpsc;

use serde::Serialize;
use tokio::sync::{mpsc, oneshot};

use crate::models::TunnelConfig;

/// Receives a connection's output and state changes ("connected", "disconnected", ...).
pub trait OutputSink: Send + Sync {
    fn emit_output(&self, instance_id: &str, data: &[u8]);
    fn emit_state(&self, instance_id: &str, status: &str, message: Option<String>);
}

pub enum ControlMsg {
    Write(Vec<u8>),
    Resize(u16, u16),
    Close,
}

/// A command to run on the SSH connection's own exec channel.
pub struct ExecRequest {
    pub command: String,
    pub reply: oneshot::Sender<Result<String, String>>,
}

/// A port forward running on an SSH connection, as shown in the forwarding panel.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatus {
    pub id: String,
    pub config: TunnelConfig,
    /// Port actually bound (differs from the config when it asked for port 0).
    pub bound_port: u16,
    /// Connections open right now / since the forward started.
    pub active: usize,
    pub total: usize,
}

pub enum TunnelRequest {
    List(oneshot::Sender<Vec<TunnelStatus>>),
    Start(TunnelConfig, oneshot::Sender<Result<Vec<TunnelStatus>, String>>),
    Stop(String, oneshot::Sender<Vec<TunnelStatus>>),
}

#[derive(Clone)]
pub struct AsyncChannels {
    pub write_tx: mpsc::UnboundedSender<Vec<u8>>,
    pub resize_tx: mpsc::UnboundedSender<(u16, u16)>,
    pub close_tx: mpsc::UnboundedSender<()>,
    /// Only SSH connections can run side commands (tmux integration).
    pub exec_tx: Option<mpsc::UnboundedSender<ExecRequest>>,
    /// Only SSH connections can forward ports.
    pub tunnel_tx: Option<mpsc::UnboundedSender<TunnelRequest>>,
}

#[derive(Clone)]
pub enum RuntimeControl {
    Sync(std_mpsc::Sender<ControlMsg>),
    Async(AsyncChannels),
}

impl RuntimeControl {
    pub fn send_write(&self, data: &[u8]) {
        match self {
            Self::Sync(tx) => {
                let _ = tx.send(ControlMsg::Write(data.to_vec()));
            }
            Self::Async(ch) => {
                let _ = ch.write_tx.send(data.to_vec());
            }
        }
    }

    pub fn send_resize(&self, cols: u16, rows: u16) {
        match self {
            Self::Sync(tx) => {
                let _ = tx.send(ControlMsg::Resize(cols, rows));
            }
            Self::Async(ch) => {
                let _ = ch.resize_tx.send((cols, rows));
            }
        }
    }

    pub fn send_close(&self) {
        match self {
            Self::Sync(tx) => {
                let _ = tx.send(ControlMsg::Close);
            }
            Self::Async(ch) => {
                let _ = ch.close_tx.send(());
            }
        }
    }
}
