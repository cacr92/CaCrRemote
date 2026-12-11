//! Windows system-audio capture, from
//! `platform/windows/speaker_capturer/process_audio_loopback.cpp`.
//!
//! WASAPI process loopback excludes this process tree, so the remote audio
//! the viewer hears is not captured and sent back. The stream is requested as
//! 48 kHz mono S16, the format the capture controller forwards.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::{implement, IUnknown, Interface, Ref, Result as WinResult, GUID};
use windows::Win32::Foundation::{
    CloseHandle, E_POINTER, HANDLE, RPC_E_CHANGED_MODE, WAIT_OBJECT_0,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};
use windows::Win32::System::Variant::VT_BLOB;

use crate::speaker_capture::{SpeakerCapturer, SpeakerSink};

/// 20 ms of 48 kHz mono S16, in 100 ns units.
const BUFFER_DURATION: i64 = 200_000;
const ACTIVATION_TIMEOUT_MS: u32 = 3_000;
const SAMPLE_RATE: u32 = 48_000;

/// Fixed event context, as in the C++ capturer, so our mute is attributable.
const MUTE_CONTEXT: GUID = GUID::from_u128(0x4f93877b_e30a_4887_b619_b1e2c4208f04);

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationHandler {
    ready: usize,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> WinResult<()> {
        // SAFETY: `ready` is an event handle created for this activation and
        // kept open until `GetActivateResult` returned.
        unsafe {
            let _ = SetEvent(HANDLE(self.ready as *mut c_void));
        }
        Ok(())
    }
}

/// Initializes COM on this thread; `Some(true)` means this call owns the
/// apartment and must balance it with `CoUninitialize`. `RPC_E_CHANGED_MODE`
/// means another apartment is already active and must be reused as is.
fn initialize_com() -> Option<bool> {
    // SAFETY: no pointers are passed; COM is process-wide.
    let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if result == RPC_E_CHANGED_MODE {
        Some(false)
    } else if result.is_ok() {
        // S_FALSE is a successful call too and needs its CoUninitialize.
        Some(true)
    } else {
        None
    }
}

/// Mutes the default render endpoint and returns its volume interface when
/// this call owns the mute; `None` means the endpoint was already muted.
fn mute_default_endpoint() -> WinResult<Option<IAudioEndpointVolume>> {
    // SAFETY: runs on the capture thread after `initialize_com`; the COM
    // objects stay alive through their interface pointers.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None::<&IUnknown>, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
        if volume.GetMute()?.as_bool() {
            return Ok(None);
        }
        volume.SetMute(true, &MUTE_CONTEXT)?;
        Ok(Some(volume))
    }
}

/// Unmutes the endpoint this capturer muted, unless it is already unmuted.
fn restore_default_endpoint(volume: &IAudioEndpointVolume) {
    // shortcut: external unmute is detected here at stop instead of live via
    // IAudioEndpointVolumeCallback; upgrade to the callback if a future change
    // must react while capture runs.
    // SAFETY: `volume` is the endpoint handle this capturer muted on this
    // thread, never a re-resolved device.
    if unsafe { volume.GetMute() }.is_ok_and(|muted| muted.as_bool()) {
        let _ = unsafe { volume.SetMute(false, &MUTE_CONTEXT) };
    }
}

/// Opens the process loopback client and starts it with a 48 kHz mono format.
fn open_client() -> WinResult<(IAudioClient, IAudioCaptureClient, HANDLE)> {
    let ready = unsafe { CreateEventW(None, false, false, None)? };
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
        ready: ready.0 as usize,
    }
    .into();
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        ..Default::default()
    };
    params.Anonymous.ProcessLoopbackParams = AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
        TargetProcessId: std::process::id(),
        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    };
    let mut activation = PROPVARIANT::default();
    // SAFETY: `VT_BLOB` reads only the blob arm, which is written here, and
    // `params` outlives the activation call.
    unsafe {
        let variant = &mut *activation.Anonymous.Anonymous;
        variant.vt = VT_BLOB;
        variant.Anonymous.blob = windows::Win32::System::Com::BLOB {
            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast::<u8>(),
        };
    }
    let result = (|| {
        let operation = unsafe {
            ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&activation),
                &handler,
            )?
        };
        if unsafe { WaitForSingleObject(ready, ACTIVATION_TIMEOUT_MS) } != WAIT_OBJECT_0 {
            return Err(windows::core::Error::from(
                windows::Win32::Foundation::E_FAIL,
            ));
        }
        let mut activated = windows::core::HRESULT(0);
        let mut interface = None;
        unsafe { operation.GetActivateResult(&mut activated, &mut interface)? };
        activated.ok()?;
        let client: IAudioClient = interface
            .ok_or_else(|| windows::core::Error::from(E_POINTER))?
            .cast()?;
        let available = unsafe { CreateEventW(None, false, false, None)? };
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                BUFFER_DURATION,
                0,
                &format,
                None,
            )?;
            client.SetEventHandle(available)?;
        }
        let capture: IAudioCaptureClient = unsafe { client.GetService()? };
        unsafe { client.Start()? };
        Ok((client, capture, available))
    })();
    let _ = unsafe { CloseHandle(ready) };
    result
}

