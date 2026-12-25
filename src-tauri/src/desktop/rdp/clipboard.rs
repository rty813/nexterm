//! CLIPRDR as FreeRDP announces it, for gateways that relay the channel to another server.
use std::sync::Arc;

use ironrdp_cliprdr::{backend::CliprdrBackend, pdu::ClipboardPdu, pdu::FormatDataResponse, CliprdrClient};
use ironrdp_pdu::gcc::{ChannelName, ChannelOptions};
use ironrdp_pdu::PduResult;
use ironrdp_svc::{CompressionCondition, SvcClientProcessor, SvcMessage, SvcProcessor};

/// `msgType` of the Monitor Ready PDU (MS-RDPECLIP 2.2.2.2).
const CB_MONITOR_READY: [u8; 2] = [1, 0];
/// `msgType` of the Clipboard Capabilities PDU (MS-RDPECLIP 2.2.2.1).
const CB_CLIP_CAPS: [u8; 2] = [7, 0];

/// Builds the backend of a new clipboard channel.
pub(super) type Backends = Arc<dyn Fn() -> Box<dyn CliprdrBackend> + Send + Sync>;

/// IronRDP's clipboard channel with two differences:
///
/// - The channel is defined with the options FreeRDP uses. A server ignores them, but a gateway
///   built on xrdp and FreeRDP copies them to its own connection. Without `SHOW_PROTOCOL` there,
///   the target's rdpclip gets our data without the channel header and cannot read it.
/// - A second Monitor Ready (the gateway moved on to the target, or rdpclip restarted) starts
///   the channel over, as a new connection does. The new peer knows neither our capabilities
///   nor the requests its predecessor left unanswered. Answers carry no request id, so one
///   request that never gets its own would shift every later answer by one.
pub(super) struct Clipboard {
    pub channel: CliprdrClient,
    backends: Backends,
    /// The server's latest capabilities, which come before its Monitor Ready.
    capabilities: Option<Vec<u8>>,
}

ironrdp_core::impl_as_any!(Clipboard);

impl std::fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Clipboard").field(&self.channel).finish()
    }
}

impl Clipboard {
    pub fn new(backends: Backends) -> Self {
        Self { channel: CliprdrClient::new(backends()), backends, capabilities: None }
    }

    /// Tells the backend that a paste it asked for was never sent. It counts on one answer
    /// for each, and would take the next paste's answer for this one's.
    pub fn fail_paste(&mut self) {
        let failed = ironrdp_core::encode_vec(&ClipboardPdu::FormatDataResponse(FormatDataResponse::new_error()));
        if let Ok(failed) = failed {
            let _ = self.channel.process(&failed);
        }
    }
}

impl SvcClientProcessor for Clipboard {}

impl SvcProcessor for Clipboard {
    fn channel_name(&self) -> ChannelName {
        self.channel.channel_name()
    }

    fn compression_condition(&self) -> CompressionCondition {
        self.channel.compression_condition()
    }

    fn channel_options(&self) -> ChannelOptions {
        ChannelOptions::INITIALIZED
            | ChannelOptions::ENCRYPT_RDP
            | ChannelOptions::COMPRESS_RDP
            | ChannelOptions::SHOW_PROTOCOL
    }

    fn max_message_size(&self) -> Option<usize> {
        self.channel.max_message_size()
    }

    fn start(&mut self) -> PduResult<Vec<SvcMessage>> {
        self.channel.start()
    }

    fn process(&mut self, payload: &[u8]) -> PduResult<Vec<SvcMessage>> {
        if payload.starts_with(&CB_CLIP_CAPS) {
            self.capabilities = Some(payload.to_vec());
        } else if payload.starts_with(&CB_MONITOR_READY) && self.channel.is_ready() {
            self.channel = CliprdrClient::new((self.backends)());
            if let Some(capabilities) = &self.capabilities {
                self.channel.process(capabilities)?;
            }
        }
        self.channel.process(payload)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use ironrdp_cliprdr::pdu::*;

    use super::*;

    /// Stands in for the user's real clipboard.
    #[derive(Debug, Clone, Default)]
    struct Text {
        /// What the server answered to each paste, `None` for a failure.
        pasted: Arc<Mutex<Vec<Option<String>>>>,
    }

    ironrdp_core::impl_as_any!(Text);

    impl Text {
        fn backends(&self) -> Backends {
            let text = self.clone();
            Arc::new(move || Box::new(text.clone()))
        }
    }

    impl CliprdrBackend for Text {
        fn temporary_directory(&self) -> &str {
            ".cliprdr"
        }
        fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
            ClipboardGeneralCapabilityFlags::empty()
        }
        fn on_ready(&mut self) {}
        fn on_request_format_list(&mut self) {}
        fn on_process_negotiated_capabilities(&mut self, _: ClipboardGeneralCapabilityFlags) {}
        fn on_remote_copy(&mut self, _: &[ClipboardFormat]) {}
        fn on_format_data_request(&mut self, _: FormatDataRequest) {}
        fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
            self.pasted.lock().unwrap().push((!response.is_error()).then(|| response.to_unicode_string().unwrap()));
        }
        fn on_file_contents_request(&mut self, _: FileContentsRequest) {}
        fn on_file_contents_response(&mut self, _: FileContentsResponse<'_>) {}
        fn on_lock(&mut self, _: LockDataId) {}
        fn on_unlock(&mut self, _: LockDataId) {}
    }

