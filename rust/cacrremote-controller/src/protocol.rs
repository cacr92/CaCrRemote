//! Port of the message builders in
//! `libs/controller/include/mobile_controller_protocol.h`.
//!
//! These wrap the wire `RemoteAction` in the JSON the mobile controllers send.
//! `NetworkReport` stays with the MiniRTC bindings because it reads native
//! traffic-statistics structures.

use cacrremote_wire::display_resolution::{DisplayResolution, DisplayResolutionChange};
use cacrremote_wire::remote_action::{
    Key, KeyFlag, Mouse, MouseFlag, Payload, PrivacyCommand, PrivacyCommandFlag, RemoteAction,
    ServiceCommand, ServiceCommandFlag, VideoSettings,
};

fn mouse_flag(flag: i32) -> Option<MouseFlag> {
    Some(match flag {
        0 => MouseFlag::Move,
        1 => MouseFlag::LeftDown,
        2 => MouseFlag::LeftUp,
        3 => MouseFlag::RightDown,
        4 => MouseFlag::RightUp,
        5 => MouseFlag::MiddleDown,
        6 => MouseFlag::MiddleUp,
        7 => MouseFlag::WheelVertical,
        8 => MouseFlag::WheelHorizontal,
        _ => return None,
    })
}

fn privacy_flag(flag: i32) -> Option<PrivacyCommandFlag> {
    Some(match flag {
        0 => PrivacyCommandFlag::Query,
        1 => PrivacyCommandFlag::Enable,
        2 => PrivacyCommandFlag::Disable,
        3 => PrivacyCommandFlag::Lock,
        _ => return None,
    })
}

pub fn privacy_message(flag: i32, block_local_input: bool) -> String {
    let Some(flag) = privacy_flag(flag) else {
        return String::new();
    };
    RemoteAction {
        payload: Payload::PrivacyCommand(PrivacyCommand {
            flag,
            block_local_input,
        }),
        ..RemoteAction::default()
    }
    .to_json()
}

pub fn secure_attention_message() -> String {
    RemoteAction {
        payload: Payload::ServiceCommand(ServiceCommand {
            flag: ServiceCommandFlag::SendSas,
        }),
        ..RemoteAction::default()
    }
    .to_json()
}

/// A position-free pointer packet. `(dx, dy)` are host display pixels and only
/// travel with `MouseFlag::Move`. Empty for values the host would reject.
pub fn relative_mouse_message(flag: i32, dx: f32, dy: f32, wheel: i32) -> String {
    let Some(flag) = mouse_flag(flag) else {
        return String::new();
    };
    if !dx.is_finite() || !dy.is_finite() {
        return String::new();
    }
    let mut mouse = Mouse {
        x: 0.0,
        y: 0.0,
        s: wheel,
        flag,
        relative: true,
        dx: 0.0,
        dy: 0.0,
        wheel_delta: 0,
    };
    if mouse.flag == MouseFlag::Move {
        mouse.dx = dx;
        mouse.dy = dy;
    }
    RemoteAction {
        payload: Payload::Mouse(mouse),
        ..RemoteAction::default()
    }
    .to_json()
}

pub fn video_settings_message(
    quality: i32,
    frame_rate: i32,
    preference: i32,
    request_id: u32,
) -> String {
    RemoteAction {
        payload: Payload::VideoSettings(VideoSettings {
            quality,
            frame_rate,
            preference,
            request_id,
            accepted: false,
        }),
        ..RemoteAction::default()
    }
    .to_json()
}

pub fn display_resolution_message(
    display_id: i32,
    display_key: &str,
    width: i32,
    height: i32,
    request_id: u32,
) -> String {
    RemoteAction {
        payload: Payload::DisplayResolution(DisplayResolutionChange {
            display_id,
            display_key: display_key.to_string(),
            resolution: DisplayResolution { width, height },
            request_id,
            accepted: false,
        }),
        ..RemoteAction::default()
    }
    .to_json()
}

/// Keyboard down packet used by the game input mapper.
pub(crate) fn key_message(key: i32, down: bool) -> RemoteAction {
    RemoteAction {
        payload: Payload::Keyboard(Key {
            key_value: key as u64,
            scan_code: 0,
            extended: false,
            flag: if down {
                KeyFlag::KeyDown
            } else {
                KeyFlag::KeyUp
            },
        }),
        ..RemoteAction::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(message: &str) -> serde_json::Value {
        serde_json::from_str(message).expect("message is JSON")
    }

    #[test]
    fn rejects_out_of_range_inputs() {
        assert_eq!(privacy_message(-1, false), "");
        assert_eq!(privacy_message(4, false), "");
        assert_eq!(relative_mouse_message(9, 0.0, 0.0, 0), "");
        assert_eq!(relative_mouse_message(0, f32::NAN, 0.0, 0), "");
        assert_eq!(relative_mouse_message(0, 0.0, f32::INFINITY, 0), "");
    }

    #[test]
    fn builds_privacy_and_sas_messages() {
        let privacy = parse(&privacy_message(2, true));
        assert_eq!(privacy["type"], 9);
        assert_eq!(privacy["privacy_command"]["flag"], 2);
        assert_eq!(privacy["privacy_command"]["block_local_input"], true);

        let sas = parse(&secure_attention_message());
        assert_eq!(sas["type"], 6);
        assert_eq!(sas["service_command"]["flag"], 0);
    }

    #[test]
    fn relative_mouse_only_carries_deltas_for_move() {
        let moved = parse(&relative_mouse_message(0, 12.5, -3.0, 2));
        assert_eq!(moved["mouse"]["relative"], true);
        assert_eq!(moved["mouse"]["dx"], 12.5);
        assert_eq!(moved["mouse"]["dy"], -3.0);
        assert_eq!(moved["mouse"]["s"], 2);

        let wheel = parse(&relative_mouse_message(7, 12.5, -3.0, 1));
        assert!(wheel["mouse"].get("dx").is_none());
        assert!(wheel["mouse"].get("dy").is_none());
        assert_eq!(wheel["mouse"]["s"], 1);
    }

    #[test]
    fn builds_settings_and_resolution_messages() {
        let settings = parse(&video_settings_message(1, 60, 2, 7));
        assert_eq!(settings["type"], 11);
        assert_eq!(settings["video_settings"]["frame_rate"], 60);
        assert_eq!(settings["video_settings"]["accepted"], false);

        let resolution = parse(&display_resolution_message(1, "built-in", 2560, 1600, 9));
        assert_eq!(resolution["type"], 15);
        assert_eq!(resolution["display_resolution"]["display_key"], "built-in");
        assert_eq!(resolution["display_resolution"]["width"], 2560);
        assert_eq!(resolution["display_resolution"]["accepted"], false);
    }
}
