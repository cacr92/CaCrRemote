//! Port of `libs/controller/include/mobile_video_timing.h`.

/// Latency from capture to submission, in milliseconds. Returns `-1` when the
/// timestamps cannot describe a local capture within the last five seconds;
/// the caller treats that as "no measurement" rather than as zero latency.
pub fn video_latency_milliseconds(captured_us: u64, received_us: u64, submitted_us: i64) -> f64 {
    if captured_us == 0
        || received_us < captured_us
        || submitted_us <= 0
        || received_us > submitted_us as u64
        || received_us - captured_us > 5_000_000
    {
        return -1.0;
    }
    (submitted_us as u64 - captured_us) as f64 / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_capture_to_submission() {
        assert_eq!(video_latency_milliseconds(1_000, 1_010, 1_250), 0.25);
        assert_eq!(video_latency_milliseconds(0, 10, 20), -1.0);
        assert_eq!(video_latency_milliseconds(1_000, 999, 1_250), -1.0);
        assert_eq!(video_latency_milliseconds(1_000, 1_010, 0), -1.0);
        assert_eq!(video_latency_milliseconds(1_000, 1_010, -5), -1.0);
    }

    #[test]
    fn rejects_stale_capture_over_five_seconds() {
        assert_eq!(video_latency_milliseconds(1, 5_000_002, 6_000_000), -1.0);
        assert_eq!(
            video_latency_milliseconds(1, 5_000_001, 6_000_000),
            5999.999
        );
    }

    #[test]
    fn rejects_receipt_after_submission() {
        assert_eq!(video_latency_milliseconds(1_000, 2_000, 1_500), -1.0);
    }
}
