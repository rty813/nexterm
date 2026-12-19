//! Ordered handoff between the physical Windows desktop and the viewer.
//! Node enforcement is authoritative. This side also forgets queued input
//! whenever the node changes the interval in which control is allowed.
use anyhow::Result;
use ironrdp_cliprdr::{
    backend::ClipboardMessage,
    pdu::{FileContentsResponse, OwnedFormatDataResponse},
};
use ironrdp_input::Database;
use ironrdp_session::{image::DecodedImage, ActiveStage, ActiveStageOutput};
use tokio::sync::watch;

use super::super::{node, InputEvent, Priority};
use super::send_input;

pub(super) fn current(rx: &watch::Receiver<Priority>, epoch: u64) -> bool {
    let now = rx.borrow();
    // A watch may coalesce pause and resume. Until handoff processes the
    // change, even an event matching the new epoch must not press a key.
    !now.has_changed() && !now.paused && now.epoch == epoch
}

pub(super) fn release_only(events: &[InputEvent]) -> bool {
    events
        .iter()
        .all(|event| matches!(event, InputEvent::ReleaseAll))
}

pub(super) fn handoff(
    stage: &mut ActiveStage,
    image: &mut DecodedImage,
    input: &mut Database,
    state: Priority,
    view_only: bool,
) -> Result<Vec<ActiveStageOutput>> {
    let mut outputs = send_input(stage, image, input, vec![InputEvent::ReleaseAll])?;
    if state.paused && !state.suspended() && state.epoch != 0 && !view_only {
        // This SVC message must travel *after* previously issued fast-path
        // input and releases on the same ordered RDP stream. A faster
        // out-of-band acknowledgement would allow delayed clicks to land.
        let ack = node::priority_ack(stage, state.epoch)?;
        outputs.push(ActiveStageOutput::ResponseFrame(ack));
    }
    Ok(outputs)
}

/// The native clipboard monitor runs on a separate thread. Stamp outgoing
/// changes at their source, not when the protocol task gets around to them.
pub(super) struct ClipboardEvent {
    message: ClipboardMessage,
    submitted: Option<Priority>,
}

impl ClipboardEvent {
    pub fn new(message: ClipboardMessage, priority: Option<&watch::Receiver<Priority>>) -> Self {
        Self {
            message,
            submitted: priority.map(|p| *p.borrow()),
        }
    }

