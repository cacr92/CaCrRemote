//! Microphone forwarding: the controller captures its default input and the
//! host plays the PCM into a virtual cable that other applications record.
//!
//! MiniRTC carries fixed 10 ms frames of 48 kHz mono signed 16-bit PCM, so
//! both ends resample and mix the device's own format to that shape here.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    Device, FromSample, Sample, SampleFormat, SizedSample, StreamConfig, SupportedStreamConfig,
};

/// MiniRTC microphone frame rate and shape.
pub const SAMPLE_RATE: u32 = 48_000;
/// One 10 ms mono frame, the size `MiniRtcSendAudioFrame` accepts.
pub const FRAME_SAMPLES: usize = 480;
const FRAME_BYTES: usize = FRAME_SAMPLES * 2;
/// Bound the queue so a stalled GUI never sends a long burst of stale speech.
const MAX_QUEUE_SAMPLES: usize = SAMPLE_RATE as usize / 4;

fn supported_format(format: SampleFormat) -> bool {
    matches!(
        format,
        SampleFormat::F32 | SampleFormat::I16 | SampleFormat::U16
    )
}

/// Streaming linear resampler to 48 kHz; mono f32 in, mono f32 out.
struct Resampler {
    step: f64,
    next: f64,
    index: u64,
    last: f32,
    started: bool,
}

impl Resampler {
    fn new(input_rate: u32) -> Self {
        Self {
            step: f64::from(input_rate) / f64::from(SAMPLE_RATE),
            next: 0.0,
            index: 0,
            last: 0.0,
            started: false,
        }
    }

    fn push(&mut self, sample: f32, out: &mut Vec<f32>) {
        if !self.started {
            self.started = true;
            self.last = sample;
        }
        let index = self.index as f64;
        while self.next <= index {
            let fraction = if index == 0.0 {
                0.0
            } else {
                self.next - (index - 1.0)
            } as f32;
            out.push(self.last + (sample - self.last) * fraction);
            self.next += self.step;
        }
        self.last = sample;
        self.index += 1;
    }
}

fn sample_to_f32<T: SizedSample>(sample: T) -> f32
where
    f32: FromSample<T>,
{
    f32::from_sample(sample)
}

fn f32_to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
}

/// Device-format capture converted to the 48 kHz mono queue.
struct CaptureState {
    channels: usize,
    resampler: Resampler,
    samples: VecDeque<i16>,
    error: Option<String>,
}

impl CaptureState {
    fn new(channels: usize, input_rate: u32) -> Self {
        Self {
            channels: channels.max(1),
            resampler: Resampler::new(input_rate),
            samples: VecDeque::new(),
            error: None,
        }
    }

    fn push<T: SizedSample>(&mut self, data: &[T])
    where
        f32: FromSample<T>,
    {
        let mut mono = Vec::with_capacity(data.len());
        for frame in data.chunks_exact(self.channels) {
            let sum: f32 = frame.iter().map(|sample| sample_to_f32(*sample)).sum();
            self.resampler.push(sum / self.channels as f32, &mut mono);
        }
        for sample in mono {
            self.samples.push_back(f32_to_i16(sample));
        }
        while self.samples.len() > MAX_QUEUE_SAMPLES {
            self.samples.pop_front();
        }
    }

    fn take_frames(&mut self) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        while self.samples.len() >= FRAME_SAMPLES {
            let mut pcm = Vec::with_capacity(FRAME_BYTES);
            for _ in 0..FRAME_SAMPLES {
                if let Some(sample) = self.samples.pop_front() {
                    pcm.extend_from_slice(&sample.to_le_bytes());
                }
            }
            frames.push(pcm);
        }
        frames
    }
}

fn build_input_stream<T>(
    device: &Device,
    config: &StreamConfig,
    state: Arc<Mutex<CaptureState>>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let error_state = Arc::clone(&state);
    device
        .build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                if let Ok(mut state) = state.lock() {
                    state.push(data);
                }
            },
            move |error| {
                if let Ok(mut state) = error_state.lock() {
                    state.error = Some(error.to_string());
                }
            },
            None,
        )
        .map_err(|error| error.to_string())
}

fn spawn_input(
    device: &Device,
    config: &StreamConfig,
    format: SampleFormat,
    state: Arc<Mutex<CaptureState>>,
) -> Result<cpal::Stream, String> {
    match format {
        SampleFormat::F32 => build_input_stream::<f32>(device, config, state),
        SampleFormat::I16 => build_input_stream::<i16>(device, config, state),
        SampleFormat::U16 => build_input_stream::<u16>(device, config, state),
        other => Err(format!("Unsupported microphone sample format: {other}")),
    }
}

