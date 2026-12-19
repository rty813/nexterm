//! The UI and Node can run on Windows editions without the Media Feature Pack.
//! Resolve MFPlat only when a desktop requests a codec. All COM objects and
//! operations for a transform live on one private MTA thread, even if the RDP
//! connection migrates between Tokio worker threads.
use std::{
    mem::ManuallyDrop,
    ptr,
    sync::mpsc::{self, SyncSender},
    thread,
    time::Duration,
};

use anyhow::{anyhow, ensure, Context, Result};
use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::{
    core::{GUID, HRESULT},
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED},
    },
};

type Create<T> = unsafe extern "system" fn(*mut Option<T>) -> HRESULT;
type CreateBuffer = unsafe extern "system" fn(u32, u32, *mut Option<IMFMediaBuffer>) -> HRESULT;
type Enumerate = unsafe extern "system" fn(
    GUID,
    u32,
    *const MFT_REGISTER_TYPE_INFO,
    *const MFT_REGISTER_TYPE_INFO,
    *mut *mut Option<IMFActivate>,
    *mut u32,
) -> HRESULT;

pub(crate) struct Media {
    create_type: Create<IMFMediaType>,
    create_sample: Create<IMFSample>,
    create_buffer: CreateBuffer,
    enumerate: Enumerate,
    shutdown: unsafe extern "system" fn() -> HRESULT,
    _dll: Library,
}

impl Media {
    fn start() -> Result<Self> {
        // SAFETY: symbols match mfapi.h. The system DLL is held until after
        // MFShutdown and all of this thread's interfaces have been released.
        unsafe {
            let dll = Library::load_with_flags("mfplat.dll", LOAD_LIBRARY_SEARCH_SYSTEM32)?;
            let start =
                *dll.get::<unsafe extern "system" fn(u32, u32) -> HRESULT>(b"MFStartup\0")?;
            let create_type = *dll.get::<Create<IMFMediaType>>(b"MFCreateMediaType\0")?;
            let create_sample = *dll.get::<Create<IMFSample>>(b"MFCreateSample\0")?;
            let create_buffer = *dll.get::<CreateBuffer>(b"MFCreateAlignedMemoryBuffer\0")?;
            let enumerate = *dll.get::<Enumerate>(b"MFTEnumEx\0")?;
            let shutdown = *dll.get::<unsafe extern "system" fn() -> HRESULT>(b"MFShutdown\0")?;
            start(MF_VERSION, MFSTARTUP_NOSOCKET).ok()?;
            Ok(Self {
                create_type,
                create_sample,
                create_buffer,
                enumerate,
                shutdown,
                _dll: dll,
            })
        }
    }

    pub fn video_type(&self, subtype: &GUID) -> Result<IMFMediaType> {
        let mut ty = None;
        unsafe {
            (self.create_type)(&mut ty).ok()?;
            let ty = ty.context("MFCreateMediaType returned no type")?;
            ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            ty.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            Ok(ty)
        }
    }

    /// The returned activation list contains owning references.
    pub fn hardware_encoders(&self) -> Result<Vec<IMFActivate>> {
        let video = |guid| MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: guid,
        };
        let mut list = ptr::null_mut();
        let mut count = 0;
        unsafe {
            (self.enumerate)(
                MFT_CATEGORY_VIDEO_ENCODER,
                (MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER).0 as u32,
                &video(MFVideoFormat_NV12),
                &video(MFVideoFormat_H264),
                &mut list,
                &mut count,
            )
            .ok()?;
            if list.is_null() {
                return Ok(Vec::new());
            }
            // MFTEnumEx allocates a CoTaskMem array. Take the entries before
            // freeing the array so each interface is released exactly once.
            let items = std::slice::from_raw_parts_mut(list, count as usize)
                .iter_mut()
                .filter_map(Option::take)
                .collect();
            CoTaskMemFree(Some(list.cast()));
            Ok(items)
        }
    }

    fn sample(&self, bytes: u32, alignment: u32) -> Result<(IMFSample, IMFMediaBuffer)> {
        ensure!(
            (1..=128 * 1024 * 1024).contains(&bytes),
            "invalid MF buffer size {bytes}"
        );
        ensure!(alignment <= 65536, "unsupported MF buffer alignment");
        let mut sample = None;
        let mut buffer = None;
        unsafe {
            (self.create_sample)(&mut sample).ok()?;
            let sample = sample.context("MFCreateSample returned no sample")?;
            let mask = alignment.max(64).next_power_of_two() - 1;
            (self.create_buffer)(bytes, mask, &mut buffer).ok()?;
            let buffer = buffer.context("MFCreateAlignedMemoryBuffer returned no buffer")?;
            sample.AddBuffer(&buffer)?;
            Ok((sample, buffer))
        }
    }

    pub fn input(&self, data: &[u8], time: i64, duration: i64) -> Result<IMFSample> {
        let len = u32::try_from(data.len())?;
        let (sample, buffer) = self.sample(len, 0)?;
        unsafe {
            let mut dst = ptr::null_mut();
            buffer.Lock(&mut dst, None, None)?;
            // This fresh, nonempty allocation is guaranteed to fit data.
            ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(len)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
        }
        Ok(sample)
    }

    pub fn output(&self, transform: &IMFTransform) -> Result<Output> {
        let info = unsafe { transform.GetOutputStreamInfo(0)? };
        let provides =
            MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
        let sample = if info.dwFlags & provides as u32 == 0 {
            Some(self.sample(info.cbSize, info.cbAlignment)?.0)
        } else {
            None
        };
        let mut slot = MFT_OUTPUT_DATA_BUFFER {
            pSample: ManuallyDrop::new(sample),
            ..Default::default()
        };
        let mut status = 0;
        let (result, sample) = unsafe {
            let result = transform.ProcessOutput(0, std::slice::from_mut(&mut slot), &mut status);
            // The generated ABI struct uses ManuallyDrop for both owning
            // fields. Also release them on NEED_MORE_INPUT and STREAM_CHANGE.
            ManuallyDrop::drop(&mut slot.pEvents);
            (result, ManuallyDrop::take(&mut slot.pSample))
        };
        match result {
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Output::Pending),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Output::Changed),
            Err(e) => Err(e.into()),
            Ok(()) => Ok(Output::Sample(
                sample.context("MFT returned no output sample")?,
            )),
        }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.shutdown)();
        }
    }
}

