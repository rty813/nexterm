//! An authenticated, single-use RDP connection to the node's interactive desktop.
//! The Node protocol carries the byte stream and its control messages. Only the
//! Windows host binaries install a provider; the client and Linux node stay small.

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};

use super::{
    mux::OpenContext,
    proto::{OpenErr, ProtoError},
};
use crate::net::BoxedStream;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    #[default]
    Auto,
    Speed,
    Quality,
    Text,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tuning {
    pub quality: Quality,
    pub max_fps: u32,
    /// Zero means adapt without a user-specified ceiling.
    pub bandwidth_kbps: u32,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            quality: Quality::Auto,
            max_fps: 30,
            bandwidth_kbps: 0,
        }
    }
}

impl Tuning {
    pub fn validate(&self) -> Result<(), ProtoError> {
        if !(1..=60).contains(&self.max_fps) {
            return Err(ProtoError::BadOpen("桌面帧率必须在 1 到 60 之间".into()));
        }
        if self.bandwidth_kbps != 0 && !(64..=100_000).contains(&self.bandwidth_kbps) {
            return Err(ProtoError::BadOpen(
                "桌面带宽上限应为 0 或 64 到 100000 Kbps".into(),
            ));
        }
        Ok(())
    }
}

/// Effective permissions are the intersection of the request and the owner's policy.
/// Both the approval prompt and the worker receive the same immutable grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Access {
    pub view_only: bool,
    pub clipboard: bool,
    /// Older peers grant text only. File streaming requires both clipboard flags.
    #[serde(default)]
    pub clipboard_files: bool,
    pub audio: bool,
}

impl Access {
    pub fn label(self, en: bool) -> String {
        let mut parts = vec![match (self.view_only, en) {
            (true, true) => "View desktop",
            (false, true) => "Control desktop",
            (true, false) => "查看本机桌面",
            (false, false) => "控制本机桌面",
        }];
        if self.clipboard {
            parts.push(match (self.clipboard_files, en) {
                (true, true) => "Clipboard (text and files)",
                (false, true) => "Text clipboard",
                (true, false) => "剪贴板（文本及文件）",
                (false, false) => "文本剪贴板",
            });
        }
        if self.audio {
            parts.push(if en { "Audio" } else { "音频" });
        }
        parts.join(" · ")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopRequest {
    pub access: Access,
    /// Requested source for the first frame, independent of desktop authorization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_monitor: Option<u32>,
    pub tuning: Tuning,
    pub hardware_encoding: bool,
    /// Supports the ordered local-priority acknowledgement on the RDP stream.
    #[serde(default)]
    pub local_priority: bool,
}

/// Per-share Windows monitor numbers. Coordinates are physical pixels of
/// the virtual desktop, not the downscaled RDP surface. Zero means all.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Monitor {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
    pub primary: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorLayout {
    pub revision: u32,
    pub selected: u32,
    pub monitors: Vec<Monitor>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorChoice {
    pub revision: u32,
    pub monitor_id: u32,
}

/// Only the active control grant can invoke an action. The Node validates
/// the epoch again after the command crosses the independent control stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DesktopAction {
    PrivacyOn,
    PrivacyOff,
    Lock,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionRequest {
    pub id: u64,
    pub epoch: u64,
    pub action: DesktopAction,
    #[serde(default)]
    pub confirmed: bool,
}

/// Zero is a host-initiated update, including capability discovery and
/// local dismissal. Positive IDs acknowledge a single request on this share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionState {
    pub id: u64,
    pub privacy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl MonitorLayout {
    pub fn includes(&self, monitor_id: u32) -> bool {
        monitor_id == 0 || self.monitors.iter().any(|m| m.id == monitor_id)
    }

    pub fn valid(&self) -> bool {
        self.revision > 0
            && (1..=64).contains(&self.monitors.len())
            && self.includes(self.selected)
            && self.monitors.iter().filter(|m| m.primary).count() == 1
            && self.monitors.iter().enumerate().all(|(i, m)| {
                m.id != 0
                    && !self.monitors[..i].iter().any(|other| other.id == m.id)
                    && (1..=32764).contains(&m.width)
                    && (1..=32764).contains(&m.height)
                    && m.x.unsigned_abs() <= 32764
                    && m.y.unsigned_abs() <= 32764
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InputIssue {
    HigherPrivilege,
    Rejected,
}

/// Coordinates belong to the projected desktop. Contains no key or button data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pointer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_issue: Option<InputIssue>,
    pub epoch: u64,
    /// Odd while the normal desktop is unavailable, even after a new capture.
    /// This counter also advances for view-only shares.
    #[serde(default)]
    pub media_epoch: u64,
    pub paused: bool,
    pub remaining_ms: u32,
    pub x: Option<u16>,
    pub y: Option<u16>,
    pub width: u16,
    pub height: u16,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub codec: String,
    pub fps: u32,
    pub kbps: u32,
    pub rtt_ms: u32,
    pub encode_ms: u32,
    pub queued_frames: u32,
    pub target_kbps: u32,
}

/// Only in the encrypted OPEN_OK of this stream. Never persisted or sent to the UI.
#[derive(Serialize, Deserialize)]
pub struct DesktopInfo {
    pub access: Access,
    #[serde(default)]
    pub local_priority: bool,
    pub fingerprint: String,
    pub username: String,
    pub password: String,
}

/// Called after policy checks and any confirmation required by the node.
pub type Provider = fn(
    DesktopRequest,
    OpenContext,
) -> BoxFuture<'static, Result<(BoxedStream, DesktopInfo), OpenErr>>;

#[cfg(test)]
mod monitor_tests {
    use super::*;

    #[test]
    fn only_monitors_from_a_valid_layout_can_be_selected() {
        let first = Monitor {
            id: 3,
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
            primary: false,
        };
        let mut layout = MonitorLayout {
            revision: 1,
            selected: 0,
            monitors: vec![
                first.clone(),
                Monitor {
                    id: 1,
                    x: 0,
                    primary: true,
                    ..first.clone()
                },
                Monitor {
                    id: 2,
                    x: 1920,
                    ..first
                },
            ],
        };
        assert!(layout.valid());
        for id in [0, 1, 2, 3] {
            layout.selected = id;
            assert!(layout.valid());
        }
        layout.selected = 4;
        assert!(!layout.valid());
        layout.selected = 0;
        layout.monitors[0].id = 1;
        assert!(!layout.valid());
        layout.monitors[0].id = 3;
        layout.monitors[0].x = i32::MIN;
        assert!(!layout.valid());
        layout.monitors[0].x = -1920;
        layout.monitors[1].primary = false;
        assert!(!layout.valid());
        layout.monitors[1].primary = true;
        layout.revision = 0;
        assert!(!layout.valid());
    }
}
