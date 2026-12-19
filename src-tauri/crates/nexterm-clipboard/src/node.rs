//! Restricted desktop clipboard for a single, authenticated Node connection.
//! The native backend owns OLE, file snapshots, delayed rendering and IStream
//! reads. Only Unicode text and, when negotiated, relative file descriptors
//! may cross this channel. Neither side has a network API taking local paths.
use std::{
    collections::{HashMap, VecDeque},
    fmt,
    sync::{Arc, Mutex},
};

use ironrdp_cliprdr::{
    backend::{
        ClipboardMessage as Message, ClipboardMessageProxy, CliprdrBackend, CliprdrBackendFactory,
    },
    is_windows_device_name,
    pdu::{
        ClipboardFormat, ClipboardFormatId, ClipboardFormatName,
        ClipboardGeneralCapabilityFlags as Caps, FileContentsFlags, FileContentsRequest,
        FileContentsResponse, FileDescriptor, FormatDataRequest, FormatDataResponse, LockDataId,
        OwnedFormatDataResponse,
    },
    MAX_LOCKED_FILE_LISTS,
};
use windows_sys::Win32::{
    System::DataExchange::GetClipboardSequenceNumber,
    UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, MSG, PM_REMOVE, WM_USER},
};

use super::{spawn, Worker};

#[cfg(test)]
mod tests;

const TEXT: ClipboardFormatId = ClipboardFormatId::CF_UNICODETEXT;
const MAX_BYTES: usize = 1 << 20;
const MAX_PENDING: usize = 16;

type SendMessage = Arc<dyn Fn(Message) + Send + Sync>;

/// One snapshot for both directions. The desktop epoch changes on lock
/// and resume. Physical activity only revokes the viewer's control epoch.
#[derive(Clone, Copy, Debug)]
pub struct NodeAccess {
    pub media_epoch: u64,
    pub control_epoch: Option<u64>,
    /// Local clipboard sequence sampled before releasing a desktop pause.
    pub clipboard_sequence: u32,
}

impl NodeAccess {
    fn epoch(&self, from_host: bool) -> Option<u64> {
        if from_host {
            Some(self.media_epoch)
        } else {
            self.control_epoch
        }
    }
}

/// Each end uses the same filter, with local priority applied to transfers
/// from the viewer to the host. Locally initiated copies remain possible.
#[derive(Clone)]
pub struct Node {
    host: bool,
    files: bool,
    access: Arc<dyn Fn() -> Option<NodeAccess> + Send + Sync>,
    send: SendMessage,
}

impl Node {
    pub fn controller(
        files: bool,
        access: impl Fn() -> Option<NodeAccess> + Send + Sync + 'static,
        send: impl Fn(Message) + Send + Sync + 'static,
    ) -> Self {
        Self {
            host: false,
            files,
            access: Arc::new(access),
            send: Arc::new(send),
        }
    }

    pub fn host(
        files: bool,
        access: impl Fn() -> Option<NodeAccess> + Send + Sync + 'static,
        send: impl Fn(Message) + Send + Sync + 'static,
    ) -> Self {
        Self {
            host: true,
            files,
            access: Arc::new(access),
            send: Arc::new(send),
        }
    }

    fn local_epoch(&self) -> Option<u64> {
        (self.access)()?.epoch(self.host)
    }

    fn peer_epoch(&self) -> Option<u64> {
        (self.access)()?.epoch(!self.host)
    }

    fn supports_files(&self, caps: Caps) -> bool {
        self.files && caps.contains(Caps::STREAM_FILECLIP_ENABLED)
    }

    fn capabilities(&self) -> Caps {
        let mut flags = Caps::USE_LONG_FORMAT_NAMES;
        if self.files {
            flags |= Caps::STREAM_FILECLIP_ENABLED
                | Caps::FILECLIP_NO_FILE_PATHS
                | Caps::CAN_LOCK_CLIPDATA
                | Caps::HUGE_FILE_SUPPORT_ENABLED;
        }
        flags
    }
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeClipboard")
            .field("host", &self.host)
            .field("files", &self.files)
            .finish()
    }
}

impl CliprdrBackendFactory for Node {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(Backend::new(self.clone()))
    }
}

