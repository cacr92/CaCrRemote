//! macOS muted system-audio capture, from
//! `platform/macos/speaker_capturer/muted_audio_tap.mm`.
//!
//! A Core Audio process tap (`CATapDescription`, macOS 14.2+) with
//! `CATapMutedWhenTapped` captures everything this process plays while muting
//! it locally, so the host hears nothing and the controller hears the system
//! mix. ScreenCaptureKit capture cannot mute playback, so this backend is used
//! only when "仅在控制端播放音频" is on.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_core_audio_types::{
    kAudioFormatFlagIsFloat, kAudioFormatLinearPCM, AudioBufferList, AudioStreamBasicDescription,
    AudioTimeStamp,
};
use objc2_foundation::{
    NSArray, NSDictionary, NSNumber, NSOperatingSystemVersion, NSProcessInfo, NSString, NSUUID,
};

use crate::speaker_capture::{SpeakerCapturer, SpeakerSink};

const OK: i32 = 0;
const SYSTEM_OBJECT: u32 = 1;
const MAIN_ELEMENT: u32 = 0;
const SCOPE_GLOBAL: u32 = 0x676c_6f62; // 'glob'
const SCOPE_INPUT: u32 = 0x696e_7074; // 'inpt'
const SELECTOR_PID_TO_PROCESS: u32 = 0x7069_6964; // 'piid'
const SELECTOR_DEVICE_ALIVE: u32 = 0x6c69_766e; // 'livn'
const SELECTOR_STREAM_FORMAT: u32 = 0x7366_6d74; // 'sfmt'
const OUTPUT_RATE: f64 = 48_000.0;

type OSStatus = i32;
type AudioObjectID = u32;
type AudioDeviceIOProcID = *mut c_void;

#[repr(C)]
struct AudioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

type IoBlock = dyn Fn(
    *const AudioTimeStamp,
    *const AudioBufferList,
    *const AudioTimeStamp,
    *mut AudioBufferList,
    *const AudioTimeStamp,
) -> OSStatus;

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyData(
        object: AudioObjectID,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        data_size: *mut u32,
        data: *mut c_void,
    ) -> OSStatus;
    fn AudioHardwareCreateProcessTap(
        description: *mut AnyObject,
        tap: *mut AudioObjectID,
    ) -> OSStatus;
    fn AudioHardwareDestroyProcessTap(tap: AudioObjectID) -> OSStatus;
    fn AudioHardwareCreateAggregateDevice(
        description: *const c_void,
        device: *mut AudioObjectID,
    ) -> OSStatus;
    fn AudioHardwareDestroyAggregateDevice(device: AudioObjectID) -> OSStatus;
    fn AudioDeviceCreateIOProcIDWithBlock(
        io_proc: *mut AudioDeviceIOProcID,
        device: AudioObjectID,
        queue: *mut c_void,
        block: *mut c_void,
    ) -> OSStatus;
    fn AudioDeviceDestroyIOProcID(device: AudioObjectID, io_proc: AudioDeviceIOProcID) -> OSStatus;
    fn AudioDeviceStart(device: AudioObjectID, io_proc: AudioDeviceIOProcID) -> OSStatus;
    fn AudioDeviceStop(device: AudioObjectID, io_proc: AudioDeviceIOProcID) -> OSStatus;
}

/// macOS 14.2 added process taps; the setting is hidden before that.
pub fn muted_output_supported() -> bool {
    NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion {
        majorVersion: 14,
        minorVersion: 2,
        patchVersion: 0,
    })
}

/// Maps the process id to a Core Audio process object, or `None`.
fn process_object(pid: u32) -> Option<AudioObjectID> {
    let address = AudioObjectPropertyAddress {
        selector: SELECTOR_PID_TO_PROCESS,
        scope: SCOPE_GLOBAL,
        element: MAIN_ELEMENT,
    };
    let mut process: AudioObjectID = 0;
    let mut size = std::mem::size_of::<AudioObjectID>() as u32;
    // SAFETY: the qualifier is one pid and the output is one AudioObjectID,
    // both borrowed for the call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            SYSTEM_OBJECT,
            &address,
            std::mem::size_of::<u32>() as u32,
            (&pid as *const u32).cast(),
            &mut size,
            (&mut process as *mut AudioObjectID).cast(),
        )
    };
    (status == OK && process != 0).then_some(process)
}

