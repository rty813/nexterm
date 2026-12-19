//! Protocol guard tests. No system clipboard access.
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};

fn fixture(files: bool) -> (Backend, mpsc::Receiver<Message>, Arc<AtomicBool>) {
    let (tx, rx) = mpsc::channel();
    let paused = Arc::new(AtomicBool::new(false));
    let check = paused.clone();
    let node = Node::controller(
        files,
        move || {
            Some(NodeAccess {
                media_epoch: 0,
                control_epoch: (!check.load(Ordering::Acquire)).then_some(2),
                clipboard_sequence: 0,
            })
        },
        move |msg| tx.send(msg).unwrap(),
    );
    (Backend::new(node), rx, paused)
}

fn file_offer() -> Message {
    Message::SendInitiateFileCopy(vec![FileDescriptor::new("文档.txt").with_file_size(33)])
}

fn copy_file(bridge: &Bridge, sequence: u32) -> Message {
    bridge.begin_copy(sequence);
    bridge.local_message(file_offer(), sequence)
}

fn paste(backend: &Backend) -> bool {
    backend
        .bridge
        .local_message(Message::SendInitiatePaste(TEXT), 0);
    backend.finish_paste()
}

fn empty(msg: Message) -> bool {
    matches!(msg, Message::SendInitiateCopy(f) if f.is_empty())
}

#[test]
fn initial_offer_empty_and_files_require_both_ends() {
    let (mut enabled, rx, _) = fixture(true);
    let (disabled, _, _) = fixture(false);
    assert!(!enabled.files());
    enabled.on_process_negotiated_capabilities(disabled.client_capabilities());
    assert!(!enabled.files());
    assert!(!disabled
        .client_capabilities()
        .contains(Caps::STREAM_FILECLIP_ENABLED));
    enabled.on_process_negotiated_capabilities(enabled.client_capabilities());
    assert!(enabled.files());
    enabled.on_request_format_list();
    assert!(empty(rx.try_recv().unwrap()));
    enabled.on_format_list_response(true);
    assert!(!enabled.initial_ack);
    enabled.bridge.initial_sequence = 21;
    assert!(empty(copy_file(&enabled.bridge, 21)));
    assert!(empty(copy_file(&enabled.bridge, 0)));
    assert!(empty(copy_file(&disabled.bridge, 22)));
    enabled.on_format_list_response(true);
    assert_eq!(enabled.bridge.offers().current, Offer::Empty);
    assert!(rx.try_recv().is_err());
}

#[test]
fn names_are_relative_and_invalid_items_never_shift_indexes() {
    assert!(valid_list(&[
        FileDescriptor::new("计划表 🐟.xlsx").with_relative_path(r"资料\船舶")
    ]));
    assert!(valid_list(&[FileDescriptor::new(".gitignore")]));
    for bad in [
        r"..\a",
        r"\\host",
        "COM².txt",
        "CON.txt",
        "NUL ",
        "AUX.",
        "LPT9",
        "..",
        "dir/../file",
        "a:b",
        "",
        "a\0b",
        "a|b",
    ] {
        assert!(!valid_list(&[
            FileDescriptor::new("ok"),
            FileDescriptor::new(bad)
        ]));
        assert!(!valid_list(&[
            FileDescriptor::new("ok").with_relative_path(bad)
        ]));
    }
    assert!(!valid_list(&[FileDescriptor::new("🐟".repeat(130))]));
    assert!(valid_list(&[FileDescriptor::new("x".repeat(259))]));
    assert!(!valid_list(&[
        FileDescriptor::new("x".repeat(259)).with_relative_path("p")
    ]));
}

#[test]
fn only_unicode_text_and_registered_file_lists_reach_ole() {
    let text = ClipboardFormat::new(TEXT);
    let files = ClipboardFormat::new(ClipboardFormatId::new(0xC111))
        .with_name(ClipboardFormatName::FILE_LIST);
    let unsafe_formats = [
        ClipboardFormat::new(ClipboardFormatId::CF_HDROP),
        ClipboardFormat::new(ClipboardFormatId::CF_DIB),
        ClipboardFormat::new(ClipboardFormatId::new(0xC000))
            .with_name(ClipboardFormatName::new("Shell IDList Array")),
        ClipboardFormat::new(TEXT).with_name(ClipboardFormatName::FILE_LIST),
    ];
    assert!(formats_for_paste(&unsafe_formats, true).is_empty());
    let both = [files.clone(), text.clone()];
    assert_eq!(formats_for_paste(&both, true), [files]);
    assert_eq!(formats_for_paste(&both, false), [text]);
}