/// Returns only the local change counter, never any clipboard data.
pub fn sequence() -> u32 {
    // SAFETY: does not open or mutate the clipboard.
    unsafe { GetClipboardSequenceNumber() }
}

fn valid_component(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or_default().trim_end();
    !part.is_empty()
        && !part.ends_with([' ', '.'])
        && !part
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        && !is_windows_device_name(stem)
        && !["CONIN$", "CONOUT$", "CLOCK$"]
            .iter()
            .any(|name| name.eq_ignore_ascii_case(stem))
        && !["COM", "LPT"].iter().any(|prefix| {
            stem.get(..3)
                .is_some_and(|v| v.eq_ignore_ascii_case(prefix))
                && matches!(stem.get(3..), Some("¹" | "²" | "³"))
        })
}

/// Reject an invalid list as a unit. Removing a descriptor changes the index
/// the other side uses to read all subsequent items.
fn valid_list(files: &[FileDescriptor]) -> bool {
    !files.is_empty()
        && files.iter().all(|file| {
            let mut len = file.name.encode_utf16().count();
            if !valid_component(&file.name) {
                return false;
            }
            if let Some(path) = &file.relative_path {
                if !path.split('\\').all(valid_component) {
                    return false;
                }
                len += path.encode_utf16().count() + 1;
            }
            len <= 259
        })
}

fn text_response(data: FormatDataResponse<'_>) -> OwnedFormatDataResponse {
    let bytes = data.data();
    if !data.is_error() && bytes.len() <= MAX_BYTES && bytes.len().is_multiple_of(2) {
        let words = bytes.as_chunks::<2>().0;
        if let Some(end) = words.iter().position(|v| *v == [0; 2]) {
            let chars = char::decode_utf16(words[..end].iter().copied().map(u16::from_le_bytes));
            if end != 0 && chars.into_iter().all(|c| c.is_ok()) {
                // Never forward the tail of a GlobalAlloc buffer.
                return FormatDataResponse::new_data(bytes[..2 * (end + 1)].to_vec());
            }
        }
    }
    FormatDataResponse::new_error()
}

fn formats_for_paste(formats: &[ClipboardFormat], files: bool) -> Vec<ClipboardFormat> {
    if files {
        if let Some(list) = formats.iter().find(|f| {
            f.id.is_registered() && f.name.as_ref() == Some(&ClipboardFormatName::FILE_LIST)
        }) {
            return vec![list.clone()];
        }
    }
    if formats.iter().any(|f| f.id == TEXT && f.name.is_none()) {
        vec![ClipboardFormat::new(TEXT)]
    } else {
        Vec::new()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Offer {
    #[default]
    Empty,
    Text {
        sequence: u32,
        epoch: u64,
    },
    Files(u64),
}

/// CLIPRDR acknowledges offers and answers format requests in order, even
/// after a native caller times out. Forget old data, never its place in line.
#[derive(Debug, Default)]
struct Pending<T> {
    queue: VecDeque<T>,
    discarded: usize,
}

impl<T: Default> Pending<T> {
    fn push(&mut self, value: T) {
        if self.queue.len() >= MAX_PENDING {
            self.queue.pop_front();
            self.discarded = self.discarded.saturating_add(1);
        }
        self.queue.push_back(value);
    }

    fn pop(&mut self) -> T {
        if self.discarded != 0 {
            self.discarded -= 1;
            T::default()
        } else {
            self.queue.pop_front().unwrap_or_default()
        }
    }
}

#[derive(Debug, Default)]
struct Offers {
    copying: Option<(u32, u64)>,
    pending: Pending<Offer>,
    current: Offer,
    locks: HashMap<u32, u64>,
    reading: Option<Offer>,
    peer_epoch: Option<u64>,
    formats: Pending<Option<u64>>,
    // A slow disk, virtual file or network share may finish after a full
    // pause/resume cycle. Stamp each direction when the request starts.
    reads: HashMap<u32, (u64, u32)>,
    pastes: HashMap<u32, (u64, u32)>,
}

impl Offers {
    fn ack(&mut self, ok: bool, active: Option<u64>) -> bool {
        let offer = self.pending.pop();
        let accepted = ok
            && matches!(offer,
            Offer::Files(epoch) | Offer::Text { epoch, .. } if Some(epoch) == active);
        self.current = if accepted { offer } else { Offer::Empty };
        accepted
    }

    fn finish_paste(&mut self, peer: Option<u64>) -> bool {
        let issued = self.formats.pop();
        issued.is_some() && issued == peer && self.peer_epoch == peer
    }

    fn start_read(&mut self, request: &FileContentsRequest, epoch: Option<u64>) -> bool {
        let Some(current) = epoch else { return false };
        if !self.allow_file(request.data_id, epoch)
            || self.reads.len() >= MAX_PENDING
            || self.reads.contains_key(&request.stream_id)
        {
            return false;
        }
        self.reads
            .insert(request.stream_id, (current, request.requested_size));
        true
    }

    fn allow_file(&self, id: Option<u32>, epoch: Option<u64>) -> bool {
        let Some(epoch) = epoch else { return false };
        match id {
            Some(id) => self.locks.get(&id) == Some(&epoch),
            None => self.current == Offer::Files(epoch),
        }
    }
}

fn checked_block<'a>(
    response: FileContentsResponse<'a>,
    request: Option<(u64, u32)>,
    epoch: Option<u64>,
) -> FileContentsResponse<'a> {
    if request.is_some_and(|(issued, max)| {
        Some(issued) == epoch && response.data().len() <= MAX_BYTES.min(max as usize)
    }) {
        response
    } else {
        FileContentsResponse::new_error(response.stream_id())
    }
}

