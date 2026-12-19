use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use ironrdp_egfx::pdu::{avc_to_annex_b, is_avc_format};
use windows::{
    core::{Interface, GUID},
    Win32::{
        Media::MediaFoundation::*,
        System::{
            Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
            Variant::VARIANT,
        },
    },
};
use yuv::{BufferStoreMut, YuvBiPlanarImageMut, YuvConversionMode, YuvRange, YuvStandardMatrix};

use crate::mf::{self, Media, Output, Worker};

#[derive(Clone, Copy)]
struct Format {
    width: u32,
    height: u32,
    fps: u32,
    kbps: u32,
}

/// The Microsoft software MFT accepts mean bitrate changes in CBR mode but
/// some Windows versions keep using the initial quantizer limits. In quality
/// mode its per-picture QP control is effective. Use the actual compressed
/// bytes as feedback, leaving transport pacing to the desktop host.
struct SoftwareRate {
    bytes_per_picture: f64,
    nominal: f64,
    qp: f64,
}

impl SoftwareRate {
    fn new(format: Format) -> Self {
        let mut rate = Self {
            bytes_per_picture: 0.,
            nominal: 0.,
            qp: 0.,
        };
        rate.update(format);
        rate
    }

    fn update(&mut self, format: Format) {
        // Tune the initial QP to 36 at ~1.8 Mbps, 1080p30. Six QP steps
        // approximately halve the bit cost. Keep the feedback correction
        // when the controller changes target, without resetting references.
        let old = self.nominal;
        self.bytes_per_picture = (f64::from(format.kbps) * 125. / f64::from(format.fps)).max(1.);
        let bytes_per_pixel = self.bytes_per_picture / f64::from(format.width * format.height);
        self.nominal = (36. + 6. * (0.0036 / bytes_per_pixel).log2()).clamp(18., 51.);
        self.qp = (self.qp + self.nominal - old).clamp(18., 51.);
    }

    fn quantizer(&self, key: bool) -> u64 {
        // An unconstrained first picture of a detailed desktop can be
        // hundreds of kilobytes. The following P pictures restore detail.
        let value = if key {
            (self.nominal + 12.).clamp(24., 51.)
        } else {
            self.qp
        };
        value.round() as u64
    }

    fn observe(&mut self, bytes: usize) {
        let factor = (bytes as f64 / self.bytes_per_picture).clamp(0.1, 10.);
        if !(0.85..=1.15).contains(&factor) {
            // Back off sooner than we increase quality, avoiding a large
            // burst when an idle desktop starts moving again.
            self.qp = (self.qp + (1.5 * factor.log2()).clamp(-1.5, 3.)).clamp(18., 51.);
        }
    }
}

impl Format {
    fn new(width: u32, height: u32, fps: u32, kbps: u32) -> Result<Self> {
        ensure!(
            (1..=8192).contains(&width) && (1..=8192).contains(&height),
            "invalid encoder dimensions"
        );
        ensure!((1..=120).contains(&fps), "invalid encoder frame rate");
        ensure!((1..=100_000).contains(&kbps), "invalid encoder bitrate");
        Ok(Self {
            width,
            height,
            fps,
            kbps,
        })
    }

    fn padded(self) -> (u32, u32) {
        (
            self.width.next_multiple_of(16),
            self.height.next_multiple_of(16),
        )
    }