/// Reads the aggregate device's input format; a mono float32 tap is required.
fn tap_format(device: AudioObjectID) -> Option<AudioStreamBasicDescription> {
    let address = AudioObjectPropertyAddress {
        selector: SELECTOR_STREAM_FORMAT,
        scope: SCOPE_INPUT,
        element: MAIN_ELEMENT,
    };
    let mut format = std::mem::MaybeUninit::<AudioStreamBasicDescription>::uninit();
    let mut size = std::mem::size_of::<AudioStreamBasicDescription>() as u32;
    // SAFETY: the output buffer is one stream description and outlives the call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &address,
            0,
            ptr::null(),
            &mut size,
            format.as_mut_ptr().cast(),
        )
    };
    // SAFETY: a success status wrote the whole struct.
    let format = unsafe { format.assume_init() };
    let valid = status == OK
        && format.mFormatID == kAudioFormatLinearPCM
        && format.mFormatFlags & kAudioFormatFlagIsFloat != 0
        && format.mBitsPerChannel == 32
        && format.mChannelsPerFrame == 1
        && format.mSampleRate > 0.0;
    valid.then_some(format)
}

fn device_alive(device: AudioObjectID) -> bool {
    let address = AudioObjectPropertyAddress {
        selector: SELECTOR_DEVICE_ALIVE,
        scope: SCOPE_GLOBAL,
        element: MAIN_ELEMENT,
    };
    let mut alive: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: the output buffer is one u32 and outlives the call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &address,
            0,
            ptr::null(),
            &mut size,
            (&mut alive as *mut u32).cast(),
        )
    };
    status == OK && alive != 0
}

/// Converts mono float PCM at `source_rate` to 48 kHz mono S16 with linear
/// interpolation, carrying the tail between callback chunks.
struct MonoConverter {
    step: f64,
    position: f64,
    carry: Vec<f32>,
}

impl MonoConverter {
    fn new(source_rate: f64) -> Self {
        Self {
            step: source_rate / OUTPUT_RATE,
            position: 0.0,
            carry: Vec::new(),
        }
    }