#[test]
fn stale_and_oversized_text_does_not_cross() {
    let text = "中文终端 42 🚢";
    assert_eq!(
        text_response(FormatDataResponse::new_unicode_string(text))
            .to_unicode_string()
            .unwrap(),
        text
    );
    for data in [
        vec![1; MAX_BYTES + 2],
        vec![1, 0, 1],
        vec![1, 0],
        vec![0, 216, 0, 0],
        vec![0, 0],
    ] {
        assert!(text_response(FormatDataResponse::new_data(data)).is_error());
    }
    let padded = text_response(FormatDataResponse::new_data(vec![65, 0, 0, 0, 66, 0]));
    assert_eq!(padded.data(), &[65, 0, 0, 0]);
    let (channel, _, _) = fixture(true);
    let bridge = channel.bridge;
    let response = || Message::SendFormatData(FormatDataResponse::new_unicode_string(text));
    let denied = |msg| matches!(msg, Message::SendFormatData(r) if r.is_error());
    assert!(denied(bridge.local_message(response(), 3)));
    bridge.offers().reading = Some(Offer::Text {
        sequence: 3,
        epoch: 2,
    });
    assert!(denied(bridge.local_message(response(), 4)));
    bridge.offers().reading = Some(Offer::Text {
        sequence: 4,
        epoch: 2,
    });
    assert!(!denied(bridge.local_message(response(), 4)));
}

#[test]
fn pauses_reject_new_and_in_flight_file_writes() {
    let (mut channel, _, pause) = fixture(true);
    channel.caps = channel.client_capabilities();
    assert!(matches!(
        copy_file(&channel.bridge, 7),
        Message::SendInitiateFileCopy(_)
    ));
    channel.on_format_list_response(true);
    channel.on_lock(LockDataId(3));
    assert!(channel.bridge.offers().allow_file(Some(3), Some(2)));
    assert!(!channel.bridge.offers().allow_file(Some(4), Some(2)));
    assert!(!channel.bridge.offers().allow_file(Some(3), Some(4)));
    pause.store(true, Ordering::Release);
    assert!(empty(copy_file(&channel.bridge, 8)));
    channel.on_format_list_response(true);
    assert!(!channel.bridge.offers().allow_file(None, Some(2)));
    assert!(!channel.bridge.offers().allow_file(Some(3), None));
    let part = Message::SendFileContentsResponse(FileContentsResponse::new_data_response(
        22,
        vec![1, 2, 3],
    ));
    assert!(
        matches!(channel.bridge.local_message(part, 9), Message::SendFileContentsResponse(data) if data.is_error() && data.stream_id()==22)
    );
    channel.on_unlock(LockDataId(3));
    assert!(!channel.bridge.offers().allow_file(Some(3), Some(2)));
}

#[test]
fn file_blocks_match_request_size_and_epoch_after_slow_reads() {
    let request = FileContentsRequest {
        stream_id: 9,
        data_id: None,
        flags: FileContentsFlags::RANGE,
        position: 0,
        index: 0,
        requested_size: 3,
    };
    let mut state = Offers {
        current: Offer::Files(2),
        ..Default::default()
    };
    assert!(!state.start_read(&request, Some(4)));
    assert!(state.start_read(&request, Some(2)));
    assert!(!state.start_read(&request, Some(2)));
    let stamp = state.reads.remove(&request.stream_id);
    let data = |len| FileContentsResponse::new_data_response(9, vec![0; len]);
    assert!(!checked_block(data(3), stamp, Some(2)).is_error());
    assert!(checked_block(data(3), stamp, Some(4)).is_error());
    assert!(checked_block(data(3), stamp, None).is_error());
    assert!(checked_block(data(4), stamp, Some(2)).is_error());
    assert!(checked_block(data(1), None, Some(2)).is_error());
    assert!(checked_block(data(MAX_BYTES + 1), Some((2, u32::MAX)), Some(2)).is_error());
}

#[test]
fn native_offer_ack_order_cannot_expose_a_later_file() {
    let (mut channel, _, _) = fixture(true);
    for seq in 1..=(MAX_PENDING as u32 + 2) {
        copy_file(&channel.bridge, seq);
    }
    assert_eq!(channel.bridge.offers().pending.queue.len(), MAX_PENDING);
    for _ in 0..2 {
        channel.on_format_list_response(true);
        assert_eq!(channel.bridge.offers().current, Offer::Empty);
    }
    channel.on_format_list_response(false);
    assert_eq!(channel.bridge.offers().current, Offer::Empty);
    channel.on_format_list_response(true);
    assert_eq!(channel.bridge.offers().current, Offer::Files(2));
}

