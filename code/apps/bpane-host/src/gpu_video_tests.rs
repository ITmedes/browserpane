use super::*;
use crate::capture::ffmpeg::CaptureRegion;

fn hint(sequence: u64) -> PageHintState {
    PageHintState {
        visible: true,
        update_seq: sequence,
        video_region: Some(CaptureRegion {
            x: 13,
            y: 21,
            w: 643,
            h: 363,
        }),
        ..PageHintState::default()
    }
}
#[test]
fn hint_requires_fresh_stable_video_and_expires_without_damage() {
    let now = Instant::now();
    let mut tracker = HintTracker::new(now);
    let first = tracker.command(hint(1), now, 1280, 720);
    assert_eq!(&first[2..10], &[0; 8]);
    let same = tracker.command(hint(1), now + Duration::from_millis(100), 1280, 720);
    assert_eq!(&same[2..10], &[0; 8]);
    let ready = tracker.command(hint(2), now + Duration::from_millis(200), 1280, 720);
    assert_eq!(
        ready,
        [16, 1, 14, 0, 22, 0, 130, 2, 106, 1, 0, 5, 208, 2, 0, 0]
    );
    let delayed = tracker.command(hint(2), now + Duration::from_millis(1100), 1280, 720);
    assert_eq!(&delayed[2..10], &ready[2..10]);
    let stale = tracker.command(hint(2), now + Duration::from_millis(1400), 1280, 720);
    assert_eq!(&stale[2..10], &[0; 8]);
    let first_after_gap = tracker.command(hint(3), now + Duration::from_millis(1500), 1280, 720);
    assert_eq!(&first_after_gap[2..10], &[0; 8]);
    let stable_again = tracker.command(hint(4), now + Duration::from_millis(1600), 1280, 720);
    assert_eq!(&stable_again[2..10], &ready[2..10]);
}
#[test]
fn no_editable_or_ambiguous_target_and_move_revokes_immediately() {
    let now = Instant::now();
    let mut t = HintTracker::new(now);
    t.command(hint(1), now, 1280, 720);
    t.command(hint(2), now, 1280, 720);
    let mut moved = hint(3);
    moved.video_region.as_mut().unwrap().y += 2;
    assert_eq!(&t.command(moved, now, 1280, 720)[2..10], &[0; 8]);
    let mut editable = hint(4);
    editable.region_kind = HintRegionKind::Editable;
    assert_eq!(&t.command(editable, now, 1280, 720)[2..10], &[0; 8]);
    let mut ambiguous = hint(5);
    ambiguous.focus_ambiguous = true;
    assert_eq!(&t.command(ambiguous, now, 1280, 720)[2..10], &[0; 8]);
    let mut overflow = hint(6);
    overflow.video_region.as_mut().unwrap().x = u32::MAX;
    assert_eq!(&t.command(overflow, now, 1280, 720)[2..10], &[0; 8]);
}
fn encoded() -> Vec<u8> {
    let mut bytes = vec![
        2, 0, 14, 0, 22, 0, 130, 2, 106, 1, 0, 5, 208, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    bytes.extend([
        0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0xaa, 0, 0, 0, 1, 0x65, 0xbb,
    ]);
    bytes
}
#[test]
fn access_unit_handles_both_start_codes_and_checks_bounds() {
    let bytes = encoded();
    let v = EncodedVideo::parse(&bytes).unwrap();
    assert_eq!(v.nals.len(), 3);
    assert_eq!(v.tile.tile_w, 642);
    assert_eq!(v.pts, 1);
    let mut old_worker = bytes.clone();
    old_worker[0] = 1;
    assert!(EncodedVideo::parse(&old_worker).is_err());
    for n in 0..29 {
        assert!(EncodedVideo::parse(&bytes[..n]).is_err());
    }
    for at in [0, 1, 22, 23] {
        let mut bad = bytes.clone();
        bad[at] = 255;
        assert!(EncodedVideo::parse(&bad).is_err());
    }
    let mut bad = bytes.clone();
    bad[2] = 255;
    bad[3] = 255;
    assert!(EncodedVideo::parse(&bad).is_err());
    let mut bad = bytes.clone();
    bad[24] = 9;
    assert!(EncodedVideo::parse(&bad).is_err());
    let mut bad = bytes[..24].to_vec();
    for _ in 0..129 {
        bad.extend([0, 0, 1, 0x65, 1]);
    }
    assert!(EncodedVideo::parse(&bad).is_err());
}
#[tokio::test]
async fn headers_and_idr_use_reliable_keyframe_transport() {
    let bytes = encoded();
    let v = EncodedVideo::parse(&bytes).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let mut id = 0;
    v.forward(&mut id, &tx).await.unwrap();
    assert_eq!(id, 3);
    for _ in 0..3 {
        let frame = rx.recv().await.unwrap();
        assert_eq!(frame.channel, ChannelId::Video);
        let video = VideoDatagram::decode(&frame.payload).unwrap();
        assert!(video.is_keyframe);
        assert_eq!(video.tile_info, Some(v.tile));
    }
}
#[test]
fn each_command_names_why_it_carried_no_region() {
    let now = Instant::now();
    let mut t = HintTracker::new(now);
    t.command(PageHintState::default(), now, 1280, 720);
    assert_eq!(t.gate(), HintGate::Hidden);
    t.command(hint(1), now, 1280, 720);
    assert_eq!(t.gate(), HintGate::Unstable);
    t.command(hint(2), now, 1280, 720);
    assert_eq!(t.gate(), HintGate::Sent);
    t.command(hint(2), now + Duration::from_millis(1300), 1280, 720);
    assert_eq!(t.gate(), HintGate::Stale);
    let mut ambiguous = hint(3);
    ambiguous.focus_ambiguous = true;
    t.command(ambiguous, now, 1280, 720);
    assert_eq!(t.gate(), HintGate::Ambiguous);
    let mut none = hint(4);
    none.video_region = None;
    t.command(none, now, 1280, 720);
    assert_eq!(t.gate(), HintGate::NoVideo);
    // A region below the frame's bottom edge leaves nothing inside it.
    t.command(hint(5), now, 1280, 64);
    assert_eq!(t.gate(), HintGate::Small);
}
#[test]
fn tail_counters_report_once_and_restart() {
    let video = TailVideo::new(true);
    assert_eq!(video.screen(), None);
    video.count_gate(HintGate::Sent);
    video.count_gate(HintGate::Stale);
    video.count_access_unit(1000);
    let line = video.report((1280, 720)).unwrap();
    assert_eq!(
        line,
        "GPU video hints: ticks=2 sent=1 hidden=0 ambiguous=0 noVideo=0 stale=1 small=0 unstable=0 size=1280x720 sizeFrom=request accessUnits=1 bytes=1000"
    );
    video.set_screen(1920, 1080);
    let line = video.report((1920, 1080)).unwrap();
    assert!(
        line.starts_with("GPU video hints: ticks=0 sent=0 "),
        "{line}"
    );
    assert!(
        line.ends_with(" sizeFrom=worker accessUnits=0 bytes=0"),
        "{line}"
    );
    assert_eq!(TailVideo::new(false).report((1280, 720)), None);
}