/// Prefer the device default; fall back to a format this module converts.
fn input_config(device: &Device) -> Result<SupportedStreamConfig, String> {
    if let Ok(config) = device.default_input_config() {
        if supported_format(config.sample_format()) {
            return Ok(config);
        }
    }
    let configs = device
        .supported_input_configs()
        .map_err(|error| error.to_string())?;
    let mut fallback = None;
    for range in configs {
        if !supported_format(range.sample_format()) {
            continue;
        }
        if let Some(config) = range.try_with_sample_rate(SAMPLE_RATE) {
            if config.sample_format() == SampleFormat::F32 {
                return Ok(config);
            }
            fallback.get_or_insert(config);
        } else {
            fallback.get_or_insert_with(|| range.with_max_sample_rate());
        }
    }
    fallback.ok_or_else(|| "No usable microphone audio format".into())
}

/// Captures the controller's default input as 48 kHz mono frames.
pub struct MicrophoneCapture {
    stream: cpal::Stream,
    state: Arc<Mutex<CaptureState>>,
}

impl MicrophoneCapture {
    pub fn start() -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or("No microphone is available")?;
        let config = input_config(&device)?;
        let stream_config = config.config();
        let state = Arc::new(Mutex::new(CaptureState::new(
            usize::from(stream_config.channels),
            stream_config.sample_rate,
        )));
        let stream = spawn_input(
            &device,
            &stream_config,
            config.sample_format(),
            Arc::clone(&state),
        )?;
        stream.play().map_err(|error| error.to_string())?;
        Ok(Self { stream, state })
    }

    /// Complete 960-byte frames queued since the last call.
    pub fn drain(&mut self) -> Vec<Vec<u8>> {
        self.state
            .lock()
            .map(|mut state| state.take_frames())
            .unwrap_or_default()
    }

    pub fn error(&self) -> Option<String> {
        self.state.lock().ok().and_then(|state| state.error.clone())
    }
}

impl Drop for MicrophoneCapture {
    fn drop(&mut self) {
        let _ = self.stream.pause();
    }
}

/// Playback into the virtual cable: 48 kHz mono f32 pulled from the queue.
struct OutputState {
    channels: usize,
    converter: OutputConverter,
    samples: VecDeque<i16>,
    error: Option<String>,
}

impl OutputState {
    fn new(channels: usize, output_rate: u32) -> Self {
        Self {
            channels: channels.max(1),
            converter: OutputConverter::new(output_rate),
            samples: VecDeque::new(),
            error: None,
        }
    }

    fn fill<T: SizedSample + FromSample<f32>>(&mut self, data: &mut [T]) {
        for frame in data.chunks_mut(self.channels) {
            let value = self.converter.next(&mut self.samples);
            for sample in frame {
                *sample = T::from_sample(value);
            }
        }
    }
}

/// Streaming linear resampler from the 48 kHz queue to the device rate.
struct OutputConverter {
    step: f64,
    position: f64,
    current: f32,
    primed: bool,
}

impl OutputConverter {
    fn new(output_rate: u32) -> Self {
        Self {
            step: f64::from(SAMPLE_RATE) / f64::from(output_rate),
            position: 0.0,
            current: 0.0,
            primed: false,
        }
    }

    fn next(&mut self, queue: &mut VecDeque<i16>) -> f32 {
        if !self.primed {
            self.primed = true;
            self.current = pop_sample(queue);
        }
        while self.position >= 1.0 {
            self.current = pop_sample(queue);
            self.position -= 1.0;
        }
        let next = queue
            .front()
            .map(|sample| i16_to_f32(*sample))
            .unwrap_or(0.0);
        let value = self.current + (next - self.current) * self.position as f32;
        self.position += self.step;
        value
    }
}

fn pop_sample(queue: &mut VecDeque<i16>) -> f32 {
    queue.pop_front().map(i16_to_f32).unwrap_or(0.0)
}

fn i16_to_f32(sample: i16) -> f32 {
    f32::from(sample) / f32::from(i16::MAX)
}

fn build_output_stream<T>(
    device: &Device,
    config: &StreamConfig,
    state: Arc<Mutex<OutputState>>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + Send + 'static + FromSample<f32>,
{
    let error_state = Arc::clone(&state);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                if let Ok(mut state) = state.lock() {
                    state.fill(data);
                }
            },
            move |error| {
                if let Ok(mut state) = error_state.lock() {
                    state.error = Some(error.to_string());
                }
            },
            None,
        )
        .map_err(|error| error.to_string())
}