    #[test]
    fn a_relaying_gateway_gets_the_options_freerdp_announces() {
        let clip = ironrdp_svc::StaticVirtualChannel::new(Clipboard::new(Text::default().backends()));
        let def = ironrdp_svc::make_channel_definition(&clip);
        assert_eq!(def.name.as_str(), Some("cliprdr"));
        assert_eq!(def.options.bits(), 0xc0a0_0000);
    }

    fn server(pdu: ClipboardPdu<'_>) -> Vec<u8> {
        ironrdp_core::encode_vec(&pdu).unwrap()
    }

    /// A clipboard whose channel went through its first handshake.
    fn ready(local: &Text) -> Clipboard {
        let mut clip = Clipboard::new(local.backends());
        let flags = ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES;
        clip.process(&server(ClipboardPdu::Capabilities(Capabilities::new(ClipboardProtocolVersion::V2, flags)))).unwrap();
        assert!(clip.process(&server(ClipboardPdu::MonitorReady)).unwrap().is_empty());
        handshake(&mut clip);
        clip
    }

    /// Capabilities (7), temporary directory (6), format list (2), then the server's answer.
    fn handshake(clip: &mut Clipboard) {
        let formats = [ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)];
        assert!(!clip.channel.is_ready());
        let sent: Vec<SvcMessage> = clip.channel.initiate_copy(&formats).unwrap().into();
        let types: Vec<u8> = sent.iter().map(|m| m.encode_unframed_pdu().unwrap()[0]).collect();
        assert_eq!(types, [7, 6, 2]);
        clip.process(&server(ClipboardPdu::FormatListResponse(FormatListResponse::Ok))).unwrap();
        assert!(clip.channel.is_ready());
    }

    #[test]
    fn every_monitor_ready_gets_a_whole_handshake() {
        let mut clip = ready(&Text::default());
        // The gateway switched to the target.
        assert!(clip.process(&server(ClipboardPdu::MonitorReady)).unwrap().is_empty());
        handshake(&mut clip);
    }

    #[test]
    fn a_request_the_previous_peer_left_unanswered_does_not_shift_later_answers() {
        let local = Text::default();
        let mut clip = ready(&local);
        // The first peer goes away without answering.
        clip.channel.initiate_paste(ClipboardFormatId::CF_UNICODETEXT).unwrap();
        clip.process(&server(ClipboardPdu::MonitorReady)).unwrap();
        handshake(&mut clip);

        let id = ClipboardFormatId::new(0xc0de);
        let files = ClipboardFormat::new(id).with_name(ClipboardFormatName::FILE_LIST);
        clip.process(&server(ClipboardPdu::FormatList(FormatList::new_unicode(&[files], true).unwrap()))).unwrap();
        clip.channel.initiate_paste(id).unwrap();
        let list = FormatDataResponse::new_file_list(&PackedFileList { files: Vec::new() }).unwrap();
        clip.process(&server(ClipboardPdu::FormatDataResponse(list))).unwrap();
        // The file list was not handed over as the text asked for first.
        assert!(local.pasted.lock().unwrap().is_empty());
    }

    #[test]
    fn a_paste_that_cannot_be_sent_is_answered() {
        let local = Text::default();
        let mut clip = Clipboard::new(local.backends());
        assert!(clip.channel.initiate_paste(ClipboardFormatId::CF_UNICODETEXT).is_err());
        clip.fail_paste();
        assert_eq!(*local.pasted.lock().unwrap(), [None]);
    }
}