#[derive(Debug, Clone)]
struct Bridge {
    node: Node,
    offers: Arc<Mutex<Offers>>,
    initial_sequence: u32,
}

impl Bridge {
    fn offers(&self) -> std::sync::MutexGuard<'_, Offers> {
        self.offers.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn begin_copy(&self, seq: u32) -> bool {
        // A WM_CLIPBOARDUPDATE posted during the lock may still be queued
        // when an earlier, slow folder scan or delayed paste finishes.
        let copy = (self.node.access)()
            .filter(|a| seq != 0 && seq != self.initial_sequence && seq != a.clipboard_sequence)
            .and_then(|a| a.epoch(self.node.host))
            .map(|epoch| (seq, epoch));
        self.offers().copying = copy;
        copy.is_some()
    }

    fn finish_copy(&self, sequence: u32, epoch: Option<u64>) -> Option<u64> {
        let started = self.offers().copying.take();
        epoch.filter(|&active| started == Some((sequence, active)))
    }

    fn local_message(&self, message: Message, seq: u32) -> Message {
        match message {
            Message::SendInitiateCopy(formats) => {
                let offered = self.finish_copy(seq, self.node.local_epoch());
                let mut text = formats_for_paste(&formats, false);
                let offer = match offered {
                    Some(epoch) if !text.is_empty() => Offer::Text {
                        sequence: seq,
                        epoch,
                    },
                    _ => {
                        text.clear();
                        Offer::Empty
                    }
                };
                self.offers().pending.push(offer);
                Message::SendInitiateCopy(text)
            }
            Message::SendInitiateFileCopy(files) => {
                let offered = self.finish_copy(seq, self.node.local_epoch());
                if let Some(epoch) = offered.filter(|_| self.node.files && valid_list(&files)) {
                    self.offers().pending.push(Offer::Files(epoch));
                    Message::SendInitiateFileCopy(files)
                } else {
                    // The native backend queued an offer and expects an ACK.
                    // Send an empty list and feed back a negative native ACK.
                    self.offers().pending.push(Offer::Empty);
                    Message::SendInitiateCopy(Vec::new())
                }
            }
            Message::SendFormatData(response) => {
                let epoch = self.node.local_epoch();
                let request = self.offers().reading.take();
                let valid = matches!(request, Some(Offer::Text { sequence, epoch: sent })
                    if sequence == seq && Some(sent) == epoch);
                Message::SendFormatData(if valid {
                    text_response(response)
                } else {
                    FormatDataResponse::new_error()
                })
            }
            Message::SendFileContentsResponse(data) => {
                let epoch = self.node.local_epoch();
                let request = self.offers().reads.remove(&data.stream_id());
                Message::SendFileContentsResponse(checked_block(data, request, epoch))
            }
            Message::SendInitiatePaste(format) => {
                let peer = self.node.peer_epoch();
                let mut state = self.offers();
                let issued = peer.filter(|p| Some(*p) == state.peer_epoch);
                state.formats.push(issued);
                Message::SendInitiatePaste(format)
            }
            Message::SendFileContentsRequest(request) => {
                let peer = self.node.peer_epoch();
                let mut state = self.offers();
                if let Some(epoch) = peer.filter(|p| Some(*p) == state.peer_epoch) {
                    state
                        .pastes
                        .insert(request.stream_id, (epoch, request.requested_size));
                }
                Message::SendFileContentsRequest(request)
            }
            other => other,
        }
    }
}

