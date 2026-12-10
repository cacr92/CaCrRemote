//! Two real MiniRTC peers negotiate a direct session over loopback.
//!
//! The production path carries the native offer/answer JSON over an
//! authenticated LAN channel and rewrites it to the normalized form before
//! handing it to the other peer (`lan_manager::local_signal`). This test does
//! the same relaying in memory, so the native media pipeline runs end to end:
//! reliable data, audio and a decoded video frame all cross the connection.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cacrremote_minirtc::{
    ConnectionStatus, DirectError, DirectEvents, DirectOptions, Peer, PeerConfig, PeerEvents,
    TurnMode, VideoCodec, VideoFrame,
};

const SESSION_ID: &str = "0123456789abcdef0123456789abcdef";
const CONTROLLER_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HOST_ID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const DATA_STREAM: &str = "data";
const AUDIO_STREAM: &str = "control_audio";
const VIDEO_STREAM: &str = "Display1";
const TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Default)]
struct Sink {
    signals: Mutex<Vec<Vec<u8>>>,
    errors: Mutex<Vec<String>>,
    connected: AtomicBool,
    data: Mutex<Vec<Vec<u8>>>,
    audio: Mutex<Vec<Vec<u8>>>,
    frames: Mutex<Vec<(u32, u32, usize)>>,
}

impl DirectEvents for Sink {
    fn send_signal(&self, message: &[u8]) -> bool {
        self.signals.lock().unwrap().push(message.to_vec());
        true
    }

    fn error(&self, error: DirectError) {
        self.errors.lock().unwrap().push(format!("{error:?}"));
    }
}

impl PeerEvents for Sink {
    fn connection_status(&self, status: ConnectionStatus, _remote_id: &str) {
        if status == ConnectionStatus::Connected {
            self.connected.store(true, Ordering::SeqCst);
        }
    }

    fn data(&self, data: &[u8], _remote_id: &str, _source_id: &str) {
        self.data.lock().unwrap().push(data.to_vec());
    }

    fn audio(&self, data: &[u8], _remote_id: &str, _source_id: &str) {
        self.audio.lock().unwrap().push(data.to_vec());
    }

    fn video_frame(&self, frame: &VideoFrame<'_>, _remote_id: &str, _source_id: &str) {
        self.frames
            .lock()
            .unwrap()
            .push((frame.width, frame.height, frame.data.len()));
    }
}

fn config(user_id: &str) -> PeerConfig {
    PeerConfig {
        user_id: user_id.to_string(),
        log_path: std::env::temp_dir()
            .join("cacrremote-direct-media-logs")
            .to_string_lossy()
            .into_owned(),
        enable_srtp: true,
        codec: VideoCodec::H264,
        turn_mode: TurnMode::Disabled,
        ..PeerConfig::default()
    }
}

fn options(local: &str, remote: &str, offerer: bool, events: Arc<Sink>) -> DirectOptions {
    DirectOptions {
        local_id: local.to_string(),
        remote_id: remote.to_string(),
        session_id: SESSION_ID.to_string(),
        local_address: lan_address(),
        remote_address: lan_address(),
        offerer,
        events,
    }
}

/// MiniRTC rejects loopback endpoints (a LAN session always has a routable
/// address), so the test uses this machine's outbound interface address.
fn lan_address() -> String {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").expect("bind an ephemeral socket");
    // TEST-NET-1: a route is needed, but UDP sends no packets.
    socket
        .connect("192.0.2.1:9")
        .expect("the machine has no outbound route");
    socket.local_addr().expect("local address").ip().to_string()
}

/// The envelope `lan_manager` sends: the normalized offer plus the shared
/// session id; native signaling rejects the raw user ids.
fn normalize(raw: &[u8], local: &str, remote: &str) -> Result<Vec<u8>, String> {
    let value: serde_json::Value =
        serde_json::from_slice(raw).map_err(|error| format!("signal is not JSON: {error}"))?;
    for (field, expected) in [
        ("transmission_id", SESSION_ID),
        ("user_id", local),
        ("remote_user_id", remote),
    ] {
        if value.get(field).and_then(serde_json::Value::as_str) != Some(expected) {
            return Err(format!("{field} does not name {expected}: {value}"));
        }
    }
    let kind = value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("signal without type: {value}"))?;
    let normalized = match kind {
        "offer" | "answer" => {
            let sdp = value
                .get("sdp")
                .cloned()
                .ok_or_else(|| format!("{kind} without sdp: {value}"))?;
            serde_json::json!({ "version": 2, "session_id": SESSION_ID, "type": kind, "sdp": sdp })
        }
        "new_candidate" => {
            let ufrag = value
                .get("ufrag")
                .cloned()
                .ok_or_else(|| format!("candidate without ufrag: {value}"))?;
            let sdp = value
                .get("sdp")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("candidate without sdp: {value}"))?;
            if sdp == "a=end-of-candidates\r\n" {
                serde_json::json!({ "version": 2, "session_id": SESSION_ID, "type": "candidate", "ufrag": ufrag, "end_of_candidates": true })
            } else {
                serde_json::json!({ "version": 2, "session_id": SESSION_ID, "type": "candidate", "ufrag": ufrag, "candidate": sdp })
            }
        }
        other => return Err(format!("unexpected signal type {other}")),
    };
    Ok(normalized.to_string().into_bytes())
}

