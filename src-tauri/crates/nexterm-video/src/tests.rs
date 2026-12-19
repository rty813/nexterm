use super::*;
use anyhow::{Context, Result};
use ironrdp_core::encode_vec;
use ironrdp_dvc::DvcProcessor;
use ironrdp_egfx::{
    avc444::{Avc444Layout, Yuv444Frame},
    client::{self, GraphicsPipelineClient},
    compositor::OutputUpdate,
    decode::H264Decoder,
    pdu::{annex_b_to_avc, Avc420Region, CapabilitiesAdvertisePdu, CapabilitySet, Encoding},
    server::{self, GraphicsPipelineServer},
};

// Some Windows Server CI images omit Media Foundation or the H.264
// transforms. Probe the OS separately: if a present transform fails to
// initialize or decode, the roundtrip tests must still fail.
fn system_codecs() -> Result<bool> {
    use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
    use windows::Win32::{
        Foundation::{CO_E_DLLNOTFOUND, REGDB_E_CLASSNOTREG},
        Media::MediaFoundation::{CLSID_MSH264DecoderMFT, CLSID_MSH264EncoderMFT, IMFTransform},
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
    };
    if unsafe { Library::load_with_flags("mfplat.dll", LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_err() {
        assert!(decoder().is_none());
        assert!(Encoder::new(320, 240, 30, 500, false).is_err());
        return Ok(false);
    }
    let worker = mf::Worker::new("rdp-codec-probe", |_| {
        for clsid in [CLSID_MSH264DecoderMFT, CLSID_MSH264EncoderMFT] {
            let mft: windows::core::Result<IMFTransform> =
                unsafe { CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER) };
            match mft {
                Err(e) if matches!(e.code(), REGDB_E_CLASSNOTREG | CO_E_DLLNOTFOUND) => {
                    return Ok(false)
                }
                Err(e) => return Err(e.into()),
                Ok(_) => {}
            }
        }
        Ok(true)
    })?;
    worker.call(|_, present| Ok(*present))
}

fn round_trip(prefer_hardware: bool) -> Result<()> {
    if !system_codecs()? {
        return Ok(());
    }
    let (w, h) = (640, 360);
    let mut enc = Encoder::new(w, h, 30, 1500, prefer_hardware)?;
    eprintln!("Initial backend {}", enc.name());
    let mut dec = decoder().context("missing Windows H.264 decoder")?;
    assert!(dec.supports_yuv420());
    for i in 0..12 {
        if i == 4 {
            enc.set_bitrate(500)?;
        }
        let val = if i % 2 == 0 { 220 } else { 30 };
        let bgra = vec![val; (w * h * 4) as usize];
        let key = i == 0 || i == 7;
        let packet = enc
            .encode(&bgra, (w * 4) as usize, key)?
            .context("missing packet")?;
        eprintln!("Frame {i}: {} {} bytes", enc.name(), packet.len());
        if key {
            dec.reset();
        }
        let packet = if i == 3 {
            annex_b_to_avc(&packet)
        } else {
            packet
        };
        let frame = dec.decode_yuv420(&packet)?;
        assert_eq!((frame.width(), frame.height()), (640, 368));
        let y = frame.luma_row(150).unwrap()[250];
        assert!(y.abs_diff(val) < 12, "frame {i} expected {val}, got {y}");
    }
    Ok(())
}

#[test]
fn software_roundtrip() -> Result<()> {
    round_trip(false)
}

#[test]
fn prefer_hardware_roundtrip() -> Result<()> {
    round_trip(true)
}

struct Handler;
impl client::GraphicsPipelineHandler for Handler {}
impl server::GraphicsPipelineHandler for Handler {
    fn capabilities_advertise(&mut self, _: &CapabilitiesAdvertisePdu) {}
    fn on_ready(&mut self, _: &CapabilitySet) {}
}

fn negotiate(avc: bool) -> Result<(GraphicsPipelineServer, GraphicsPipelineClient)> {
    let pair = negotiate_with(if avc { decoder() } else { None })?;
    assert_eq!(pair.0.supports_avc420(), avc);
    assert_eq!(pair.0.supports_avc444(), avc);
    Ok(pair)
}

fn negotiate_with(
    codec: Option<Box<dyn H264Decoder>>,
) -> Result<(GraphicsPipelineServer, GraphicsPipelineClient)> {
    let mut client = GraphicsPipelineClient::new(Box::new(Handler), codec);
    let mut server = GraphicsPipelineServer::new(Box::new(Handler));
    server.start(1)?;
    for pdu in client.start(1)? {
        for reply in server.process(1, &encode_vec(&*pdu)?)? {
            client.process(1, &encode_vec(&*reply)?)?;
        }
    }
    Ok((server, client))
}

fn exchange(
    server: &mut GraphicsPipelineServer,
    client: &mut GraphicsPipelineClient,
) -> Result<OutputUpdate> {
    for pdu in server.drain_output() {
        for reply in client.process(1, &encode_vec(&*pdu)?)? {
            server.process(1, &encode_vec(&*reply)?)?;
        }
    }
    assert_eq!(server.frames_in_flight(), 0);
    assert_eq!(client.dropped_updates(), 0);
    client.drain_output().pop().context("no EGFX update")
}

#[test]
fn node_negotiates_avc420_with_separate_lossless_updates_across_resets() -> Result<()> {
    if !system_codecs()? {
        return Ok(());
    }
    let mut direct = node_decoder().context("missing Node decoder")?;
    assert!(!direct.supports_yuv420());
    assert!(direct.decode(&[]).is_err());
    let (mut server, mut client) = negotiate_with(Some(direct))?;
    assert!(server.supports_avc420());
    assert!(!server.supports_avc444());
    assert!(matches!(
        client.negotiated_capabilities(),
        Some(CapabilitySet::V8_1 { .. })
    ));
    for (n, (w, h)) in [(322_u16, 186_u16), (640, 360), (640, 360)]
        .into_iter()
        .enumerate()
    {
        if n > 0 {
            server.resize(w, h);
        }
        let surface = server.create_surface(w, h).unwrap();
        assert!(server.map_surface_to_output(surface, 0, 0));
        let mut encoder = Encoder::new(w.into(), h.into(), 30, 4000, false)?;
        let regions = [Avc420Region::full_frame(w, h, 22)];
        let pixels = usize::from(w) * usize::from(h);
        let mut destination = None;
        for i in 0..2 {
            let bgra = if i == 0 {
                [23, 65, 222, 255]
            } else {
                [215, 122, 63, 255]
            };
            let packet = encoder
                .encode(&bgra.repeat(pixels), usize::from(w) * 4, i == 0)?
                .context("missing AVC420 packet")?;
            server
                .send_avc420_frame(surface, &packet, &regions, i * 33)
                .unwrap();
            let image = exchange(&mut server, &mut client)?;
            assert_eq!(client.take_output_reset(), (i == 0).then_some((w, h)));
            assert_eq!(image.data.len(), pixels * 4);
            for pixel in [0, pixels / 2, pixels - 1] {
                let expected = [bgra[2], bgra[1], bgra[0], 255];
                let actual = &image.data[pixel * 4..pixel * 4 + 4];
                assert!(actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) < 12));
            }
            destination = Some(image.region);
        }
        // MS-RDPEGFX ClearCodec composite payload: one 4-byte BGR run
        // covering the first 2 x 2 pixels, no glyph cache or sub-codecs.
        let mut destination = destination.unwrap();
        destination.right = 2;
        destination.bottom = 2;
        let tile = server::MixedTilePayload::ClearCodec {
            destination,
            bitmap_data: vec![
                0, n as u8, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 12, 35, 201, 4,
            ],
        };
        server.send_mixed_frame(surface, vec![tile], 66).unwrap();
        let update = exchange(&mut server, &mut client)?;
        assert_eq!(update.data, [201, 35, 12, 255].repeat(4));
    }
    Ok(())
}

