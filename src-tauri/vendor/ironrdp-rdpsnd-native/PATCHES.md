# Nexterm playback patch

Upstream is the crates.io release of ironrdp-rdpsnd-native 0.8.0 by Devolutions and Teleport.
The crate archive SHA-256 is 03efdf6b486987efb6c1c0f9038742f0fb5a5d7e527955f8dbde11cfe46c0e89.
See LICENSE-MIT and LICENSE-APACHE.

- The CPAL output callback applies PlaybackVolume to each pane independently. Its two RDP channels share local gain and server volume. A new login clears the previous server balance.
- Node can suspend both sound channels without overwriting the user's volume. After resume, old device callbacks remain silent and the next wave opens a fresh decoder and sample buffer.
- The Windows process mixer is shared by all panes, so the session_volume module and its endpoint helper are omitted.
- The manifest uses ironrdp-rdpsnd 0.12 to match the viewer and omits examples, development dependencies and lints. Codec negotiation, decoding, device switching and latency handling are unchanged.
- Regression coverage lives in the Nexterm desktop audio tests.
