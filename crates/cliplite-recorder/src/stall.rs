//! Stall watchdog decisions for the engine FFmpeg (pure; no threads, no clock).
//!
//! FFmpeg can lose its video input yet stay alive: when ddagrab loses the
//! desktop (`AcquireNextFrame failed: 887a0026`, DXGI_ERROR_ACCESS_LOST after
//! a fullscreen or mode change) the audio input keeps the process running, so
//! the supervisor never sees an exit and the ring silently freezes.
use std::time::{Duration, Instant};

/// No new ring chunk for this long after the pipeline's first chunk = stalled.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// No first chunk this long after the pipeline started = stalled.
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

/// Tracks when a pipeline last produced a ring chunk.
#[derive(Debug, Clone)]
pub struct StallDetector {
    started: Instant,
    last_chunk: Option<Instant>,
}

impl StallDetector {
    pub fn new(now: Instant) -> Self {
        Self { started: now, last_chunk: None }
    }

    pub fn on_chunk(&mut self, now: Instant) {
        self.last_chunk = Some(now);
    }

    /// The restart reason if the pipeline has stalled at `now`, else None.
    pub fn check(&self, now: Instant) -> Option<String> {
        let (since, limit) = match self.last_chunk {
            Some(t) => (t, STALL_TIMEOUT),
            None => (self.started, STARTUP_TIMEOUT),
        };
        let quiet = now.saturating_duration_since(since);
        (quiet >= limit).then(|| format!("stalled: no video for {}s", quiet.as_secs()))
    }
}

/// An FFmpeg stderr line that means the video input is gone for good.
pub fn is_capture_lost(line: &str) -> bool {
    line.contains("AcquireNextFrame failed") || line.contains("Error during demuxing")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn fires_after_stall_timeout_without_chunks() {
        let t0 = Instant::now();
        let mut d = StallDetector::new(t0);
        d.on_chunk(t0 + ms(1000));
        assert_eq!(d.check(t0 + ms(1000) + ms(4999)), None);
        assert_eq!(d.check(t0 + ms(1000) + ms(5000)).as_deref(), Some("stalled: no video for 5s"));
        assert_eq!(d.check(t0 + ms(1000) + ms(7300)).as_deref(), Some("stalled: no video for 7s"));
    }

    #[test]
    fn startup_allows_fifteen_seconds_before_the_first_chunk() {
        let t0 = Instant::now();
        let d = StallDetector::new(t0);
        assert_eq!(d.check(t0 + ms(6000)), None, "the 5 s stall rule does not apply before the first chunk");
        assert_eq!(d.check(t0 + ms(14_999)), None);
        assert_eq!(d.check(t0 + ms(15_000)).as_deref(), Some("stalled: no video for 15s"));
    }

    #[test]
    fn each_chunk_resets_the_timer() {
        let t0 = Instant::now();
        let mut d = StallDetector::new(t0);
        for i in 1..=10 {
            d.on_chunk(t0 + ms(i * 4000));
            assert_eq!(d.check(t0 + ms(i * 4000 + 4000)), None, "chunk {i}");
        }
        assert!(d.check(t0 + ms(40_000 + 5000)).is_some());
    }

    #[test]
    fn capture_lost_matches_fatal_input_errors_only() {
        assert!(is_capture_lost("[Parsed_ddagrab_0 @ 0000021d] AcquireNextFrame failed: 887a0026"));
        assert!(is_capture_lost("[in#1/lavfi @ 0000021d] Error during demuxing: Generic error in an external library"));
        for normal in [
            "frame=  120 fps= 30 q=23.0 size=    1024kB time=00:00:04.00 bitrate=2097.2kbits/s speed=   1x",
            "Input #1, lavfi, from 'ddagrab=output_idx=0:framerate=60:draw_mouse=1':",
            "[Parsed_ddagrab_0 @ 0000021d] EOF timestamp not reliable",
            "Stream mapping:",
            "",
        ] {
            assert!(!is_capture_lost(normal), "{normal}");
        }
    }
}