    fn nv12(self, bgra: &[u8], stride: usize, out: &mut Vec<u8>) -> Result<()> {
        let (w, h) = self.padded();
        let stride = u32::try_from(stride)?;
        let len = usize::try_from(u64::from(self.height) * u64::from(stride))?;
        ensure!(
            stride >= self.width * 4 && bgra.len() >= len,
            "invalid BGRA stride or buffer length"
        );
        let pitch = w as usize;
        let height = self.height as usize;
        let luma = (w * h) as usize;
        out.resize(luma + luma / 2, 0);
        let (y, uv) = out.split_at_mut(luma);
        // RDP's conversion uses full-range BT.709, including the 0 and 255
        // endpoints. The converter finds an odd last row via the remainder
        // of the slice, so exclude padding rows in both source and target.
        yuv::bgra_to_yuv_nv12(
            &mut YuvBiPlanarImageMut {
                width: self.width,
                height: self.height,
                y_plane: BufferStoreMut::Borrowed(&mut y[..pitch * height]),
                y_stride: w,
                uv_plane: BufferStoreMut::Borrowed(&mut uv[..pitch * height.div_ceil(2)]),
                uv_stride: w,
            },
            &bgra[..len],
            stride,
            YuvRange::Full,
            YuvStandardMatrix::Bt709,
            YuvConversionMode::Balanced,
        )?;
        // Repeat edge pixels, keeping the coded padding outside the desktop
        // from bleeding a black or coloured line into the last row/column.
        let width = self.width as usize;
        if width < pitch {
            for row in y.chunks_exact_mut(pitch).take(height) {
                let last = row[width - 1];
                row[width..].fill(last);
            }
            let pairs = width.next_multiple_of(2);
            for row in uv.chunks_exact_mut(pitch).take(height.div_ceil(2)) {
                let pair = [row[pairs - 2], row[pairs - 1]];
                row[pairs..].as_chunks_mut::<2>().0.fill(pair);
            }
        }
        for (plane, n) in [(y, height), (uv, height.div_ceil(2))] {
            for row in n..plane.len() / pitch {
                plane.copy_within((n - 1) * pitch..n * pitch, row * pitch);
            }
        }
        Ok(())
    }

    fn media_type(self, media: &Media, subtype: &GUID) -> Result<IMFMediaType> {
        let ty = media.video_type(subtype)?;
        let (w, h) = self.padded();
        let pair = |a: u32, b: u32| (u64::from(a) << 32) | u64::from(b);
        unsafe {
            ty.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
            ty.SetUINT64(&MF_MT_FRAME_RATE, pair(self.fps, 1))?;
            ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            ty.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            ty.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
            if *subtype == MFVideoFormat_H264 {
                ty.SetUINT32(&MF_MT_AVG_BITRATE, self.kbps * 1000)?;
                ty.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
            } else {
                ty.SetUINT32(&MF_MT_DEFAULT_STRIDE, w)?;
                ty.SetUINT32(&MF_MT_SAMPLE_SIZE, w * h * 3 / 2)?;
                ty.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)?;
            }
        }
        Ok(ty)
    }
}

/// H.264 encoder for a single EGFX surface. The encoder negotiates a Windows
/// hardware MFT first if requested. An unusable device falls back to Microsoft's
/// synchronous software MFT and starts a fresh bitstream with a key frame.
pub struct Encoder {
    worker: Worker<Transform>,
    format: Format,
    nv12: Vec<u8>,
    hardware: bool,
}

impl Encoder {
    pub fn new(width: u32, height: u32, fps: u32, kbps: u32, hardware: bool) -> Result<Self> {
        let format = Format::new(width, height, fps, kbps)?;
        let worker = Worker::new("rdp-avc-encoder", move |mf| {
            Transform::create(mf, format, hardware)
        })?;
        let hardware = worker.call(|_, state| Ok(state.hardware()))?;
        Ok(Self {
            worker,
            format,
            nv12: Vec::new(),
            hardware,
        })
    }

    pub fn is_hardware(&self) -> bool {
        self.hardware
    }