/// Run with --release --ignored --nocapture. Time delivery of identical
/// H.264 packets through EGFX to the composited RGBA buffer. Encoding, IPC,
/// the network and WebView rendering are outside this measurement.
#[test]
#[ignore = "Windows MF 1080p decoder comparison, no wall-clock assertions in CI"]
fn compare_node_avc420_1080p() -> Result<()> {
    use std::time::Instant;

    if !system_codecs()? {
        eprintln!("Skipping comparison: Windows Media Foundation codecs unavailable");
        return Ok(());
    }
    let (w, h) = (1920_u16, 1080_u16);
    let mut encoder = Encoder::new(w.into(), h.into(), 30, 4000, false)?;
    let direct = node_decoder().context("missing Node decoder")?;
    let mut clients = [negotiate(true)?, negotiate_with(Some(direct))?];
    let surfaces = clients.each_mut().map(|(server, _)| {
        let surface = server.create_surface(w, h).unwrap();
        assert!(server.map_surface_to_output(surface, 0, 0));
        surface
    });
    let mut bgra = Vec::with_capacity(usize::from(w) * usize::from(h) * 4);
    for y in 0..h {
        for x in 0..w {
            bgra.extend_from_slice(&[x as u8, y as u8, (x ^ y) as u8, 255]);
        }
    }
    let mut times = [Vec::new(), Vec::new()];
    let regions = [Avc420Region::full_frame(w, h, 22)];
    for n in 0..68 {
        bgra.rotate_left(13 * 4);
        let packet = encoder
            .encode(&bgra, usize::from(w) * 4, n == 0)?
            .context("no packet")?;
        let mut reference: Option<Vec<u8>> = None;
        for k in [n % 2, 1 - n % 2] {
            let (server, client) = &mut clients[k];
            server
                .send_avc420_frame(surfaces[k], &packet, &regions, n as u32 * 33)
                .unwrap();
            let start = Instant::now();
            let image = exchange(server, client)?;
            if n >= 8 {
                times[k].push(start.elapsed().as_secs_f64() * 1000.);
            }
            assert_eq!(image.data.len(), bgra.len());
            if let Some(first) = &reference {
                assert!(first
                    .iter()
                    .zip(&image.data)
                    .all(|(a, b)| a.abs_diff(*b) <= 2));
            } else {
                reference = Some(image.data);
            }
        }
    }
    for (name, mut values) in ["planes", "direct"].into_iter().zip(times) {
        values.sort_by(f64::total_cmp);
        let n = values.len();
        eprintln!(
            "{name}: n={n}, mean={:.2} ms, p50={:.2} ms, p95={:.2} ms",
            values.iter().sum::<f64>() / n as f64,
            values[n / 2],
            values[n * 95 / 100 - 1],
        );
    }
    Ok(())
}