#[test]
fn host_filters_initial_paused_and_withdrawn_offers() {
    let enabled = Arc::new(AtomicBool::new(true));
    let current = enabled.clone();
    let entry = Node::host(
        true,
        move || {
            current.load(Ordering::Acquire).then_some(NodeAccess {
                media_epoch: 0,
                control_epoch: Some(4),
                clipboard_sequence: 0,
            })
        },
        drop,
    );
    let mut host = Backend::new(entry);
    let text = [ClipboardFormat::new(TEXT)];
    host.on_remote_copy(&text);
    assert!(!paste(&host));
    host.on_remote_copy(&text);
    assert!(paste(&host));
    enabled.store(false, Ordering::Release);
    assert!(!paste(&host));
    assert!(empty(copy_file(&host.bridge, 7)));
    enabled.store(true, Ordering::Release);
    host.on_remote_copy(&[]);
    assert!(!paste(&host));
}

#[test]
fn desktop_lock_revokes_delayed_offers_and_replies_in_both_directions() {
    let access = |media_epoch, control_epoch| {
        Some(NodeAccess {
            media_epoch,
            control_epoch,
            clipboard_sequence: if media_epoch > 0 { 36 } else { 0 },
        })
    };
    for host in [false, true] {
        let current = Arc::new(Mutex::new(access(0, Some(2))));
        let read = current.clone();
        let active = move || *read.lock().unwrap();
        let node = if host {
            Node::host(true, active, drop)
        } else {
            Node::controller(true, active, drop)
        };
        let mut backend = Backend::new(node);
        backend.caps = backend.client_capabilities();
        backend.first = false;
        let text = [ClipboardFormat::new(TEXT)];
        backend.on_remote_copy(&text);
        assert!(paste(&backend));
        backend
            .bridge
            .local_message(Message::SendInitiatePaste(TEXT), 0);
        assert!(matches!(
            copy_file(&backend.bridge, 34),
            Message::SendInitiateFileCopy(_)
        ));
        backend.on_format_list_response(true);
        backend.on_lock(LockDataId(7));
        assert!(backend
            .bridge
            .offers()
            .allow_file(Some(7), backend.bridge.node.local_epoch()));
        assert!(backend.bridge.begin_copy(35));
        *current.lock().unwrap() = None;
        assert!(backend.bridge.node.local_epoch().is_none());
        assert!(backend.bridge.node.peer_epoch().is_none());
        backend
            .bridge
            .local_message(Message::SendInitiatePaste(TEXT), 0);
        *current.lock().unwrap() = access(2, Some(6));
        // A pending directory scan, a file stream with a preserved lock,
        // and a paste completed late must not become current again.
        assert!(empty(backend.bridge.local_message(file_offer(), 35)));
        assert!(!backend
            .bridge
            .offers()
            .allow_file(Some(7), backend.bridge.node.local_epoch()));
        backend.on_remote_copy(&text);
        backend
            .bridge
            .local_message(Message::SendInitiatePaste(TEXT), 0);
        assert!(!backend.finish_paste());
        assert!(!backend.finish_paste());
        assert!(backend.finish_paste());
        assert!(!backend.finish_paste());
        *current.lock().unwrap() = None;
        assert!(!backend.bridge.begin_copy(36));
        *current.lock().unwrap() = access(4, Some(10));
        assert!(empty(backend.bridge.local_message(file_offer(), 36)));
        // A notification posted while locked, processed after resuming.
        assert!(!backend.bridge.begin_copy(36));
        assert!(matches!(
            copy_file(&backend.bridge, 37),
            Message::SendInitiateFileCopy(_)
        ));
    }
}

#[test]
fn physical_activity_still_allows_the_owner_to_copy_to_the_viewer() {
    let (mut viewer, _, paused) = fixture(true);
    viewer.on_remote_copy(&[ClipboardFormat::new(TEXT)]);
    paused.store(true, Ordering::Release);
    assert!(!viewer.bridge.begin_copy(27));
    assert!(paste(&viewer));
    let owner = Node::host(
        true,
        || {
            Some(NodeAccess {
                media_epoch: 4,
                control_epoch: None,
                clipboard_sequence: 0,
            })
        },
        drop,
    );
    let mut host = Backend::new(owner);
    host.first = false;
    host.on_remote_copy(&[ClipboardFormat::new(TEXT)]);
    assert!(!paste(&host));
    assert!(matches!(
        copy_file(&host.bridge, 28),
        Message::SendInitiateFileCopy(_)
    ));
}
