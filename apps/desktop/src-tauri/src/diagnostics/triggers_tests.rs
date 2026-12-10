use super::*;

const T0: u64 = 1_700_000_000;

fn sample(t: u64, actual: f64, stalls: u32) -> HealthSample {
    HealthSample { t, target_fps: 60.0, actual_fps: actual, stalls, ring_secs: 30.0 }
}

/// Feed `secs` samples from `start` (engine started long ago, buffer on, ddagrab);
/// returns the triggers fired.
fn feed(e: &mut TriggerEngine, start: u64, secs: u64, actual: f64, stalls: u32) -> Vec<Trigger> {
    (start..start + secs)
        .filter_map(|t| e.on_health(&sample(t, actual, stalls), "ddagrab", true, 1000.0))
        .collect()
}

#[test]
fn low_fps_after_30s() {
    let mut e = TriggerEngine::default();
    // 29 s low: nothing yet.
    assert!(feed(&mut e, T0, 30, 40.0, 0).is_empty(), "t0..t0+29 is 29 s of low fps");
    // The 31st low sample is 30 s after the first.
    let fired = feed(&mut e, T0 + 30, 1, 40.0, 0);
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].kind, TriggerKind::LowFps);
    // Exactly 80% is fine.
    let mut e = TriggerEngine::default();
    assert!(feed(&mut e, T0, 120, 48.0, 0).is_empty());
    // A static ddagrab desktop still delivers full fps: never a trigger.
    let mut e = TriggerEngine::default();
    assert!(feed(&mut e, T0, 600, 60.0, 0).is_empty());
    // A healthy sample resets the run.
    let mut e = TriggerEngine::default();
    assert!(feed(&mut e, T0, 20, 40.0, 0).is_empty());
    assert!(feed(&mut e, T0 + 20, 1, 60.0, 0).is_empty());
    assert!(feed(&mut e, T0 + 21, 25, 40.0, 0).is_empty());
}

#[test]
fn suppressed_first_15s_after_restart() {
    let mut e = TriggerEngine::default();
    // Low fps and stalls during the 15 s after a (re)start never count.
    for i in 0..15u64 {
        let s = sample(T0 + i, 10.0, 20);
        assert_eq!(e.on_health(&s, "ddagrab", true, i as f64), None);
    }
    // After the window, low fps needs a full 30 s of its own.
    for i in 15..44u64 {
        let s = sample(T0 + i, 10.0, 0);
        assert_eq!(e.on_health(&s, "ddagrab", true, i as f64), None, "t+{i}");
    }
    let s = sample(T0 + 45, 10.0, 0);
    assert_eq!(e.on_health(&s, "ddagrab", true, 45.0).map(|t| t.kind), Some(TriggerKind::LowFps));
}

#[test]
fn no_trigger_when_buffer_off() {
    let mut e = TriggerEngine::default();
    for i in 0..600u64 {
        assert_eq!(e.on_health(&sample(T0 + i, 5.0, 30), "ddagrab", false, 1000.0), None);
    }
}

#[test]
fn gfxcapture_fps_ignored() {
    let mut e = TriggerEngine::default();
    for i in 0..600u64 {
        assert_eq!(e.on_health(&sample(T0 + i, 2.0, 30), "gfxcapture", true, 1000.0), None);
    }
    // Errors still count for gfxcapture.
    assert!(e.on_event(DiagEvent::SaveFailed { msg: "remux failed".into() }, T0 + 600).is_some());
}

#[test]
fn stalls_over_10_per_minute() {
    let mut e = TriggerEngine::default();
    // 10 stalls in a minute is the limit, not over it.
    assert!(feed(&mut e, T0, 60, 60.0, 0).is_empty());
    let mut fired = Vec::new();
    for i in 0..10 {
        fired.extend(feed(&mut e, T0 + 60 + i * 6, 5, 60.0, 0));
        fired.extend(e.on_health(&sample(T0 + 65 + i * 6, 60.0, 1), "ddagrab", true, 1000.0));
    }
    assert!(fired.is_empty(), "10 stalls/min: {fired:?}");
    let fired = feed(&mut e, T0 + 200, 1, 60.0, 11);
    assert_eq!(fired.iter().map(|t| t.kind).collect::<Vec<_>>(), vec![TriggerKind::Stalls]);
}

