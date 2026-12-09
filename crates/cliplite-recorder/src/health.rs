//! Capture health from video-frame PTS (see the TS chunker's `drain_frame_pts`).
//!
//! The pump calls [`HealthMeter::on_frame`] once per video frame (one `Vec`
//! push, amortised); the engine's health ticker calls [`HealthMeter::tick`]
//! once per second, which does the per-second work: counts the frames, finds
//! the stalls, and appends a sample to a 300-entry ring.
use std::collections::VecDeque;

use cliplite_core::ring::Snapshot;
use cliplite_diag::HealthSample;

/// Health samples kept (5 minutes at 1 Hz).
pub const HEALTH_RING: usize = 300;
/// A stall is a PTS gap longer than this many frame intervals.
pub const STALL_INTERVALS: f64 = 4.0;
const TICKS_PER_S: f64 = 90_000.0;
/// MPEG-TS PTS is 33 bits wide.
const PTS_WRAP: i64 = 1 << 33;

pub struct HealthMeter {
    /// Frame PTS seen since the last tick, in stream order.
    pending: Vec<i64>,
    /// Highest (wrap-unwrapped) PTS seen this epoch.
    max_pts: Option<i64>,
    ring: VecDeque<HealthSample>,
}

impl Default for HealthMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl HealthMeter {
    pub fn new() -> Self {
        Self { pending: Vec::with_capacity(256), max_pts: None, ring: VecDeque::with_capacity(HEALTH_RING) }
    }

    /// One video frame (raw 33-bit PTS, stream order). O(1); the buffer's
    /// capacity is reused across ticks.
    pub fn on_frame(&mut self, pts: i64) {
        self.pending.push(pts);
    }

    /// Close the current second: `actual_fps` is the number of frames since
    /// the last tick; `stalls` counts forward PTS jumps longer than
    /// [`STALL_INTERVALS`] frame intervals (measured from the highest PTS so
    /// far, so B-frame reordering is not a gap, and a gap spanning two ticks
    /// still counts once).
    pub fn tick(&mut self, now_unix_s: u64, target_fps: f64, ring_secs: f64) -> HealthSample {
        let limit = if target_fps > 0.0 { STALL_INTERVALS * TICKS_PER_S / target_fps } else { f64::INFINITY };
        let mut stalls = 0u32;
        for &raw in &self.pending {
            let pts = match self.max_pts {
                None => raw,
                Some(max) => unwrap_pts(raw, max),
            };
            if let Some(max) = self.max_pts {
                if pts <= max {
                    continue;
                }
                if (pts - max) as f64 > limit {
                    stalls += 1;
                }
            }
            self.max_pts = Some(pts);
        }
        let sample = HealthSample {
            t: now_unix_s,
            target_fps,
            actual_fps: self.pending.len() as f64,
            stalls,
            ring_secs,
        };
        self.pending.clear();
        if self.ring.len() == HEALTH_RING {
            self.ring.pop_front();
        }
        self.ring.push_back(sample.clone());
        sample
    }

    /// A new FFmpeg (epoch) restarts the PTS clock: forget this epoch's
    /// frames so the jump is not a stall. The history is kept.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.max_pts = None;
    }

    /// The last [`HEALTH_RING`] samples, oldest first. (The desktop app keeps
    /// its own copy from the `Health` events; this is for tests and future use.)
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn history(&self) -> impl Iterator<Item = &HealthSample> {
        self.ring.iter()
    }
}

/// The snapshot's video-frame PTS in stream order, as one timeline for
/// `cliplite_diag::clip_timing`.
///
/// Within an epoch the 33-bit wrap is undone; each later epoch (a restarted
/// FFmpeg, whose PTS clock starts over) is shifted to begin one frame interval
/// after the previous one ends, as the concat remux joins them.
pub fn snapshot_frame_pts(snap: &Snapshot, nominal_fps: f64) -> Vec<i64> {
    let interval = if nominal_fps > 0.0 { (TICKS_PER_S / nominal_fps).round() as i64 } else { 0 };
    let total = snap.segments.iter().flat_map(|(_, cs)| cs).map(|c| c.frame_pts.len()).sum();
    let mut out = Vec::with_capacity(total);
    let mut end: Option<i64> = None; // highest PTS so far, on the output timeline
    for (_, chunks) in &snap.segments {
        let mut seg_max: Option<i64> = None;
        let mut shift = 0;
        for &raw in chunks.iter().flat_map(|c| c.frame_pts.iter()) {
            let pts = match seg_max {
                None => {
                    shift = end.map_or(0, |e| e + interval - raw);
                    raw
                }
                Some(max) => unwrap_pts(raw, max),
            };
            seg_max = Some(seg_max.map_or(pts, |m| m.max(pts)));
            out.push(pts + shift);
            end = Some(end.map_or(pts + shift, |e| e.max(pts + shift)));
        }
    }
    out
}

