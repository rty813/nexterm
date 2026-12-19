//! Optional Windows render-device loopback. Never open a microphone or fall
//! back to uncompressed PCM. An unsupported output endpoint disables sound.
use std::{sync::Arc, time::Instant};

use anyhow::{ensure, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ironrdp_rdpsnd::{
    pdu::{AudioFormat, WaveFormat},
    server::{NegotiatedFormat, RdpsndError, RdpsndServerHandler, RdpsndServerMessage},
};
use ironrdp_server::{ServerEvent, ServerEventSender, SoundServerFactory};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use crate::{network::Meter, quality::audio_kbps, Gate};

mod volume;

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const PACKET_MS: usize = 40;
const SAMPLES: usize = RATE as usize * CHANNELS as usize * PACKET_MS / 1000;

// Match the shape advertised by ironrdp-rdpsnd-native's Opus sink.
const FORMAT: AudioFormat = AudioFormat {
    format: WaveFormat::OPUS,
    n_channels: CHANNELS,
    n_samples_per_sec: RATE,
    n_avg_bytes_per_sec: RATE * 4,
    n_block_align: 4,
    bits_per_sample: 16,
    data: None,
};

pub(crate) fn factory(gate: Arc<Gate>, meter: Arc<Meter>) -> Box<dyn SoundServerFactory> {
    Box::new(Factory {
        gate,
        meter,
        sender: None,
    })
}

struct Factory {
    gate: Arc<Gate>,
    meter: Arc<Meter>,
    sender: Option<UnboundedSender<ServerEvent>>,
}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        self.sender = Some(sender);
    }
}

impl SoundServerFactory for Factory {
    fn build_backend(&self) -> Box<dyn RdpsndServerHandler> {
        Box::new(Backend {
            gate: self.gate.clone(),
            meter: self.meter.clone(),
            sender: self.sender.clone(),
            stream: None,
            volume: None,
        })
    }
}

struct Backend {
    gate: Arc<Gate>,
    meter: Arc<Meter>,
    sender: Option<UnboundedSender<ServerEvent>>,
    stream: Option<cpal::Stream>,
    volume: Option<volume::Monitor>,
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node audio")
            .field("playing", &self.stream.is_some())
            .finish()
    }
}

impl RdpsndServerHandler for Backend {
    fn get_formats(&self) -> &[AudioFormat] {
        std::slice::from_ref(&FORMAT)
    }

    fn choose_format<'a>(
        &mut self,
        common: &'a [NegotiatedFormat],
    ) -> Option<&'a NegotiatedFormat> {
        common
            .iter()
            .find(|f| f.format().matches_for_negotiation(&FORMAT))
    }

    fn start(&mut self, _: &NegotiatedFormat) -> Result<(), Box<dyn RdpsndError>> {
        self.open()
            .map_err(|e| Box::new(std::io::Error::other(e)) as Box<dyn RdpsndError>)
    }

    fn stop(&mut self) {
        self.stream = None;
        self.volume = None;
    }
}

impl Backend {
    fn open(&mut self) -> Result<()> {
        ensure!(self.gate.allowed(), "desktop not active");
        let sender = self.sender.clone().context("missing sound channel")?;
        let mut pump = Pump::new(sender, self.meter.clone())?;
        #[cfg(test)]
        if self.gate.synthetic {
            // Handshake tests use a generated tone, sent over the real SVC.
            let tone = (0..SAMPLES)
                .map(|i| (i as f32 * 0.04).sin() * 0.4)
                .collect::<Vec<_>>();
            pump.consume(&tone);
            return Ok(());
        }
        ensure!(
            !self.gate.synthetic,
            "test sources cannot open system audio"
        );
        // On WASAPI, opening the *output* endpoint as input selects loopback.
        // Using default_input_device here would select the microphone.
        let device = cpal::default_host()
            .default_output_device()
            .context("no sound endpoint")?;
        let volume = volume::Monitor::start(&device)?;
        let level = volume.level.clone();
        let config = cpal::StreamConfig {
            sample_rate: RATE,
            channels: CHANNELS,
            buffer_size: cpal::BufferSize::Default,
        };
        let gate = self.gate.clone();
        let stream = device.build_input_stream(
            &config,
            move |samples: &[f32], info| {
                pump.capture(gate.media_epoch(), info.timestamp(), samples, level.read());
            },
            |_| {},
            None,
        )?;
        stream.play()?;
        self.stream = Some(stream);
        self.volume = Some(volume);
        Ok(())
    }
}

struct Pump {
    sender: UnboundedSender<ServerEvent>,
    meter: Arc<Meter>,
    kbps: u32,
    fence: Option<oneshot::Receiver<Option<std::net::SocketAddr>>>,
    encoder: opus2::Encoder,
    epoch: Instant,
    active: Option<(u64, cpal::StreamInstant)>,
    samples: Vec<f32>,
    quiet: u8,
}

