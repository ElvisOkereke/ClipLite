//! Trigger engine (pure): turns 1 Hz health samples and app events into at
//! most one [`Trigger`] per episode. Thresholds, suppression and re-arm come
//! from the plan's Global Constraints:
//!
//! - fps below 80% of target for 30 s ([`TriggerKind::LowFps`])
//! - more than 10 stalls in the last minute ([`TriggerKind::Stalls`])
//! - 3 or more engine restarts within 10 min ([`TriggerKind::RestartStorm`])
//! - any crash, any save failure
//! - 3 or more failures of the same action within 10 min ([`TriggerKind::RepeatedFailure`])
//!
//! fps/stall checks are suppressed for 15 s after an engine start or restart,
//! while nothing is capturing (neither the buffer nor a recording), and when the capture source is `gfxcapture`
//! (variable frame rate on a static screen). Each trigger fires once per
//! episode and re-arms after 5 min without the symptom.
use std::collections::{HashMap, VecDeque};

use cliplite_diag::{error_template, HealthSample, Trigger, TriggerKind};

/// fps below this fraction of the target counts as low.
pub const LOW_FPS_RATIO: f64 = 0.8;
/// Low fps must last this long (s) to trigger.
pub const LOW_FPS_SECS: u64 = 30;
/// More than this many stalls in [`STALL_WINDOW_SECS`] triggers.
pub const STALLS_PER_MIN: u32 = 10;
pub const STALL_WINDOW_SECS: u64 = 60;
/// Restarts / same-action failures counted over this window (s).
pub const EVENT_WINDOW_SECS: u64 = 600;
pub const RESTART_STORM_COUNT: usize = 3;
pub const REPEATED_FAILURE_COUNT: usize = 3;
/// fps/stall checks are off for this long (s) after an engine start or restart.
pub const SUPPRESS_AFTER_START_SECS: f64 = 15.0;
/// A fired trigger re-arms after this long (s) without its symptom.
pub const REARM_SECS: u64 = 300;
/// Capture source whose fps and stalls are ignored.
pub const GFXCAPTURE: &str = "gfxcapture";

/// App-side events the engine reacts to. `now` is passed separately (unix s).
#[derive(Debug, Clone, PartialEq)]
pub enum DiagEvent {
    /// The recorder restarted its capture pipeline.
    RestartObserved,
    /// A replay save failed (benign "nothing to save" cases filtered by the caller).
    SaveFailed { msg: String },
    /// A user action (start, stop, pause, ...) failed.
    ActionFailed { action: String, msg: String },
    /// A crash: recorder exit/panic, app panic, unclean shutdown.
    Crash { detail: String },
}

/// Once-per-episode latch: disarmed when it fires, re-armed after
/// [`REARM_SECS`] without the symptom.
#[derive(Debug, Default, Clone)]
struct Latch {
    fired: bool,
    /// Last time (unix s) the symptom was seen.
    last_bad: Option<u64>,
}

impl Latch {
    /// The symptom is present at `t`; true if this should fire now.
    fn bad(&mut self, t: u64) -> bool {
        self.rearm_if_quiet(t);
        self.last_bad = Some(t);
        if self.fired {
            false
        } else {
            self.fired = true;
            true
        }
    }

    /// The symptom is seen at `t` but not (yet) over the threshold: it keeps
    /// the episode open.
    fn seen(&mut self, t: u64) {
        self.rearm_if_quiet(t);
        if self.fired {
            self.last_bad = Some(t);
        }
    }

    fn rearm_if_quiet(&mut self, t: u64) {
        if self.fired && self.last_bad.is_some_and(|b| t.saturating_sub(b) >= REARM_SECS) {
            self.fired = false;
        }
    }
}

#[derive(Debug, Default)]
pub struct TriggerEngine {
    /// Start (unix s) of the current low-fps run.
    low_since: Option<u64>,
    low_fps: Latch,
    /// (t, stalls) for the last [`STALL_WINDOW_SECS`].
    stalls: VecDeque<(u64, u32)>,
    stall_latch: Latch,
    restarts: VecDeque<u64>,
    restart_latch: Latch,
    /// Failure times per action.
    failures: HashMap<String, VecDeque<u64>>,
    failure_latch: HashMap<String, Latch>,
    /// Keyed by message template, so a different failure still fires.
    save_latch: HashMap<String, Latch>,
    crash_latch: HashMap<String, Latch>,
}

