//! Extended Clipboard pseudo-encoding (`0xC0A1E5CE`, RFC 6143 community extension).
//!
//! When negotiated via `SetEncodings`, `ClientCutText` and `ServerCutText` reinterpret
//! their 32-bit `length` field as signed (`i32`):
//! - `length >= 0`: legacy ISO-8859-1 text of `length` bytes;
//! - `length < 0`: extended message of `-length` bytes starting with a 32-bit `flags` word.

use std::io::Read;
use std::sync::atomic::{AtomicU32, Ordering};

use flate2::{read::ZlibDecoder, Compress, Compression, FlushCompress, Status};

use crate::{limits::MAX_TEXT, VncError};

pub const FORMAT_UTF8: u32 = 1 << 0;
pub const FORMAT_RTF: u32 = 1 << 1;
pub const FORMAT_HTML: u32 = 1 << 2;
pub const FORMAT_DIB: u32 = 1 << 3;
pub const FORMAT_FILES: u32 = 1 << 4;
pub const FORMAT_MASK: u32 = 0x0000_ffff;

pub const ACTION_CAPS: u32 = 1 << 24;
pub const ACTION_REQUEST: u32 = 1 << 25;
pub const ACTION_PEEK: u32 = 1 << 26;
pub const ACTION_NOTIFY: u32 = 1 << 27;
pub const ACTION_PROVIDE: u32 = 1 << 28;
pub const ACTION_MASK: u32 = 0xff00_0000;

/// Decoded extended `ServerCutText` body (`length < 0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtendedServerClipboard {
    /// Server advertised its supported formats, actions and per-format unsolicited size limits.
    Caps { flags: u32, utf8_limit: u32 },
    /// Server asks us to provide our announced clipboard formats.
    Request { flags: u32 },
    /// Server asks us to re-announce our available clipboard formats.
    Peek,
    /// Server announces new clipboard formats available for request.
    Notify { flags: u32 },
    /// Server sent compressed clipboard payloads.
    Provide { utf8: Option<String> },
    /// Unrecognized or oversized extended message safely ignored.
    Ignored,
}

/// Shared capability state updated when the server sends a `caps` message.
#[derive(Default)]
pub(crate) struct ClipboardState {
    server_flags: AtomicU32,
    server_utf8_limit: AtomicU32,
    local_utf8: std::sync::Mutex<Option<String>>,
}

impl ClipboardState {
    pub(crate) fn set_server_caps(&self, flags: u32, utf8_limit: u32) {
        self.server_utf8_limit.store(utf8_limit, Ordering::Release);
        self.server_flags.store(flags, Ordering::Release);
    }

    pub(crate) fn server_flags(&self) -> u32 {
        self.server_flags.load(Ordering::Acquire)
    }

    pub(crate) fn server_utf8_limit(&self) -> u32 {
        self.server_utf8_limit.load(Ordering::Acquire)
    }

    pub(crate) fn set_local(&self, text: Option<String>) {
        *self.local_utf8.lock().unwrap_or_else(|e| e.into_inner()) = text;
    }

