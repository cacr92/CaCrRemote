//! Network statistics cache, from `apps/desktop/src/gui/runtime/net_traffic_stats_cache.h`.
//!
//! Fields arrive in independent one-second reports; the cache keeps the last
//! complete snapshot for the UI and smooths RTT for presentation only.

use std::time::Instant;

use crate::gui_state::ConnectionLatencyStats;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InboundStats {
    pub bitrate: u32,
    pub rtp_packet_count: u32,
    pub loss_rate: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OutboundStats {
    pub bitrate: u32,
    pub rtp_packet_count: u32,
}

/// Mirror of the C API's per-peer statistics with owned strings.
#[derive(Clone, Debug, PartialEq)]
pub struct TrafficStats {
    pub video_inbound_stats: InboundStats,
    pub video_outbound_stats: OutboundStats,
    pub audio_inbound_stats: InboundStats,
    pub audio_outbound_stats: OutboundStats,
    pub data_inbound_stats: InboundStats,
    pub data_outbound_stats: OutboundStats,
    pub total_inbound_stats: InboundStats,
    pub total_outbound_stats: OutboundStats,
    pub srtp_active: bool,
    /// -1 without a valid sample; zero is a valid RTT.
    pub rtt_ms: f64,
    pub video_encoder: String,
    pub video_decoder: String,
    pub local_endpoint: String,
    pub remote_endpoint: String,
    pub hevc_timeout_stream: String,
    pub relay_protocol: String,
}

impl Default for TrafficStats {
    fn default() -> Self {
        Self {
            video_inbound_stats: InboundStats::default(),
            video_outbound_stats: OutboundStats::default(),
            audio_inbound_stats: InboundStats::default(),
            audio_outbound_stats: OutboundStats::default(),
            data_inbound_stats: InboundStats::default(),
            data_outbound_stats: OutboundStats::default(),
            total_inbound_stats: InboundStats::default(),
            total_outbound_stats: OutboundStats::default(),
            srtp_active: false,
            rtt_ms: -1.0,
            video_encoder: String::new(),
            video_decoder: String::new(),
            local_endpoint: String::new(),
            remote_endpoint: String::new(),
            hevc_timeout_stream: String::new(),
            relay_protocol: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoCodecNames {
    pub remote_encoder: String,
    pub local_decoder: String,
    pub hevc_timeout_stream: String,
}

#[derive(Debug, Default)]
struct Inner {
    stats: TrafficStats,
    codecs: VideoCodecNames,
    last_report: Option<Instant>,
}

/// `NetTrafficStatsCache`. One mutex keeps the scalar fields and strings
/// consistent without changing the values the UI observes.
#[derive(Debug, Default)]
pub struct NetTrafficStatsCache {
    inner: std::sync::Mutex<Inner>,
    latency: std::sync::Mutex<ConnectionLatencyStats>,
}

impl NetTrafficStatsCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn store_remote_video_encoder(&self, encoder: &str, hevc_timeout_stream: &str) {
        let mut inner = self.lock();
        inner.codecs.remote_encoder = encoder.to_string();
        inner.codecs.hevc_timeout_stream = hevc_timeout_stream.to_string();
    }

    pub fn video_codecs(&self) -> VideoCodecNames {
        self.lock().codecs.clone()
    }

    pub fn store(&self, stats: &TrafficStats) {
        self.store_at(stats, Instant::now());
    }

    pub fn store_at(&self, stats: &TrafficStats, now: Instant) {
        {
            let mut inner = self.lock();
            inner.stats.local_endpoint = stats.local_endpoint.clone();
            inner.stats.remote_endpoint = stats.remote_endpoint.clone();
            inner.stats.video_encoder = stats.video_encoder.clone();
            inner.codecs.local_decoder = stats.video_decoder.clone();
            inner.stats.video_inbound_stats = stats.video_inbound_stats;
            inner.stats.video_outbound_stats = stats.video_outbound_stats;
            inner.stats.audio_inbound_stats = stats.audio_inbound_stats;
            inner.stats.audio_outbound_stats = stats.audio_outbound_stats;
            inner.stats.data_inbound_stats = stats.data_inbound_stats;
            inner.stats.data_outbound_stats = stats.data_outbound_stats;
            inner.stats.total_inbound_stats = stats.total_inbound_stats;
            inner.stats.total_outbound_stats = stats.total_outbound_stats;
            inner.stats.srtp_active = stats.srtp_active;
            inner.stats.rtt_ms = stats.rtt_ms;
            inner.stats.relay_protocol = stats.relay_protocol.clone();
            inner.last_report = Some(now);
        }
        self.latency().update(stats.rtt_ms, now);
    }

    pub fn load(&self) -> TrafficStats {
        let inner = self.lock();
        let mut stats = inner.stats.clone();
        stats.video_decoder = inner.codecs.local_decoder.clone();
        stats
    }

    pub fn data_outbound_bitrate(&self) -> u32 {
        self.lock().stats.data_outbound_stats.bitrate
    }

    pub fn smoothed_rtt_ms(&self) -> Option<f64> {
        self.smoothed_rtt_ms_at(Instant::now())
    }

    pub fn smoothed_rtt_ms_at(&self, now: Instant) -> Option<f64> {
        self.latency().get(now)
    }

    pub fn reset_latency(&self) {
        self.latency().reset();
    }

    pub fn has_recent_report(&self) -> bool {
        self.has_recent_report_at(Instant::now())
    }

    pub fn has_recent_report_at(&self, now: Instant) -> bool {
        self.lock().last_report.is_some_and(|last| {
            now.saturating_duration_since(last) < std::time::Duration::from_secs(3)
        })
    }

    pub fn reset(&self) {
        self.store(&TrafficStats::default());
        self.lock().codecs = VideoCodecNames::default();
        self.reset_latency();
        self.lock().last_report = None;
    }

    fn latency(&self) -> std::sync::MutexGuard<'_, ConnectionLatencyStats> {
        // INFALLIBLE: no code panics while holding this lock.
        self.latency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // INFALLIBLE: no code panics while holding this lock.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats() -> TrafficStats {
        TrafficStats {
            video_inbound_stats: InboundStats {
                bitrate: 4_000_000,
                rtp_packet_count: 120,
                loss_rate: 0.01,
            },
            video_outbound_stats: OutboundStats {
                bitrate: 2_000_000,
                rtp_packet_count: 60,
            },
            audio_inbound_stats: InboundStats {
                bitrate: 64_000,
                rtp_packet_count: 50,
                loss_rate: 0.0,
            },
            audio_outbound_stats: OutboundStats {
                bitrate: 32_000,
                rtp_packet_count: 25,
            },
            data_inbound_stats: InboundStats {
                bitrate: 1_000,
                rtp_packet_count: 10,
                loss_rate: 0.0,
            },
            data_outbound_stats: OutboundStats {
                bitrate: 2_000,
                rtp_packet_count: 20,
            },
            total_inbound_stats: InboundStats {
                bitrate: 4_065_000,
                rtp_packet_count: 180,
                loss_rate: 0.01,
            },
            total_outbound_stats: OutboundStats {
                bitrate: 2_034_000,
                rtp_packet_count: 105,
            },
            srtp_active: true,
            rtt_ms: 24.0,
            video_encoder: "h264_hw".into(),
            video_decoder: "h264_sw".into(),
            local_endpoint: "192.0.2.10:5000".into(),
            remote_endpoint: "192.0.2.20:6000".into(),
            hevc_timeout_stream: String::new(),
            relay_protocol: "udp".into(),
        }
    }

    #[test]
    fn stores_and_loads_every_reported_field() {
        let cache = NetTrafficStatsCache::new();
        cache.store(&stats());
        let loaded = cache.load();
        assert_eq!(loaded.video_inbound_stats.bitrate, 4_000_000);
        assert_eq!(loaded.video_inbound_stats.loss_rate, 0.01);
        assert_eq!(loaded.audio_outbound_stats.rtp_packet_count, 25);
        assert!(loaded.srtp_active);
        assert_eq!(loaded.rtt_ms, 24.0);
        assert_eq!(loaded.local_endpoint, "192.0.2.10:5000");
        assert_eq!(loaded.video_encoder, "h264_hw");
        assert_eq!(loaded.video_decoder, "h264_sw");
        assert_eq!(loaded.relay_protocol, "udp");
        assert_eq!(cache.data_outbound_bitrate(), 2_000);
    }

    #[test]
    fn remote_codecs_are_kept_separately_from_the_snapshot() {
        let cache = NetTrafficStatsCache::new();
        cache.store(&stats());
        cache.store_remote_video_encoder("hevc_hw", "screen1");
        assert_eq!(
            cache.video_codecs(),
            VideoCodecNames {
                remote_encoder: "hevc_hw".into(),
                local_decoder: "h264_sw".into(),
                hevc_timeout_stream: "screen1".into(),
            }
        );
        // The snapshot's decoder comes from the local cache entry.
        assert_eq!(cache.load().video_decoder, "h264_sw");
    }

    #[test]
    fn reports_expire_after_three_seconds() {
        let cache = NetTrafficStatsCache::new();
        let now = Instant::now();
        assert!(!cache.has_recent_report_at(now));
        cache.store_at(&stats(), now);
        assert!(cache.has_recent_report_at(now + std::time::Duration::from_millis(2999)));
        assert!(!cache.has_recent_report_at(now + std::time::Duration::from_secs(3)));
    }

    #[test]
    fn rtt_is_smoothed_and_reset_with_the_cache() {
        let cache = NetTrafficStatsCache::new();
        let now = Instant::now();
        let mut report = stats();
        cache.store_at(&report, now);
        assert_eq!(cache.smoothed_rtt_ms_at(now), Some(24.0));
        report.rtt_ms = 64.0;
        cache.store_at(&report, now + std::time::Duration::from_millis(1000));
        assert_eq!(
            cache.smoothed_rtt_ms_at(now + std::time::Duration::from_millis(1000)),
            Some(34.0)
        );
        // An unavailable RTT does not overwrite the smoothed value.
        report.rtt_ms = -1.0;
        cache.store_at(&report, now + std::time::Duration::from_millis(1500));
        assert_eq!(
            cache.smoothed_rtt_ms_at(now + std::time::Duration::from_millis(1500)),
            Some(34.0)
        );
        cache.reset();
        assert_eq!(cache.smoothed_rtt_ms_at(now), None);
        assert_eq!(cache.load().rtt_ms, -1.0);
        assert!(!cache.has_recent_report_at(now));
    }

    #[test]
    fn reset_clears_endpoints_codecs_and_counters() {
        let cache = NetTrafficStatsCache::new();
        cache.store(&stats());
        cache.store_remote_video_encoder("hevc_hw", "screen1");
        cache.reset();
        let loaded = cache.load();
        assert_eq!(loaded, TrafficStats::default());
        assert_eq!(cache.video_codecs(), VideoCodecNames::default());
        assert_eq!(cache.data_outbound_bitrate(), 0);
    }
}
