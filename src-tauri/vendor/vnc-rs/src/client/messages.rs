use crate::{
    clipboard::{self, ExtendedServerClipboard},
    limits::MAX_TEXT,
    PixelFormat, Rect, VncEncoding, VncError,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug)]
pub(super) enum ClientMsg {
    SetPixelFormat(PixelFormat),
    SetEncodings(Vec<VncEncoding>, Option<crate::TightPreferences>),
    FramebufferUpdateRequest(Rect, u8),
    KeyEvent(u32, bool),
    PointerEvent(u16, u16, u8),
    ClientCutText(String),
    RawBytes(Vec<u8>),
    #[cfg(not(target_arch = "wasm32"))]
    SetDesktopSize(crate::DesktopLayout),
}

impl ClientMsg {
    pub(super) async fn write<S>(self, writer: &mut S) -> Result<(), VncError>
    where
        S: AsyncWrite + Unpin,
    {
        match self {
            ClientMsg::SetPixelFormat(pf) => {
                // +--------------+--------------+--------------+
                // | No. of bytes | Type [Value] | Description  |
                // +--------------+--------------+--------------+
                // | 1            | U8 [0]       | message-type |
                // | 3            |              | padding      |
                // | 16           | PIXEL_FORMAT | pixel-format |
                // +--------------+--------------+--------------+
                let mut payload = vec![0_u8, 0, 0, 0];
                payload.extend(<PixelFormat as Into<Vec<u8>>>::into(pf));
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::SetEncodings(mut encodings, preferences) => {
                //  +--------------+--------------+---------------------+
                // | No. of bytes | Type [Value] | Description         |
                // +--------------+--------------+---------------------+
                // | 1            | U8 [2]       | message-type        |
                // | 1            |              | padding             |
                // | 2            | U16          | number-of-encodings |
                // +--------------+--------------+---------------------+

                // This is followed by number-of-encodings repetitions of the following:
                // +--------------+--------------+---------------+
                // | No. of bytes | Type [Value] | Description   |
                // +--------------+--------------+---------------+
                // | 4            | S32          | encoding-type |
                // +--------------+--------------+---------------+
                let mut hints = Vec::new();
                if let Some(p) = preferences.filter(|_| encodings.contains(&VncEncoding::Tight)) {
                    if let (Some(tight), Some(zrle)) = (
                        encodings.iter().position(|e| *e == VncEncoding::Tight),
                        encodings.iter().position(|e| *e == VncEncoding::Zrle),
                    ) {
                        if (tight < zrle) != p.prefer_tight {
                            encodings.swap(tight, zrle);
                        }
                    }
                    hints.push(-256 + i32::from(p.compression.min(9)));
                    if let Some(quality) = p.jpeg_quality {
                        hints.push(-32 + i32::from(quality.min(9)));
                    }
                }
                let count = u16::try_from(encodings.len() + hints.len())
                    .map_err(|_| VncError::General("Too many VNC encodings".into()))?;
                let mut payload = vec![2, 0];
                payload.extend_from_slice(&count.to_be_bytes());
                for e in encodings {
                    payload.extend_from_slice(&u32::from(e).to_be_bytes());
                }
                for hint in hints {
                    payload.extend_from_slice(&hint.to_be_bytes());
                }
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::FramebufferUpdateRequest(rect, incremental) => {
                // +--------------+--------------+--------------+
                // | No. of bytes | Type [Value] | Description  |
                // +--------------+--------------+--------------+
                // | 1            | U8 [3]       | message-type |
                // | 1            | U8           | incremental  |
                // | 2            | U16          | x-position   |
                // | 2            | U16          | y-position   |
                // | 2            | U16          | width        |
                // | 2            | U16          | height       |
                // +--------------+--------------+--------------+
                let mut payload = vec![3, incremental];
                payload.extend_from_slice(&rect.x.to_be_bytes());
                payload.extend_from_slice(&rect.y.to_be_bytes());
                payload.extend_from_slice(&rect.width.to_be_bytes());
                payload.extend_from_slice(&rect.height.to_be_bytes());
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::KeyEvent(keycode, down) => {
                // +--------------+--------------+--------------+
                // | No. of bytes | Type [Value] | Description  |
                // +--------------+--------------+--------------+
                // | 1            | U8 [4]       | message-type |
                // | 1            | U8           | down-flag    |
                // | 2            |              | padding      |
                // | 4            | U32          | key          |
                // +--------------+--------------+--------------+
                let mut payload = vec![4, down as u8, 0, 0];
                payload.write_u32(keycode).await?;
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::PointerEvent(x, y, mask) => {
                // +--------------+--------------+--------------+
                // | No. of bytes | Type [Value] | Description  |
                // +--------------+--------------+--------------+
                // | 1            | U8 [5]       | message-type |
                // | 1            | U8           | button-mask  |
                // | 2            | U16          | x-position   |
                // | 2            | U16          | y-position   |
                // +--------------+--------------+--------------+
                let mut payload = vec![5, mask];
                payload.write_u16(x).await?;
                payload.write_u16(y).await?;
                writer.write_all(&payload).await?;
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            ClientMsg::SetDesktopSize(layout) => {
                layout.validate()?;
                let mut payload = vec![251, 0];
                payload.extend_from_slice(&layout.width.to_be_bytes());
                payload.extend_from_slice(&layout.height.to_be_bytes());
                payload.extend_from_slice(&[layout.screens.len() as u8, 0]);
                for screen in layout.screens {
                    payload.extend_from_slice(&screen.id.to_be_bytes());
                    payload.extend_from_slice(&screen.x.to_be_bytes());
                    payload.extend_from_slice(&screen.y.to_be_bytes());
                    payload.extend_from_slice(&screen.width.to_be_bytes());
                    payload.extend_from_slice(&screen.height.to_be_bytes());
                    payload.extend_from_slice(&screen.flags.to_be_bytes());
                }
                // Some servers release resize confirmations only with an outstanding
                // update request. Keep it ordered with the resize and bounded to one pixel.
                payload.extend_from_slice(&[3, 1, 0, 0, 0, 0, 0, 1, 0, 1]);
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::ClientCutText(s) => {
                //   +--------------+--------------+--------------+
                //   | No. of bytes | Type [Value] | Description  |
                //   +--------------+--------------+--------------+
                //   | 1            | U8 [6]       | message-type |
                //   | 3            |              | padding      |
                //   | 4            | U32          | length       |
                //   | length       | U8 array     | text         |
                //   +--------------+--------------+--------------+
                let bytes = clipboard::encode_latin1(&s);
                let mut payload = vec![6_u8, 0, 0, 0];
                payload.write_u32(bytes.len() as u32).await?;
                payload.write_all(&bytes).await?;
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::RawBytes(bytes) => {
                writer.write_all(&bytes).await?;
                Ok(())
            }
        }
    }
}

#[derive(Debug)]
pub(super) enum ServerMsg {
    FramebufferUpdate(u16),
    // SetColorMapEntries,
    Bell,
    ServerCutText(String),
    ExtendedClipboard(ExtendedServerClipboard),
}

impl ServerMsg {
    pub(super) async fn read<S>(reader: &mut S, extended_clipboard: bool) -> Result<Self, VncError>
    where
        S: AsyncRead + Unpin,
    {
        let server_msg = reader.read_u8().await?;

        match server_msg {
            0 => {
                // FramebufferUpdate
                //   +--------------+--------------+----------------------+
                //   | No. of bytes | Type [Value] | Description          |
                //   +--------------+--------------+----------------------+
                //   | 1            | U8 [0]       | message-type         |
                //   | 1            |              | padding              |
                //   | 2            | U16          | number-of-rectangles |
                //   +--------------+--------------+----------------------+
                let _padding = reader.read_u8().await?;
                let rects = reader.read_u16().await?;
                Ok(ServerMsg::FramebufferUpdate(rects))
            }
            1 => {
                // SetColorMapEntries
                Err(VncError::WrongServerMessage)
            }
            2 => {
                // Bell
                Ok(ServerMsg::Bell)
            }
            3 => {
                // ServerCutText (legacy U32 length, or signed S32 when ExtendedClipboard is active)
                let mut padding = [0; 3];
                reader.read_exact(&mut padding).await?;
                let raw_len = reader.read_u32().await?;
                if extended_clipboard && (raw_len & 0x8000_0000) != 0 {
                    let byte_len = (raw_len as i32).unsigned_abs() as usize;
                    // Cap single extended clipboard packets at 32 MiB to reject bogus frames;
                    // skip oversized (> MAX_TEXT + 64) or malformed clipboard payloads cleanly
                    // so a clipboard hiccup never drops the desktop session.
                    if byte_len > 32 * 1024 * 1024 {
                        return Err(VncError::General("VNC extended clipboard exceeds size limit".into()));
                    }
                    if byte_len > MAX_TEXT + 64 {
                        let mut left = byte_len;
                        let mut discard = [0_u8; 8192];
                        while left > 0 {
                            let step = left.min(discard.len());
                            reader.read_exact(&mut discard[..step]).await?;
                            left -= step;
                        }
                        return Ok(Self::ExtendedClipboard(ExtendedServerClipboard::Ignored));
                    }
                    let mut body = vec![0_u8; byte_len];
                    reader.read_exact(&mut body).await?;
                    let parsed = match clipboard::decode_extended(&body) {
                        Ok(ext) => ext,
                        Err(err) => {
                            tracing::warn!("Ignoring malformed extended clipboard message: {err}");
                            ExtendedServerClipboard::Ignored
                        }
                    };
                    return Ok(Self::ExtendedClipboard(parsed));
                }
                let length = raw_len as usize;
                if length > MAX_TEXT {
                    return Err(VncError::General("VNC string exceeds size limit".into()));
                }
                let mut bytes = vec![0_u8; length];
                reader.read_exact(&mut bytes).await?;
                Ok(Self::ServerCutText(clipboard::decode_latin1(&bytes)))
            }
            _ => Err(VncError::WrongServerMessage),
        }
    }
}