/// Reads buffers until the stop event is signalled.
fn read_loop(
    capture: &IAudioCaptureClient,
    stop: HANDLE,
    available: HANDLE,
    sink: &mut SpeakerSink,
    running: &AtomicBool,
) {
    let mut silence: Vec<i16> = Vec::new();
    loop {
        let wait = unsafe { WaitForMultipleObjects(&[stop, available], false, INFINITE) };
        if wait.0 != WAIT_OBJECT_0.0 + 1 {
            break;
        }
        loop {
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            if unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }.is_err()
                || data.is_null()
            {
                break;
            }
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                silence.clear();
                silence.resize(frames as usize, 0);
                sink(&silence);
            } else {
                // SAFETY: `data` holds one buffer of `frames` mono S16 frames
                // until the matching ReleaseBuffer below.
                sink(unsafe { std::slice::from_raw_parts(data.cast::<i16>(), frames as usize) });
            }
            let _ = unsafe { capture.ReleaseBuffer(frames) };
        }
        if !running.load(Ordering::Relaxed) {
            break;
        }
    }
}

/// One WASAPI process-loopback stream; capture runs on its own thread.
pub struct WindowsSpeakerCapturer {
    stop: Option<HANDLE>,
    thread: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
    mute_local_output: bool,
}

impl WindowsSpeakerCapturer {
    pub fn new() -> Self {
        Self {
            stop: None,
            thread: None,
            running: Arc::new(AtomicBool::new(false)),
            mute_local_output: false,
        }
    }
}

impl Default for WindowsSpeakerCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeakerCapturer for WindowsSpeakerCapturer {
    fn start(&mut self, mut sink: SpeakerSink) -> bool {
        if self.running.load(Ordering::Relaxed) {
            return true;
        }
        self.stop();
        let Ok(stop) = (unsafe { CreateEventW(None, true, false, None) }) else {
            return false;
        };
        let (sender, receiver) = mpsc::channel();
        let running = Arc::clone(&self.running);
        let stop_raw = stop.0 as usize;
        let mute = self.mute_local_output;
        let thread = thread::spawn(move || {
            // SAFETY: the capture thread owns COM and both event handles; the
            // stop handle stays open until `stop` joined this thread.
            let stop = HANDLE(stop_raw as *mut c_void);
            let Some(uninit_com) = initialize_com() else {
                let _ = sender.send(false);
                return;
            };
            // Mute before capture starts, so a failed mute fails the start.
            let muted = if mute {
                let Ok(volume) = mute_default_endpoint() else {
                    let _ = sender.send(false);
                    if uninit_com {
                        unsafe { CoUninitialize() };
                    }
                    return;
                };
                volume
            } else {
                None
            };
            match open_client() {
                Ok((client, capture, available)) => {
                    running.store(true, Ordering::Relaxed);
                    let _ = sender.send(true);
                    read_loop(&capture, stop, available, &mut sink, &running);
                    running.store(false, Ordering::Relaxed);
                    let _ = unsafe { client.Stop() };
                    let _ = unsafe { CloseHandle(available) };
                }
                Err(_) => {
                    let _ = sender.send(false);
                }
            }
            // `stop` joins this thread, so the endpoint is restored before
            // stop returns; Drop goes through stop too.
            if let Some(volume) = muted {
                restore_default_endpoint(&volume);
            }
            if uninit_com {
                unsafe { CoUninitialize() };
            }
        });
        let started = receiver
            .recv_timeout(Duration::from_millis(ACTIVATION_TIMEOUT_MS as u64 + 500))
            .unwrap_or(false);
        if !started {
            unsafe {
                let _ = SetEvent(stop);
            }
            let _ = thread.join();
            unsafe {
                let _ = CloseHandle(stop);
            }
            return false;
        }
        self.stop = Some(stop);
        self.thread = Some(thread);
        true
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(stop) = self.stop.take() {
            unsafe {
                let _ = SetEvent(stop);
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            unsafe {
                let _ = CloseHandle(stop);
            }
        }
    }

    fn set_mute_local_output(&mut self, mute: bool) {
        self.mute_local_output = mute;
    }
}

impl Drop for WindowsSpeakerCapturer {
    fn drop(&mut self) {
        self.stop();
    }
}