    fn push(&mut self, input: &[f32]) -> Vec<i16> {
        self.carry.extend_from_slice(input);
        let mut output = Vec::new();
        loop {
            let index = self.position.floor() as usize;
            let Some(&first) = self.carry.get(index) else {
                break;
            };
            let Some(&second) = self.carry.get(index + 1) else {
                break;
            };
            let fraction = (self.position - index as f64) as f32;
            let sample = first + (second - first) * fraction;
            output.push((sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16);
            self.position += self.step;
        }
        let consumed = (self.position.floor() as usize).min(self.carry.len());
        if consumed > 0 {
            self.carry.drain(..consumed);
            self.position -= consumed as f64;
        }
        output
    }
}

fn create_description(process: AudioObjectID) -> Option<Retained<AnyObject>> {
    let class = AnyClass::get(c"CATapDescription")?;
    let number = NSNumber::numberWithUnsignedInt(process);
    let excluded = NSArray::from_retained_slice(&[number]);
    // SAFETY: `CATapDescription` is a framework class; the selector is its
    // documented initializer and every message uses the declared types.
    unsafe {
        let description: *mut AnyObject = msg_send![class, alloc];
        let description: *mut AnyObject =
            msg_send![description, initMonoGlobalTapButExcludeProcesses: &*excluded];
        let description = Retained::from_raw(description)?;
        let name = NSString::from_str("CaCrRemote remote audio");
        let _: () = msg_send![&description, setName: &*name];
        let _: () = msg_send![&description, setPrivate: true];
        let _: () = msg_send![&description, setMuteBehavior: 2isize];
        Some(description)
    }
}

fn tap_uuid(description: &AnyObject) -> Option<Retained<NSString>> {
    // SAFETY: both properties are declared on `CATapDescription`.
    unsafe {
        let uuid: Retained<NSUUID> = msg_send![description, UUID];
        Some(msg_send![&uuid, UUIDString])
    }
}

/// Creates the private aggregate device that exposes the tap as an input.
fn create_aggregate(uid: &NSString) -> Option<AudioObjectID> {
    let name_key = NSString::from_str("name");
    let uid_key = NSString::from_str("uid");
    let private_key = NSString::from_str("private");
    let autostart_key = NSString::from_str("tapautostart");
    let taps_key = NSString::from_str("taps");
    let name = NSString::from_str("CaCrRemote remote audio");
    let device_uid = NSUUID::UUID().UUIDString();
    let private = NSNumber::numberWithBool(true);
    let autostart = NSNumber::numberWithBool(false);
    let uid_object: &AnyObject = uid;
    let sub_tap = NSDictionary::<NSString, AnyObject>::from_slices(&[&*uid_key], &[uid_object]);
    let taps = NSArray::from_retained_slice(&[sub_tap]);
    let values: [&AnyObject; 5] = [&name, &device_uid, &private, &autostart, &taps];
    let keys: [&NSString; 5] = [&name_key, &uid_key, &private_key, &autostart_key, &taps_key];
    let device = NSDictionary::<NSString, AnyObject>::from_slices(&keys, &values);
    let mut aggregate: AudioObjectID = 0;
    // SAFETY: NSDictionary is toll-free bridged to CFDictionaryRef, and the
    // output is one AudioObjectID.
    let status = unsafe {
        AudioHardwareCreateAggregateDevice(
            (&*device as *const NSDictionary<NSString, AnyObject>).cast(),
            &mut aggregate,
        )
    };
    (status == OK).then_some(aggregate)
}

/// A muted Core Audio process tap; audio arrives on the HAL's IO thread.
pub struct MacMutedTapCapturer {
    tap: AudioObjectID,
    aggregate: AudioObjectID,
    io: AudioDeviceIOProcID,
    block: Option<RcBlock<IoBlock>>,
    running: Arc<AtomicBool>,
}

impl MacMutedTapCapturer {
    pub fn new() -> Self {
        Self {
            tap: 0,
            aggregate: 0,
            io: ptr::null_mut(),
            block: None,
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    fn start_inner(&mut self, sink: SpeakerSink) -> bool {
        if !muted_output_supported() {
            return false;
        }
        let Some(process) = process_object(std::process::id()) else {
            return false;
        };
        let Some(description) = create_description(process) else {
            return false;
        };
        let Some(uid) = tap_uuid(&description) else {
            return false;
        };
        let mut tap: AudioObjectID = 0;
        // SAFETY: the description outlives the call and `tap` is one output id.
        let status = unsafe {
            AudioHardwareCreateProcessTap(
                &*description as *const AnyObject as *mut AnyObject,
                &mut tap,
            )
        };
        if status != OK || tap == 0 {
            return false;
        }
        self.tap = tap;
        let Some(aggregate) = create_aggregate(&uid) else {
            self.stop();
            return false;
        };
        self.aggregate = aggregate;
        let Some(format) = tap_format(aggregate) else {
            self.stop();
            return false;
        };

        let sink = Arc::new(Mutex::new(Some(sink)));
        let converter = Arc::new(Mutex::new(MonoConverter::new(format.mSampleRate)));
        let running = Arc::clone(&self.running);
        let block_sink = Arc::clone(&sink);
        let block_converter = Arc::clone(&converter);
        let block = RcBlock::new(
            move |_now: *const AudioTimeStamp,
                  input: *const AudioBufferList,
                  _input_time: *const AudioTimeStamp,
                  _output: *mut AudioBufferList,
                  _output_time: *const AudioTimeStamp|
                  -> OSStatus {
                if !running.load(Ordering::Relaxed) || input.is_null() {
                    return OK;
                }
                // SAFETY: the HAL passes one valid buffer list for the call.
                let list = unsafe { &*input };
                if list.mNumberBuffers == 0 {
                    return OK;
                }
                // SAFETY: `mBuffers` has `mNumberBuffers` entries.
                let buffer = unsafe { &*list.mBuffers.as_ptr() };
                if buffer.mData.is_null() || buffer.mNumberChannels != 1 {
                    return OK;
                }
                let samples = buffer.mDataByteSize as usize / std::mem::size_of::<f32>();
                // SAFETY: the HAL provides `mDataByteSize` bytes of float PCM.
                let samples =
                    unsafe { std::slice::from_raw_parts(buffer.mData.cast::<f32>(), samples) };
                let frame = block_converter
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(samples);
                if !frame.is_empty() {
                    let mut sink = block_sink
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(sink) = sink.as_mut() {
                        sink(&frame);
                    }
                }
                OK
            },
        );
        let mut io: AudioDeviceIOProcID = ptr::null_mut();
        // SAFETY: the block is retained by the HAL after this call; a null
        // queue keeps the IO proc on the HAL's own thread.
        let status = unsafe {
            AudioDeviceCreateIOProcIDWithBlock(
                &mut io,
                aggregate,
                ptr::null_mut(),
                RcBlock::as_ptr(&block).cast(),
            )
        };
        if status != OK {
            self.stop();
            return false;
        }
        self.io = io;
        self.block = Some(block);
        // SAFETY: the IO proc was created for this device.
        if unsafe { AudioDeviceStart(aggregate, self.io) } != OK {
            self.stop();
            return false;
        }
        self.running.store(true, Ordering::Relaxed);
        true
    }
}

impl Default for MacMutedTapCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeakerCapturer for MacMutedTapCapturer {
    fn start(&mut self, sink: SpeakerSink) -> bool {
        self.stop();
        if !self.start_inner(sink) {
            self.stop();
            return false;
        }
        true
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed) && self.aggregate != 0 && device_alive(self.aggregate)
    }

    fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if !self.io.is_null() && self.aggregate != 0 {
            // SAFETY: both ids were created together by `start_inner`.
            unsafe {
                AudioDeviceStop(self.aggregate, self.io);
                AudioDeviceDestroyIOProcID(self.aggregate, self.io);
            }
            self.io = ptr::null_mut();
        }
        self.block = None;
        if self.aggregate != 0 {
            // SAFETY: the aggregate id came from `AudioHardwareCreateAggregateDevice`.
            unsafe { AudioHardwareDestroyAggregateDevice(self.aggregate) };
            self.aggregate = 0;
        }
        if self.tap != 0 {
            // SAFETY: the tap id came from `AudioHardwareCreateProcessTap`.
            unsafe { AudioHardwareDestroyProcessTap(self.tap) };
            self.tap = 0;
        }
    }
}

impl Drop for MacMutedTapCapturer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(converter: &mut MonoConverter, input: &[f32]) -> Vec<i16> {
        converter.push(input)
    }