#[test]
fn no_decoder_disables_avc_negotiation() -> Result<()> {
    negotiate(false)?;
    Ok(())
}

#[test]
fn egfx_avc420_and_both_avc444_layouts() -> Result<()> {
    if !system_codecs()? {
        return Ok(());
    }
    const WIDTH: u16 = 322;
    const HEIGHT: u16 = 186;
    let (mut server, mut client) = negotiate(true)?;
    let surface = server.create_surface(WIDTH, HEIGHT).unwrap();
    assert!(server.map_surface_to_output(surface, 0, 0));
    let rects = [Avc420Region::new(0, 0, WIDTH, HEIGHT, 16, 90)];
    let mut encoder = Encoder::new(WIDTH.into(), HEIGHT.into(), 30, 5000, false)?;
    for (i, layout) in [None, Some(Avc444Layout::V1), Some(Avc444Layout::V2)]
        .into_iter()
        .enumerate()
    {
        let mut pixels = Vec::new();
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                // Pixel-width changes in chroma reveal swapped AVC444 views.
                let red = layout.is_none() || (x + y) % 2 == 0;
                pixels.extend_from_slice(if red {
                    &[220, 50, 50, 255]
                } else {
                    &[50, 50, 220, 255]
                });
            }
        }
        if let Some(layout) = layout {
            let source = Yuv444Frame::from_rgba(&pixels, WIDTH, HEIGHT).unwrap();
            let (primary, auxiliary) = source.split(layout)?;
            let main = encoder.encode_view(&primary)?;
            let aux = encoder.encode_view(&auxiliary)?;
            match layout {
                Avc444Layout::V1 => {
                    server.send_avc444_frame(surface, &main, &rects, Some(&aux), Some(&rects), 100)
                }
                Avc444Layout::V2 => server.send_avc444v2_frame(
                    surface,
                    Encoding::LUMA_AND_CHROMA,
                    &main,
                    &rects,
                    Some(&aux),
                    Some(&rects),
                    200,
                ),
            }
            .unwrap();
        } else {
            let mut bgra = pixels.clone();
            for p in bgra.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
            }
            let main = encoder
                .encode(&bgra, usize::from(WIDTH) * 4, true)?
                .unwrap();
            server.send_avc420_frame(surface, &main, &rects, 0).unwrap();
        }
        let result = &exchange(&mut server, &mut client)?.data;
        assert_eq!(result.len(), pixels.len(), "unpadded output {i}");
        let mae = result
            .iter()
            .zip(&pixels)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum::<u64>() as f64
            / result.len() as f64;
        assert!(mae < 12.0, "colour mismatch {i}: {mae}");
    }
    Ok(())
}