    pub fn name(&self) -> &'static str {
        if self.hardware {
            "H.264 (MF hardware)"
        } else {
            "H.264 (MF software)"
        }
    }

    pub fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        ensure!((1..=100_000).contains(&kbps), "invalid encoder bitrate");
        if self.format.kbps != kbps {
            let config = Format {
                kbps,
                ..self.format
            };
            self.hardware = self.worker.call(move |mf, state| {
                if let Some(rate) = &mut state.software_rate {
                    rate.update(config);
                } else if state
                    .set(&CODECAPI_AVEncCommonMeanBitRate, kbps * 1000)
                    .is_err()
                {
                    // Older MFTs cannot be reconfigured once streaming.
                    *state = Transform::create(mf, config, state.hardware())?;
                }
                Ok(state.hardware())
            })?;
            self.format = config;
        }
        Ok(())
    }

    /// Converts the visible BGRA rows, padding to 16x16 for H.264. The wire
    /// surface / destination rectangle keeps the original unpadded size.
    pub fn encode(
        &mut self,
        bgra: &[u8],
        stride: usize,
        force_idr: bool,
    ) -> Result<Option<Vec<u8>>> {
        self.format.nv12(bgra, stride, &mut self.nv12)?;
        self.submit(force_idr)
    }

    fn submit(&mut self, force_idr: bool) -> Result<Option<Vec<u8>>> {
        let frame = std::mem::take(&mut self.nv12);
        let config = self.format;
        let (frame, packet, hw) = self.worker.call(move |mf, state| {
            let result = state.encode(mf, &frame, force_idr);
            let packet = match result {
                Ok(data) => data,
                Err(_) if state.hardware() => {
                    *state = Transform::create(mf, config, false)?;
                    state.encode(mf, &frame, false)?
                }
                Err(e) => return Err(e),
            };
            Ok((frame, packet, state.hardware()))
        })?;
        self.nv12 = frame;
        self.hardware = hw;
        Ok(packet)
    }

    #[cfg(test)]
    pub(crate) fn encode_view(
        &mut self,
        view: &ironrdp_egfx::decode::Yuv420Frame,
    ) -> Result<Vec<u8>> {
        assert_eq!(
            self.format.padded(),
            (u32::from(view.width()), u32::from(view.height()))
        );
        self.nv12.clear();
        for row in 0..usize::from(view.height()) {
            self.nv12.extend_from_slice(view.luma_row(row).unwrap());
        }
        for row in 0..usize::from(view.height()) / 2 {
            for (u, v) in view
                .u_row(row)
                .unwrap()
                .iter()
                .zip(view.v_row(row).unwrap())
            {
                self.nv12.extend_from_slice(&[*u, *v]);
            }
        }
        self.submit(false)?.context("no encoded AVC444 view")
    }
}

struct Device(IMFActivate);
impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ShutdownObject();
        }
    }
}

struct Transform {
    mft: IMFTransform,
    codec: ICodecAPI,
    events: Option<IMFMediaEventGenerator>,
    device: Option<Device>,
    requests: usize,
    duration: i64,
    time: i64,
    headers: Vec<u8>,
    software_rate: Option<SoftwareRate>,
}

impl Drop for Transform {
    fn drop(&mut self) {
        mf::end(&self.mft);
    }
}