    pub(crate) fn get_local(&self) -> Option<String> {
        self.local_utf8.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Build the client `caps` reply: UTF-8 text (max unsolicited size `MAX_TEXT`)
/// with `caps | request | peek | notify | provide`.
pub fn encode_client_caps() -> Vec<u8> {
    let flags = FORMAT_UTF8 | ACTION_CAPS | ACTION_REQUEST | ACTION_PEEK | ACTION_NOTIFY | ACTION_PROVIDE;
    let mut payload = Vec::with_capacity(8);
    payload.extend_from_slice(&flags.to_be_bytes());
    payload.extend_from_slice(&(MAX_TEXT as u32).to_be_bytes());
    wrap_extended(&payload)
}

/// Build an extended `ClientCutText` frame with `action | formats` and no extra data
/// (`request`, `peek`, or `notify`).
pub fn encode_action(action: u32, formats: u32) -> Vec<u8> {
    let flags = (action & ACTION_MASK) | (formats & FORMAT_MASK);
    wrap_extended(&flags.to_be_bytes())
}

/// Build an extended `provide` `ClientCutText` frame carrying UTF-8 text (CRLF normalized + NUL).
///
/// Flushes the zlib stream with `Z_SYNC_FLUSH` (`00 00 ff ff`) rather than `Z_FINISH`:
/// TigerVNC <= 1.11 (`ZlibInStream::decompress`) checks `inflate(...) != Z_OK` and drops the
/// connection if `inflate` returns `Z_STREAM_END`, while UltraVNC, LibVNCServer, noVNC and
/// newer TigerVNC all accept `Z_SYNC_FLUSH`.
pub fn encode_provide_utf8(text: &str) -> Result<Vec<u8>, VncError> {
    let wire = to_wire_utf8(text);
    if wire.len() > MAX_TEXT + 1 {
        return Err(VncError::General("Clipboard text exceeds size limit".into()));
    }
    let mut raw = Vec::with_capacity(4 + wire.len());
    raw.extend_from_slice(&(wire.len() as u32).to_be_bytes());
    raw.extend_from_slice(&wire);

    let compressed = zlib_compress_sync(&raw)?;

    let flags = ACTION_PROVIDE | FORMAT_UTF8;
    let mut payload = Vec::with_capacity(4 + compressed.len());
    payload.extend_from_slice(&flags.to_be_bytes());
    payload.extend_from_slice(&compressed);
    Ok(wrap_extended(&payload))
}

fn zlib_compress_sync(mut input: &[u8]) -> Result<Vec<u8>, VncError> {
    let mut comp = Compress::new(Compression::default(), true);
    let mut out = Vec::with_capacity(input.len().min(65536) + 32);
    while !input.is_empty() {
        out.reserve(4096);
        let before_in = comp.total_in();
        comp.compress_vec(input, &mut out, FlushCompress::None)
            .map_err(|e| VncError::General(format!("Clipboard zlib compress failed: {e}")))?;
        let consumed = (comp.total_in() - before_in) as usize;
        input = &input[consumed..];
    }
    loop {
        out.reserve(4096);
        let before_out = comp.total_out();
        let status = comp
            .compress_vec(&[], &mut out, FlushCompress::Sync)
            .map_err(|e| VncError::General(format!("Clipboard zlib flush failed: {e}")))?;
        let produced = (comp.total_out() - before_out) as usize;
        if matches!(status, Status::Ok) && out.len() < out.capacity() {
            break;
        }
        if produced == 0 {
            break;
        }
    }
    Ok(out)
}

/// Wrap an extended payload in a `ClientCutText` (type 6) message with negative `S32` length.
fn wrap_extended(payload: &[u8]) -> Vec<u8> {
    let neg_len = -(payload.len() as i32);
    let mut msg = Vec::with_capacity(8 + payload.len());
    msg.extend_from_slice(&[6, 0, 0, 0]);
    msg.extend_from_slice(&(neg_len as u32).to_be_bytes());
    msg.extend_from_slice(payload);
    msg
}

/// Convert legacy ISO-8859-1 bytes to a Rust UTF-8 `String` (each byte `b` -> `char::from(b)`),
/// normalizing CRLF / lone CR to LF.
pub fn decode_latin1(bytes: &[u8]) -> String {
    let s: String = bytes.iter().map(|&b| char::from(b)).collect();
    normalize_lf(&s)
}

/// Encode a Rust `String` as legacy ISO-8859-1 bytes (non-Latin-1 codepoints become `'?'`,
/// CRLF normalized to LF as RFC 6143 requires for legacy `ClientCutText`).
pub fn encode_latin1(text: &str) -> Vec<u8> {
    normalize_lf(text)
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

/// Parse the body of an extended `ServerCutText` message (`abs(length)` bytes).
pub fn decode_extended(body: &[u8]) -> Result<ExtendedServerClipboard, VncError> {
    if body.len() < 4 {
        return Err(VncError::General("Extended clipboard message too short".into()));
    }
    let flags = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
    let action = flags & ACTION_MASK;
    let formats = flags & FORMAT_MASK;
    let rest = &body[4..];

    if action & ACTION_CAPS != 0 {
        let count = formats.count_ones() as usize;
        if rest.len() < count * 4 {
            return Err(VncError::General("Truncated extended clipboard caps".into()));
        }
        let mut utf8_limit = 0;
        let mut offset = 0;
        for bit in 0..16 {
            if formats & (1 << bit) != 0 {
                let limit = u32::from_be_bytes([
                    rest[offset],
                    rest[offset + 1],
                    rest[offset + 2],
                    rest[offset + 3],
                ]);
                if (1 << bit) == FORMAT_UTF8 {
                    utf8_limit = limit;
                }
                offset += 4;
            }
        }
        return Ok(ExtendedServerClipboard::Caps { flags, utf8_limit });
    }

    match action {
        ACTION_REQUEST => Ok(ExtendedServerClipboard::Request { flags }),
        ACTION_PEEK => Ok(ExtendedServerClipboard::Peek),
        ACTION_NOTIFY => Ok(ExtendedServerClipboard::Notify { flags }),
        ACTION_PROVIDE => {
            if formats & FORMAT_UTF8 == 0 {
                return Ok(ExtendedServerClipboard::Provide { utf8: None });
            }
            let mut decoder = ZlibDecoder::new(rest);
            let mut utf8 = None;
            for bit in 0..16 {
                let fmt = 1_u32 << bit;
                if formats & fmt == 0 {
                    continue;
                }
                let mut size_buf = [0_u8; 4];
                decoder.read_exact(&mut size_buf)?;
                let size = u32::from_be_bytes(size_buf) as usize;
                if size > MAX_TEXT + 1 {
                    // Drain oversized format safely without unbounded allocation.
                    let mut skipped = 0;
                    let mut discard = [0_u8; 4096];
                    while skipped < size {
                        let want = (size - skipped).min(discard.len());
                        let n = decoder.read(&mut discard[..want])?;
                        if n == 0 {
                            return Err(VncError::General("Unexpected EOF in extended clipboard".into()));
                        }
                        skipped += n;
                    }
                    continue;
                }
                let mut data = vec![0_u8; size];
                decoder.read_exact(&mut data)?;
                if fmt == FORMAT_UTF8 {
                    let slice = match data.iter().position(|&b| b == 0) {
                        Some(nul) => &data[..nul],
                        None => data.as_slice(),
                    };
                    if let Ok(text) = std::str::from_utf8(slice) {
                        utf8 = Some(normalize_lf(text));
                    }
                    break;
                }
            }
            Ok(ExtendedServerClipboard::Provide { utf8 })
        }
        _ => Ok(ExtendedServerClipboard::Ignored),
    }
}

/// Convert any line endings (`\r\n`, `\r`, `\n`) to `\r\n` and append a trailing NUL byte,
/// stopping at any interior NUL as required by the Extended Clipboard UTF-8 format.
pub fn to_wire_utf8(text: &str) -> Vec<u8> {
    let clean = match text.find('\0') {
        Some(i) => &text[..i],
        None => text,
    };
    let mut out = Vec::with_capacity(clean.len() + 16);
    let bytes = clean.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                out.extend_from_slice(b"\r\n");
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'\n' => {
                out.extend_from_slice(b"\r\n");
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    out.push(0);
    out
}

/// Normalize `\r\n` and lone `\r` to `\n`.
pub fn normalize_lf(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_provide_round_trips_chinese_and_line_endings() {
        let msg = encode_provide_utf8("你好，VNC！\n第二行\r\n第三行\r第四行").unwrap();
        assert_eq!(&msg[..4], &[6, 0, 0, 0]);
        let raw_len = i32::from_be_bytes([msg[4], msg[5], msg[6], msg[7]]);
        assert!(raw_len < 0);
        assert_eq!((-raw_len) as usize, msg.len() - 8);

        let decoded = decode_extended(&msg[8..]).unwrap();
        assert_eq!(
            decoded,
            ExtendedServerClipboard::Provide {
                utf8: Some("你好，VNC！\n第二行\n第三行\n第四行".into()),
            }
        );
    }

    #[test]
    fn caps_parses_utf8_limit_among_multiple_formats() {
        let flags = ACTION_CAPS | ACTION_PROVIDE | ACTION_NOTIFY | FORMAT_UTF8 | FORMAT_RTF | FORMAT_HTML;
        let mut body = Vec::new();
        body.extend_from_slice(&flags.to_be_bytes());
        body.extend_from_slice(&(10 * 1024 * 1024_u32).to_be_bytes()); // UTF-8
        body.extend_from_slice(&(2 * 1024 * 1024_u32).to_be_bytes()); // RTF
        body.extend_from_slice(&0_u32.to_be_bytes()); // HTML
        assert_eq!(
            decode_extended(&body).unwrap(),
            ExtendedServerClipboard::Caps {
                flags,
                utf8_limit: 10 * 1024 * 1024,
            }
        );
    }

    #[test]
    fn sync_flush_zlib_stream_without_trailer_decodes_cleanly() {
        // TigerVNC's ZlibOutStream flushes with Z_SYNC_FLUSH (no Z_FINISH Adler32 trailer).
        let text = "跨主机中文剪贴板测试 🚀\r\nLine 2\0";
        let mut raw = Vec::new();
        raw.extend_from_slice(&(text.len() as u32).to_be_bytes());
        raw.extend_from_slice(text.as_bytes());

        let mut comp = flate2::Compress::new(Compression::default(), true);
        let mut zbytes = vec![0_u8; 256];
        comp.compress(&raw, &mut zbytes, flate2::FlushCompress::Sync).unwrap();
        zbytes.truncate(comp.total_out() as usize);

        let mut body = Vec::new();
        body.extend_from_slice(&(ACTION_PROVIDE | FORMAT_UTF8).to_be_bytes());
        body.extend_from_slice(&zbytes);

        assert_eq!(
            decode_extended(&body).unwrap(),
            ExtendedServerClipboard::Provide {
                utf8: Some("跨主机中文剪贴板测试 🚀\nLine 2".into()),
            }
        );
    }

    #[test]
    fn provide_uses_sync_flush_so_inflate_returns_z_ok_for_tigervnc() {
        let msg = encode_provide_utf8("测试粘贴不断连 Hello VNC\nLine 2").unwrap();
        let zstream = &msg[12..];
        assert_eq!(&zstream[zstream.len() - 4..], &[0x00, 0x00, 0xff, 0xff]);

        // TigerVNC <= 1.11 ZlibInStream requires `inflate(..., Z_SYNC_FLUSH) == Z_OK` (not StreamEnd).
        let mut decomp = flate2::Decompress::new(true);
        let mut out = vec![0_u8; 256];
        let status = decomp
            .decompress(zstream, &mut out, flate2::FlushDecompress::Sync)
            .unwrap();
        assert!(matches!(status, Status::Ok));
        assert_eq!(decomp.total_in() as usize, zstream.len());
    }

    #[test]
    fn client_caps_advertises_max_text_for_utf8() {
        let msg = encode_client_caps();
        assert_eq!(&msg[..4], &[6, 0, 0, 0]);
        assert_eq!(i32::from_be_bytes([msg[4], msg[5], msg[6], msg[7]]), -8);
        assert_eq!(
            decode_extended(&msg[8..]).unwrap(),
            ExtendedServerClipboard::Caps {
                flags: FORMAT_UTF8
                    | ACTION_CAPS
                    | ACTION_REQUEST
                    | ACTION_PEEK
                    | ACTION_NOTIFY
                    | ACTION_PROVIDE,
                utf8_limit: MAX_TEXT as u32,
            }
        );
    }

    #[test]
    fn latin1_helpers_preserve_iso8859_1_and_replace_non_latin1() {
        let bytes = encode_latin1("café 中文\r\nhi");
        assert_eq!(bytes, b"caf\xe9 ??\nhi");
        assert_eq!(decode_latin1(b"caf\xe9\r\nhi"), "café\nhi");
    }
}
