//! Optional downscaling. Same display rectangle as input normalization, no
//! changes to the host's actual resolution. Avoid per-frame heap allocation.
use super::{Frame, TILE};
use crate::win::Projection;
use std::ops::Range;

struct Axis {
    first: usize,
    second: usize,
    mix: u32,
}

fn axis(src: u16, dst: u16, stride: usize) -> Vec<Axis> {
    (0..dst)
        .map(|pos| {
            let subpixel = ((u64::from(pos) * 2 + 1) * u64::from(src) * 128 / u64::from(dst))
                .saturating_sub(128) as u32;
            let sample = (subpixel >> 8).min(u32::from(src - 1));
            Axis {
                first: sample as usize * stride,
                second: (sample + 1).min(u32::from(src - 1)) as usize * stride,
                mix: subpixel & 255,
            }
        })
        .collect()
}

pub(super) struct Scaler {
    pub original: Frame,
    x: Vec<Axis>,
    y: Vec<Axis>,
    // The exact output interval touched by each source tile column.
    columns: Vec<Range<usize>>,
    #[cfg(target_arch = "x86_64")]
    simd: Option<avx2::Kernel>,
    row: Vec<u8>,
}

impl Scaler {
    pub fn new(projection: Projection) -> Self {
        Self::from_frame(projection, Frame::new(projection.source.size()))
    }

    pub fn from_frame(projection: Projection, original: Frame) -> Self {
        let geo = projection.source;
        let x = axis(geo.width, projection.view.width, 4);
        let y = axis(geo.height, projection.view.height, original.stride);
        let columns = (0..original.cols)
            .map(|col| {
                // The first output pixel may also read the previous tile.
                let start = x.partition_point(|a| a.second < col * TILE * 4);
                let end = x.partition_point(|a| a.first < (col + 1) * TILE * 4);
                start..end
            })
            .collect();
        Self {
            #[cfg(target_arch = "x86_64")]
            simd: avx2::Kernel::new(&x, original.stride),
            original,
            row: vec![255; x.len() * 4],
            columns,
            x,
            y,
        }
    }

    pub fn apply(&mut self, target: &mut Frame) {
        if !self.original.dirty() {
            return;
        }
        let src = &self.original.pixels;
        let stride = self.original.stride;
        let cols = self.original.cols;
        let tiles = &self.original.tiles;
        let full = tiles.iter().all(|&dirty| dirty);
        for (row_index, y) in self.y.iter().enumerate() {
            let top = &src[y.first..y.first + stride];
            let bottom = &src[y.second..y.second + stride];
            let mut render = |start: usize, end: usize| {
                #[cfg(target_arch = "x86_64")]
                if let Some(kernel) = &self.simd {
                    // Include at most three neighbouring pixels on each side.
                    // update_span still compares every pixel before marking it.
                    let start = start / 4 * 4;
                    let end = end.next_multiple_of(4);
                    let pixels = &mut self.row[start * 4..end * 4];
                    kernel.draw(start, pixels, top, bottom, y.mix);
                    target.update_span(start, row_index, pixels);
                    return;
                }
                let pixels = &mut self.row[start * 4..end * 4];
                scalar(pixels, &self.x[start..end], top, bottom, y.mix);
                target.update_span(start, row_index, pixels);
            };
            if full {
                render(0, self.x.len());
                continue;
            }
            // Bilinear filtering can straddle both a horizontal and a vertical
            // tile boundary. Include either source row, coalescing adjacent runs.
            let a = y.first / stride / TILE * cols;
            let b = y.second / stride / TILE * cols;
            let dirty = |i: usize| tiles[a + i] || tiles[b + i];
            let mut col = 0;
            while col < cols {
                if !dirty(col) {
                    col += 1;
                    continue;
                }
                let start = self.columns[col].start;
                col += 1;
                while col < cols && dirty(col) {
                    col += 1;
                }
                let end = self.columns[col - 1].end;
                if start < end {
                    render(start, end);
                }
            }
        }
        self.original.clear();
    }
}

