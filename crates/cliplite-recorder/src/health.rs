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
/// Frames buffered between ticks at most (4 s at 240 fps); above this the ticker is not running.
pub const MAX_PENDING: usize = 960;

/// The highest PTS this many are held back to the next tick. Our encoders
/// reorder at most 2 frames: NVENC `-bf 2` (depth 1), libx264 superfast with 3
/// B-frames and normal B-pyramid (`P4 B2 B1 B3`, depth 2), AMF default (no
/// B-frames), QSV default (up to 3 B-frames, depth ≤ 2). Holding back 3 covers
/// that with one frame of margin; raise it if any encoder's B-frame depth grows.
const HOLD_BACK: usize = 3;

pub struct HealthMeter {
    /// Frame PTS not yet placed in display order: those since the last tick
    /// (stream order) plus up to [`HOLD_BACK`] held back from it.
    pending: Vec<i64>,
    /// Frames arrived since the last tick.
    arrived: u32,
    /// Highest (wrap-unwrapped) PTS seen this epoch: the unwrap reference.
    max_pts: Option<i64>,
    /// The last PTS placed in display order this epoch.
    last_shown: Option<i64>,
    ring: VecDeque<HealthSample>,
}

impl Default for HealthMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl HealthMeter {
    pub fn new() -> Self {
        Self {
            pending: Vec::with_capacity(256),
            arrived: 0,
            max_pts: None,
            last_shown: None,
            ring: VecDeque::with_capacity(HEALTH_RING),
        }
    }

    /// One video frame (raw 33-bit PTS, stream order). O(1); the buffer's
    /// capacity is reused across ticks. If nothing ticks (more than
    /// [`MAX_PENDING`] frames waiting), the buffer is dropped rather than grown.
    pub fn on_frame(&mut self, pts: i64) {
        if self.pending.len() >= MAX_PENDING {
            self.pending.clear();
        }
        self.pending.push(pts);
        self.arrived = self.arrived.saturating_add(1);
    }

