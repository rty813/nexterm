//! A VNC peer may share its physical desktop. Only follow the pane on an
//! explicit request, with a layout the client can resize without dropping
//! screens. The framebuffer always follows server events, never a guess.

use std::time::Duration;

use tokio::time::{sleep_until, Instant};
use vnc::{DesktopLayout, ResizeError, VncClient};

use super::super::{BoxFuture, PaneSize, SessionCtx};

const DEBOUNCE: Duration = Duration::from_millis(400);

fn supported(layout: &DesktopLayout) -> bool {
    matches!(layout.screens.as_slice(), [s]
        if s.x == 0 && s.y == 0 && s.width == layout.width && s.height == layout.height)
}

#[derive(Default)]
pub(super) struct Controller {
    pending: Option<(Instant, PaneSize)>,
    reply: Option<BoxFuture<'static, Result<(), ResizeError>>>,
    refused: bool,
}

impl Controller {
    pub(super) fn observe(&mut self, ctx: &SessionCtx, layout: Option<&DesktopLayout>) {
        let allowed = !ctx.desktop.view_only && !self.refused && layout.is_some_and(supported);
        ctx.metrics().set_dynamic_resize(allowed);
        if !allowed {
            self.pending = None;
        }
    }

    pub(super) fn request(&mut self, ctx: &SessionCtx, target: Option<PaneSize>) {
        self.pending = target
            .filter(|_| ctx.metrics().dynamic_resize())
            .map(|size| (Instant::now() + DEBOUNCE, size));
    }

    pub(super) fn in_flight(&self) -> bool {
        self.reply.is_some()
    }

    /// The reply future must survive other branches of select! and mode
    /// changes. Cancelling after dispatch makes the RFB outcome uncertain.
    /// One newer size can wait behind it, and switching to Fit clears it.
    pub(super) async fn advance(&mut self, ctx: &SessionCtx, client: &VncClient) {
        if self.reply.is_none() {
            let Some((at, size)) = self.pending else {
                return std::future::pending().await;
            };
            sleep_until(at).await;
            self.pending = None;
            // The decoder can already know about a newer layout whose event
            // is still waiting behind pixel updates on the pane task.
            let Some(layout) = client.desktop_layout().filter(supported) else {
                self.observe(ctx, None);
                return;
            };
            if (layout.width, layout.height) == (size.width, size.height) {
                return;
            }
            let client = client.clone();
            self.reply = Some(Box::pin(async move {
                client
                    .resize_desktop(size.width, size.height)
                    .await
                    .map(|_| ())
            }));
        }
        let result = self.reply.as_mut().expect("resize pending").await;
        self.reply = None;
        if let Err(error) = result {
            // A refusal or unknown outcome must not trigger an automatic
            // retry on the next pane change. A temporary incompatible layout
            // can be superseded by a new server advertisement.
            self.refused = !matches!(
                error,
                ResizeError::Unsupported | ResizeError::UnsupportedLayout
            );
            self.observe(ctx, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnc::ScreenLayout;

    #[test]
    fn only_one_screen_covering_the_entire_framebuffer_is_resizable() {
        let screen = ScreenLayout {
            id: 42,
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
            flags: 1,
        };
        let layout = |screens| DesktopLayout {
            width: 1280,
            height: 720,
            screens,
        };
        assert!(supported(&layout(vec![screen])));
        assert!(!supported(&layout(vec![])));
        let half = ScreenLayout {
            width: 640,
            ..screen
        };
        let other = ScreenLayout {
            id: 7,
            x: 640,
            ..half
        };
        assert!(!supported(&layout(vec![half])));
        assert!(!supported(&layout(vec![other])));
        assert!(!supported(&layout(vec![half, other])));
    }
}