impl Transform {
    fn create(media: &Media, config: Format, prefer_hardware: bool) -> Result<Self> {
        if prefer_hardware {
            for dev in media.hardware_encoders().unwrap_or_default() {
                let device = Device(dev);
                if let Ok(transform) = unsafe { device.0.ActivateObject::<IMFTransform>() } {
                    if let Ok(state) = Self::init(media, config, transform, Some(device)) {
                        return Ok(state);
                    }
                }
            }
        }
        let mft = unsafe { CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)? };
        Self::init(media, config, mft, None)
    }

    fn set(&self, key: &GUID, value: impl Into<VARIANT>) -> windows::core::Result<()> {
        unsafe { self.codec.SetValue(key, &value.into()) }
    }

    fn init(mf: &Media, config: Format, mft: IMFTransform, device: Option<Device>) -> Result<Self> {
        let mut events = None;
        unsafe {
            if let Ok(attr) = mft.GetAttributes() {
                if attr.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attr.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                    events = Some(mft.cast()?);
                }
                let _ = attr.SetUINT32(&MF_LOW_LATENCY, 1);
            }
        }
        let codec = mft.cast()?;
        let mut state = Self {
            mft,
            codec,
            events,
            device,
            requests: 0,
            duration: 10_000_000 / i64::from(config.fps),
            time: 0,
            headers: Vec::new(),
            software_rate: None,
        };
        // MFT vendors implement different subsets of the optional controls.
        // Set the mandatory bitrate on the media type as well.
        let _ = state
            .set(&CODECAPI_AVLowLatencyMode, true)
            .or_else(|_| state.set(&CODECAPI_AVLowLatencyMode, 1u32));
        if !state.hardware() {
            let rate = SoftwareRate::new(config);
            if state
                .set(
                    &CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_Quality.0 as u32,
                )
                .is_ok()
                && state
                    .set(&CODECAPI_AVEncVideoEncodeQP, rate.quantizer(true))
                    .is_ok()
            {
                state.software_rate = Some(rate);
            }
        }
        if state.software_rate.is_none() {
            let _ = state.set(
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_CBR.0 as u32,
            );
        }
        let _ = state.set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0u32);
        // The ordered RDP stream does not discard submitted pictures. A
        // periodic IDR can land during the last static refinement, replacing
        // crisp text with a lower-quality picture indefinitely. Prefer an
        // long GOP and request an IDR explicitly on resynchronization. The
        // Microsoft software MFT misbehaves with a UINT_MAX GOP in CBR mode.
        let gop = if state.hardware() {
            u32::MAX
        } else {
            u32::from(u16::MAX)
        };
        let _ = state.set(&CODECAPI_AVEncMPVGOPSize, gop);
        let _ = state.set(&CODECAPI_AVEncCommonQualityVsSpeed, 80u32);
        let _ = state.set(&CODECAPI_AVEncCommonMeanBitRate, config.kbps * 1000);
        if state.hardware() {
            // A vendor default VBV can spend several seconds of bandwidth
            // on a single text-heavy desktop IDR. Request ~320 ms of CBR
            // buffering. This is only a hint, pacing still uses actual bytes.
            let _ = state.set(&CODECAPI_AVEncCommonBufferSize, config.kbps * 40);
        }
        let output = config.media_type(mf, &MFVideoFormat_H264)?;
        let input = config.media_type(mf, &MFVideoFormat_NV12)?;
        unsafe {
            state
                .mft
                .SetOutputType(0, &output, 0)
                .context("H.264 output format")?;
            state
                .mft
                .SetInputType(0, &input, 0)
                .context("NV12 input format")?;
        }
        mf::begin(&state.mft)?;
        Ok(state)
    }

    fn hardware(&self) -> bool {
        self.device.is_some()
    }

    // Only asynchronous MFTs issue NeedInput / HaveOutput events. Each
    // NeedInput grants one credit, including those received while waiting
    // for the previous output. Never wait indefinitely for a driver.
    fn wait(&mut self, need_input: bool) -> Result<()> {
        let Some(events) = self.events.as_ref() else {
            return Ok(());
        };
        let start = Instant::now();
        loop {
            if need_input && self.requests > 0 {
                self.requests -= 1;
                return Ok(());
            }
            ensure!(
                start.elapsed() < Duration::from_secs(1),
                "MFT event timeout"
            );
            unsafe {
                let event = match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(event) => event,
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                };
                event.GetStatus()?.ok()?;
                let kind = event.GetType()? as i32;
                if kind == METransformNeedInput.0 {
                    self.requests += 1;
                } else if kind == METransformHaveOutput.0 {
                    ensure!(!need_input, "MFT produced an unexpected extra frame");
                    return Ok(());
                } else if kind == MEError.0 {
                    bail!("hardware encoder reported an error");
                }
            }
        }
    }

    fn encode(&mut self, mf: &Media, nv12: &[u8], force_idr: bool) -> Result<Option<Vec<u8>>> {
        self.wait(true)?;
        let key = self.headers.is_empty() || force_idr;
        if let Some(rate) = &self.software_rate {
            self.set(&CODECAPI_AVEncVideoEncodeQP, rate.quantizer(key))?;
        }
        if force_idr && self.time > 0 {
            self.set(&CODECAPI_AVEncVideoForceKeyFrame, 1u32)?;
        }
        let sample = mf.input(nv12, self.time, self.duration)?;
        unsafe {
            self.mft
                .ProcessInput(0, &sample, 0)
                .context("submitting NV12 frame")?;
        }
        self.time += self.duration;
        self.wait(false)?;
        let output = match mf.output(&self.mft)? {
            Output::Pending => return Ok(None),
            Output::Changed => bail!("encoder changed output format"),
            Output::Sample(sample) => sample,
        };
        let mut data = mf::read(&output, |bytes| {
            Ok(if is_avc_format(bytes) {
                avc_to_annex_b(bytes)
            } else {
                bytes.to_vec()
            })
        })?;
        ensure!(
            data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]),
            "non-Annex-B encoder output"
        );
        if key {
            let (sps, pps, idr) = parameter_sets(&data);
            ensure!(idr, "encoder did not provide the requested IDR");
            if let (Some(sps), Some(pps)) = (sps, pps) {
                self.headers.clear();
                self.headers.extend_from_slice(sps);
                self.headers.extend_from_slice(pps);
            } else {
                ensure!(!self.headers.is_empty(), "no SPS/PPS in first frame");
                data.splice(0..0, self.headers.iter().copied());
            }
        } else if let Some(rate) = &mut self.software_rate {
            rate.observe(data.len());
        }
        Ok(Some(data))
    }
}

