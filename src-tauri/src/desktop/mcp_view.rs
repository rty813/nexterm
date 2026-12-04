//! MCP screenshots of a desktop pane: scaling the framebuffer down for the model, PNG
//! encoding, and the mapping between screenshot and remote desktop coordinates.
//!
//! The agent always works in the coordinates of its latest full screenshot; a `region`
//! screenshot is only a magnifier and never changes that mapping.

use super::frame::Rect;

/// Longest side of a full screenshot unless the agent asks otherwise (models scale larger
/// images down themselves, and their clicks then miss).
pub const DEFAULT_MAX_SIDE: u32 = 1280;
pub const MIN_MAX_SIDE: u32 = 640;
pub const MAX_MAX_SIDE: u32 = 1920;

/// What the agent's coordinates refer to: its latest full screenshot of one desktop size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShotView {
    /// `FrameOut::generation` when it was taken (a new desktop size invalidates it).
    pub generation: u32,
    pub remote_w: u32,
    pub remote_h: u32,
    pub shot_w: u32,
    pub shot_h: u32,
}

/// Size of a picture of `w` x `h` with its longest side at most `max_side` (never enlarged).
pub fn fit_size(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let long = w.max(h);
    if long <= max_side || long == 0 {
        return (w, h);
    }
    let scale = |v: u32| ((u64::from(v) * u64::from(max_side) + u64::from(long) / 2) / u64::from(long)).max(1) as u32;
    (scale(w), scale(h))
}

/// A screenshot rectangle (`x, y, w, h` in the view's screenshot coordinates) in remote
/// desktop pixels, clipped to the desktop. `None` when nothing of it is on the desktop.
pub fn region_to_remote(view: &ShotView, x: f64, y: f64, w: f64, h: f64) -> Option<Rect> {
    if !(w > 0.0 && h > 0.0) || view.shot_w == 0 || view.shot_h == 0 {
        return None;
    }
    let sx = f64::from(view.remote_w) / f64::from(view.shot_w);
    let sy = f64::from(view.remote_h) / f64::from(view.shot_h);
    let left = (x * sx).floor().max(0.0);
    let top = (y * sy).floor().max(0.0);
    let right = ((x + w) * sx).ceil().min(f64::from(view.remote_w));
    let bottom = ((y + h) * sy).ceil().min(f64::from(view.remote_h));
    if right <= left || bottom <= top {
        return None;
    }
    Some(Rect::new(left as u32, top as u32, (right - left) as u32, (bottom - top) as u32))
}

/// A screenshot point in remote desktop pixels (clamped onto the desktop).
pub fn to_remote(view: &ShotView, x: f64, y: f64) -> (u16, u16) {
    let map = |v: f64, shot: u32, remote: u32| -> u16 {
        if shot == 0 || remote == 0 || !v.is_finite() {
            return 0;
        }
        let r = (v * f64::from(remote) / f64::from(shot)).round();
        r.clamp(0.0, f64::from(remote - 1)).min(f64::from(u16::MAX)) as u16
    };
    (map(x, view.shot_w, view.remote_w), map(y, view.shot_h, view.remote_h))
}

/// A remote desktop point in screenshot coordinates.
pub fn to_shot(view: &ShotView, x: u16, y: u16) -> (u32, u32) {
    let map = |v: u16, shot: u32, remote: u32| -> u32 {
        if remote == 0 {
            return 0;
        }
        ((u64::from(v) * u64::from(shot) + u64::from(remote) / 2) / u64::from(remote)) as u32
    };
    (map(x, view.shot_w, view.remote_w), map(y, view.shot_h, view.remote_h))
}

/// The agent's mouse pointer, drawn into screenshots (the framebuffer has no cursor; the
/// pane draws the remote one itself). `#` outline, `o` fill.
const POINTER: [&str; 17] = [
    "#",
    "##",
    "#o#",
    "#oo#",
    "#ooo#",
    "#oooo#",
    "#ooooo#",
    "#oooooo#",
    "#ooooooo#",
    "#oooooooo#",
    "#ooooo#####",
    "#oo#oo#",
    "#o# #oo#",
    "##  #oo#",
    "#    #oo#",
    "     #oo#",
    "      ##",
];

/// Draw the pointer with its tip at (`x`, `y`) into RGB pixels (clipped at the edges).
pub fn draw_pointer(rgb: &mut [u8], w: u32, h: u32, x: u32, y: u32) {
    for (dy, row) in POINTER.iter().enumerate() {
        for (dx, c) in row.bytes().enumerate() {
            let color = match c {
                b'#' => [0, 0, 0],
                b'o' => [255, 255, 255],
                _ => continue,
            };
            let (px, py) = (x + dx as u32, y + dy as u32);
            if px >= w || py >= h {
                continue;
            }
            let i = (py as usize * w as usize + px as usize) * 3;
            if let Some(p) = rgb.get_mut(i..i + 3) {
                p.copy_from_slice(&color);
            }
        }
    }
}