fn scalar(pixels: &mut [u8], axes: &[Axis], top: &[u8], bottom: &[u8], fy: u32) {
    for (dst, x) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(axes) {
        for (ch, out) in dst[..3].iter_mut().enumerate() {
            let mix = |row: &[u8]| {
                u32::from(row[x.first + ch]) * (256 - x.mix) + u32::from(row[x.second + ch]) * x.mix
            };
            *out = ((mix(top) * (256 - fy) + mix(bottom) * fy + 32768) >> 16) as u8;
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::Axis;
    use std::arch::x86_64::*;

    struct Quad {
        offsets: [i32; 4],
        weights: [i32; 4],
    }

    pub(super) struct Kernel {
        stride: usize,
        quads: Vec<Quad>,
    }

    impl Kernel {
        pub(super) fn new(x: &[Axis], stride: usize) -> Option<Self> {
            if !is_x86_feature_detected!("avx2")
                || !x.len().is_multiple_of(4)
                || x.iter().any(|a| {
                    a.first > i32::MAX as usize || a.second != a.first + 4 || a.first + 8 > stride
                })
            {
                return None;
            }
            let quads = x
                .as_chunks::<4>()
                .0
                .iter()
                .map(|q| Quad {
                    offsets: q.each_ref().map(|a| a.first as i32),
                    weights: q.each_ref().map(|a| pair(a.mix)),
                })
                .collect();
            Some(Self { stride, quads })
        }

        pub(super) fn draw(
            &self,
            start: usize,
            dst: &mut [u8],
            top: &[u8],
            bottom: &[u8],
            fy: u32,
        ) {
            assert!(top.len() == self.stride && bottom.len() == self.stride);
            let (pixels, tail) = dst.as_chunks_mut::<16>();
            debug_assert!(tail.is_empty());
            let groups = &self.quads[start / 4..][..pixels.len()];
            // SAFETY: construction requires AVX2, and checks that both
            // adjacent BGRA pixels fit in each source row at every offset.
            unsafe { draw(groups, pixels, top, bottom, fy) }
        }
    }

    fn pair(f: u32) -> i32 {
        ((256 - f) | (f << 16)) as i32
    }

    /// Process four output pixels per group. A 128-bit lane contains two
    /// adjacent input pairs. Preserve all 16 fractional bits until rounding.
    #[target_feature(enable = "avx2")]
    unsafe fn draw(groups: &[Quad], dst: &mut [[u8; 16]], top: &[u8], bottom: &[u8], fy: u32) {
        // BGRA BGRA -> BB GG RR AA for two neighbouring pixel pairs.
        let shuffle = _mm256_broadcastsi128_si256(_mm_setr_epi8(
            0, 4, 1, 5, 2, 6, 3, 7, 8, 12, 9, 13, 10, 14, 11, 15,
        ));
        let vertical = _mm256_set1_epi32(pair(fy));
        let zero = _mm256_setzero_si256();
        let opaque = _mm_set1_epi32(0xff00_0000u32 as i32);
        for (q, out) in groups.iter().zip(dst) {
            // SAFETY: each input array and output chunk is exactly 16 bytes.
            let offsets = unsafe { _mm_loadu_si128(q.offsets.as_ptr().cast()) };
            let weights =
                _mm256_broadcastsi128_si256(unsafe { _mm_loadu_si128(q.weights.as_ptr().cast()) });
            let even =
                _mm256_permutevar8x32_epi32(weights, _mm256_setr_epi32(0, 0, 0, 0, 2, 2, 2, 2));
            let odd =
                _mm256_permutevar8x32_epi32(weights, _mm256_setr_epi32(1, 1, 1, 1, 3, 3, 3, 3));
            let horizontal = |row: &[u8]| {
                // SAFETY: validated byte offsets each cover eight bytes
                // within the matching row, with no alignment requirement.
                let pairs = unsafe { _mm256_i32gather_epi64::<1>(row.as_ptr().cast(), offsets) };
                let channels = _mm256_shuffle_epi8(pairs, shuffle);
                (
                    _mm256_madd_epi16(_mm256_unpacklo_epi8(channels, zero), even),
                    _mm256_madd_epi16(_mm256_unpackhi_epi8(channels, zero), odd),
                )
            };
            let (t0, t1) = horizontal(top);
            let (b0, b1) = horizontal(bottom);
            let blend = |t, b| {
                // madd uses signed 16-bit values. Centre horizontal sums
                // on 32768, then undo that bias and add 0.5 before shifting.
                let values = _mm256_or_si256(t, _mm256_slli_epi32::<16>(b));
                let signed = _mm256_xor_si256(values, _mm256_set1_epi16(i16::MIN));
                let sum = _mm256_madd_epi16(signed, vertical);
                _mm256_srli_epi32::<16>(_mm256_add_epi32(sum, _mm256_set1_epi32(32768 * 257)))
            };
            let words = _mm256_packus_epi32(blend(t0, b0), blend(t1, b1));
            let bytes = _mm_packus_epi16(
                _mm256_castsi256_si128(words),
                _mm256_extracti128_si256::<1>(words),
            );
            unsafe { _mm_storeu_si128(out.as_mut_ptr().cast(), _mm_or_si128(bytes, opaque)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::Geometry;
    use ironrdp_server::DesktopSize;

    fn test_projection(w: u16, h: u16, width: u16, height: u16) -> Projection {
        let source = Geometry {
            x: -130,
            y: -70,
            width: w,
            height: h,
        };
        Projection {
            desktop: source,
            source,
            view: DesktopSize { width, height },
        }
    }

    // Original full-frame scalar path, kept as a pixel-exact reference.
    fn reference(s: &mut Scaler, target: &mut Frame) {
        let src = &s.original.pixels;
        for (row_index, y) in s.y.iter().enumerate() {
            let top = &src[y.first..y.first + s.original.stride];
            let bottom = &src[y.second..y.second + s.original.stride];
            scalar(&mut s.row, &s.x, top, bottom, y.mix);
            target.update_span(0, row_index, &s.row);
        }
    }

    fn pattern(s: &mut Scaler) {
        let mut seed = 37u32;
        for pixel in s.original.pixels.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *pixel = seed.to_le_bytes();
        }
    }

    #[test]
    fn sparse_runs_and_saturated_channels_match_the_full_frame() {
        let p = test_projection(391, 197, 288, 146);
        let mut s = Scaler::new(p);
        let mut expected = Frame::new(p.view);
        let mut actual = Frame::new(p.view);
        #[cfg(target_arch = "x86_64")]
        assert_eq!(s.simd.is_some(), is_x86_feature_detected!("avx2"));
        for pass in 0..2 {
            // Also exercise the portable sparse path on an AVX2 machine.
            #[cfg(target_arch = "x86_64")]
            if pass == 1 {
                s.simd = None;
            }
            s.original.invalidate();
            s.original.pixels.fill(if pass == 0 { 255 } else { 0 });
            reference(&mut s, &mut expected);
            s.apply(&mut actual);
            assert!(actual.pixels == expected.pixels);
            assert!(actual.pixels.chunks_exact(4).all(|p| p[3] == 255));
            actual.clear();
            expected.clear();
            for y in [0, 63, 64, 128, 196] {
                // Multiple disjoint dirty intervals in one scanline, with
                // adjacent dirty tiles spanning x = 64 and x = 320.
                s.original.update_span(60, y, &[0, 255, 0, 99].repeat(8));
                s.original.update_span(318, y, &[255, 0, 255, 42].repeat(8));
            }
            reference(&mut s, &mut expected);
            s.apply(&mut actual);
            assert!(actual.pixels == expected.pixels);
            assert_eq!(actual.tiles, expected.tiles);
            actual.clear();
            // Source alpha is ignored. An alpha-only change must never
            // dirty the output or affect a previously scaled colour.
            s.original.update_span(60, 0, &[0, 255, 0, 0].repeat(8));
            assert!(s.original.dirty());
            s.apply(&mut actual);
            assert!(!actual.dirty());
        }
    }

    #[test]
    fn full_and_sparse_scaling_match_reference_at_tile_and_padding_edges() {
        for p in [
            test_projection(257, 129, 192, 96),
            test_projection(255, 147, 252, 146),
            test_projection(391, 197, 160, 80),
            test_projection(4095, 87, 16, 2),
            test_projection(1, 511, 4, 128),
            test_projection(256, 128, 252, 126),
        ] {
            let mut s = Scaler::new(p);
            let mut actual = Frame::new(p.view);
            let mut expected = Frame::new(p.view);
            pattern(&mut s);
            let w = usize::from(p.source.width);
            let h = usize::from(p.source.height);
            for (idx, (x, y)) in [
                (0, 0),
                (63, 63),
                (64, 64),
                (63, 64),
                (64, 63),
                (127, 65),
                (128, 64),
                (129, 126),
                (w - 1, h - 1),
                (0, 0),
            ]
            .into_iter()
            .enumerate()
            {
                // Let the first pass refresh every tile. Each later pass
                // dirties one tile and can influence up to four output tiles.
                let color = [255, idx as u8, 0, 0];
                s.original.update_span(x.min(w - 1), y.min(h - 1), &color);
                reference(&mut s, &mut expected);
                s.apply(&mut actual);
                assert!(
                    actual.pixels == expected.pixels,
                    "projection {p:?}, pass {idx}"
                );
                assert_eq!(actual.tiles, expected.tiles);
                assert!(!s.original.dirty());
                actual.clear();
                expected.clear();
            }
        }
    }

    #[test]
    #[ignore = "Release benchmark of synthetic 3440x1440 input, no monitor access"]
    fn compare_ultrawide_scaling() {
        use std::time::Instant;
        for (width, height) in [(2560, 1072), (2240, 938), (1920, 804), (1280, 536)] {
            let p = test_projection(3440, 1440, width, height);
            let mut s = Scaler::new(p);
            pattern(&mut s);
            let mut alternate: Vec<_> = s.original.pixels.iter().map(|p| !p).collect();
            let mut actual = Frame::new(p.view);
            let mut expected = Frame::new(p.view);
            for full in [true, false] {
                let mut times = [Vec::new(), Vec::new()];
                for n in 0..36 {
                    if full {
                        std::mem::swap(&mut s.original.pixels, &mut alternate);
                        s.original.invalidate();
                    } else {
                        s.original.update_span(1700, 699, &[n as u8; 8 * 4]);
                    }
                    for i in [n % 2, 1 - n % 2] {
                        let start = Instant::now();
                        if i == 0 {
                            reference(&mut s, &mut expected);
                        } else {
                            s.apply(&mut actual);
                        }
                        if n >= 4 {
                            times[i].push(start.elapsed().as_secs_f64() * 1000.);
                        }
                    }
                    assert!(
                        actual.pixels == expected.pixels,
                        "size {width} × {height}, frame {n}"
                    );
                    actual.clear();
                    expected.clear();
                }
                for (name, mut values) in ["original", "optimized"].into_iter().zip(times) {
                    values.sort_by(f64::total_cmp);
                    let n = values.len();
                    eprintln!("3440x1440 -> {width}x{height}, full={full}, {name}: n={n} mean={:.3} ms p50={:.3} ms p95={:.3} ms",
                        values.iter().sum::<f64>() / n as f64, values[n / 2], values[n * 95 / 100]);
                }
            }
        }
    }

    #[test]
    fn wide_desktop_interpolation_reaches_the_last_monitor() {
        let x = axis(6400, 4096, 4);
        assert_eq!(x.last().unwrap().second, 6399 * 4);
        assert!(x.windows(2).all(|pair| pair[0].first < pair[1].first));
    }

    #[test]
    fn scaling_blends_neighbors_and_skips_idle_frames() {
        let projection = Projection {
            desktop: Geometry::test_pattern(),
            source: Geometry {
                x: -8,
                y: 0,
                width: 8,
                height: 4,
            },
            view: DesktopSize {
                width: 4,
                height: 2,
            },
        };
        let mut scaler = Scaler::new(projection);
        let mut target = Frame::new(projection.view);
        for (i, p) in scaler
            .original
            .pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            p.copy_from_slice(&[(i % 8) as u8 * 2, (i / 8) as u8 * 2, 0, 0]);
        }
        scaler.apply(&mut target);
        assert_eq!(&target.pixels[..4], &[1, 1, 0, 255]);
        assert_eq!(&target.pixels[28..], &[13, 5, 0, 255]);
        target.clear();
        scaler.apply(&mut target);
        assert!(!target.dirty());
    }
}