/// `raw` (33-bit PTS) moved by whole wraps to within +-2^32 of `near`.
fn unwrap_pts(raw: i64, near: i64) -> i64 {
    raw + (near - raw + PTS_WRAP / 2).div_euclid(PTS_WRAP) * PTS_WRAP
}

#[cfg(test)]
mod tests {
    use super::*;
    use cliplite_core::ts::Chunk;
    use std::sync::Arc;

    const I60: i64 = 1500; // one 60 fps interval at 90 kHz

    fn feed(m: &mut HealthMeter, pts: impl IntoIterator<Item = i64>) {
        for p in pts {
            m.on_frame(p);
        }
    }

    #[test]
    fn health_counts_frames_and_stalls() {
        let mut m = HealthMeter::new();
        // Second 1: 50 frames with one 10-interval gap (a stall) and one
        // 4-interval gap (not a stall: it must be longer than 4).
        let mut pts: Vec<i64> = (0..20).map(|i| i * I60).collect();
        pts.extend((0..20).map(|i| 29 * I60 + i * I60)); // gap of 10 intervals
        pts.extend((0..10).map(|i| 52 * I60 + i * I60)); // gap of 4 intervals
        feed(&mut m, pts);
        let s = m.tick(1000, 60.0, 12.5);
        assert_eq!(s, HealthSample { t: 1000, target_fps: 60.0, actual_fps: 50.0, stalls: 1, ring_secs: 12.5 });

        // A gap spanning two ticks is still a stall, counted in the second.
        feed(&mut m, (0..30).map(|i| 100 * I60 + i * I60));
        let s = m.tick(1001, 60.0, 13.5);
        assert_eq!((s.actual_fps, s.stalls), (30.0, 1));

        // Nothing arrived: zero fps, no stalls.
        let s = m.tick(1002, 60.0, 13.5);
        assert_eq!((s.actual_fps, s.stalls), (0.0, 0));

        // After an epoch change the PTS restarts; that jump is not a stall.
        m.reset();
        feed(&mut m, (0..60).map(|i| 7 * I60 + i * I60));
        let s = m.tick(1003, 60.0, 14.0);
        assert_eq!((s.actual_fps, s.stalls), (60.0, 0));

        // The history keeps samples across resets and is capped at 300.
        assert_eq!(m.history().count(), 4);
        for t in 0..400 {
            m.tick(2000 + t, 60.0, 0.0);
        }
        assert_eq!(m.history().count(), HEALTH_RING);
        assert_eq!(m.history().next().unwrap().t, 2000 + 400 - HEALTH_RING as u64);
    }

    #[test]
    fn health_static_ddagrab_full_fps() {
        // ddagrab on a static screen repeats frames at the full rate: evenly
        // spaced PTS, B-frame reordered (-bf 2), crossing the 33-bit wrap.
        let mut m = HealthMeter::new();
        let base = PTS_WRAP - 90 * I60;
        let mut t = 0u64;
        for sec in 0..5i64 {
            for gop in 0..20i64 {
                let f = sec * 60 + gop * 3;
                // Stream order: P(f+2) before B(f), B(f+1).
                for k in [2, 0, 1] {
                    m.on_frame((base + (f + k) * I60) % PTS_WRAP);
                }
            }
            t += 1;
            let s = m.tick(t, 60.0, 30.0);
            assert_eq!((s.actual_fps, s.stalls), (60.0, 0), "second {sec}");
        }
    }

    fn chunk(epoch: u32, pts: &[i64]) -> Chunk {
        Chunk {
            epoch,
            start_pts_90k: pts[0] as u64,
            end_pts_90k: pts[0] as u64 + 90_000,
            data: vec![0x47; 188].into(),
            frame_pts: pts.to_vec().into(),
        }
    }

    #[test]
    fn snapshot_pts_are_one_timeline_across_epochs_and_wraps() {
        let psi: Arc<[u8]> = vec![0u8; 4].into();
        let near_wrap = PTS_WRAP - 3000;
        let snap = Snapshot {
            segments: vec![
                (psi.clone(), vec![chunk(0, &[near_wrap, near_wrap + 1500]), chunk(0, &[0, 1500])]),
                // The restarted FFmpeg starts its PTS again from a low value.
                (psi, vec![chunk(1, &[126_000, 127_500])]),
            ],
            secs: 2.0,
            last_seq: 2,
        };
        let pts = snapshot_frame_pts(&snap, 60.0);
        let rel: Vec<i64> = pts.iter().map(|p| p - pts[0]).collect();
        assert_eq!(rel, [0, 1500, 3000, 4500, 6000, 7500]);
        let ct = cliplite_diag::clip_timing(&pts, 60.0);
        assert_eq!(ct.frames, 6);
        assert_eq!(ct.gap_histogram, vec![(1, 5)]);
    }
}
