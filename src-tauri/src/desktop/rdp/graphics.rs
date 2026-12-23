//! Connection preferences sent at activation and codec names observed while
//! decoding. RDP picks the actual bitrate and can mix codecs within a frame.
use std::sync::Arc;

use ironrdp_core::{decode_cursor, ReadCursor};
use ironrdp_egfx::{
    client::{BitmapUpdate, GraphicsPipelineClient, GraphicsPipelineHandler},
    pdu::{CapabilitySet, Codec1Type, SolidFillPdu},
};
use ironrdp_pdu::{
    fast_path::{FastPathHeader, FastPathUpdatePdu, UpdateCode},
    gcc::ConnectionType,
    rdp::client_info::PerformanceFlags as Flags,
};
use nexterm_core::node::desktop::Quality;

use super::super::metrics::Metrics;
use crate::models::DesktopConfig;

#[derive(Clone, Copy)]
pub(super) struct Profile {
    pub network: ConnectionType,
    pub effects: Flags,
    pub lossy_bitmap: bool,
    pub prefer_420: bool,
}

impl Profile {
    pub fn from_desktop(desktop: &DesktopConfig) -> Self {
        let baseline = Self {
            network: ConnectionType::Lan,
            effects: Flags::default() - Flags::DISABLE_FULLWINDOWDRAG,
            lossy_bitmap: true,
            prefer_420: false,
        };
        // Node has an independent, live rate controller. Never limit the
        // negotiated graphics capabilities when switching its presets.
        if desktop.node_desktop {
            return baseline;
        }
        let reduced = Flags::DISABLE_WALLPAPER
            | Flags::DISABLE_FULLWINDOWDRAG
            | Flags::DISABLE_MENUANIMATIONS
            | Flags::DISABLE_CURSOR_SHADOW;
        match desktop.quality {
            Quality::Speed => Self {
                network: ConnectionType::BroadbandLow,
                effects: reduced,
                prefer_420: true,
                ..baseline
            },
            Quality::Quality => Self {
                network: ConnectionType::Lan,
                effects: Flags::ENABLE_FONT_SMOOTHING | Flags::ENABLE_DESKTOP_COMPOSITION,
                lossy_bitmap: false,
                ..baseline
            },
            Quality::Text => Self {
                network: ConnectionType::Wan,
                effects: reduced | Flags::ENABLE_FONT_SMOOTHING,
                lossy_bitmap: false,
                ..baseline
            },
            Quality::Auto | Quality::Custom => Self {
                // IronRDP's connector sets SUPPORT_NET_CHAR_AUTODETECT and
                // answers both connect-time and active-stage probes.
                network: ConnectionType::Autodetect,
                ..baseline
            },
        }
    }
}

struct DefaultCaps;
impl GraphicsPipelineHandler for DefaultCaps {}

struct GraphicsHandler {
    prefer_420: bool,
    metrics: Option<Arc<Metrics>>,
}

impl GraphicsHandler {
    fn record(&self, name: &str) {
        if let Some(metrics) = &self.metrics {
            metrics.set_codec(name);
        }
    }
}

impl GraphicsPipelineHandler for GraphicsHandler {
    fn capabilities(&self) -> Vec<CapabilitySet> {
        let mut caps = DefaultCaps.capabilities();
        if self.prefer_420 {
            // V10+ includes AVC444. V8.1 advertises AVC420 only; V8 remains
            // available when the decoder or server cannot do H.264.
            caps.retain(|c| matches!(c, CapabilitySet::V8_1 { .. } | CapabilitySet::V8 { .. }));
        }
        caps
    }

    fn on_bitmap_updated(&mut self, update: &BitmapUpdate) {
        if !update.data.is_empty() {
            self.record(bitmap_name(update.codec_id));
        }
    }

    fn on_solid_fill(&mut self, _: &SolidFillPdu) {
        self.record("RDPGFX SolidFill");
    }

    fn on_reset_graphics(&mut self, _: u32, _: u32) {
        if let Some(metrics) = &self.metrics {
            metrics.reset_graphics();
        }
    }

