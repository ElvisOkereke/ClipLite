use crate::schema::ClipTiming;
use std::collections::BTreeMap;

const TICKS_PER_S: f64 = 90_000.0;
/// MPEG-TS PTS is 33 bits wide.
const PTS_WRAP: i128 = 1 << 33;
/// Gaps of this many frame intervals or more share one bucket.
pub const GAP_CAP_INTERVALS: u32 = 30;
const LARGEST_GAPS: usize = 8;

/// Summarises frame timing from video PTS values (90 kHz units).
///
/// `pts_90k` must be in **stream (arrival) order**: the 33-bit PTS wrap is undone before
/// sorting by placing each value within +-2^32 of the running maximum (so a frame reordered
/// back across the wrap is handled); the values are then sorted to undo B-frame reordering.
///
/// Duplicate PTS (gap 0) land in histogram bucket 0 and do not count towards `actual_fps`,
/// which uses unique frames; `frames` is the number of values given.
pub fn clip_timing(pts_90k: &[i64], nominal_fps: f64) -> ClipTiming {
    // Unwrap each sample to the representative closest to the running maximum
    // (within +-2^32), so a frame reordered back across the wrap is placed correctly.
    let mut pts: Vec<i128> = Vec::with_capacity(pts_90k.len());
    let mut max_seen: Option<i128> = None;
    for &raw in pts_90k {
        let raw = raw as i128;
        let v = match max_seen {
            None => raw,
            Some(m) => raw + (m - raw + PTS_WRAP / 2).div_euclid(PTS_WRAP) * PTS_WRAP,
        };
        max_seen = Some(max_seen.map_or(v, |m| m.max(v)));
        pts.push(v);
    }
    pts.sort_unstable();

    let mut ct = ClipTiming {
        nominal_fps,
        actual_fps: 0.0,
        frames: pts.len() as u64,
        span_s: 0.0,
        gap_histogram: Vec::new(),
        largest_gaps_ms: Vec::new(),
    };
    if pts.len() < 2 {
        return ct;
    }

    ct.span_s = (pts[pts.len() - 1] - pts[0]) as f64 / TICKS_PER_S;
    let mut unique = pts.clone();
    unique.dedup();
    if ct.span_s > 0.0 {
        ct.actual_fps = (unique.len() - 1) as f64 / ct.span_s;
    }
    if !(nominal_fps > 0.0) {
        return ct;
    }

    let interval = TICKS_PER_S / nominal_fps;
    let mut hist: BTreeMap<u32, u64> = BTreeMap::new();
    let mut gaps_ms: Vec<f64> = Vec::with_capacity(pts.len() - 1);
    for w in pts.windows(2) {
        let gap = (w[1] - w[0]) as f64;
        let k = ((gap / interval).round().min(GAP_CAP_INTERVALS as f64)) as u32;
        *hist.entry(k).or_default() += 1;
        gaps_ms.push(gap * 1000.0 / TICKS_PER_S);
    }
    ct.gap_histogram = hist.into_iter().collect();
    gaps_ms.sort_by(|a, b| b.total_cmp(a));
    gaps_ms.truncate(LARGEST_GAPS);
    ct.largest_gaps_ms = gaps_ms;
    ct
}
