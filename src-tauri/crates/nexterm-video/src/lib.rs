//! Low-latency Windows Media Foundation codecs for the RDP graphics pipeline.
#![cfg(windows)]

mod decode;
mod encode;
mod mf;

pub use decode::{decoder, node_decoder};
pub use encode::Encoder;

#[cfg(test)]
mod tests;