#[test]
fn rejected_sizes_and_stride_do_not_consume_frames() -> Result<()> {
    for (w, h, fps, kbps) in [
        (0, 100, 1, 10),
        (100, 9000, 1, 10),
        (100, 100, 0, 10),
        (100, 100, 1, 0),
    ] {
        assert!(Encoder::new(w, h, fps, kbps, false).is_err());
    }
    if !system_codecs()? {
        return Ok(());
    }
    let mut enc = Encoder::new(320, 240, 30, 500, false)?;
    let buf = vec![0; 320 * 240 * 4];
    assert!(enc.encode(&buf, usize::MAX, false).is_err());
    assert!(enc.encode(&buf, 320 * 4 - 1, false).is_err());
    assert!(enc.encode(&buf[1..], 320 * 4, false).is_err());
    assert!(enc.encode(&buf, 320 * 4, false)?.is_some());
    Ok(())
}

// Independent high-profile IDR. Recreate with FFmpeg:
// -f lavfi -i color=red:s=322x186:r=30 -frames:v 1 -c:v libx264 -preset veryfast
// -tune zerolatency -bf 0 -threads 1 -colorspace bt709 -bsf:v filter_units=remove_types=6 -f h264
#[test]
fn external_annex_b_sample_and_reset() -> Result<()> {
    if !system_codecs()? {
        return Ok(());
    }
    let packet = &[
        0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x0d, 0xac, 0xb4, 0x0a, 0x8c, 0xf1, 0x12, 0x60,
        0x2d, 0x40, 0x80, 0x80, 0x50, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0xc8,
        0xf1, 0x42, 0xaa, 0x00, 0x00, 0x00, 0x01, 0x68, 0xef, 0x0f, 0xcb, 0x00, 0x00, 0x01, 0x65,
        0x88, 0x84, 0x04, 0xbf, 0xe4, 0xff, 0x05, 0xe0, 0xfa, 0x81, 0x81, 0x69, 0xb6, 0xff, 0x6f,
        0xc8, 0xfb, 0x10, 0xbd, 0x1c, 0x5b, 0x7b, 0xd9, 0x2e, 0xb2, 0x0e, 0x95, 0xf8, 0xb6, 0x97,
        0x7e, 0x3a, 0xb7, 0xc8, 0x77, 0x2f, 0x63, 0xae, 0xe1, 0x00, 0x00, 0x37, 0xac, 0x97, 0x88,
        0x0c, 0xc5, 0x3c, 0xe4, 0x07, 0xd7, 0xac, 0x00, 0x2c, 0xe0, 0x00, 0x06, 0x58, 0x68, 0x8a,
        0x1a, 0x1c, 0xf8, 0xcb, 0x75, 0x1e, 0x61,
    ];
    let mut dec = decoder().context("missing Windows H.264 decoder")?;
    for bytes in [packet.as_slice().to_vec(), annex_b_to_avc(packet)] {
        let pic = dec.decode_yuv420(&bytes)?;
        eprintln!("external image size {}x{}", pic.width(), pic.height());
        assert!(pic.width() >= 322 && pic.height() >= 186);
        for (x, y) in [(0, 0), (161, 93), (321, 185)] {
            let actual = [
                pic.luma_row(y).unwrap()[x],
                pic.u_row(y / 2).unwrap()[x / 2],
                pic.v_row(y / 2).unwrap()[x / 2],
            ];
            for (a, e) in actual.into_iter().zip([62, 102, 239]) {
                assert!(a.abs_diff(e) < 4, "pixel {x},{y}: {actual:?}");
            }
        }
        dec.reset();
    }
    Ok(())
}

#[test]
fn worker_drops_thread_confined_state_before_returning() -> Result<()> {
    use std::{rc::Rc, sync::mpsc};
    if !system_codecs()? {
        return Ok(());
    }
    let (notify, rx) = mpsc::channel();
    struct Confined(Rc<mpsc::Sender<()>>);
    impl Drop for Confined {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    let worker = mf::Worker::new("rdp-test", move |_| Ok(Confined(Rc::new(notify))))?;
    drop(worker);
    rx.try_recv()
        .context("encoder dropped before worker state")?;
    Ok(())
}