impl Pump {
    fn encoder(kbps: u32) -> Result<opus2::Encoder> {
        let mut encoder =
            opus2::Encoder::new(RATE, opus2::Channels::Stereo, opus2::Application::Audio)?;
        encoder.set_bitrate(opus2::Bitrate::Bits(kbps as i32 * 1_000))?;
        encoder.set_vbr(false)?;
        Ok(encoder)
    }

    fn new(sender: UnboundedSender<ServerEvent>, meter: Arc<Meter>) -> Result<Self> {
        let kbps = audio_kbps(meter.max_kbps.load(std::sync::atomic::Ordering::Relaxed));
        Ok(Self {
            sender,
            meter,
            kbps,
            fence: None,
            encoder: Self::encoder(kbps)?,
            epoch: Instant::now(),
            active: None,
            samples: Vec::with_capacity(SAMPLES),
            quiet: 0,
        })
    }

    fn capture(
        &mut self,
        media_epoch: Option<u64>,
        timestamp: cpal::InputStreamTimestamp,
        data: &[f32],
        level: f32,
    ) {
        let Some(epoch) = media_epoch else {
            self.active = None;
            self.samples.clear();
            return;
        };
        // A quiet endpoint might not produce any callbacks during a lock.
        // Drop the partial packet and Opus history even for that case.
        let floor = match self.active {
            Some((prior, floor)) if prior == epoch => floor,
            _ => {
                self.samples.clear();
                self.quiet = 0;
                // Resetting libopus alone can still produce different first
                // packets depending on the last pre-lock signal.
                if epoch != 0 {
                    let Ok(encoder) = Self::encoder(self.kbps) else {
                        self.active = None;
                        return;
                    };
                    self.encoder = encoder;
                }
                self.active = Some((epoch, timestamp.callback));
                timestamp.callback
            }
        };
        // WASAPI can deliver older samples in multiple queued callbacks.
        // Both timestamps use the same device clock. Only accept buffers
        // that started after this desktop became available to the pump.
        if timestamp.capture >= floor {
            self.consume_at_level(data, level);
        }
    }

    #[cfg(test)]
    fn consume(&mut self, data: &[f32]) {
        self.consume_at_level(data, 1.0);
    }

    fn consume_at_level(&mut self, mut data: &[f32], level: f32) {
        while !data.is_empty() {
            let count = data.len().min(SAMPLES - self.samples.len());
            if level == 0.0 {
                self.samples.resize(self.samples.len() + count, 0.0);
            } else if level == 1.0 {
                self.samples.extend_from_slice(&data[..count]);
            } else {
                self.samples
                    .extend(data[..count].iter().map(|sample| sample * level));
            }
            data = &data[count..];
            if self.samples.len() == SAMPLES {
                self.write();
                self.samples.clear();
            }
        }
    }

