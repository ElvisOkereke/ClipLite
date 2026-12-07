use super::*;

const PRIMARY: Rect = Rect { x: 0, y: 0, width: 1920, height: 1080 };

#[test]
fn place_top_right_primary() {
    assert_eq!(place(Corner::TopRight, PRIMARY, (360, 320), 1.0, 24), (1536, 24));
}

#[test]
fn place_bottom_left_scaled() {
    // 1.5x: margin 36, window 540x480 physical.
    assert_eq!(place(Corner::BottomLeft, PRIMARY, (360, 320), 1.5, 24), (36, 1080 - 480 - 36));
    assert_eq!(place(Corner::BottomRight, PRIMARY, (360, 320), 1.5, 24), (1920 - 540 - 36, 564));
}

#[test]
fn place_negative_origin() {
    let left = Rect { x: -1920, y: 0, width: 1920, height: 1080 };
    assert_eq!(place(Corner::TopLeft, left, (360, 320), 1.0, 24), (-1896, 24));
    assert_eq!(place(Corner::TopRight, left, (360, 320), 1.0, 24), (-384, 24));
    let above = Rect { x: 0, y: -1440, width: 2560, height: 1440 };
    assert_eq!(place(Corner::BottomLeft, above, (360, 320), 1.0, 24), (24, -344));
}

#[test]
fn buffer_caps_at_ten_keeps_newest() {
    let mut b = NoticeBuffer::default();
    for i in 0..13 {
        b.push(Notice::Error { message: i.to_string() });
    }
    let got: Vec<String> = b.drain().into_iter().map(|n| match n {
        Notice::Error { message } => message,
        other => panic!("{other:?}"),
    }).collect();
    assert_eq!(got, (3..13).map(|i| i.to_string()).collect::<Vec<_>>());
    assert!(b.drain().is_empty(), "drain empties the buffer");
}

#[test]
fn notice_serializes_tagged() {
    let n = Notice::ClipSaved {
        id: "C:/clips/a.mp4".into(), secs: 42.5, app: Some("Valorant".into()),
        shortcut: Some("Ctrl+Alt+F12".into()), thumbnail: None,
    };
    let v = serde_json::to_value(&n).unwrap();
    assert_eq!(v["kind"], "clipSaved");
    assert_eq!(v["secs"], 42.5);
    assert_eq!(v["app"], "Valorant");
    let s = serde_json::to_string(&Notice::RecordingPaused).unwrap();
    assert_eq!(s, r#"{"kind":"recordingPaused"}"#);
    let b = serde_json::to_value(Notice::BufferOn { secs: 60 }).unwrap();
    assert_eq!((b["kind"].as_str(), b["secs"].as_u64()), (Some("bufferOn"), Some(60)));
    let t = serde_json::to_value(Notice::ThumbnailReady { id: "x".into(), thumbnail: "t.jpg".into() }).unwrap();
    assert_eq!(t["kind"], "thumbnailReady");
}

#[test]
fn rec_state_and_corner_serialize_for_the_ui() {
    let r = RecState { recording: true, paused: false, started_at_ms: Some(5), paused_total_ms: 7 };
    let v = serde_json::to_value(r).unwrap();
    assert_eq!((v["startedAtMs"].as_u64(), v["pausedTotalMs"].as_u64()), (Some(5), Some(7)));
    assert_eq!(serde_json::to_value(Corner::BottomLeft).unwrap(), "bottom-left");
    assert_eq!(serde_json::from_value::<Corner>("top-right".into()).unwrap(), Corner::TopRight);
}

#[test]
fn stale_ack_is_ignored() {
    assert!(!should_hide(4, 5, false), "the page has not seen seq 5 yet");
}

#[test]
fn matching_ack_hides() {
    assert!(should_hide(5, 5, false));
    assert!(should_hide(0, 0, false), "nothing ever sent");
}

#[test]
fn chip_visible_blocks_hide() {
    assert!(!should_hide(5, 5, true));
}

#[test]
fn ack_from_the_future_is_ignored() {
    assert!(!should_hide(6, 5, false));
}

#[test]
fn stamped_payload_carries_seq_and_body() {
    let v = serde_json::to_value(Stamped { seq: 7, body: Notice::BufferOn { secs: 30 } }).unwrap();
    assert_eq!(v, serde_json::json!({ "seq": 7, "kind": "bufferOn", "secs": 30 }));
    let r = serde_json::to_value(Stamped { seq: 8, body: RecState::default() }).unwrap();
    assert_eq!((r["seq"].as_u64(), r["recording"].as_bool()), (Some(8), Some(false)));
}

#[test]
fn only_notices_that_add_a_card_show_the_window() {
    assert!(!Notice::ThumbnailReady { id: "a".into(), thumbnail: "t".into() }.adds_card());
    assert!(Notice::BufferOff.adds_card());
    assert!(Notice::Error { message: "x".into() }.adds_card());
}

#[test]
fn capture_exclusion_needs_build_19041() {
    assert!(!capture_exclusion_supported(18363), "1909");
    assert!(!capture_exclusion_supported(19040));
    assert!(capture_exclusion_supported(19041), "2004");
    assert!(capture_exclusion_supported(22631));
}
