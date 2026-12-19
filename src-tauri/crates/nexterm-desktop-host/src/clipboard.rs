//! Node desktop clipboard. Only installed for an authenticated, interactive
//! control session with clipboard access. File access is a separate grant.
use std::sync::Arc;

use ironrdp_cliprdr::backend::{CliprdrBackend, CliprdrBackendFactory};
use ironrdp_server::{CliprdrServerFactory, ServerEvent, ServerEventSender};
use tokio::sync::mpsc::UnboundedSender;

use crate::Gate;

pub(crate) fn factory(gate: Arc<Gate>, files: bool) -> Box<dyn CliprdrServerFactory> {
    Box::new(Factory {
        gate,
        files,
        sender: None,
    })
}

struct Factory {
    gate: Arc<Gate>,
    files: bool,
    sender: Option<UnboundedSender<ServerEvent>>,
}

impl CliprdrServerFactory for Factory {}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        self.sender = Some(sender);
    }
}

impl CliprdrBackendFactory for Factory {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        let gate = self.gate.clone();
        let sender = self.sender.clone();
        nexterm_clipboard::Node::host(
            self.files,
            move || {
                if gate.synthetic {
                    return None;
                }
                let (media_epoch, clipboard_sequence) = gate.clipboard_epoch()?;
                let epoch = gate.priority.epoch();
                Some(nexterm_clipboard::NodeAccess {
                    media_epoch,
                    clipboard_sequence,
                    control_epoch: gate.priority.accepts(epoch).then_some(epoch),
                })
            },
            move |message| {
                if let Some(tx) = &sender {
                    let _ = tx.send(ServerEvent::Clipboard(message));
                }
            },
        )
        .build_cliprdr_backend()
    }
}