    /// Close the current second. `actual_fps` is the number of frames that
    /// arrived since the last tick. `stalls` counts **display-order** gaps
    /// longer than [`STALL_INTERVALS`] frame intervals: the pending PTS are
    /// unwrapped and sorted in place, compared with the last frame shown, and
    /// the top [`HOLD_BACK`] are kept for the next tick (a B-frame for them may
    /// still arrive). Frames at or below the last shown are skipped. A gap
    /// spanning two ticks counts once.
    pub fn tick(&mut self, now_unix_s: u64, target_fps: f64, ring_secs: f64) -> HealthSample {
        let limit = if target_fps > 0.0 { STALL_INTERVALS * TICKS_PER_S / target_fps } else { f64::INFINITY };
        for p in self.pending.iter_mut() {
            if let Some(max) = self.max_pts {
                *p = unwrap_pts(*p, max);
            }
            self.max_pts = Some(self.max_pts.map_or(*p, |m| m.max(*p)));
        }
        self.pending.sort_unstable();
        let ready = self.pending.len().saturating_sub(HOLD_BACK);
        let mut stalls = 0u32;
        for &pts in &self.pending[..ready] {
            match self.last_shown {
                Some(last) if pts <= last => continue,
                Some(last) if (pts - last) as f64 > limit => stalls += 1,
                _ => {}
            }
            self.last_shown = Some(pts);
        }
        self.pending.drain(..ready);
        let sample = HealthSample {
            t: now_unix_s,
            target_fps,
            actual_fps: f64::from(self.arrived),
            stalls,
            ring_secs,
        };
        self.arrived = 0;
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
        self.arrived = 0;
        self.max_pts = None;
        self.last_shown = None;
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
/// FFmpeg, whose PTS clock starts over) is shifted so that the lowest PTS of
/// its first chunk lands one frame interval after the previous epoch's highest
/// (in stream order the first frame need not be the lowest), as the concat
/// remux joins them.
pub fn snapshot_frame_pts(snap: &Snapshot, nominal_fps: f64) -> Vec<i64> {
    let interval = if nominal_fps > 0.0 { (TICKS_PER_S / nominal_fps).round() as i64 } else { 0 };
    let total = snap.segments.iter().flat_map(|(_, cs)| cs).map(|c| c.frame_pts.len()).sum();
    let mut out: Vec<i64> = Vec::with_capacity(total);
    let mut end: Option<i64> = None; // highest PTS so far, on the output timeline
    for (_, chunks) in &snap.segments {
        let start = out.len();
        let mut seg_max: Option<i64> = None;
        for &raw in chunks.iter().flat_map(|c| c.frame_pts.iter()) {
            let pts = seg_max.map_or(raw, |max| unwrap_pts(raw, max));
            seg_max = Some(seg_max.map_or(pts, |m| m.max(pts)));
            out.push(pts);
        }
        // Leading chunks without frames contribute nothing, so this is the
        // first chunk that has any.
        let first_len = chunks.iter().map(|c| c.frame_pts.len()).find(|&n| n > 0).unwrap_or(0);
        let Some(anchor) = out[start..start + first_len].iter().min().copied() else { continue };
        let shift = end.map_or(0, |e| e + interval - anchor);
        for p in &mut out[start..] {
            *p += shift;
        }
        end = out[start..].iter().max().copied().max(end);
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

    /// Display-order frame indices -> stream order as libx264 emits them with
    /// a B-pyramid: per group of 4, `P(f+3) Bref(f+1) B(f) B(f+2)`, so the
    /// stream-order maximum jumps 4 intervals at steady state.
    fn pyramid_stream_order(display: &[i64]) -> Vec<i64> {
        let mut out = Vec::new();
        for g in display.chunks(4) {
            match g {
                [a, b, c, d] => out.extend([*d, *b, *a, *c]),
                rest => out.extend(rest.iter().rev()),
            }
        }
        out
    }

    /// Feed `display` frame indices (60 fps) in pyramid stream order, ticking
    /// every 60 frames; returns the total stalls.
    fn stalls_for(display: &[i64]) -> u32 {
        let mut m = HealthMeter::new();
        let stream = pyramid_stream_order(display);
        let mut stalls = 0;
        for (t, sec) in stream.chunks(60).enumerate() {
            feed(&mut m, sec.iter().map(|f| 1_000_000 + f * I60));
            stalls += m.tick(t as u64, 60.0, 0.0).stalls;
        }
        stalls += m.tick(99, 60.0, 0.0).stalls;
        stalls
    }

    #[test]
    fn stalls_are_display_order_gaps_steady_pyramid() {
        let display: Vec<i64> = (0..600).collect();
        assert_eq!(stalls_for(&display), 0);
    }

    #[test]
    fn stalls_one_dropped_frame_is_not_a_stall() {
        for drop in [3, 59, 60, 61, 123, 300] {
            let display: Vec<i64> = (0..600).filter(|&f| f != drop).collect();
            assert_eq!(stalls_for(&display), 0, "dropped frame {drop}");
        }
    }

    #[test]
    fn stalls_single_five_interval_gap_is_one_stall() {
        for at in [10, 58, 59, 60, 61, 250] {
            // Frames at+1 ..= at+4 are missing: a 5-interval display gap.
            let display: Vec<i64> = (0..600).filter(|&f| f <= at || f > at + 4).collect();
            assert_eq!(stalls_for(&display), 1, "gap after frame {at}");
        }
    }

    #[test]
    fn pending_is_capped_when_nobody_ticks() {
        let mut m = HealthMeter::new();
        for i in 0..100_000 {
            m.on_frame(i * I60);
        }
        assert!(m.pending.len() <= MAX_PENDING, "{}", m.pending.len());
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
                // The restarted FFmpeg starts its PTS again from a low value;
                // in stream order its first chunk is not led by its lowest PTS.
                (psi, vec![chunk(1, &[127_500, 126_000, 130_500, 129_000])]),
            ],
            secs: 2.0,
            last_seq: 2,
        };
        let pts = snapshot_frame_pts(&snap, 60.0);
        let rel: Vec<i64> = pts.iter().map(|p| p - pts[0]).collect();
        assert_eq!(rel, [0, 1500, 3000, 4500, 7500, 6000, 10500, 9000]);
        let ct = cliplite_diag::clip_timing(&pts, 60.0);
        assert_eq!(ct.frames, 8);
        assert_eq!(ct.gap_histogram, vec![(1, 7)]);
    }
}