impl ClipboardMessageProxy for Bridge {
    fn send_clipboard_message(&self, message: Message) {
        let filtered = self.local_message(message, sequence());
        (self.node.send)(filtered);
    }
}

struct Backend {
    bridge: Bridge,
    native: Option<Box<dyn CliprdrBackend>>,
    worker: Option<Worker>,
    caps: Caps,
    first: bool,
    initial_ack: bool,
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.bridge.node.fmt(f)
    }
}

ironrdp_core::impl_as_any!(Backend);

impl Backend {
    fn new(node: Node) -> Self {
        let first = node.host;
        Self {
            bridge: Bridge {
                node,
                offers: Arc::default(),
                initial_sequence: 0,
            },
            native: None,
            worker: None,
            caps: Caps::empty(),
            first,
            initial_ack: false,
        }
    }

    fn files(&self) -> bool {
        self.bridge.node.supports_files(self.caps)
    }

    fn finish_paste(&self) -> bool {
        let peer = self.bridge.node.peer_epoch();
        self.bridge.offers().finish_paste(peer)
    }
}

impl CliprdrBackend for Backend {
    fn temporary_directory(&self) -> &str {
        ""
    }

    fn client_capabilities(&self) -> Caps {
        self.bridge.node.capabilities()
    }

    fn on_request_format_list(&mut self) {
        // Handshake only. Do not transfer the pre-connection clipboard.
        if !self.bridge.node.host && !self.initial_ack && self.native.is_none() {
            self.initial_ack = true;
            (self.bridge.node.send)(Message::SendInitiateCopy(Vec::new()));
        }
    }

    fn on_ready(&mut self) {
        if self.native.is_some()
            || (self.bridge.node.host && self.bridge.node.local_epoch().is_none())
        {
            return;
        }
        self.bridge.initial_sequence = sequence();
        let files = self.files();
        let copy = self.bridge.clone();
        let result = spawn(
            self.bridge.clone(),
            files,
            move || copy.begin_copy(sequence()),
            |factory| {
                let mut native = factory.build_cliprdr_backend();
                // Native on_ready normally re-offers any pre-existing files. Deliver
                // Ready before enabling streams so old folders are not enumerated.
                native.on_ready();
                // SAFETY: drain only the hidden monitor's posted backend events on
                // this new STA before the channel can receive more callbacks.
                unsafe {
                    let mut msg: MSG = std::mem::zeroed();
                    while PeekMessageW(&mut msg, 0, WM_USER, WM_USER, PM_REMOVE) != 0 {
                        DispatchMessageW(&msg);
                    }
                }
                native
            },
        );
        match result {
            Ok((worker, mut native)) => {
                native.on_process_negotiated_capabilities(self.caps);
                self.native = Some(native);
                self.worker = Some(worker);
            }
            Err(err) => eprintln!("[node] clipboard unavailable: {err:#}"),
        }
    }

    fn on_process_negotiated_capabilities(&mut self, caps: Caps) {
        self.caps = caps & self.client_capabilities();
        if let Some(native) = &mut self.native {
            native.on_process_negotiated_capabilities(self.caps);
        }
    }

