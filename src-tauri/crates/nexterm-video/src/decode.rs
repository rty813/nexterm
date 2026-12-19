use anyhow::{bail, ensure, Context, Result};
use ironrdp_egfx::{
    decode::{DecodedFrame, DecoderError, DecoderResult, H264Decoder, Yuv420Frame},
    pdu::{avc_to_annex_b, is_avc_format},
};
use windows::{
    core::Interface,
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
    },
};
use yuv::{YuvBiPlanarImage, YuvConversionMode, YuvRange, YuvStandardMatrix};

use crate::mf::{self, Media, Output, Worker};

/// Return no decoder when the Windows edition has no Media Foundation or
/// usable low-latency H.264 transform. IronRDP then negotiates non-AVC modes.
pub fn decoder() -> Option<Box<dyn H264Decoder>> {
    Some(Box::new(ClientDecoder::new()?))
}

/// Node sends AVC420 pictures and separate ClearCodec updates. Returning only
/// RGBA lets IronRDP use our direct NV12 conversion and advertise AVC420 without
/// promising support for AVC444's two separate YUV views.
pub fn node_decoder() -> Option<Box<dyn H264Decoder>> {
    Some(Box::new(NodeDecoder(ClientDecoder::new()?)))
}

struct NodeDecoder(ClientDecoder);

impl H264Decoder for NodeDecoder {
    fn decode(&mut self, data: &[u8]) -> DecoderResult<DecodedFrame> {
        self.0.decode_to(data, Layout::to_rgba)
    }

    fn reset(&mut self) {
        self.0.reset();
    }
}

struct ClientDecoder(Worker<Decoder>);

impl ClientDecoder {
    fn new() -> Option<Self> {
        Worker::new("rdp-avc-decoder", Decoder::new).ok().map(Self)
    }

    fn decode_to<T: Send + 'static>(
        &self,
        data: &[u8],
        convert: fn(&Layout, &[u8]) -> Result<T>,
    ) -> DecoderResult<T> {
        if data.is_empty() || data.len() > 32 * 1024 * 1024 {
            return Err(DecoderError::msg("invalid H.264 packet size"));
        }
        let bytes = if is_avc_format(data) {
            avc_to_annex_b(data)
        } else {
            data.to_vec()
        };
        self.0
            .call(move |media, state| state.decode(media, &bytes, convert))
            .map_err(|e| DecoderError::msg(format!("Media Foundation H.264: {e:#}")))
    }
}

impl H264Decoder for ClientDecoder {
    fn decode(&mut self, data: &[u8]) -> DecoderResult<DecodedFrame> {
        Ok(self.decode_yuv420(data)?.to_rgba())
    }

    fn supports_yuv420(&self) -> bool {
        true
    }

    fn decode_yuv420(&mut self, data: &[u8]) -> DecoderResult<Yuv420Frame> {
        self.decode_to(data, Layout::to_yuv)
    }

    fn reset(&mut self) {
        // ResetGraphics may change dimensions or start a fresh SPS sequence.
        let _ = self.0.call(|media, state| {
            *state = Decoder::new(media)?;
            Ok(())
        });
    }
}

struct Decoder {
    mft: IMFTransform,
    layout: Layout,
    time: i64,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        mf::end(&self.mft);
    }
}

impl Decoder {
    fn new(media: &Media) -> Result<Self> {
        unsafe {
            let mft: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            let api: ICodecAPI = mft.cast()?;
            // AVC444 carries consecutive main and auxiliary pictures in a
            // single stream. Reordering those pictures corrupts the colours.
            api.SetValue(&CODECAPI_AVLowLatencyMode, &1u32.into())
                .or_else(|_| api.SetValue(&CODECAPI_AVLowLatencyMode, &true.into()))
                .context("H.264 low-latency mode")?;
            let typ = media.video_type(&MFVideoFormat_H264)?;
            mft.SetInputType(0, &typ, 0)
                .context("H.264 decoder input format")?;
            let layout = Layout::select(&mft)?;
            mf::begin(&mft)?;
            Ok(Self {
                mft,
                layout,
                time: 0,
            })
        }
    }

    fn decode<T>(
        &mut self,
        mf: &Media,
        data: &[u8],
        convert: fn(&Layout, &[u8]) -> Result<T>,
    ) -> Result<T> {
        const STEP: i64 = 10_000_000 / 30;
        let sample = mf.input(data, self.time, STEP)?;
        unsafe {
            self.mft
                .ProcessInput(0, &sample, 0)
                .context("submitting H.264 packet")?;
        }
        self.time += STEP;
        for _ in 0..3 {
            match mf.output(&self.mft)? {
                Output::Changed => self.layout = Layout::select(&self.mft)?,
                Output::Pending => bail!("decoder buffered a picture in low-latency mode"),
                Output::Sample(sample) => {
                    return mf::read(&sample, |bytes| convert(&self.layout, bytes))
                }
            }
        }
        bail!("repeated H.264 format changes")
    }
}