    pub fn into_message(self, priority: &watch::Receiver<Priority>) -> ClipboardMessage {
        let Some(submitted) = self.submitted else {
            return self.message;
        };
        if !submitted.paused && current(priority, submitted.epoch) {
            return self.message;
        }
        // Keep CLIPRDR's initial capability handshake and request/reply
        // accounting intact without transferring a stale clipboard value.
        match self.message {
            ClipboardMessage::SendInitiateCopy(_) | ClipboardMessage::SendInitiateFileCopy(_) => {
                ClipboardMessage::SendInitiateCopy(Vec::new())
            }
            ClipboardMessage::SendFormatData(_) => {
                ClipboardMessage::SendFormatData(OwnedFormatDataResponse::new_error())
            }
            ClipboardMessage::SendFileContentsResponse(old) => {
                ClipboardMessage::SendFileContentsResponse(FileContentsResponse::new_error(
                    old.stream_id(),
                ))
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;

    use ironrdp_graphics::image_processing::PixelFormat;
    use ironrdp_session::ActiveStageBuilder;
    use ironrdp_svc::StaticChannelSet;

    use super::*;
    use crate::desktop::rdp::to_fast_path;

    #[test]
    fn only_a_current_authorized_epoch_can_send_after_coalesced_changes() {
        let (tx, mut rx) = watch::channel(Priority::default());
        assert!(current(&rx, 0));
        tx.send_replace(Priority {
            paused: true,
            epoch: 1,
            ..Priority::default()
        });
        assert!(!current(&rx, 0));
        assert!(!current(&rx, 1));
        tx.send_replace(Priority {
            paused: false,
            epoch: 1,
            ..Priority::default()
        });
        assert!(!current(&rx, 0));
        assert!(!current(&rx, 1));
        rx.mark_unchanged();
        assert!(!current(&rx, 0));
        assert!(current(&rx, 1));
        assert!(release_only(&[InputEvent::ReleaseAll]));
        assert!(!release_only(&[
            InputEvent::ReleaseAll,
            InputEvent::Move { x: 12, y: 8 }
        ]));
    }

    #[test]
    fn handoff_writes_releases_before_priority_ack_exactly_once() -> Result<()> {
        let mut channels = StaticChannelSet::new();
        channels.insert(node::PriorityChannel);
        channels.attach_channel_id(TypeId::of::<node::PriorityChannel>(), 1007);
        let mut stage = ActiveStageBuilder {
            static_channels: channels,
            user_channel_id: 1001,
            io_channel_id: 1003,
            message_channel_id: None,
            share_id: 1,
            compression_type: None,
            enable_server_pointer: false,
            pointer_software_rendering: false,
        }
        .build();
        let mut image = DecodedImage::new(PixelFormat::RgbA32, 64, 64);
        let mut db = Database::new();
        let _ = to_fast_path(
            &mut db,
            vec![
                InputEvent::Key {
                    code: "ControlLeft".into(),
                    key: String::new(),
                    down: true,
                },
                InputEvent::Button {
                    x: 10,
                    y: 20,
                    button: 0,
                    down: true,
                },
            ],
        );
        let paused = Priority {
            paused: true,
            epoch: 77,
            ..Priority::default()
        };
        let pause = handoff(&mut stage, &mut image, &mut db, paused, false)?;
        let [ActiveStageOutput::ResponseFrame(releases), ActiveStageOutput::ResponseFrame(ack)] =
            pause.as_slice()
        else {
            panic!("expected fast-path release followed by acknowledgement")
        };
        let releases =
            ironrdp_core::decode::<ironrdp_pdu::input::fast_path::FastPathInput>(releases)?;
        assert_eq!(releases.input_events().len(), 2);
        assert!(db.release_all().is_empty());
        assert_eq!(*ack, node::priority_ack(&stage, 77)?);
        for (state, view_only) in [
            (
                Priority {
                    paused: false,
                    epoch: 77,
                    ..paused
                },
                false,
            ),
            (
                Priority {
                    paused: true,
                    epoch: 0,
                    ..paused
                },
                false,
            ),
            (paused, true),
            (
                Priority {
                    media_epoch: 1,
                    ..paused
                },
                false,
            ),
        ] {
            assert!(handoff(&mut stage, &mut image, &mut db, state, view_only)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn queued_clipboard_writes_expire_when_control_is_suspended() {
        let (tx, mut rx) = watch::channel(Priority::default());
        let data = || {
            ClipboardMessage::SendFormatData(OwnedFormatDataResponse::new_unicode_string("test"))
        };
        let failed = |message| match message {
            ClipboardMessage::SendFormatData(value) => value.is_error(),
            _ => panic!("missing response"),
        };
        let old = ClipboardEvent::new(data(), Some(&rx));
        tx.send_replace(Priority {
            paused: true,
            epoch: 1,
            ..Priority::default()
        });
        let paused = ClipboardEvent::new(data(), Some(&rx));
        assert!(!failed(ClipboardEvent::new(data(), None).into_message(&rx)));
        tx.send_replace(Priority {
            paused: false,
            epoch: 1,
            ..Priority::default()
        });
        rx.mark_unchanged();
        assert!(failed(old.into_message(&rx)));
        assert!(failed(paused.into_message(&rx)));
        assert!(!failed(
            ClipboardEvent::new(data(), Some(&rx)).into_message(&rx)
        ));
    }
}