    fn on_format_list_response(&mut self, ok: bool) {
        if std::mem::take(&mut self.initial_ack) {
            return;
        }
        let active = self.bridge.node.local_epoch();
        let accepted = self.bridge.offers().ack(ok, active);
        if let Some(native) = &mut self.native {
            native.on_format_list_response(accepted);
        }
    }

    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        if std::mem::take(&mut self.first) {
            return;
        }
        let Some(epoch) = self.bridge.node.peer_epoch() else {
            return;
        };
        let formats = formats_for_paste(formats, self.files());
        self.bridge.offers().peer_epoch = (!formats.is_empty()).then_some(epoch);
        if let Some(native) = &mut self.native {
            native.on_remote_copy(&formats);
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let epoch = self.bridge.node.local_epoch();
        let seq = sequence();
        let allowed = {
            let mut state = self.bridge.offers();
            let current = matches!(state.current, Offer::Text { sequence, epoch: sent }
                if sequence == seq && epoch == Some(sent));
            if request.format == TEXT && current && state.reading.is_none() {
                state.reading = Some(state.current);
                true
            } else {
                false
            }
        };
        if let Some(native) = self.native.as_mut().filter(|_| allowed) {
            native.on_format_data_request(request);
        } else {
            (self.bridge.node.send)(Message::SendFormatData(FormatDataResponse::new_error()));
        }
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        let response = if self.finish_paste() {
            text_response(response)
        } else {
            FormatDataResponse::new_error()
        };
        if let Some(native) = &mut self.native {
            native.on_format_data_response(response);
        }
    }

    fn on_remote_file_list(&mut self, files: &[FileDescriptor], lock: Option<u32>) {
        let allowed = self.finish_paste() && self.files() && valid_list(files);
        if let Some(native) = &mut self.native {
            if allowed {
                native.on_remote_file_list(files, lock);
            } else {
                native.on_format_data_response(FormatDataResponse::new_error());
            }
        }
    }

    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        let access = self.bridge.node.local_epoch();
        let valid = self.files()
            && request.index >= 0
            && ((request.flags == FileContentsFlags::SIZE
                && request.position == 0
                && request.requested_size == 8)
                || (request.flags == FileContentsFlags::RANGE
                    && request.requested_size != 0
                    && request
                        .position
                        .checked_add(request.requested_size.into())
                        .is_some()))
            && self.native.is_some()
            && self.bridge.offers().start_read(&request, access);
        if let Some(native) = self.native.as_mut().filter(|_| valid) {
            // The native backend reads at most 1 MiB, including virtual files.
            native.on_file_contents_request(request);
        } else {
            (self.bridge.node.send)(Message::SendFileContentsResponse(
                FileContentsResponse::new_error(request.stream_id),
            ));
        }
    }

    fn on_file_contents_response(&mut self, response: FileContentsResponse<'_>) {
        let epoch = self.bridge.node.peer_epoch().filter(|_| self.files());
        let request = self.bridge.offers().pastes.remove(&response.stream_id());
        if let Some(native) = &mut self.native {
            native.on_file_contents_response(checked_block(response, request, epoch));
        }
    }

    fn on_lock(&mut self, id: LockDataId) {
        if !self.files() {
            return;
        }
        let mut state = self.bridge.offers();
        let Offer::Files(epoch) = state.current else {
            return;
        };
        if state.locks.len() >= MAX_LOCKED_FILE_LISTS
            || self.bridge.node.local_epoch() != Some(epoch)
        {
            return;
        }
        state.locks.insert(id.0, epoch);
        drop(state);
        if let Some(native) = &mut self.native {
            native.on_lock(id);
        }
    }

    fn on_unlock(&mut self, id: LockDataId) {
        self.bridge.offers().locks.remove(&id.0);
        if let Some(native) = &mut self.native {
            native.on_unlock(id);
        }
    }

    fn on_outgoing_locks_cleared(&mut self, locks: &[LockDataId]) {
        if let Some(native) = &mut self.native {
            native.on_outgoing_locks_cleared(locks);
        }
    }

    fn now_ms(&self) -> u64 {
        ironrdp_cliprdr_native::native_now_ms()
    }

    fn elapsed_ms(&self, since: u64) -> u64 {
        self.now_ms().saturating_sub(since)
    }
}
