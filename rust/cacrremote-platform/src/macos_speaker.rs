//! macOS system-audio capture, from
//! `platform/macos/speaker_capturer/speaker_capturer_macosx.mm`.
//!
//! ScreenCaptureKit delivers 48 kHz mono audio as CMSampleBuffers. When the
//! host asks to mute its own playback, capture moves to a muted Core Audio
//! process tap (`macos_muted_tap`) instead.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_core_audio_types::{
    kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved,
    kAudioFormatFlagIsSignedInteger, kAudioFormatLinearPCM, AudioBuffer, AudioBufferList,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
    CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput,
    SCStreamOutputType,
};

use crate::macos_muted_tap::MacMutedTapCapturer;
use crate::macos_sck::{shareable_content, wait_start};
use crate::speaker_capture::{SpeakerCapturer, SpeakerSink};

const SAMPLE_RATE: f64 = 48_000.0;
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// The two planes an audio buffer list can hold; the C struct declares one.
#[repr(C)]
struct AudioBufferList2 {
    count: u32,
    buffers: [AudioBuffer; 2],
}

impl AudioBufferList2 {
    fn zeroed() -> Self {
        // SAFETY: all zeroes is a valid bit pattern for this plain C layout.
        unsafe { std::mem::zeroed() }
    }
}

/// Mixes `frames` frames of `channels` down to mono S16. `right` starts at the
/// second sample of interleaved input, or is the second plane when planar.
/// `offsetof(AudioBufferList, mBuffers) + planes * sizeof(AudioBuffer)`;
/// CoreMedia rejects a larger list than it asks for.
fn buffer_list_size(planes: usize) -> usize {
    std::mem::size_of::<AudioBufferList>()
        + planes.saturating_sub(1) * std::mem::size_of::<AudioBuffer>()
}

fn downmix_float(
    left: &[f32],
    right: &[f32],
    frames: usize,
    channels: usize,
    planar: bool,
) -> Vec<i16> {
    let stride = if planar { 1 } else { channels };
    (0..frames)
        .map(|frame| {
            let first = left[frame * stride];
            let second = if channels == 1 {
                first
            } else {
                right[frame * stride]
            };
            let value = ((first + second) * 0.5).clamp(-1.0, 1.0);
            if value.is_finite() {
                (value * 32767.0) as i16
            } else {
                0
            }
        })
        .collect()
}

fn downmix_int(
    left: &[i16],
    right: &[i16],
    frames: usize,
    channels: usize,
    planar: bool,
) -> Vec<i16> {
    let stride = if planar { 1 } else { channels };
    (0..frames)
        .map(|frame| {
            let first = i32::from(left[frame * stride]);
            let second = if channels == 1 {
                first
            } else {
                i32::from(right[frame * stride])
            };
            ((first + second) / 2) as i16
        })
        .collect()
}

