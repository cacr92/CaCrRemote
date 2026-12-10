//! Wire constants from `stream_names.h` and `video_frame_rates.h`.

/// MiniRTC audio stream name.
pub const AUDIO_STREAM: &str = "control_audio";
/// MiniRTC microphone stream name.
pub const MICROPHONE_STREAM: &str = "microphone";
/// MiniRTC data stream name.
pub const DATA_STREAM: &str = "data";
/// MiniRTC mouse stream name.
pub const MOUSE_STREAM: &str = "mouse";
/// MiniRTC cursor-image stream name.
pub const CURSOR_IMAGE_STREAM: &str = "cursor_image";
/// MiniRTC keyboard stream name.
pub const KEYBOARD_STREAM: &str = "keyboard";
/// MiniRTC control stream name.
pub const CONTROL_STREAM: &str = "control_data";
/// MiniRTC's reliable WebRTC control channel uses this legacy callback source.
pub const WEB_CONTROL_STREAM: &str = "data-stream";
/// MiniRTC file stream name.
pub const FILE_STREAM: &str = "file";
/// MiniRTC file-feedback stream name.
pub const FILE_FEEDBACK_STREAM: &str = "file_feedback";
/// MiniRTC clipboard stream name.
pub const CLIPBOARD_STREAM: &str = "clipboard";
/// MiniRTC clipboard-files stream name.
pub const CLIPBOARD_FILES_STREAM: &str = "clipboard_files";

/// File chunk size on the wire.
pub const FILE_CHUNK_SIZE: usize = 64 * 1024;
/// Maximum clipboard payload in bytes.
pub const MAX_CLIPBOARD_BYTES: usize = 128 * 1024;

/// Frame rates accepted by the interactive video settings.
pub const VIDEO_FRAME_RATES: [i32; 4] = [30, 60, 120, 144];

/// True when `fps` is one of [`VIDEO_FRAME_RATES`].
pub fn is_video_frame_rate(fps: i64) -> bool {
    VIDEO_FRAME_RATES.iter().any(|&rate| i64::from(rate) == fps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_names_match_cpp() {
        assert_eq!(CONTROL_STREAM, "control_data");
        assert_eq!(FILE_FEEDBACK_STREAM, "file_feedback");
        assert_eq!(WEB_CONTROL_STREAM, "data-stream");
        assert_eq!(CLIPBOARD_FILES_STREAM, "clipboard_files");
    }

    #[test]
    fn frame_rate_membership() {
        assert!(is_video_frame_rate(30));
        assert!(is_video_frame_rate(144));
        assert!(!is_video_frame_rate(15));
        assert!(!is_video_frame_rate(0));
        assert!(!is_video_frame_rate(-30));
    }
}
