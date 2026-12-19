//! Large desktop batches can be tens of MB. On Windows, keep their bytes in
//! WebView2 read-only mappings and use the same ordered Tauri channel for the
//! notifications, resize barriers, cursor messages and fallback batches.
use tauri::ipc::{Channel, InvokeResponseBody};

use super::frame::{self, FrameSink, Framebuffer, Rect};

pub(super) struct ChannelSink {
    channel: Channel<InvokeResponseBody>,
    owner: String,
    #[cfg(windows)]
    buffers: Option<win::Buffers>,
}

impl ChannelSink {
    pub(super) fn new(
        window: tauri::WebviewWindow,
        channel: Channel<InvokeResponseBody>,
        shared_buffers: bool,
    ) -> Self {
        #[cfg(not(windows))]
        let _ = shared_buffers;
        Self {
            owner: window.label().to_owned(),
            #[cfg(windows)]
            buffers: shared_buffers.then(|| win::Buffers::new(window, channel.id())),
            channel,
        }
    }

    #[cfg(windows)]
    fn retire(&self) {
        if let Some(buffers) = &self.buffers {
            for id in buffers.retire() {
                let mut message = vec![7];
                message.extend_from_slice(&id.to_le_bytes());
                let _ = self.channel.send(InvokeResponseBody::Raw(message));
            }
        }
    }
}

impl FrameSink for ChannelSink {
    fn owner(&self) -> Option<&str> {
        Some(&self.owner)
    }

    fn send(&self, frame: Vec<u8>) -> bool {
        #[cfg(windows)]
        if frame.first() == Some(&frame::MSG_RESIZE) {
            self.retire();
        }
        self.channel.send(InvokeResponseBody::Raw(frame)).is_ok()
    }

    fn batch(&self, fb: &Framebuffer, seq: u32, rects: &[Rect]) {
        #[cfg(windows)]
        if let Some(id) = self.buffers.as_ref().and_then(|b| b.write(fb, seq, rects)) {
            let mut message = vec![6];
            message.extend_from_slice(&seq.to_le_bytes());
            message.extend_from_slice(&id.to_le_bytes());
            self.send(message);
            return;
        }
        self.send(frame::encode_batch(fb, seq, rects));
    }

    #[cfg(windows)]
    fn buffer_ready(&self, id: u32) -> bool {
        self.buffers.as_ref().is_some_and(|b| b.ready(id))
    }

    #[cfg(windows)]
    fn release_through(&self, seq: u32) {
        if let Some(buffers) = &self.buffers {
            buffers.release_through(seq);
        }
    }

    #[cfg(windows)]
    fn buffer_lost(&self, id: u32, seq: u32) -> bool {
        if self.buffers.as_ref().is_some_and(|b| b.disable(id, seq)) {
            self.retire();
            return true;
        }
        false
    }

    #[cfg(windows)]
    fn finish(&self) {
        if let Some(buffers) = &self.buffers {
            buffers.stop();
        }
        self.retire();
    }
}

#[cfg(windows)]
impl Drop for ChannelSink {
    fn drop(&mut self) {
        self.retire();
    }
}