/// Converts one ScreenCaptureKit audio sample buffer to mono S16 PCM, using
/// the same accept/reject rules as the native capturer.
unsafe fn pcm_from_sample_buffer(sample_buffer: &CMSampleBuffer) -> Option<Vec<i16>> {
    let description = sample_buffer.format_description()?;
    let format = CMAudioFormatDescriptionGetStreamBasicDescription(&description);
    if format.is_null() {
        return None;
    }
    // SAFETY: the format description outlives the call and owns this struct.
    let format = unsafe { &*format };
    let Ok(frames) = usize::try_from(sample_buffer.num_samples()) else {
        return None;
    };
    if frames == 0
        || format.mFormatID != kAudioFormatLinearPCM
        || format.mSampleRate != SAMPLE_RATE
        || format.mFormatFlags & kAudioFormatFlagIsBigEndian != 0
    {
        return None;
    }
    let channels = format.mChannelsPerFrame as usize;
    if channels != 1 && channels != 2 {
        return None;
    }
    let planar = format.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
    let floating = format.mFormatFlags & kAudioFormatFlagIsFloat != 0;
    let sample_size = if floating { 4 } else { 2 };
    if !floating && format.mFormatFlags & kAudioFormatFlagIsSignedInteger == 0 {
        return None;
    }
    if format.mBitsPerChannel as usize != sample_size * 8
        || format.mBytesPerFrame as usize != sample_size * if planar { 1 } else { channels }
    {
        return None;
    }

    let mut list = AudioBufferList2::zeroed();
    let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
    let planes = if planar { channels } else { 1 };
    let buffer_list_size = buffer_list_size(planes);
    // SAFETY: `list` holds `planes` buffers (at most two), and the returned
    // block buffer is released below.
    let status = sample_buffer.audio_buffer_list_with_retained_block_buffer(
        std::ptr::null_mut(),
        (&mut list as *mut AudioBufferList2).cast::<AudioBufferList>(),
        buffer_list_size,
        None,
        None,
        kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
        &mut block,
    );
    if status != 0 {
        return None;
    }
    let _retained = NonNull::new(block).map(|pointer| CFRetained::from_raw(pointer));
    if list.count as usize != planes {
        return None;
    }
    for buffer in &list.buffers[..planes] {
        let valid = !buffer.mData.is_null()
            && buffer.mNumberChannels == if planar { 1 } else { channels as u32 }
            && frames <= buffer.mDataByteSize as usize / format.mBytesPerFrame as usize;
        if !valid {
            return None;
        }
    }

    let first = list.buffers[0].mData;
    if floating {
        let (left, right) = if planar {
            (
                unsafe { std::slice::from_raw_parts(first.cast::<f32>(), frames) },
                if channels == 1 {
                    unsafe { std::slice::from_raw_parts(first.cast::<f32>(), frames) }
                } else {
                    unsafe {
                        std::slice::from_raw_parts(list.buffers[1].mData.cast::<f32>(), frames)
                    }
                },
            )
        } else {
            let interleaved =
                unsafe { std::slice::from_raw_parts(first.cast::<f32>(), frames * channels) };
            (interleaved, &interleaved[1..])
        };
        Some(downmix_float(left, right, frames, channels, planar))
    } else {
        let (left, right) = if planar {
            (
                unsafe { std::slice::from_raw_parts(first.cast::<i16>(), frames) },
                if channels == 1 {
                    unsafe { std::slice::from_raw_parts(first.cast::<i16>(), frames) }
                } else {
                    unsafe {
                        std::slice::from_raw_parts(list.buffers[1].mData.cast::<i16>(), frames)
                    }
                },
            )
        } else {
            let interleaved =
                unsafe { std::slice::from_raw_parts(first.cast::<i16>(), frames * channels) };
            (interleaved, &interleaved[1..])
        };
        Some(downmix_int(left, right, frames, channels, planar))
    }
}

struct SinkIvars {
    callback: Mutex<Option<SpeakerSink>>,
    running: Arc<AtomicBool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "CaCrRemoteSpeakerSink"]
    #[ivars = SinkIvars]
    struct SpeakerSinkObject;

    unsafe impl NSObjectProtocol for SpeakerSinkObject {}

    unsafe impl SCStreamOutput for SpeakerSinkObject {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output(
            &self,
            _stream: &SCStream,
            sample_buffer: &CMSampleBuffer,
            output_type: SCStreamOutputType,
        ) {
            let ivars = self.ivars();
            if output_type != SCStreamOutputType::Audio || !ivars.running.load(Ordering::Relaxed) {
                return;
            }
            let Some(pcm) = (unsafe { pcm_from_sample_buffer(sample_buffer) }) else {
                return;
            };
            let mut callback = ivars
                .callback
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(callback) = callback.as_mut() {
                callback(&pcm);
            }
        }
    }

    unsafe impl SCStreamDelegate for SpeakerSinkObject {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop(&self, _stream: &SCStream, _error: &NSError) {
            self.ivars().running.store(false, Ordering::Relaxed);
        }
    }
);

impl SpeakerSinkObject {
    fn new(callback: SpeakerSink, running: Arc<AtomicBool>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(SinkIvars {
            callback: Mutex::new(Some(callback)),
            running,
        });
        unsafe { msg_send![super(this), init] }
    }
}

/// macOS 14.2 added the muted process tap used for `mute_local_audio`.
pub fn muted_output_supported() -> bool {
    crate::macos_muted_tap::muted_output_supported()
}

/// ScreenCaptureKit normally; a muted Core Audio tap when local playback must
/// be suppressed.
pub struct MacSpeakerCapturer {
    stream: Option<Retained<SCStream>>,
    sink: Option<Retained<SpeakerSinkObject>>,
    running: Arc<AtomicBool>,
    tap: Option<MacMutedTapCapturer>,
    mute_local_output: bool,
}

impl MacSpeakerCapturer {
    pub fn new() -> Self {
        Self {
            stream: None,
            sink: None,
            running: Arc::new(AtomicBool::new(false)),
            tap: None,
            mute_local_output: false,
        }
    }
}