    fn on_close(&mut self) {
        self.record("");
    }
}

fn bitmap_name(codec: Codec1Type) -> &'static str {
    match codec {
        Codec1Type::Avc420 => "H.264 AVC420",
        Codec1Type::Avc444 => "H.264 AVC444",
        Codec1Type::Avc444v2 => "H.264 AVC444v2",
        Codec1Type::ClearCodec => "ClearCodec",
        Codec1Type::RemoteFx => "RemoteFX",
        Codec1Type::Planar => "RDPGFX Planar",
        Codec1Type::Alpha => "RDPGFX Alpha",
        // IronRDP also reports decoded RemoteFX Progressive tiles as
        // Uncompressed. Don't claim that these arrived raw on the wire.
        Codec1Type::Uncompressed => "RDPGFX",
    }
}

// ActiveStage drains the compositor after EndFrame. IronRDP filters AVC
// capability sets when the platform decoder cannot initialize.
pub(super) fn pipeline(prefer_420: bool, metrics: Option<Arc<Metrics>>) -> GraphicsPipelineClient {
    #[cfg(windows)]
    let decoder = nexterm_video::decoder();
    #[cfg(not(windows))]
    let decoder = None;
    GraphicsPipelineClient::new(
        Box::new(GraphicsHandler {
            prefer_420,
            metrics,
        }),
        decoder,
    )
}

/// The shared Node desktop sends full AVC420 pictures and separate lossless
/// updates. Keep ordinary RDP on its own decoder with AVC444 negotiation.
pub(super) fn node_pipeline(metrics: Option<Arc<Metrics>>) -> GraphicsPipelineClient {
    #[cfg(windows)]
    let decoder = nexterm_video::node_decoder();
    #[cfg(not(windows))]
    let decoder = None;
    GraphicsPipelineClient::new(
        Box::new(GraphicsHandler {
            prefer_420: true,
            metrics,
        }),
        decoder,
    )
}