#[cfg(windows)]
mod win {
    use std::sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    };

    use tauri::{webview::PlatformWebview, WebviewWindow};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Environment12, ICoreWebView2_17, COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
    };
    use windows::{
        core::{Interface, HSTRING},
        Win32::{
            Foundation::HANDLE,
            System::Memory::{
                MapViewOfFile, UnmapViewOfFile, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
            },
        },
    };

    use super::{frame, Framebuffer, Rect};
    use crate::desktop::lock;

    // Two slots at most. A 4K frame fits; unusually large surfaces and tiny
    // deltas still have the ordinary channel. No allocation at desktop login.
    const MIN_BATCH: usize = 128 * 1024;
    const MAX_BATCH: usize = 32 * 1024 * 1024;
    static NEXT_ID: AtomicU32 = AtomicU32::new(1);

    pub(super) struct Buffers {
        window: WebviewWindow,
        channel_id: u32,
        pool: Arc<Mutex<Pool>>,
    }

    #[derive(Default)]
    struct Pool {
        disabled: bool,
        slots: Vec<Slot>,
    }

    struct Slot {
        id: u32,
        mapping: Option<Mapping>,
        ready: bool,
        busy: Option<u32>,
    }

    impl Pool {
        fn ready(&mut self, id: u32) -> bool {
            let Some(slot) = self.slots.iter_mut().find(|s| s.id == id) else {
                return false;
            };
            if slot.mapping.is_none() || self.disabled {
                return false;
            }
            slot.ready = true;
            true
        }

        fn release_through(&mut self, seq: u32) {
            // A valid cumulative ACK has consumed every earlier channel
            // message. The stall timer alone never unlocks mapped bytes.
            for slot in &mut self.slots {
                if slot
                    .busy
                    .is_some_and(|sent| seq.wrapping_sub(sent) < (1 << 31))
                {
                    slot.busy = None;
                }
            }
        }

        fn disable(&mut self, id: u32, seq: u32) -> bool {
            if !self.slots.iter().any(|s| s.id == id && s.busy == Some(seq)) {
                return false;
            }
            self.disabled = true;
            true
        }
    }

    impl Buffers {
        pub(super) fn new(window: WebviewWindow, channel_id: u32) -> Self {
            Self {
                window,
                channel_id,
                pool: Default::default(),
            }
        }

        pub(super) fn ready(&self, id: u32) -> bool {
            lock(&self.pool).ready(id)
        }

        pub(super) fn release_through(&self, seq: u32) {
            lock(&self.pool).release_through(seq);
        }

        pub(super) fn disable(&self, id: u32, seq: u32) -> bool {
            lock(&self.pool).disable(id, seq)
        }

        pub(super) fn retire(&self) -> Vec<u32> {
            lock(&self.pool).slots.drain(..).map(|s| s.id).collect()
        }

        pub(super) fn stop(&self) {
            lock(&self.pool).disabled = true;
        }

        pub(super) fn write(&self, fb: &Framebuffer, seq: u32, rects: &[Rect]) -> Option<u32> {
            let len = frame::batch_len(rects);
            if !(MIN_BATCH..=MAX_BATCH).contains(&len) {
                return None;
            }
            let mut pool = lock(&self.pool);
            if pool.disabled {
                return None;
            }
            for slot in &mut pool.slots {
                if !slot.ready || slot.busy.is_some() {
                    continue;
                }
                let map = slot.mapping.as_mut()?;
                if len > map.size {
                    continue;
                }
                let mut offset = 0;
                frame::write_batch(fb, seq, rects, |bytes| {
                    map.write(offset, bytes);
                    offset += bytes.len();
                });
                debug_assert_eq!(len, offset);
                slot.busy = Some(seq);
                return Some(slot.id);
            }
            if pool.slots.len() >= frame::WINDOW as usize {
                return None;
            }
            // Always return a normal frame while a slot is being installed.
            // The native callback only posts zero-filled buffers. No desktop
            // pixels enter the mapping until its owner confirms receipt.
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            pool.slots.push(Slot {
                id,
                mapping: None,
                ready: false,
                busy: None,
            });
            drop(pool);
            let capacity = (fb.data.len() + 7 + 8 * frame::MAX_RECTS).min(MAX_BATCH);
            let weak = Arc::downgrade(&self.pool);
            let channel = self.channel_id;
            if self
                .window
                .with_webview(move |webview| {
                    let Some(pool) = weak.upgrade() else { return };
                    let mut pool = lock(&pool);
                    let Some(slot) = pool.slots.iter_mut().find(|slot| slot.id == id) else {
                        return;
                    };
                    slot.mapping = Mapping::post(webview, channel, id, capacity).ok();
                    if slot.mapping.is_none() {
                        pool.disabled = true;
                    }
                })
                .is_err()
            {
                lock(&self.pool).disabled = true;
            }
            None
        }
    }

    struct Mapping {
        view: MEMORY_MAPPED_VIEW_ADDRESS,
        size: usize,
    }

    // SAFETY: this is an independent kernel mapping. No WebView2/COM objects
    // leave the UI thread. All writes and unmapping are serialized by the pool.
    unsafe impl Send for Mapping {}

    impl Mapping {
        fn post(
            webview: PlatformWebview,
            channel: u32,
            id: u32,
            size: usize,
        ) -> windows::core::Result<Self> {
            let meta = HSTRING::from(format!(
                r#"{{"kind":"nexterm-desktop","channelId":{channel},"bufferId":{id}}}"#
            ));
            // SAFETY: called on the window thread. Map our own view of the
            // borrowed handle before releasing the COM buffer. The mapping
            // and the read-only renderer view have independent lifetimes.
            unsafe {
                let env: ICoreWebView2Environment12 = webview.environment().cast()?;
                let core: ICoreWebView2_17 = webview.controller().CoreWebView2()?.cast()?;
                let buffer = env.CreateSharedBuffer(size as u64)?;
                let mut handle = HANDLE::default();
                buffer.FileMappingHandle(&mut handle)?;
                let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, size);
                if view.Value.is_null() {
                    return Err(windows::core::Error::from_thread());
                }
                let map = Self { view, size };
                core.PostSharedBufferToScript(
                    &buffer,
                    COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
                    &meta,
                )?;
                Ok(map)
            }
        }

        fn write(&mut self, offset: usize, bytes: &[u8]) {
            assert!(offset <= self.size && bytes.len() <= self.size - offset);
            // SAFETY: valid range checked above, the source is ordinary Rust
            // storage and never aliases the mapping. Only idle slots are filled.
            unsafe {
                let dst = self.view.Value.cast::<u8>().add(offset);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            }
        }
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: uniquely owned view from MapViewOfFile.
            unsafe {
                let _ = UnmapViewOfFile(self.view);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn pending(id: u32, seq: u32) -> Slot {
            Slot {
                id,
                mapping: None,
                ready: false,
                busy: Some(seq),
            }
        }

        #[test]
        fn only_cumulative_ack_releases_busy_slots_across_wraparound() {
            let mut pool = Pool {
                slots: vec![pending(10, u32::MAX), pending(11, 0)],
                ..Pool::default()
            };
            pool.release_through(u32::MAX - 1);
            assert!(pool.slots.iter().all(|slot| slot.busy.is_some()));
            pool.release_through(u32::MAX);
            assert_eq!(pool.slots[0].busy, None);
            assert_eq!(pool.slots[1].busy, Some(0));
            pool.release_through(1);
            assert!(pool.slots.iter().all(|slot| slot.busy.is_none()));
        }

        #[test]
        fn readiness_and_failure_require_the_corresponding_slot_and_batch() {
            let mut pool = Pool {
                slots: vec![pending(17, 7)],
                ..Pool::default()
            };
            assert!(!pool.ready(18));
            assert!(!pool.ready(17), "empty slot is not posted yet");
            assert!(!pool.disable(17, 6));
            assert!(!pool.disable(16, 7));
            assert!(!pool.disabled);
            assert!(pool.disable(17, 7));
            assert!(pool.disabled);
        }
    }
}
