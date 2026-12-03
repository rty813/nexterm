//! Local terminals: builds a `nexterm_core::pty::PtySpec` from the session (shell,
//! $TERM, folder, startup command, agent hook environment) and starts it in the core.

use std::sync::Arc;
use anyhow::Result;
use nexterm_core::pty::{spawn_pty, PtyShell, PtySpec};

use crate::manager::{core_sink, RuntimeControl, TerminalSink};
use crate::models::{ProtocolType, SessionConfig};

pub fn spawn_local_pty(
    instance_id: String,
    session: SessionConfig,
    cols: u16,
    rows: u16,
    sink: Arc<dyn TerminalSink>,
) -> Result<RuntimeControl> {
    let shell = match session.protocol {
        ProtocolType::GitBash => PtyShell::GitBash,
        ProtocolType::Powershell => PtyShell::Powershell,
        ProtocolType::Cmd => PtyShell::Cmd,
        ProtocolType::Wsl => PtyShell::Wsl,
        ProtocolType::Custom => PtyShell::Custom(session.shell_command.clone()),
        _ => PtyShell::Default,
    };
    let spec = PtySpec {
        env: agent_env(&instance_id),
        instance_id,
        shell,
        cols,
        rows,
        term: session.term.clone(),
        working_dir: session.working_dir.clone(),
        startup_command: session.startup_command.clone(),
        session_env: session.env.clone(),
    };
    let tx = spawn_pty(spec, core_sink(sink))?;
    Ok(RuntimeControl::Sync(tx))
}

/// AI agent hooks report their status for this pane (see agent.rs); WSLENV passes
/// the variables on into WSL.
fn agent_env(instance_id: &str) -> Vec<(String, String)> {
    let Some(url) = crate::agent::endpoint() else { return Vec::new() };
    let wslenv = std::env::var("WSLENV").unwrap_or_default();
    let extra = "NEXTERM_AGENT_URL/u:NEXTERM_PANE_ID/u";
    vec![
        ("NEXTERM_AGENT_URL".into(), url.to_string()),
        ("NEXTERM_PANE_ID".into(), instance_id.to_string()),
        ("WSLENV".into(), if wslenv.is_empty() { extra.to_string() } else { format!("{wslenv}:{extra}") }),
    ]
}
