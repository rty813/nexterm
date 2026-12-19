//! A WASAPI loopback can deliver the mix before the render endpoint's master
//! volume. Follow that endpoint, without using COM on CPAL's audio callback.

use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::Result;
use cpal::traits::DeviceTrait;
use windows::{
    core::HSTRING,
    Win32::{
        Media::Audio::{Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator},
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
        },
    },
};

#[derive(Default)]
pub(super) struct Level {
    gain: AtomicU32,
    #[cfg(test)]
    observed: AtomicBool,
}

impl Level {
    fn update(&self, muted: bool, value: f32) {
        let gain = if muted || !value.is_finite() {
            0.0
        } else {
            value.clamp(0.0, 1.0)
        };
        self.gain.store(gain.to_bits(), Ordering::Relaxed);
    }

    pub(super) fn read(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }
}

pub(super) struct Monitor {
    pub(super) level: Arc<Level>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl Monitor {
    pub(super) fn start(device: &cpal::Device) -> Result<Self> {
        // Pin the monitor to the same output CPAL opened. The default output
        // could change at any point between acquiring the two interfaces.
        let endpoint = device.id()?.1;
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(Level::default());
        let reader = {
            let stop = stop.clone();
            let level = level.clone();
            thread::Builder::new()
                .name("node-output-volume".into())
                .spawn(move || {
                    // SAFETY: this fresh thread owns the COM apartment. All
                    // interfaces are released before CoUninitialize.
                    unsafe {
                        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                            return;
                        }
                        while !stop.load(Ordering::Acquire) {
                            let Ok(output) = open(&endpoint) else {
                                thread::park_timeout(Duration::from_secs(1));
                                continue;
                            };
                            while !stop.load(Ordering::Acquire) {
                                match (output.GetMute(), output.GetMasterVolumeLevelScalar()) {
                                    (Ok(muted), Ok(volume)) => {
                                        level.update(muted.as_bool(), volume);
                                        #[cfg(test)]
                                        level.observed.store(true, Ordering::Release);
                                    }
                                    _ => {
                                        // Do not send full-volume samples from
                                        // a device we can no longer observe.
                                        level.update(true, 0.0);
                                        thread::park_timeout(Duration::from_secs(1));
                                        break;
                                    }
                                }
                                thread::park_timeout(Duration::from_millis(50));
                            }
                        }
                        CoUninitialize();
                    }
                })?
        };
        Ok(Self { level, stop, reader: Some(reader) })
    }
}

fn open(endpoint: &str) -> windows::core::Result<IAudioEndpointVolume> {
    // SAFETY: called on the monitor's COM thread, with a valid UTF-16
    // device identifier and no activation parameters.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDevice(&HSTRING::from(endpoint))?;
        device.Activate(CLSCTX_ALL, None)
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(reader) = self.reader.take() {
            reader.thread().unpark();
            let _ = reader.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Level;

    /// Never modifies the system volume, plays sound or opens a capture stream.
    #[test]
    #[ignore = "requires a Windows render endpoint"]
    fn reads_the_selected_wasapi_endpoint() {
        use std::time::{Duration, Instant};
        use cpal::traits::HostTrait;
        let device = cpal::default_host().default_output_device().expect("output endpoint");
        let monitor = super::Monitor::start(&device).expect("initialize reader");
        let end = Instant::now() + Duration::from_secs(3);
        while !monitor.level.observed.load(super::Ordering::Acquire) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(monitor.level.observed.load(super::Ordering::Acquire));
        assert!((0.0..=1.0).contains(&monitor.level.read()));
    }

    #[test]
    fn endpoint_level_is_muted_until_read_and_cannot_amplify() {
        let level = Level::default();
        assert_eq!(level.read(), 0.0);
        for (muted, system, expected) in [
            (false, 0.35, 0.35),
            (true, 1.0, 0.0),
            (false, 0.0, 0.0),
            (false, 1.2, 1.0),
            (false, f32::NAN, 0.0),
        ] {
            level.update(muted, system);
            assert_eq!(level.read(), expected);
        }
    }
}