/// Extract the parameter sets with their start codes from an Annex B IDR.
fn parameter_sets(data: &[u8]) -> (Option<&[u8]>, Option<&[u8]>, bool) {
    let (mut sps, mut pps, mut idr) = (None, None, false);
    let mut previous = None;
    for (offset, code) in data.windows(4).enumerate() {
        if code[..3] != [0, 0, 1] {
            continue;
        }
        let start = if offset > 0 && data[offset - 1] == 0 {
            offset - 1
        } else {
            offset
        };
        if let Some((at, kind)) = previous {
            if kind == 7 {
                sps = Some(&data[at..start]);
            }
            if kind == 8 {
                pps = Some(&data[at..start]);
            }
        }
        let kind = code[3] & 31;
        if kind == 5 {
            idr = true;
            break;
        }
        previous = Some((start, kind));
    }
    (sps, pps, idr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_rate_tracks_target_and_clamps_outliers() {
        let base = Format::new(1920, 1080, 30, 1800).unwrap();
        let mut rate = SoftwareRate::new(base);
        let normal = rate.quantizer(false);
        assert!(rate.quantizer(true) > normal);
        rate.observe(7500);
        assert_eq!(rate.quantizer(false), normal);
        rate.observe(30_000);
        assert!(rate.quantizer(false) > normal);
        rate.update(Format { kbps: 7200, ..base });
        assert!(rate.quantizer(false) < normal);
        for _ in 0..100 {
            rate.observe(0);
        }
        assert_eq!(rate.quantizer(false), 18);
        for _ in 0..100 {
            rate.observe(1_000_000);
        }
        assert_eq!(rate.quantizer(false), 51);
    }

    #[test]
    fn nv12_padding_replicates_edges_without_stride_bytes() -> Result<()> {
        let f = Format::new(5, 3, 30, 500)?;
        let mut input = vec![255u8; 3 * 32];
        for row in input.chunks_mut(32) {
            row[..20].fill(0);
        }
        let mut out = Vec::new();
        f.nv12(&input, 32, &mut out)?;
        assert_eq!(out.len(), 16 * 16 * 3 / 2);
        assert!(out[..16 * 16].iter().all(|x| *x == 0));
        assert!(out[16 * 16..].iter().all(|x| *x == 128));
        Ok(())
    }
}