impl Default for MacSpeakerCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeakerCapturer for MacSpeakerCapturer {
    fn start(&mut self, sink: SpeakerSink) -> bool {
        if self.is_running() {
            return true;
        }
        self.stop();
        if self.mute_local_output {
            let mut tap = MacMutedTapCapturer::new();
            if !tap.start(sink) {
                return false;
            }
            self.tap = Some(tap);
            return true;
        }
        let content = match shareable_content() {
            Ok(content) => content,
            Err(_) => return false,
        };
        let displays = unsafe { content.displays() };
        let main = objc2_core_graphics::CGMainDisplayID();
        let display = unsafe {
            displays
                .iter()
                .find(|display| display.displayID() == main)
                .or_else(|| displays.iter().next())
        };
        let Some(display) = display else {
            return false;
        };
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::new(),
            )
        };
        let configuration = unsafe { SCStreamConfiguration::new() };
        unsafe {
            configuration.setCapturesAudio(true);
            // Keep audio written to the virtual microphone out of the stream.
            configuration.setExcludesCurrentProcessAudio(true);
            configuration.setSampleRate(SAMPLE_RATE as _);
            configuration.setChannelCount(1);
        }
        let object = SpeakerSinkObject::new(sink, Arc::clone(&self.running));
        let delegate = ProtocolObject::from_ref(&*object);
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &configuration,
                Some(delegate),
            )
        };
        let output = ProtocolObject::from_ref(&*object);
        let queue = DispatchQueue::new("com.cacr92.cacrremote.speaker-audio", None);
        if unsafe {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    output,
                    SCStreamOutputType::Audio,
                    Some(&queue),
                )
                .is_err()
        } {
            return false;
        }
        let started = wait_start(|completion| unsafe {
            stream.startCaptureWithCompletionHandler(Some(completion as &_));
        });
        if started.is_err() {
            stop_stream(&stream);
            return false;
        }
        self.running.store(true, Ordering::Relaxed);
        self.stream = Some(stream);
        self.sink = Some(object);
        true
    }

    fn set_mute_local_output(&mut self, mute: bool) {
        self.mute_local_output = mute;
    }

    fn is_running(&self) -> bool {
        match self.tap.as_ref() {
            Some(tap) => tap.is_running(),
            None => self.running.load(Ordering::Relaxed),
        }
    }

    fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.tap = None;
        if let Some(object) = self.sink.take() {
            object
                .ivars()
                .callback
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }
        if let Some(stream) = self.stream.take() {
            stop_stream(&stream);
        }
    }
}

impl Drop for MacSpeakerCapturer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Waits for `stopCapture` so a restart starts from a clean stream.
fn stop_stream(stream: &SCStream) {
    let (sender, receiver) = mpsc::channel();
    let completion = RcBlock::new(move |_error: *mut NSError| {
        let _ = sender.send(());
    });
    unsafe {
        stream.stopCaptureWithCompletionHandler(Some(&completion));
    }
    let _ = receiver.recv_timeout(STOP_TIMEOUT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_buffer_list_is_sized_for_its_planes() {
        assert_eq!(buffer_list_size(1), 24);
        assert_eq!(buffer_list_size(2), 40);
    }

    #[test]
    fn float_planes_average_to_mono() {
        assert_eq!(
            downmix_float(&[1.0, 0.5], &[-1.0, 0.0], 2, 2, true),
            vec![0, 8191]
        );
    }

    #[test]
    fn interleaved_stereo_is_averaged() {
        let interleaved = [0.5f32, -0.5, 1.0, 1.0];
        assert_eq!(
            downmix_float(&interleaved, &interleaved[1..], 2, 2, false),
            vec![0, 32767]
        );
    }

    #[test]
    fn mono_and_invalid_float_values_are_handled() {
        assert_eq!(
            downmix_float(&[0.25, f32::NAN], &[], 2, 1, false),
            vec![8191, 0]
        );
        assert_eq!(downmix_float(&[2.0], &[], 1, 1, false), vec![32767]);
    }

    #[test]
    fn integer_stereo_is_averaged() {
        let interleaved = [100i16, 300, 200, 400];
        assert_eq!(
            downmix_int(&interleaved, &interleaved[1..], 2, 2, false),
            vec![200, 300]
        );
        assert_eq!(downmix_int(&[123, -123], &[], 2, 1, false), vec![123, -123]);
    }
}