fn spawn_output(
    device: &Device,
    config: &StreamConfig,
    format: SampleFormat,
    state: Arc<Mutex<OutputState>>,
) -> Result<cpal::Stream, String> {
    match format {
        SampleFormat::F32 => build_output_stream::<f32>(device, config, state),
        SampleFormat::I16 => build_output_stream::<i16>(device, config, state),
        SampleFormat::U16 => build_output_stream::<u16>(device, config, state),
        other => Err(format!("Unsupported virtual microphone format: {other}")),
    }
}

fn output_config(device: &Device) -> Result<SupportedStreamConfig, String> {
    if let Ok(config) = device.default_output_config() {
        if supported_format(config.sample_format()) {
            return Ok(config);
        }
    }
    let configs = device
        .supported_output_configs()
        .map_err(|error| error.to_string())?;
    configs
        .into_iter()
        .find(|range| supported_format(range.sample_format()))
        .map(|range| range.with_max_sample_rate())
        .ok_or_else(|| "No usable virtual microphone audio format".into())
}

/// The virtual cable this platform installs for host microphone forwarding.
fn is_virtual_cable(name: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        // CrossDesk is the pre-rename driver some hosts still have installed.
        name == "CaCrRemote Microphone" || name == "CrossDesk Microphone"
    }
    #[cfg(target_os = "windows")]
    {
        // Windows may localize the pin name; the adapter name stays distinct.
        name == "CABLE Input" || name.ends_with(" (VB-Audio Virtual Cable)")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = name;
        false
    }
}

/// Pack46 also exposes a 16-channel pin; prefer the main one.
fn is_secondary_cable_pin(name: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        name.starts_with("CABLE In 16")
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = name;
        false
    }
}

fn find_virtual_cable(host: &cpal::Host) -> Result<(Device, String), String> {
    let devices = host.output_devices().map_err(|error| error.to_string())?;
    let mut fallback = None;
    for device in devices {
        let Ok(description) = device.description() else {
            continue;
        };
        let name = description.name();
        if !is_virtual_cable(name) {
            continue;
        }
        if is_secondary_cable_pin(name) {
            fallback.get_or_insert((device, name.to_string()));
            continue;
        }
        return Ok((device, name.to_string()));
    }
    fallback.ok_or_else(|| "The virtual microphone is not installed".into())
}

/// True when the platform virtual cable is currently published.
pub fn virtual_microphone_available() -> bool {
    find_virtual_cable(&cpal::default_host()).is_ok()
}

/// Playback endpoint for microphone audio received from a controller.
pub struct VirtualMicrophone {
    stream: cpal::Stream,
    state: Arc<Mutex<OutputState>>,
    name: String,
}

impl VirtualMicrophone {
    pub fn open() -> Result<Self, String> {
        let host = cpal::default_host();
        let (device, name) = find_virtual_cable(&host)?;
        let config = output_config(&device)?;
        let stream_config = config.config();
        let state = Arc::new(Mutex::new(OutputState::new(
            usize::from(stream_config.channels),
            stream_config.sample_rate,
        )));
        let stream = spawn_output(
            &device,
            &stream_config,
            config.sample_format(),
            Arc::clone(&state),
        )?;
        stream.play().map_err(|error| error.to_string())?;
        Ok(Self {
            stream,
            state,
            name,
        })
    }

    /// Queues one PCM packet; false reports a closed or overlong stream.
    pub fn push(&mut self, pcm: &[u8]) -> bool {
        if pcm.is_empty() || pcm.len() % 2 != 0 || pcm.len() > MAX_QUEUE_SAMPLES * 2 {
            return false;
        }
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state.error.is_some() {
            return false;
        }
        if state.samples.len() + pcm.len() / 2 > MAX_QUEUE_SAMPLES {
            // Drop stale speech when playback fell behind.
            state.samples.clear();
        }
        for bytes in pcm.chunks_exact(2) {
            state
                .samples
                .push_back(i16::from_le_bytes([bytes[0], bytes[1]]));
        }
        true
    }

