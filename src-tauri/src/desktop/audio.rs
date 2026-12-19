//! Keep Media Foundation optional for both RDP sound channels. The native
//! backend probes AAC by calling MFStartup while choosing server formats.

use ironrdp_rdpsnd::client::RdpsndClientHandler;
use ironrdp_rdpsnd::pdu::{AudioFormat, AudioFormatFlags, PitchPdu, VolumePdu, WaveFormat};
use ironrdp_rdpsnd_native::cpal::RdpsndBackend;
pub(super) use ironrdp_rdpsnd_native::cpal::PlaybackVolume;
use std::{borrow::Cow, time::Duration};

pub(super) fn playback(volume: PlaybackVolume) -> Box<dyn RdpsndClientHandler> {
    let backend = RdpsndBackend::with_volume(volume);
    #[cfg(windows)]
    if !aac_runtime() {
        return Box::new(WithoutAac::new(backend));
    }
    Box::new(backend)
}

#[cfg(windows)]
fn aac_runtime() -> bool {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        // SAFETY: Load only the OS component. Keep the one module reference
        // for the process lifetime, including all subsequent delay imports.
        // The pointers are queried for presence, not called through a cast.
        unsafe {
            let dll = LoadLibraryExW(
                windows_sys::w!("mfplat.dll"),
                0,
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            dll != 0
                && [
                    c"MFStartup",
                    c"MFShutdown",
                    c"MFCreateMediaType",
                    c"MFCreateSample",
                    c"MFCreateMemoryBuffer",
                    c"MFInitMediaTypeFromWaveFormatEx",
                ]
                .iter()
                .all(|name| GetProcAddress(dll, name.as_ptr().cast()).is_some())
        }
    })
}

#[derive(Debug)]
struct WithoutAac {
    backend: RdpsndBackend,
    formats: Vec<AudioFormat>,
}

impl WithoutAac {
    fn new(backend: RdpsndBackend) -> Self {
        let formats = Self::exclude_aac(backend.get_formats());
        Self { backend, formats }
    }

    fn exclude_aac(formats: &[AudioFormat]) -> Vec<AudioFormat> {
        formats
            .iter()
            .filter(|f| f.format != WaveFormat::AAC_MS)
            .cloned()
            .collect()
    }
}

impl RdpsndClientHandler for WithoutAac {
    fn get_flags(&self) -> AudioFormatFlags {
        self.backend.get_flags()
    }

    fn get_formats(&self) -> &[AudioFormat] {
        &self.formats
    }

    fn choose_formats(&self, offered: &[AudioFormat]) -> Vec<AudioFormat> {
        self.backend.choose_formats(&Self::exclude_aac(offered))
    }

    fn wave(&mut self, format: &AudioFormat, ts: u32, data: Cow<'_, [u8]>) {
        if format.format != WaveFormat::AAC_MS {
            self.backend.wave(format, ts, data);
        }
    }

    fn playback_latency(&self) -> Duration {
        self.backend.playback_latency()
    }

    fn set_volume(&mut self, volume: VolumePdu) {
        self.backend.set_volume(volume);
    }

    fn set_pitch(&mut self, pitch: PitchPdu) {
        self.backend.set_pitch(pitch);
    }

    fn close(&mut self) {
        self.backend.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_reaches_output_samples_and_mute_survives_updates_on_other_channels() {
        let pane = PlaybackVolume::default();
        let login = pane.new_login();
        let mut dynamic = playback(login.clone());
        let mut legacy = WithoutAac::new(RdpsndBackend::with_volume(login.clone()));
        let samples = |volume: &PlaybackVolume| {
            let mut pcm = [12_000i16, -12_000, 24_000, -24_000];
            volume.apply(&mut pcm, 2);
            pcm
        };
        let full = samples(&login);
        assert_eq!(full, [12_000, -12_000, 24_000, -24_000]);
        pane.set_local(50);
        assert_eq!(samples(&login), [6000, -6000, 12000, -12000]);
        dynamic.set_volume(VolumePdu { volume_left: u16::MAX, volume_right: 0 });
        assert_eq!(samples(&login), [6000, 0, 12000, 0]);
        pane.set_local(0);
        legacy.set_volume(VolumePdu { volume_left: 0, volume_right: u16::MAX });
        assert_eq!(samples(&login), [0; 4]);
        assert_eq!(samples(&PlaybackVolume::default()), full);
        let next = pane.new_login();
        assert_eq!(samples(&next), [0; 4]);
        pane.set_local(100);
        assert_eq!(samples(&login), [0, -12000, 0, -24000]);
        assert_eq!(samples(&next), full);
    }

    #[test]
    fn suspended_node_discards_old_playout_even_if_device_missed_the_lock() {
        let pane = PlaybackVolume::default();
        let channel = pane.new_login();
        let samples = |epoch| {
            let mut pcm = [12_000_i16, -12_000];
            channel.apply_stream(epoch, &mut pcm, 2);
            pcm
        };
        pane.set_local(40);
        assert_eq!(samples(0), [4800, -4800]);
        pane.set_media_epoch(1);
        assert_eq!(samples(0), [0, 0]);
        assert_eq!(samples(1), [0, 0]);
        pane.set_media_epoch(2);
        assert_eq!(samples(0), [0, 0]);
        assert_eq!(samples(2), [4800, -4800]);
        pane.set_local(0);
        pane.set_media_epoch(4);
        assert_eq!(samples(4), [0, 0]);
        pane.set_local(100);
        assert_eq!(samples(2), [0, 0]);
        assert_eq!(samples(4), [12_000, -12_000]);
    }

    #[test]
    fn without_media_foundation_opus_remains_available_but_aac_is_not_probed() {
        let mut audio = WithoutAac::new(RdpsndBackend::new());
        assert!(audio
            .get_formats()
            .iter()
            .all(|f| f.format != WaveFormat::AAC_MS));
        let opus = audio
            .get_formats()
            .iter()
            .find(|f| f.format == WaveFormat::OPUS)
            .unwrap()
            .clone();
        let aac = AudioFormat {
            format: WaveFormat::AAC_MS,
            ..opus.clone()
        };
        let chosen = audio.choose_formats(&[aac.clone(), opus]);
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen[0].format, WaveFormat::OPUS);
        audio.wave(&aac, 0, Cow::Borrowed(&[]));
        assert_eq!(audio.playback_latency(), Duration::ZERO);
        audio.close();
    }
}
