#![cfg_attr(doc, doc = include_str!("../README.md"))]
#![doc(html_logo_url = "https://cdnweb.devolutions.net/images/projects/devolutions/logos/devolutions-icon-shadow.svg")]
#[cfg(all(windows, feature = "aac"))]
mod aac;
#[cfg(feature = "capture")]
pub mod capture;
pub mod cpal;
pub mod device;
pub mod error;

#[cfg(feature = "capture")]
pub use capture::{RdpeaiCaptureBackend, is_pcm_capture_format, take_capture_packets};
pub use device::{AudioDeviceInfo, DeviceSelector, Direction, list_devices};
pub use error::{RdpsndNativeError, RdpsndNativeErrorKind, RdpsndNativeResult};