pub(crate) enum Output {
    Sample(IMFSample),
    Pending,
    Changed,
}

pub(crate) fn read<T>(sample: &IMFSample, consume: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
    struct Locked(IMFMediaBuffer);
    impl Drop for Locked {
        fn drop(&mut self) {
            unsafe {
                let _ = self.0.Unlock();
            }
        }
    }
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut bytes, mut cap, mut len) = (ptr::null_mut(), 0, 0);
        buffer.Lock(&mut bytes, Some(&mut cap), Some(&mut len))?;
        let _guard = Locked(buffer);
        ensure!(
            !bytes.is_null() && len > 0 && len <= cap && len <= 128 * 1024 * 1024,
            "invalid MFT output buffer"
        );
        // Valid for the duration of the lock. The slice cannot outlive this call.
        consume(std::slice::from_raw_parts(bytes, len as usize))
    }
}

pub(crate) fn begin(transform: &IMFTransform) -> Result<()> {
    unsafe {
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }
    Ok(())
}

pub(crate) fn end(transform: &IMFTransform) {
    unsafe {
        let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

type Job<T> = Box<dyn FnOnce(&Media, &mut T) + Send>;

/// No unbounded video queue. A hung driver cannot block the app indefinitely.
/// Dropping the sender closes the worker once its current call has completed.
pub(crate) struct Worker<T> {
    jobs: Option<SyncSender<Job<T>>>,
    stopped: mpsc::Receiver<()>,
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        drop(self.jobs.take());
        // Wait for normal transform/MF/COM teardown before the caller starts
        // another session. Don't hold up disconnection on a stalled driver.
        let _ = self.stopped.recv_timeout(Duration::from_millis(250));
    }
}

const TIMEOUT: Duration = Duration::from_secs(5);

impl<T: 'static> Worker<T> {
    pub fn new(
        name: &str,
        init: impl FnOnce(&Media) -> Result<T> + Send + 'static,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Job<T>>(1);
        let (started, ready) = mpsc::sync_channel(1);
        let (exited, stopped) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let setup = || -> Result<_> {
                    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
                    let apartment = Apartment;
                    let media = Media::start()?;
                    let state = init(&media)?;
                    Ok((apartment, media, state))
                };
                match setup() {
                    Ok((_apartment, media, mut state)) => {
                        let _ = started.send(Ok(()));
                        while let Ok(job) = rx.recv() {
                            job(&media, &mut state);
                        }
                        // Release all transform references before shutting down MF.
                        drop(state);
                        drop(media);
                    }
                    Err(e) => {
                        let _ = started.send(Err(e));
                    }
                }
                let _ = exited.send(());
            })?;
        ready
            .recv_timeout(TIMEOUT)
            .context("starting video worker")??;
        Ok(Self {
            jobs: Some(tx),
            stopped,
        })
    }

    pub fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Media, &mut T) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.jobs
            .as_ref()
            .context("video worker stopped")?
            .try_send(Box::new(move |media, state| {
                let _ = tx.send(f(media, state));
            }))
            .map_err(|_| anyhow!("video worker unavailable"))?;
        rx.recv_timeout(TIMEOUT)
            .context("video worker unavailable")?
    }
}