/// RGBA `src` (`sw` x `sh`, rows packed) as RGB at `dw` x `dh`, each pixel the average of
/// the source pixels it covers (shrinking only; text stays legible, no aliasing).
pub fn shrink_to_rgb(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw.max(1) as usize, dh.max(1) as usize);
    let mut out = Vec::with_capacity(dw * dh * 3);
    if sw == 0 || sh == 0 || src.len() < sw * sh * 4 {
        out.resize(dw * dh * 3, 0);
        return out;
    }
    let span = |i: usize, s: usize, d: usize| {
        let a = i * s / d;
        let b = ((i + 1) * s / d).max(a + 1).min(s);
        (a, b)
    };
    let cols: Vec<(usize, usize)> = (0..dw).map(|x| span(x, sw, dw)).collect();
    let mut sums = vec![[0u32; 3]; dw];
    for y in 0..dh {
        let (y0, y1) = span(y, sh, dh);
        for s in sums.iter_mut() {
            *s = [0; 3];
        }
        for row in y0..y1 {
            let line = &src[row * sw * 4..(row + 1) * sw * 4];
            for (s, &(x0, x1)) in sums.iter_mut().zip(&cols) {
                for px in line[x0 * 4..x1 * 4].chunks_exact(4) {
                    s[0] += u32::from(px[0]);
                    s[1] += u32::from(px[1]);
                    s[2] += u32::from(px[2]);
                }
            }
        }
        for (s, &(x0, x1)) in sums.iter().zip(&cols) {
            let n = ((x1 - x0) * (y1 - y0)) as u32;
            out.extend(s.iter().map(|v| ((v + n / 2) / n) as u8));
        }
    }
    out
}

/// RGB pixels as a PNG file.
pub fn encode_png(rgb: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    let mut enc = png::Encoder::new(&mut buf, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgb).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_size_shrinks_the_long_side_and_never_enlarges() {
        assert_eq!(fit_size(2560, 1440, 1280), (1280, 720));
        assert_eq!(fit_size(1440, 2560, 1280), (720, 1280));
        assert_eq!(fit_size(1024, 768, 1280), (1024, 768));
        assert_eq!(fit_size(1366, 768, 1280), (1280, 720));
        assert_eq!(fit_size(5000, 1, 1000), (1000, 1));
    }

    #[test]
    fn region_maps_screenshot_to_remote_pixels_and_clips() {
        let view = ShotView { generation: 1, remote_w: 2560, remote_h: 1440, shot_w: 1280, shot_h: 720 };
        assert_eq!(region_to_remote(&view, 10.0, 20.0, 100.0, 50.0), Some(Rect::new(20, 40, 200, 100)));
        // Partly off the desktop: clipped.
        assert_eq!(region_to_remote(&view, 1200.0, 700.0, 200.0, 200.0), Some(Rect::new(2400, 1400, 160, 40)));
        assert_eq!(region_to_remote(&view, -10.0, -10.0, 20.0, 20.0), Some(Rect::new(0, 0, 20, 20)));
        // Entirely off, or empty.
        assert_eq!(region_to_remote(&view, 1300.0, 0.0, 10.0, 10.0), None);
        assert_eq!(region_to_remote(&view, 0.0, 0.0, 0.0, 10.0), None);
    }

    #[test]
    fn points_map_between_screenshot_and_remote() {
        let view = ShotView { generation: 1, remote_w: 2560, remote_h: 1440, shot_w: 1280, shot_h: 720 };
        assert_eq!(to_remote(&view, 100.0, 50.0), (200, 100));
        assert_eq!(to_remote(&view, 100.4, 50.6), (201, 101));
        // Off the picture: onto its edge.
        assert_eq!(to_remote(&view, -5.0, 9999.0), (0, 1439));
        assert_eq!(to_remote(&view, f64::NAN, 0.0), (0, 0));
        assert_eq!(to_shot(&view, 200, 101), (100, 51));
        let same = ShotView { generation: 1, remote_w: 1024, remote_h: 768, shot_w: 1024, shot_h: 768 };
        assert_eq!(to_remote(&same, 1023.0, 767.0), (1023, 767));
    }

    #[test]
    fn pointer_is_drawn_and_clipped() {
        let mut rgb = vec![128u8; 20 * 20 * 3];
        draw_pointer(&mut rgb, 20, 20, 2, 3);
        // Tip outline at (2, 3), fill below it.
        assert_eq!(&rgb[(3 * 20 + 2) * 3..][..3], &[0, 0, 0]);
        assert_eq!(&rgb[(5 * 20 + 3) * 3..][..3], &[255, 255, 255]);
        assert_eq!(&rgb[..3], &[128, 128, 128]);
        // At the corner nothing is written out of bounds.
        draw_pointer(&mut rgb, 20, 20, 19, 19);
        assert_eq!(&rgb[(19 * 20 + 19) * 3..][..3], &[0, 0, 0]);
    }

    #[test]
    fn shrink_averages_covered_pixels() {
        // 2x2 -> 1x1: the average.
        let src = [0, 0, 0, 255, 100, 100, 100, 255, 200, 0, 0, 255, 100, 200, 0, 255];
        assert_eq!(shrink_to_rgb(&src, 2, 2, 1, 1), vec![100, 75, 25]);
        // Same size: alpha dropped, colours kept.
        assert_eq!(shrink_to_rgb(&src, 2, 2, 2, 2), vec![0, 0, 0, 100, 100, 100, 200, 0, 0, 100, 200, 0]);
        // 3x1 -> 2x1: uneven spans still cover every column once.
        let src = [10, 0, 0, 255, 20, 0, 0, 255, 30, 0, 0, 255];
        assert_eq!(shrink_to_rgb(&src, 3, 1, 2, 1), vec![10, 0, 0, 25, 0, 0]);
    }

    #[test]
    fn png_round_trips() {
        let rgb: Vec<u8> = (0..4 * 3 * 3).map(|i| i as u8).collect();
        let file = encode_png(&rgb, 4, 3).unwrap();
        assert_eq!(&file[1..4], b"PNG");
        let mut reader = png::Decoder::new(std::io::Cursor::new(file)).read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (4, 3));
        assert_eq!(&buf[..info.buffer_size()], &rgb[..]);
    }
}