    pub fn error(&self) -> Option<String> {
        self.state.lock().ok().and_then(|state| state.error.clone())
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for VirtualMicrophone {
    fn drop(&mut self) {
        let _ = self.stream.pause();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_48k_resampler_passes_every_sample_once() {
        let mut resampler = Resampler::new(SAMPLE_RATE);
        let mut out = Vec::new();
        for sample in [0.0f32, 0.25, -0.5, 1.0] {
            resampler.push(sample, &mut out);
        }
        // The first output is the first sample twice (start-up), then each
        // following input sample exactly once at its own output time.
        assert_eq!(out.len(), 4);
        assert_eq!(out[0], 0.0);
        assert_eq!(out[1], 0.25);
        assert_eq!(out[2], -0.5);
        assert_eq!(out[3], 1.0);
    }

    #[test]
    fn a_24k_resampler_doubles_the_rate() {
        let mut resampler = Resampler::new(24_000);
        let mut out = Vec::new();
        for sample in [0.0f32, 1.0, 1.0, 1.0] {
            resampler.push(sample, &mut out);
        }
        // Two outputs per input after the first, which has no left neighbour.
        assert_eq!(out.len(), 7);
        assert_eq!(out[0], 0.0);
        assert_eq!(out[1], 0.5);
        assert_eq!(out[2], 1.0);
        assert_eq!(out[3], 1.0);
    }

    #[test]
    fn a_96k_resampler_halves_the_rate() {
        let mut resampler = Resampler::new(96_000);
        let mut out = Vec::new();
        for (index, sample) in [0.0f32, 2.0, 4.0, 6.0].into_iter().enumerate() {
            resampler.push(if index == 0 { 0.0 } else { sample }, &mut out);
        }
        assert_eq!(out, vec![0.0, 4.0]);
    }

    #[test]
    fn capture_mixes_channels_and_emits_10ms_frames() {
        let mut state = CaptureState::new(2, SAMPLE_RATE);
        state.push(&vec![0i16; FRAME_SAMPLES * 2]);
        let frames = state.take_frames();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].len(), FRAME_BYTES);
        assert!(frames[0].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn capture_waits_for_a_whole_frame() {
        let mut state = CaptureState::new(1, SAMPLE_RATE);
        state.push(&vec![0i16; FRAME_SAMPLES - 1]);
        assert!(state.take_frames().is_empty());
        state.push(&[0i16]);
        assert_eq!(state.take_frames().len(), 1);
    }

    #[test]
    fn capture_mixes_stereo_to_mono() {
        let mut state = CaptureState::new(2, SAMPLE_RATE);
        state.push(&[i16::MAX, i16::MAX]);
        let sample = state.samples.pop_front().unwrap();
        assert!(sample > i16::MAX / 2);
    }

    #[test]
    fn the_capture_queue_drops_the_oldest_audio() {
        let mut state = CaptureState::new(1, SAMPLE_RATE);
        state.samples.extend(vec![1i16; MAX_QUEUE_SAMPLES]);
        state.push(&[i16::MAX]);
        assert_eq!(state.samples.len(), MAX_QUEUE_SAMPLES);
        assert!(state
            .samples
            .back()
            .is_some_and(|sample| (i32::from(*sample) - i32::from(i16::MAX)).abs() <= 1));
    }

    #[test]
    fn a_48k_output_passes_queue_samples_in_order() {
        let mut state = OutputState::new(1, SAMPLE_RATE);
        state.samples.extend([0i16, i16::MAX, i16::MIN]);
        let mut data = [0f32; 3];
        state.fill(&mut data);
        assert_eq!(data[0], 0.0);
        assert!((data[1] - 1.0).abs() < 0.01);
        assert!((data[2] + 1.0).abs() < 0.01);
    }

    #[test]
    fn an_idle_output_writes_silence() {
        let mut state = OutputState::new(2, SAMPLE_RATE);
        let mut data = [1f32; 4];
        state.fill(&mut data);
        assert!(data.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn output_duplicates_mono_to_every_channel() {
        let mut state = OutputState::new(2, SAMPLE_RATE);
        state.samples.push_back(i16::MAX);
        let mut data = [0f32; 2];
        state.fill(&mut data);
        assert_eq!(data[0], data[1]);
        assert!(data[0] > 0.99);
    }

    #[test]
    fn a_24k_output_consumes_two_source_samples_per_frame() {
        let mut converter = OutputConverter::new(24_000);
        let mut samples = VecDeque::from(vec![0i16, 0, i16::MAX]);
        let first = converter.next(&mut samples);
        let second = converter.next(&mut samples);
        assert_eq!(first, 0.0);
        assert!((second - 1.0).abs() < 0.01);
        assert!(samples.is_empty());
    }

    #[test]
    fn virtual_cable_names_match_the_installed_driver() {
        #[cfg(target_os = "macos")]
        {
            assert!(is_virtual_cable("CaCrRemote Microphone"));
            assert!(is_virtual_cable("CrossDesk Microphone"));
            assert!(!is_virtual_cable("MacBook Pro Microphone"));
        }
        #[cfg(target_os = "windows")]
        {
            assert!(is_virtual_cable("CABLE Input (VB-Audio Virtual Cable)"));
            assert!(is_virtual_cable("CABLE Input"));
            assert!(!is_virtual_cable("Speakers (Realtek)"));
        }
    }
}
