//! A logical stream of a node link, as a tokio byte stream.
//!
//! [`NodeStream`] implements `AsyncRead + AsyncWrite + Unpin + Send`, so it can be boxed
//! into `net::BoxedStream` and used wherever a TCP socket is used today. Writes return
//! `Pending` while the stream's send window (or the link's in-flight cap) is exhausted;
//! `shutdown` sends EOF (half close); dropping the stream sends CLOSE after anything
//! still queued.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;

use super::mux::{MuxError, Shared};
use super::proto::Ctrl;

pub struct NodeStream {
    shared: Arc<Shared>,
    id: u32,
    ctrl_rx: Option<mpsc::UnboundedReceiver<Ctrl>>,
}

impl NodeStream {
    pub(super) fn new(shared: Arc<Shared>, id: u32, ctrl_rx: Option<mpsc::UnboundedReceiver<Ctrl>>) -> Self {
        NodeStream { shared, id, ctrl_rx }
    }

    /// The stream id on the link.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// A handle for sending CTRL messages (resize) that outlives moving the stream into
    /// a `BoxedStream`.
    pub fn ctrl(&self) -> CtrlSender {
        CtrlSender::new(self.shared.clone(), self.id)
    }

    /// The incoming CTRL messages (exit code, ...). Can be taken once; the channel ends
    /// when the stream or the link closes. `None` on the node side, where the
    /// `OpenHandler` got the receiver.
    pub fn take_ctrl_rx(&mut self) -> Option<mpsc::UnboundedReceiver<Ctrl>> {
        self.ctrl_rx.take()
    }

    /// Close immediately with a message the peer sees as its read error.
    pub fn abort(self, message: &str) {
        self.shared.abort(self.id, message);
    }
}

impl AsyncRead for NodeStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.shared.poll_read(self.id, cx, buf)
    }
}

impl AsyncWrite for NodeStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.shared.poll_write(self.id, cx, buf)
    }

    /// Queued frames go out on their own; nothing to wait for.
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(self.shared.shutdown(self.id))
    }
}

impl Drop for NodeStream {
    fn drop(&mut self) {
        self.shared.drop_stream(self.id);
    }
}

impl std::fmt::Debug for NodeStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeStream").field("id", &self.id).finish()
    }
}

/// Sends CTRL messages on one stream; cheap to clone.
#[derive(Clone)]
pub struct CtrlSender {
    shared: Arc<Shared>,
    id: u32,
}

impl CtrlSender {
    pub(super) fn new(shared: Arc<Shared>, id: u32) -> Self {
        CtrlSender { shared, id }
    }

    pub fn stream_id(&self) -> u32 {
        self.id
    }

    /// Also true if the controller cancelled a still-pending OPEN.
    pub fn is_closed(&self) -> bool {
        self.shared.closed(self.id)
    }

    pub fn send(&self, ctrl: &Ctrl) -> Result<(), MuxError> {
        self.shared.send_ctrl(self.id, ctrl)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), MuxError> {
        self.send(&Ctrl::Resize { cols, rows })
    }

    pub fn exit(&self, code: i32) -> Result<(), MuxError> {
        self.send(&Ctrl::Exit { code })
    }

    /// Close the stream immediately with a message (discarding queued data).
    pub fn abort(&self, message: &str) {
        self.shared.abort(self.id, message);
    }
}