fn prune(q: &mut VecDeque<u64>, now: u64, window: u64) {
    while q.front().is_some_and(|&t| now.saturating_sub(t) >= window) {
        q.pop_front();
    }
}

impl TriggerEngine {
    /// One health sample (time = `sample.t`). `capturing`: the engine is capturing for the
    /// buffer or a recording; `since_engine_start_s`: seconds since the engine (re)started.
    pub fn on_health(
        &mut self,
        sample: &HealthSample,
        capture_source: &str,
        capturing: bool,
        since_engine_start_s: f64,
    ) -> Option<Trigger> {
        let t = sample.t;
        let suppressed = !capturing
            || since_engine_start_s < SUPPRESS_AFTER_START_SECS
            || capture_source.eq_ignore_ascii_case(GFXCAPTURE)
            || sample.target_fps <= 0.0;
        if suppressed {
            // A suppressed stretch starts a fresh run; it is neither healthy nor bad.
            self.low_since = None;
            self.stalls.clear();
            return None;
        }

        // Low fps.
        let mut out = None;
        let low = sample.actual_fps < LOW_FPS_RATIO * sample.target_fps;
        if low {
            let since = *self.low_since.get_or_insert(t);
            if t.saturating_sub(since) >= LOW_FPS_SECS {
                if self.low_fps.bad(t) {
                    out = Some(Trigger {
                        kind: TriggerKind::LowFps,
                        detail: format!(
                            "fps {:.1} of {:.1} target for {} s",
                            sample.actual_fps,
                            sample.target_fps,
                            t - since
                        ),
                    });
                }
            } else {
                self.low_fps.seen(t);
            }
        } else {
            self.low_since = None;
            self.low_fps.rearm_if_quiet(t);
        }

        // Stalls in the last minute.
        self.stalls.push_back((t, sample.stalls));
        while self.stalls.front().is_some_and(|&(s, _)| t.saturating_sub(s) >= STALL_WINDOW_SECS) {
            self.stalls.pop_front();
        }
        let per_min: u32 = self.stalls.iter().map(|&(_, n)| n).sum();
        if per_min > STALLS_PER_MIN {
            if self.stall_latch.bad(t) && out.is_none() {
                out = Some(Trigger {
                    kind: TriggerKind::Stalls,
                    detail: format!("{per_min} stalls in the last minute"),
                });
            }
        } else if sample.stalls > 0 {
            self.stall_latch.seen(t);
        } else {
            self.stall_latch.rearm_if_quiet(t);
        }
        out
    }

    /// An app event at `now` (unix s).
    pub fn on_event(&mut self, ev: DiagEvent, now: u64) -> Option<Trigger> {
        match ev {
            DiagEvent::RestartObserved => {
                prune(&mut self.restarts, now, EVENT_WINDOW_SECS);
                self.restarts.push_back(now);
                let n = self.restarts.len();
                if n >= RESTART_STORM_COUNT {
                    self.restart_latch.bad(now).then(|| Trigger {
                        kind: TriggerKind::RestartStorm,
                        detail: format!("{n} engine restarts in 10 min"),
                    })
                } else {
                    self.restart_latch.seen(now);
                    None
                }
            }
            DiagEvent::SaveFailed { msg } => {
                let latch = self.save_latch.entry(error_template(&msg)).or_default();
                latch.bad(now).then(|| Trigger { kind: TriggerKind::SaveFailed, detail: msg })
            }
            DiagEvent::ActionFailed { action, msg } => {
                let q = self.failures.entry(action.clone()).or_default();
                prune(q, now, EVENT_WINDOW_SECS);
                q.push_back(now);
                let n = q.len();
                let latch = self.failure_latch.entry(action.clone()).or_default();
                if n >= REPEATED_FAILURE_COUNT {
                    latch.bad(now).then(|| Trigger {
                        kind: TriggerKind::RepeatedFailure,
                        detail: format!("{action} failed {n} times in 10 min; last: {msg}"),
                    })
                } else {
                    latch.seen(now);
                    None
                }
            }
            DiagEvent::Crash { detail } => {
                let latch = self.crash_latch.entry(error_template(&detail)).or_default();
                latch.bad(now).then(|| Trigger { kind: TriggerKind::Crash, detail })
            }
        }
    }
}

#[cfg(test)]
#[path = "triggers_tests.rs"]
mod tests;
