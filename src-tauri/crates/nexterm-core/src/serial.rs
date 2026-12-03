//! Serial ports: listing and opening. The app's `serial_conn.rs` runs a terminal
//! session on the opened port.

use std::time::Duration;
use anyhow::{Context, Result};
use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};

use crate::models::SerialConfig;

/// An open serial port (read timeout 50 ms).
pub type PortHandle = Box<dyn SerialPort>;

/// List serial ports present on this machine (e.g. COM3, COM4).
pub fn list_ports() -> Vec<String> {
    serialport::available_ports()
        .map(|ports| ports.into_iter().map(|p| p.port_name).collect())
        .unwrap_or_default()
}

/// Opens `port_name` (e.g. COM3, surrounding whitespace ignored) with the session's settings.
pub fn open(port_name: &str, cfg: &SerialConfig) -> Result<PortHandle> {
    let port_name = port_name.trim();
    if port_name.is_empty() {
        anyhow::bail!("未指定串口号（例如 COM3）");
    }
    serialport::new(port_name, cfg.baud_rate)
        .data_bits(data_bits(cfg))
        .parity(parity(cfg))
        .stop_bits(stop_bits(cfg))
        .flow_control(flow_control(cfg))
        .timeout(Duration::from_millis(50))
        .open()
        .with_context(|| format!("无法打开串口 {}（{} bps）", port_name, cfg.baud_rate))
}

fn data_bits(cfg: &SerialConfig) -> DataBits {
    match cfg.data_bits {
        5 => DataBits::Five,
        6 => DataBits::Six,
        7 => DataBits::Seven,
        _ => DataBits::Eight,
    }
}

fn parity(cfg: &SerialConfig) -> Parity {
    match cfg.parity.as_str() {
        "odd" => Parity::Odd,
        "even" => Parity::Even,
        _ => Parity::None,
    }
}

fn stop_bits(cfg: &SerialConfig) -> StopBits {
    if cfg.stop_bits == 2 {
        StopBits::Two
    } else {
        StopBits::One
    }
}

fn flow_control(cfg: &SerialConfig) -> FlowControl {
    match cfg.flow_control.as_str() {
        "software" => FlowControl::Software,
        "hardware" => FlowControl::Hardware,
        _ => FlowControl::None,
    }
}