#[test]
fn once_per_episode_rearm_after_5min() {
    let mut e = TriggerEngine::default();
    assert_eq!(feed(&mut e, T0, 200, 30.0, 0).len(), 1, "one trigger per episode");
    // Healthy for less than 5 min, then low again: same episode.
    let t = T0 + 200;
    assert!(feed(&mut e, t, 200, 60.0, 0).is_empty());
    assert!(feed(&mut e, t + 200, 60, 30.0, 0).is_empty(), "re-armed too early");
    // Healthy for 5 min: re-armed, the next 30 s of low fps fires again.
    let t = t + 260;
    assert!(feed(&mut e, t, 300, 60.0, 0).is_empty());
    assert_eq!(feed(&mut e, t + 300, 31, 30.0, 0).len(), 1);

    // Events: the same save failure twice within 5 min fires once; after 5 min, again.
    let msg = "remux failed at C:\\clips\\a.mp4 (code 1)".to_string();
    assert!(e.on_event(DiagEvent::SaveFailed { msg: msg.clone() }, T0).is_some());
    assert!(e.on_event(DiagEvent::SaveFailed { msg: msg.replace("a.mp4", "b.mp4") }, T0 + 100).is_none());
    assert!(e.on_event(DiagEvent::SaveFailed { msg: "disk full".into() }, T0 + 101).is_some(),
            "a different failure is a different episode");
    assert!(e.on_event(DiagEvent::SaveFailed { msg }, T0 + 100 + 300).is_some());
}

#[test]
fn restart_storm_3_in_10min() {
    let mut e = TriggerEngine::default();
    assert!(e.on_event(DiagEvent::RestartObserved, T0).is_none());
    assert!(e.on_event(DiagEvent::RestartObserved, T0 + 100).is_none());
    // The first restart left the 10 min window.
    assert!(e.on_event(DiagEvent::RestartObserved, T0 + 600).is_none());
    let t = e.on_event(DiagEvent::RestartObserved, T0 + 650).expect("3 within 10 min");
    assert_eq!(t.kind, TriggerKind::RestartStorm);
    // More restarts in the same storm: no second report.
    assert!(e.on_event(DiagEvent::RestartObserved, T0 + 700).is_none());
    assert!(e.on_event(DiagEvent::RestartObserved, T0 + 800).is_none());
    // Quiet for 5 min, then a new storm fires again.
    let t = T0 + 800 + 300 + 600;
    assert!(e.on_event(DiagEvent::RestartObserved, t).is_none());
    assert!(e.on_event(DiagEvent::RestartObserved, t + 10).is_none());
    assert!(e.on_event(DiagEvent::RestartObserved, t + 20).is_some());
}

#[test]
fn repeated_failure_3_same_action() {
    let mut e = TriggerEngine::default();
    let fail = |action: &str, n: u32| DiagEvent::ActionFailed { action: action.into(), msg: format!("boom {n}") };
    assert!(e.on_event(fail("start_recording", 1), T0).is_none());
    assert!(e.on_event(fail("stop_recording", 1), T0 + 1).is_none());
    assert!(e.on_event(fail("start_recording", 2), T0 + 2).is_none());
    assert!(e.on_event(fail("stop_recording", 2), T0 + 3).is_none(), "different actions do not add up");
    let t = e.on_event(fail("start_recording", 3), T0 + 4).expect("3rd failure of the same action");
    assert_eq!(t.kind, TriggerKind::RepeatedFailure);
    assert!(t.detail.contains("start_recording"));
    assert!(e.on_event(fail("start_recording", 4), T0 + 5).is_none(), "once per episode");
    // Spread over more than 10 min: no trigger.
    let mut e = TriggerEngine::default();
    assert!(e.on_event(fail("pause", 1), T0).is_none());
    assert!(e.on_event(fail("pause", 2), T0 + 400).is_none());
    assert!(e.on_event(fail("pause", 3), T0 + 800).is_none());
}

#[test]
fn every_crash_fires() {
    let mut e = TriggerEngine::default();
    assert!(e.on_event(DiagEvent::Crash { detail: "recorder exited unexpectedly".into() }, T0).is_some());
    assert!(e.on_event(DiagEvent::Crash { detail: "app panicked at src/x.rs:1".into() }, T0 + 1).is_some());
}