struct Layout {
    width: u16,
    height: u16,
    stride: usize,
}

impl Layout {
    fn select(mft: &IMFTransform) -> Result<Self> {
        unsafe {
            for n in 0..32 {
                let typ = mft
                    .GetOutputAvailableType(0, n)
                    .context("enumerating H.264 output types")?;
                if typ.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                let size = typ.GetUINT64(&MF_MT_FRAME_SIZE)?;
                let width = u16::try_from(size >> 32)?;
                let height = u16::try_from(size & 0xffff_ffff)?;
                let stride = typ
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .unwrap_or(u32::from(width)) as usize;
                ensure!(
                    (1..=8192).contains(&width) && (1..=8192).contains(&height),
                    "unsupported NV12 dimensions"
                );
                ensure!(
                    stride >= usize::from(width).next_multiple_of(2) && stride <= 16384,
                    "invalid NV12 stride"
                );
                mft.SetOutputType(0, &typ, 0)
                    .context("selecting NV12 decoder output")?;
                return Ok(Self {
                    width,
                    height,
                    stride,
                });
            }
        }
        bail!("no NV12 output")
    }

    fn nv12<'a>(&self, bytes: &'a [u8]) -> Result<YuvBiPlanarImage<'a, u8>> {
        let h = usize::from(self.height);
        let luma = self.stride * h;
        let size = luma + self.stride * h.div_ceil(2);
        ensure!(bytes.len() >= size, "short NV12 output");
        Ok(YuvBiPlanarImage {
            width: self.width.into(),
            height: self.height.into(),
            y_plane: &bytes[..luma],
            y_stride: self.stride as u32,
            uv_plane: &bytes[luma..size],
            uv_stride: self.stride as u32,
        })
    }

    fn to_rgba(&self, bytes: &[u8]) -> Result<DecodedFrame> {
        let src = self.nv12(bytes)?;
        let stride = src.width * 4;
        let mut rgba = vec![0; stride as usize * usize::from(self.height)];
        // Match the host's full-range BT.709 transform. Both planes borrow
        // the locked MF sample. Only the tightly packed RGBA output escapes.
        yuv::yuv_nv12_to_rgba(
            &src,
            &mut rgba,
            stride,
            YuvRange::Full,
            YuvStandardMatrix::Bt709,
            YuvConversionMode::Balanced,
        )?;
        Ok(DecodedFrame::new(rgba, src.width, src.height))
    }

    fn to_yuv(&self, bytes: &[u8]) -> Result<Yuv420Frame> {
        let src = self.nv12(bytes)?;
        let cw = usize::from(self.width).div_ceil(2);
        let ch = usize::from(self.height).div_ceil(2);
        let mut u = vec![0; cw * ch];
        let mut v = vec![0; cw * ch];
        for ((source, u), v) in src
            .uv_plane
            .chunks_exact(self.stride)
            .zip(u.chunks_exact_mut(cw))
            .zip(v.chunks_exact_mut(cw))
        {
            for ((p, u), v) in source.as_chunks::<2>().0.iter().zip(u).zip(v) {
                (*u, *v) = (p[0], p[1]);
            }
        }
        Ok(Yuv420Frame::new(
            self.width,
            self.height,
            src.y_plane.to_vec(),
            self.stride,
            u,
            v,
            cw,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_direct_rgba_matches_rdpegfx_with_odd_sizes_and_padded_rows() -> Result<()> {
        for (width, height, stride) in [(1, 1, 2), (7, 3, 16), (513, 257, 576), (640, 368, 640)] {
            let layout = Layout {
                width,
                height,
                stride,
            };
            let h = usize::from(height);
            let len = stride * (h + h.div_ceil(2));
            let mut sample = vec![0; len + 32];
            for (i, b) in sample.iter_mut().enumerate() {
                *b = (i * 101 + i / stride * 23) as u8;
            }
            let reference = layout.to_yuv(&sample)?.to_rgba();
            let direct = layout.to_rgba(&sample)?;
            assert_eq!(direct.data().len(), usize::from(width) * h * 4);
            // Both use full-range BT.709. IronRDP truncates its result after
            // eight fractional bits while yuv rounds a higher-precision transform.
            assert!(direct
                .data()
                .iter()
                .zip(reference.data())
                .all(|(a, b)| a.abs_diff(*b) <= 2));
            assert!(direct.data().chunks_exact(4).all(|p| p[3] == 255));
            assert!(layout.to_rgba(&sample[..len - 1]).is_err());
        }
        let layout = Layout {
            width: 2,
            height: 1,
            stride: 2,
        };
        let levels = layout.to_rgba(&[0, 255, 128, 128])?;
        assert_eq!(levels.data(), [0, 0, 0, 255, 255, 255, 255, 255]);
        Ok(())
    }
}
