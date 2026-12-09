use crate::schema::ClipTiming;
use std::collections::BTreeMap;

const TICKS_PER_S: f64 = 90_000.0;
/// Gaps of this many frame intervals or more share one bucket.
pub const GAP_CAP_INTERVALS: u32 = 30;
const LARGEST_GAPS: usize = 8;

/// Summarises frame timing from video PTS values (90 kHz units, any order).
pub fn clip_timing(pts_90k: &[i64], nominal_fps: f64) -> ClipTiming {
    let mut pts = pts_90k.to_vec();
    pts.sort_unstable();

    let frames = pts.len() as u64;
    let mut ct = ClipTiming {
        nominal_fps,
        actual_fps: 0.0,
        frames,
        span_s: 0.0,
        gap_histogram: Vec::new(),
        largest_gaps_ms: Vec::new(),
    };
    if pts.len() < 2 {
        return ct;
    }

    ct.span_s = (pts[pts.len() - 1] - pts[0]) as f64 / TICKS_PER_S;
    if ct.span_s > 0.0 {
        ct.actual_fps = (frames - 1) as f64 / ct.span_s;
    }
    if !(nominal_fps > 0.0) {
        return ct;
    }

    let interval = TICKS_PER_S / nominal_fps;
    let mut hist: BTreeMap<u32, u64> = BTreeMap::new();
    let mut gaps_ms: Vec<f64> = Vec::with_capacity(pts.len() - 1);
    for w in pts.windows(2) {
        let gap = (w[1] - w[0]) as f64;
        let k = ((gap / interval).round() as u32).clamp(1, GAP_CAP_INTERVALS);
        *hist.entry(k).or_default() += 1;
        gaps_ms.push(gap * 1000.0 / TICKS_PER_S);
    }
    ct.gap_histogram = hist.into_iter().collect();
    gaps_ms.sort_by(|a, b| b.total_cmp(a));
    gaps_ms.truncate(LARGEST_GAPS);
    ct.largest_gaps_ms = gaps_ms;
    ct
}