/// Inspect only successful legacy graphics updates. The fast-path update
/// headers are outside the bulk compression. Do not decode pixels twice or
/// infer a codec from advertised capabilities or the requested colour depth.
pub(super) fn fast_path_label(frame: &[u8]) -> Option<&'static str> {
    let mut src = ReadCursor::new(frame);
    let header = decode_cursor::<FastPathHeader>(&mut src).ok()?;
    // The session decrypts Standard RDP updates internally. The original wire
    // payload is still encrypted and cannot be inspected for a codec name.
    if !header.flags.is_empty() || src.len() != header.data_length {
        return None;
    }
    let mut label = None;
    while !src.is_empty() {
        let update = decode_cursor::<FastPathUpdatePdu<'_>>(&mut src).ok()?;
        match update.update_code {
            UpdateCode::Bitmap => label = Some("RDP Bitmap"),
            UpdateCode::Orders => label = Some("RDP Orders"),
            UpdateCode::SurfaceCommands => label = Some("RDP Surface"),
            _ => {}
        }
    }
    label
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use ironrdp_core::encode_vec;
    use ironrdp_dvc::DvcProcessor;
    use ironrdp_egfx::{
        decode::{DecodedFrame, DecoderResult, H264Decoder, Yuv420Frame},
        pdu::{Avc420Region, CapabilitiesAdvertisePdu, Encoding},
        server::{self, GraphicsPipelineServer},
    };
    use ironrdp_pdu::fast_path::{EncryptionFlags, Fragmentation};

    use super::*;

    #[test]
    fn fast_path_classifies_the_update_envelope_without_decoding_pixels() -> Result<()> {
        for (code, expected) in [
            (UpdateCode::Bitmap, Some("RDP Bitmap")),
            (UpdateCode::SurfaceCommands, Some("RDP Surface")),
            (UpdateCode::Orders, Some("RDP Orders")),
            (UpdateCode::NewPointer, None),
        ] {
            let update = encode_vec(&FastPathUpdatePdu {
                fragmentation: Fragmentation::Single,
                update_code: code,
                compression_flags: None,
                compression_type: None,
                data: &[9; 183],
            })?;
            let mut raw = encode_vec(&FastPathHeader::new(EncryptionFlags::empty(), update.len()))?;
            raw.extend_from_slice(&update);
            assert_eq!(fast_path_label(&raw), expected);
            raw.pop();
            assert!(fast_path_label(&raw).is_none());
            let mut encrypted = encode_vec(&FastPathHeader::new(EncryptionFlags::ENCRYPTED, update.len()))?;
            encrypted.extend(update);
            assert!(fast_path_label(&encrypted).is_none());
        }
        Ok(())
    }

    struct Server;
    impl server::GraphicsPipelineHandler for Server {
        fn capabilities_advertise(&mut self, _: &CapabilitiesAdvertisePdu) {}
        fn on_ready(&mut self, _: &CapabilitySet) {}
    }

    // Make negotiation and update labelling deterministic without requiring
    // MF hardware in this protocol test. nexterm-video tests real decoding.
    struct Pixels;
    impl H264Decoder for Pixels {
        fn supports_yuv420(&self) -> bool {
            true
        }

        fn decode_yuv420(&mut self, _: &[u8]) -> DecoderResult<Yuv420Frame> {
            Yuv420Frame::new(
                64,
                64,
                vec![96; 4096],
                64,
                vec![100; 1024],
                vec![200; 1024],
                32,
            )
        }

        fn decode(&mut self, bytes: &[u8]) -> DecoderResult<DecodedFrame> {
            Ok(self.decode_yuv420(bytes)?.to_rgba())
        }
    }

    #[test]
    fn capabilities_are_preferences_metrics_follow_received_graphics() -> Result<()> {
        for (speed, avc) in [(true, true), (true, false), (false, true), (false, false)] {
            let metrics = Arc::new(Metrics::default());
            let mut client = GraphicsPipelineClient::new(
                Box::new(GraphicsHandler {
                    prefer_420: speed,
                    metrics: Some(metrics.clone()),
                }),
                if avc { Some(Box::new(Pixels)) } else { None },
            );
            let mut server = GraphicsPipelineServer::new(Box::new(Server));
            server.start(1)?;
            for pdu in client.start(1)? {
                for reply in server.process(1, &encode_vec(&*pdu)?)? {
                    client.process(1, &encode_vec(&*reply)?)?;
                }
            }
            assert!(
                metrics.codec().is_empty(),
                "capabilities are not a received codec"
            );
            assert_eq!(server.supports_avc420(), avc);
            assert_eq!(server.supports_avc444(), avc && !speed);
            if !avc {
                continue;
            }
            let surface = server.create_surface(64, 64).unwrap();
            assert!(server.map_surface_to_output(surface, 0, 0));
            let region = [Avc420Region::full_frame(64, 64, 22)];
            let stream = &[0, 0, 0, 1, 0x65, 1];
            for label in ["H.264 AVC420", "H.264 AVC444", "H.264 AVC444v2"] {
                match label {
                    "H.264 AVC420" => server.send_avc420_frame(surface, stream, &region, 0),
                    _ if speed => break,
                    "H.264 AVC444" => server.send_avc444_frame(
                        surface,
                        stream,
                        &region,
                        Some(stream),
                        Some(&region),
                        100,
                    ),
                    _ => server.send_avc444v2_frame(
                        surface,
                        Encoding::LUMA_AND_CHROMA,
                        stream,
                        &region,
                        Some(stream),
                        Some(&region),
                        200,
                    ),
                }
                .unwrap();
                for pdu in server.drain_output() {
                    for reply in client.process(1, &encode_vec(&*pdu)?)? {
                        server.process(1, &encode_vec(&*reply)?)?;
                    }
                }
                assert_eq!(metrics.codec(), label);
                assert_eq!(server.frames_in_flight(), 0);
            }
        }
        Ok(())
    }
}