    #[test]
    fn at_48k_the_samples_pass_through_unchanged() {
        let mut converter = MonoConverter::new(48_000.0);
        let first = samples(&mut converter, &[0.0, 0.5, -0.5, 1.0]);
        // The last sample needs the next chunk.
        assert_eq!(first, vec![0, 16_383, -16_383]);
        assert_eq!(samples(&mut converter, &[0.25]), vec![32_767]);
    }

    #[test]
    fn a_lower_source_rate_is_interpolated_up() {
        let mut converter = MonoConverter::new(24_000.0);
        let first = samples(&mut converter, &[0.0, 1.0, 0.0]);
        assert_eq!(first, vec![0, 16_383, 32_767, 16_383]);
        // The carried sample joins the next chunk before interpolating.
        let rest = samples(&mut converter, &[0.0, 1.0]);
        assert_eq!(rest, vec![0, 0, 0, 16_383]);
    }

    #[test]
    fn a_higher_source_rate_is_decimated() {
        let mut converter = MonoConverter::new(96_000.0);
        let first = samples(&mut converter, &[0.0, 1.0, 0.0, 1.0, 0.0]);
        assert_eq!(first, vec![0, 0]);
        assert_eq!(samples(&mut converter, &[1.0, 1.0]), vec![0]);
    }
}
