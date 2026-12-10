//! Trusted-device integration tests: the real [`ControllerTrust`] gate drives
//! admission, rejection and the [`HostSession`] behind it, mirroring the Tauri
//! main loop.

mod support;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use cacrremote_core::controller_trust::{Action, ControllerTrust};
use cacrremote_core::host_session::DataOutcome;
use cacrremote_core::remote_input::PushResult;
use cacrremote_core::trusted_devices::{Device, TrustedDevices};
use cacrremote_wire::constants::{CONTROL_STREAM, MOUSE_STREAM};
use cacrremote_wire::remote_action::{Mouse, MouseFlag, Payload, RemoteAction};
use serde_json::Value;

use support::{harness, host_information, Harness};

fn directory(tag: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "cacrremote-integration-trust-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock before the epoch")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn identity(tag: &str) -> TrustedDevices {
    let root = directory(tag);
    TrustedDevices::open(&root.join("device"), &root.join("cache"), false)
        .expect("trusted device identity")
}

fn challenge(actions: &[Action]) -> Option<String> {
    actions.iter().rev().find_map(|action| match action {
        Action::Challenge { nonce, .. } => Some(nonce.clone()),
        _ => None,
    })
}

/// The Tauri main loop's dispatch gate: trust messages are consumed, and
/// everything else only reaches the session once the controller is admitted.
fn dispatch(
    trust: &mut ControllerTrust,
    harness: &mut Harness,
    controller: &str,
    stream: &str,
    data: &[u8],
    now: Instant,
) -> Option<DataOutcome> {
    if trust.handle(controller, stream, data, now) || !trust.allows(controller) {
        return None;
    }
    Some(harness.host.data(controller, stream, data, now))
}

fn left_down() -> RemoteAction {
    RemoteAction {
        payload: Payload::Mouse(Mouse {
            x: 0.5,
            y: 0.5,
            flag: MouseFlag::LeftDown,
            ..Mouse::default()
        }),
        ..RemoteAction::default()
    }
}

#[test]
fn a_trusted_controller_is_admitted_then_receives_frames_and_input() {
    let host_identity = identity("trusted-host");
    let controller_identity = identity("trusted-controller");
    host_identity
        .add(Device {
            public_key: controller_identity.public_key().to_string(),
            name: "Controller".into(),
            device_id: "111111111".into(),
        })
        .expect("trusted device");
    let mut trust = ControllerTrust::new(true, Some(host_identity));
    let mut harness = harness(2, 30, 1);
    harness.host.set_host_information(host_information(2));
    let now = Instant::now();

    // Nothing reaches the session before the proof is verified.
    assert!(!trust.begin("111111111", now));
    assert!(!trust.allows("111111111"));
    let nonce = challenge(&trust.tick(now)).expect("challenge");
    let proof = controller_identity
        .proof(&nonce, "111111111", "Controller")
        .expect("proof");
    assert_eq!(
        dispatch(
            &mut trust,
            &mut harness,
            "111111111",
            CONTROL_STREAM,
            proof.to_string().as_bytes(),
            now
        ),
        None
    );
    let actions = trust.tick(now);
    assert!(actions.iter().any(|action| matches!(
        action,
        Action::Admit { controller, .. } if controller == "111111111"
    )));
    assert!(trust.allows("111111111"));

    // The main loop opens the host session on admission; the join
    // announcement reaches the controller first.
    harness.host.controller_connected("111111111");
    let controls = harness.controls.lock().unwrap();
    assert_eq!(controls.len(), 1);
    assert_eq!(controls[0].0, CONTROL_STREAM);
    let text = std::str::from_utf8(&controls[0].1).expect("UTF-8 JSON");
    let action = RemoteAction::from_json(text).expect("host information decodes");
    let Payload::HostInformation(info) = action.payload else {
        panic!("expected host information");
    };
    assert_eq!(info.displays.len(), 2);
    drop(controls);

    let mouse = left_down();
    assert_eq!(
        dispatch(
            &mut trust,
            &mut harness,
            "111111111",
            MOUSE_STREAM,
            mouse.to_json().as_bytes(),
            now
        ),
        Some(DataOutcome::Input(PushResult::Queued))
    );
    // One input action plus one frame per display.
    assert_eq!(harness.host.tick(now), 3);
    assert_eq!(harness.host.input().backend().applied.len(), 1);
    assert_eq!(harness.frames.lock().unwrap().len(), 2);
}

#[test]
fn an_untrusted_controller_is_rejected_and_never_reaches_input_or_video() {
    let host_identity = identity("rejecting-host");
    let controller_identity = identity("untrusted-controller");
    let mut trust = ControllerTrust::new(true, Some(host_identity));
    let mut harness = harness(2, 30, 1);
    harness.host.set_host_information(host_information(2));
    let now = Instant::now();

    assert!(!trust.begin("222222222", now));
    let nonce = challenge(&trust.tick(now)).expect("challenge");
    let mut proof = controller_identity
        .proof(&nonce, "222222222", "Controller")
        .expect("proof");
    proof["supports_rejection_notice"] = Value::Bool(true);
    assert_eq!(
        dispatch(
            &mut trust,
            &mut harness,
            "222222222",
            CONTROL_STREAM,
            proof.to_string().as_bytes(),
            now
        ),
        None
    );
    let actions = trust.tick(now);
    assert!(actions.iter().any(|action| matches!(
        action,
        Action::Reject {
            reason: "public_key_not_trusted",
            notify: true,
            ..
        }
    )));
    assert!(!trust.allows("222222222"));

    // A rejected controller's input is gated out before the session sees it.
    let mouse = left_down();
    assert_eq!(
        dispatch(
            &mut trust,
            &mut harness,
            "222222222",
            MOUSE_STREAM,
            mouse.to_json().as_bytes(),
            now
        ),
        None
    );
    assert_eq!(harness.host.tick(now), 0);
    assert_eq!(harness.host.controllers().count(), 0);
    assert!(harness.host.input().backend().applied.is_empty());
    assert!(harness.frames.lock().unwrap().is_empty());
    assert!(harness.controls.lock().unwrap().is_empty());

    // The connection closes after the rejection-notice delay.
    assert!(trust
        .tick(now + Duration::from_secs(3))
        .iter()
        .any(|action| matches!(action, Action::Close { .. })));
}
