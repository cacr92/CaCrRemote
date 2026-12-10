//! Controlled-host integration tests: fake transport, capture source and a
//! recording input backend drive a real [`HostSession`].

mod support;

use std::time::{Duration, Instant};

use cacrremote_core::host_session::DataOutcome;
use cacrremote_core::remote_input::PushResult;
use cacrremote_wire::constants::{CONTROL_STREAM, KEYBOARD_STREAM, MOUSE_STREAM};
use cacrremote_wire::remote_action::{Key, KeyFlag, Mouse, MouseFlag, Payload, RemoteAction};

use support::{harness, host_information};

#[test]
fn joining_controller_receives_host_information_with_the_display_list() {
    let mut harness = harness(2, 30, 0);
    harness.host.set_host_information(host_information(2));

    harness.host.controller_connected("controller");

    let controls = harness.controls.lock().unwrap();
    assert_eq!(controls.len(), 1);
    assert_eq!(controls[0].0, CONTROL_STREAM);
    let text = std::str::from_utf8(&controls[0].1).expect("host information is UTF-8 JSON");
    let action = RemoteAction::from_json(text).expect("host information decodes");
    let Payload::HostInformation(info) = action.payload else {
        panic!("expected host information, got {:?}", action.payload);
    };
    assert_eq!(info.host_name, "Integration Desk");
    assert_eq!(info.displays.len(), 2);
    assert_eq!(info.displays[0].name, "Display 1");
    assert_eq!(info.displays[0].right, 1920);
    assert_eq!(info.displays[1].left, 1920);
    assert_eq!(info.displays[1].bottom, 1080);
    assert!(info.supports_chunked_clipboard_text);
}

#[test]
fn pointer_and_keyboard_streams_apply_then_release_on_disconnect() {
    let start = Instant::now();
    let mut harness = harness(2, 60, 1);
    harness.host.controller_connected("controller");

    let mouse = RemoteAction {
        payload: Payload::Mouse(Mouse {
            x: 0.25,
            y: 0.75,
            flag: MouseFlag::LeftDown,
            ..Mouse::default()
        }),
        ..RemoteAction::default()
    };
    assert_eq!(
        harness.host.data(
            "controller",
            MOUSE_STREAM,
            mouse.to_json().as_bytes(),
            start
        ),
        DataOutcome::Input(PushResult::Queued)
    );
    let key = RemoteAction {
        payload: Payload::Keyboard(Key {
            key_value: 0x41,
            flag: KeyFlag::KeyDown,
            ..Key::default()
        }),
        ..RemoteAction::default()
    };
    assert_eq!(
        harness.host.data(
            "controller",
            KEYBOARD_STREAM,
            key.to_json().as_bytes(),
            start
        ),
        DataOutcome::Input(PushResult::Queued)
    );
    let text = RemoteAction {
        payload: Payload::TextInput("hello".into()),
        ..RemoteAction::default()
    };
    assert_eq!(
        harness.host.data(
            "controller",
            KEYBOARD_STREAM,
            text.to_json().as_bytes(),
            start
        ),
        DataOutcome::Input(PushResult::Queued)
    );

    // An unknown controller never queues input, even on a valid stream.
    assert_eq!(
        harness
            .host
            .data("stranger", MOUSE_STREAM, mouse.to_json().as_bytes(), start),
        DataOutcome::Invalid
    );

    // The dispatcher runs one queued action per tick; the first tick also
    // sends one frame per display.
    assert_eq!(harness.host.tick(start), 3);
    assert_eq!(harness.host.tick(start), 1);
    assert_eq!(harness.host.tick(start), 1);
    let applied = &harness.host.input().backend().applied;
    assert_eq!(applied.len(), 3);
    assert!(matches!(
        applied[0].1.payload,
        Payload::Mouse(Mouse {
            flag: MouseFlag::LeftDown,
            ..
        })
    ));
    assert!(matches!(
        applied[1].1.payload,
        Payload::Keyboard(Key {
            key_value: 0x41,
            flag: KeyFlag::KeyDown,
            ..
        })
    ));
    assert_eq!(applied[2].1.payload, Payload::TextInput("hello".into()));
    assert_eq!(harness.frames.lock().unwrap().len(), 2);

    harness.host.controller_disconnected("controller", start);
    harness.host.tick(start + Duration::from_millis(1));
    harness.host.tick(start + Duration::from_millis(2));
    assert_eq!(harness.host.input().backend().released, vec!["controller"]);
    assert_eq!(harness.host.controllers().count(), 0);
    // Nothing is streamed once the last controller leaves.
    assert_eq!(harness.frames.lock().unwrap().len(), 2);
}