    fn write(&mut self) {
        if self.samples.iter().all(|v| v.abs() < 0.00001) {
            self.quiet = self.quiet.saturating_add(1);
            if self.quiet > 3 {
                return;
            }
        } else {
            self.quiet = 0;
        }
        // Never feed an unbounded queue while RDP waits on the link.
        if self.sender.is_closed() {
            return;
        }
        if let Some(done) = &mut self.fence {
            if matches!(done.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
                return;
            }
        }
        let kbps = audio_kbps(
            self.meter
                .max_kbps
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        if kbps != self.kbps {
            if self
                .encoder
                .set_bitrate(opus2::Bitrate::Bits(kbps as i32 * 1_000))
                .is_err()
            {
                return;
            }
            self.kbps = kbps;
        }
        let Ok(payload) = self.encoder.encode_vec_float(&self.samples, 512) else {
            return;
        };
        let timestamp = self.epoch.elapsed().as_millis() as u32;
        let _ = self
            .sender
            .send(ServerEvent::Rdpsnd(RdpsndServerMessage::Wave(
                payload, timestamp,
            )));
        let (ack, done) = oneshot::channel();
        let _ = self.sender.send(ServerEvent::GetLocalAddr(ack));
        self.fence = Some(done);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ironrdp_rdpsnd::{
        client::RdpsndClientHandler,
        pdu::{PitchPdu, VolumePdu},
    };
    use std::{
        borrow::Cow,
        sync::atomic::{AtomicBool, Ordering},
    };

    #[derive(Debug, Default, Clone)]
    pub(crate) struct Receiver(pub Arc<AtomicBool>);

    impl RdpsndClientHandler for Receiver {
        fn get_formats(&self) -> &[AudioFormat] {
            std::slice::from_ref(&FORMAT)
        }
        fn wave(&mut self, format: &AudioFormat, _: u32, data: Cow<'_, [u8]>) {
            assert_eq!(format.format, WaveFormat::OPUS);
            let mut decoder = opus2::Decoder::new(RATE, opus2::Channels::Stereo).unwrap();
            let mut samples = [0f32; SAMPLES];
            let frames = decoder.decode_float(&data, &mut samples, false).unwrap();
            assert_eq!(frames, SAMPLES / 2);
            assert!(samples.iter().any(|v| v.abs() > 0.05));
            self.0.store(true, Ordering::Release);
        }
        fn set_volume(&mut self, _: VolumePdu) {}
        fn set_pitch(&mut self, _: PitchPdu) {}
        fn close(&mut self) {}
    }

    #[test]
    fn system_volume_and_mute_reach_the_opus_stream() {
        let source: Vec<_> = (0..SAMPLES)
            .map(|i| (i as f32 * 0.04).sin() * 0.4)
            .collect();
        let rms = |gain| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut pump = Pump::new(tx, Arc::new(Meter::new(0))).unwrap();
            pump.consume_at_level(&source, gain);
            let ServerEvent::Rdpsnd(RdpsndServerMessage::Wave(packet, _)) = rx.try_recv().unwrap()
            else {
                panic!("missing Opus packet");
            };
            let mut decoder = opus2::Decoder::new(RATE, opus2::Channels::Stereo).unwrap();
            let mut pcm = [0f32; SAMPLES];
            assert_eq!(
                decoder.decode_float(&packet, &mut pcm, false).unwrap(),
                SAMPLES / 2
            );
            (pcm.iter().map(|v| v * v).sum::<f32>() / SAMPLES as f32).sqrt()
        };
        let full = rms(1.0);
        assert!(full > 0.15);
        assert!((0.30..0.52).contains(&(rms(0.4) / full)));
        assert!(rms(0.0) < 0.0001);
    }

    #[test]
    fn lock_discards_partial_packets_device_backlog_and_opus_history() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut pump = Pump::new(tx, Arc::new(Meter::new(0))).unwrap();
        let timestamp = |capture, callback| cpal::InputStreamTimestamp {
            capture: cpal::StreamInstant::new(capture, 0),
            callback: cpal::StreamInstant::new(callback, 0),
        };
        let tone = [0.4; SAMPLES];
        let silence = [0.0; SAMPLES];
        pump.capture(Some(0), timestamp(1, 1), &tone, 1.0);
        assert!(matches!(rx.try_recv().unwrap(), ServerEvent::Rdpsnd(_)));
        let ServerEvent::GetLocalAddr(reply) = rx.try_recv().unwrap() else {
            panic!("missing audio fence");
        };
        let _ = reply.send(None);
        pump.capture(Some(0), timestamp(2, 2), &tone[..120], 1.0);
        assert_eq!(pump.samples.len(), 120);
        // No callback while locked, followed by two delayed WASAPI packets.
        pump.capture(Some(2), timestamp(3, 5), &tone, 1.0);
        pump.capture(Some(2), timestamp(4, 6), &tone, 1.0);
        assert!(pump.samples.is_empty() && rx.is_empty());
        pump.capture(Some(2), timestamp(6, 7), &silence, 1.0);
        let ServerEvent::Rdpsnd(RdpsndServerMessage::Wave(packet, _)) = rx.try_recv().unwrap()
        else {
            panic!("missing resumed audio");
        };
        // A lossy decoder can produce a non-zero noise floor on silence.
        // Compare with a fresh encoder using exactly the same settings.
        let (tx, mut baseline) = tokio::sync::mpsc::unbounded_channel();
        let mut clean = Pump::new(tx, Arc::new(Meter::new(0))).unwrap();
        clean.consume(&silence);
        let ServerEvent::Rdpsnd(RdpsndServerMessage::Wave(expected, _)) =
            baseline.try_recv().unwrap()
        else {
            panic!("missing baseline audio");
        };
        assert_eq!(packet, expected);
        let _ = rx.try_recv().unwrap();
        pump.capture(Some(2), timestamp(7, 7), &tone[..200], 1.0);
        pump.capture(None, timestamp(8, 8), &tone, 1.0);
        assert!(pump.samples.is_empty() && rx.is_empty());
    }

    #[test]
    fn bounded_silent_gate_and_frame_size() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let meter = Arc::new(Meter::new(0));
        let mut pump = Pump::new(tx, meter.clone()).unwrap();
        for n in 0..10 {
            pump.consume(&[0.0; SAMPLES / 2]);
            pump.consume(&[0.0; SAMPLES / 2]);
            if n < 3 {
                let ServerEvent::Rdpsnd(RdpsndServerMessage::Wave(packet, _)) =
                    rx.try_recv().unwrap()
                else {
                    panic!()
                };
                assert_eq!(packet.len(), 240);
                let ServerEvent::GetLocalAddr(reply) = rx.try_recv().unwrap() else {
                    panic!()
                };
                let _ = reply.send(None);
            }
            assert!(rx.try_recv().is_err());
        }
        meter.max_kbps.store(64, Ordering::Relaxed);
        for _ in 0..5 {
            pump.consume(&[0.02; SAMPLES]);
        }
        assert_eq!(rx.len(), 2);
        let ServerEvent::Rdpsnd(RdpsndServerMessage::Wave(packet, _)) = rx.try_recv().unwrap()
        else {
            panic!()
        };
        assert_eq!(packet.len(), 60);
    }
}