/// Delivers every queued native message from one side to the other.
fn relay(from: &Sink, to: &Peer, local: &str, remote: &str) -> Result<(), String> {
    let queued = std::mem::take(&mut *from.signals.lock().unwrap());
    for raw in queued {
        let message = normalize(&raw, local, remote)?;
        if !to.receive_direct_signal(&message) {
            return Err(format!(
                "the peer rejected {}",
                String::from_utf8_lossy(&message)
            ));
        }
    }
    Ok(())
}

/// Pumps both directions until `done` or the deadline.
fn pump_until(
    controller: &Peer,
    host: &Peer,
    sinks: (&Sink, &Sink),
    done: impl Fn() -> bool,
) -> bool {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Err(error) = relay(sinks.0, host, CONTROLLER_ID, HOST_ID) {
            panic!("controller to host: {error}");
        }
        if let Err(error) = relay(sinks.1, controller, HOST_ID, CONTROLLER_ID) {
            panic!("host to controller: {error}");
        }
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn nv12_frame(width: u32, height: u32, phase: u8) -> Vec<u8> {
    (0..(width * height * 3 / 2) as usize)
        .map(|index| index.wrapping_add(phase as usize) as u8)
        .collect()
}

#[test]
fn a_direct_session_carries_data_audio_and_video() {
    let controller_sink = Arc::new(Sink::default());
    let host_sink = Arc::new(Sink::default());
    let controller =
        Peer::new(&config(CONTROLLER_ID), controller_sink.clone()).expect("controller");
    let host = Peer::new(&config(HOST_ID), host_sink.clone()).expect("host");
    assert!(controller.add_data_stream(DATA_STREAM, true));
    assert!(host.add_data_stream(DATA_STREAM, true));
    assert!(controller.add_audio_stream(AUDIO_STREAM));
    assert!(host.add_audio_stream(AUDIO_STREAM));
    assert!(host.add_video_stream(VIDEO_STREAM));

    assert!(controller.init_direct(&options(
        CONTROLLER_ID,
        HOST_ID,
        true,
        controller_sink.clone()
    )));
    assert!(host.init_direct(&options(HOST_ID, CONTROLLER_ID, false, host_sink.clone())));
    assert!(host.start_direct_session(false));
    assert!(controller.start_direct_session(true));

    assert!(
        pump_until(&controller, &host, (&controller_sink, &host_sink), || {
            controller_sink.connected.load(Ordering::SeqCst)
                && host_sink.connected.load(Ordering::SeqCst)
        }),
        "the direct session did not connect"
    );

    let from_controller = b"hello from the controller".to_vec();
    let from_host = b"hello from the host".to_vec();
    assert!(controller.send_reliable(DATA_STREAM, &from_controller));
    assert!(host.send_reliable(DATA_STREAM, &from_host));
    assert!(host.send_audio(AUDIO_STREAM, &[7; 960]));

    let (width, height) = (64, 48);
    let frames: Vec<Vec<u8>> = (0..20)
        .map(|index| nv12_frame(width, height, index))
        .collect();
    // A keyframe is requested on the first send; frames are paced like a
    // 30 fps capture so the encoder can produce them.
    let _ = controller.request_remote_video_key_frame(HOST_ID, VIDEO_STREAM);
    for frame in &frames {
        assert!(host.send_video(VIDEO_STREAM, frame, width, height));
        std::thread::sleep(Duration::from_millis(16));
    }

    assert!(
        pump_until(&controller, &host, (&controller_sink, &host_sink), || {
            let frames = controller_sink.frames.lock().unwrap().len();
            frames > 0
                && host_sink
                    .data
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|message| message == &from_controller)
                && controller_sink
                    .data
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|message| message == &from_host)
                && controller_sink
                    .audio
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|frame| frame.len() == 960)
        }),
        "media did not arrive: frames={:?} data={:?} audio={:?}",
        controller_sink.frames.lock().unwrap(),
        controller_sink.data.lock().unwrap().len(),
        controller_sink.audio.lock().unwrap().len()
    );

    let frame = controller_sink.frames.lock().unwrap()[0];
    assert_eq!((frame.0, frame.1), (width, height));
    assert!(frame.2 >= (width * height * 3 / 2) as usize);
    assert!(controller_sink.errors.lock().unwrap().is_empty());
    assert!(host_sink.errors.lock().unwrap().is_empty());

    controller.close_direct_session();
    host.close_direct_session();
}
