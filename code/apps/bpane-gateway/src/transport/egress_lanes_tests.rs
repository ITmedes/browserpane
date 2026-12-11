use super::*;
use tokio::sync::oneshot;

fn wire_bytes(wire: &WireFrame) -> Vec<u8> {
    [&wire.head[..], &wire.body[..]].concat()
}

#[tokio::test]
async fn video_flows_while_a_tile_write_is_blocked() {
    let (mut lanes, reliable, video) = EgressLanes::new();
    lanes.reliable(Bytes::from_static(b"tile"), false).unwrap();
    let (started, ready) = oneshot::channel();
    let (release, unblock) = oneshot::channel::<()>();
    let mut started = Some(started);
    let mut unblock = Some(unblock);
    let writer = tokio::spawn(reliable.run(move |_| {
        started.take().unwrap().send(()).unwrap();
        let wait = unblock.take().unwrap();
        async move { wait.await.map_err(|_| ()) }
    }));
    ready.await.unwrap();
    let (sent, received) = oneshot::channel();
    let mut sent = Some(sent);
    let datagrams = tokio::spawn(video.run(move |bytes| {
        assert_eq!(bytes, b"delta");
        sent.take().unwrap().send(()).unwrap();
    }));
    lanes.datagram(Bytes::from_static(b"delta")).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), received)
        .await
        .unwrap()
        .unwrap();
    release.send(()).unwrap();
    drop(lanes);
    writer.await.unwrap().unwrap();
    datagrams.await.unwrap().unwrap();
}

#[tokio::test]
async fn delta_waits_for_its_keyframe_but_not_the_following_tile() {
    let (mut lanes, reliable, video) = EgressLanes::new();
    lanes.reliable(Bytes::from_static(b"sps"), true).unwrap();
    lanes.reliable(Bytes::from_static(b"idr"), true).unwrap();
    lanes.reliable(Bytes::from_static(b"tile"), false).unwrap();
    lanes.datagram(Bytes::from_static(b"delta")).unwrap();
    let (sent, mut received) = mpsc::unbounded_channel();
    let datagrams = tokio::spawn(video.run(move |bytes| {
        sent.send(bytes.to_vec()).unwrap();
    }));
    tokio::task::yield_now().await;
    assert!(received.try_recv().is_err());
    let (tile_started, ready) = oneshot::channel();
    let mut tile_started = Some(tile_started);
    let writer = tokio::spawn(reliable.run(move |wire| {
        let signal = if wire.head == b"tile"[..] {
            tile_started.take()
        } else {
            None
        };
        async move {
            if let Some(signal) = signal {
                signal.send(()).unwrap();
                std::future::pending::<()>().await;
            }
            Ok(())
        }
    }));
    ready.await.unwrap();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), received.recv())
            .await
            .unwrap()
            .unwrap(),
        b"delta"
    );
    writer.abort();
    drop(lanes);
    datagrams.await.unwrap().unwrap();
}

#[tokio::test]
async fn reliable_order_and_inflight_byte_budget_are_preserved() {
    let (mut lanes, reliable, video) = EgressLanes::new();
    for value in [b"grid".as_slice(), b"region", b"tile", b"ack"] {
        lanes
            .reliable(Bytes::copy_from_slice(value), false)
            .unwrap();
    }
    let mut seen = Vec::new();
    drop(video);
    let budget = lanes.budget.clone();
    drop(lanes);
    reliable
        .run(|wire| {
            seen.push(wire.head);
            async { Ok(()) }
        })
        .await
        .unwrap();
    assert_eq!(
        seen.iter().map(|b| b.as_ref()).collect::<Vec<_>>(),
        vec![b"grid".as_slice(), b"region", b"tile", b"ack"]
    );
    assert_eq!(budget.available_permits(), BYTE_LIMIT);
}

#[test]
fn two_unacknowledged_gpu_tile_batches_fit_a_stalled_reliable_lane() {
    // Nothing drains: the viewer's stream is blocked for both batches.
    let (mut lanes, _reliable, _video) = EgressLanes::new();
    for _ in 0..2 * GPU_TILE_BATCH_MESSAGES {
        lanes.reliable(Bytes::from_static(b"tile"), false).unwrap();
    }
    // The hub's fan-out must not be the tighter bound for such a burst.
    assert!(crate::session_hub::BROADCAST_CAPACITY >= RELIABLE_PACKETS);
}

#[test]
fn overflow_is_explicit_and_cancellation_releases_every_permit() {
    let (mut lanes, reliable, video) = EgressLanes::new();
    for _ in 0..RELIABLE_PACKETS {
        lanes.reliable(Bytes::from_static(b"x"), false).unwrap();
    }
    assert!(lanes.reliable(Bytes::from_static(b"x"), false).is_err());
    for _ in 0..VIDEO_PACKETS {
        lanes.datagram(Bytes::from_static(b"y")).unwrap();
    }
    assert!(lanes.datagram(Bytes::from_static(b"y")).is_err());
    drop(reliable);
    drop(video);
    assert_eq!(lanes.budget.available_permits(), BYTE_LIMIT);
    let (mut lanes, reliable, _) = EgressLanes::new();
    lanes
        .reliable(Bytes::from(vec![0; BYTE_LIMIT]), false)
        .unwrap();
    assert!(lanes.datagram(Bytes::from_static(b"x")).is_err());
    drop(reliable);
    assert_eq!(lanes.budget.available_permits(), BYTE_LIMIT);
}

#[tokio::test]
async fn failed_keyframe_never_releases_dependent_deltas() {
    let (mut lanes, reliable, video) = EgressLanes::new();
    lanes.reliable(Bytes::from_static(b"idr"), true).unwrap();
    lanes.datagram(Bytes::from_static(b"delta")).unwrap();
    assert!(reliable.run(|_| async { Err(()) }).await.is_err());
    assert!(video
        .run(|_| panic!("delta escaped failed keyframe"))
        .await
        .is_err());
}

#[tokio::test]
async fn a_keyframe_cannot_jump_over_preceding_queued_deltas() {
    let (mut lanes, reliable, video) = EgressLanes::new();
    lanes.datagram(Bytes::from_static(b"old delta")).unwrap();
    lanes
        .reliable(Bytes::from_static(b"new idr"), true)
        .unwrap();
    lanes.datagram(Bytes::from_static(b"new delta")).unwrap();
    let trace = Arc::new(std::sync::Mutex::new(Vec::new()));
    let writes = trace.clone();
    let writer = tokio::spawn(reliable.run(move |wire| {
        writes.lock().unwrap().push(wire.head.to_vec());
        async { Ok(()) }
    }));
    tokio::task::yield_now().await;
    assert!(trace.lock().unwrap().is_empty()); // old delta has not been sent
    let sends = trace.clone();
    let sender = tokio::spawn(video.run(move |bytes| sends.lock().unwrap().push(bytes.to_vec())));
    drop(lanes);
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        writer.await.unwrap().unwrap();
        sender.await.unwrap().unwrap();
    })
    .await
    .unwrap();
    assert_eq!(
        *trace.lock().unwrap(),
        [
            b"old delta".to_vec(),
            b"new idr".to_vec(),
            b"new delta".to_vec()
        ]
    );
}

#[tokio::test]
async fn shared_body_is_budgeted_and_delivered_with_its_head_uncopied() {
    let (mut lanes, reliable, video) = EgressLanes::new();
    drop(video);
    let body = Bytes::from(vec![7u8; 4096]);
    let head = Bytes::from_static(b"head!");
    lanes
        .reliable(
            WireFrame {
                head: head.clone(),
                body: body.clone(),
            },
            false,
        )
        .unwrap();
    let used = head.len() + body.len();
    assert_eq!(lanes.budget.available_permits(), BYTE_LIMIT - used);
    // Head and body are admitted or refused as one frame.
    let oversized = WireFrame {
        head: head.clone(),
        body: Bytes::from(vec![0; BYTE_LIMIT - used - head.len() + 1]),
    };
    assert!(lanes.reliable(oversized, false).is_err());
    assert_eq!(lanes.budget.available_permits(), BYTE_LIMIT - used);
    let budget = lanes.budget.clone();
    drop(lanes);
    let mut delivered = Vec::new();
    reliable
        .run(|wire| {
            delivered.push(wire);
            async { Ok(()) }
        })
        .await
        .unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].body.as_ptr(), body.as_ptr());
    let mut stream = Vec::new();
    delivered[0].write_to(&mut stream).await.unwrap();
    assert_eq!(stream, [&head[..], &body[..]].concat());
    drop(delivered);
    assert_eq!(budget.available_permits(), BYTE_LIMIT);
}

#[tokio::test]
async fn urgent_frames_pass_a_blocked_main_lane_and_share_its_budget() {
    let (mut lanes, reliable, video) = EgressLanes::new();
    drop(video);
    // Without an urgent lane, urgent frames keep their place on the main lane.
    lanes.reliable(Bytes::from_static(b"tile"), false).unwrap();
    lanes.urgent(Bytes::from_static(b"cursor")).unwrap();
    let urgent = lanes.urgent_lane();
    lanes.urgent(Bytes::from_static(b"audio")).unwrap();
    let budget = lanes.budget.clone();
    assert_eq!(budget.available_permits(), BYTE_LIMIT - 15);

    let (started, ready) = oneshot::channel();
    let (release, unblock) = oneshot::channel::<()>();
    let (mut started, mut unblock) = (Some(started), Some(unblock));
    let mut main_lane = Vec::new();
    let (main_tx, main_rx) = tokio::sync::mpsc::unbounded_channel();
    let main = tokio::spawn(reliable.run(move |wire| {
        main_tx.send(wire_bytes(&wire)).unwrap();
        // The first write blocks, as on a stream stalled by a lost packet.
        let wait = unblock.take();
        if let Some(started) = started.take() {
            started.send(()).unwrap();
        }
        async move {
            match wait {
                Some(wait) => wait.await.map_err(|_| ()),
                None => Ok(()),
            }
        }
    }));
    ready.await.unwrap();

    let (sent, received) = oneshot::channel();
    let mut sent = Some(sent);
    let fast = tokio::spawn(urgent.lane.run(move |wire| {
        sent.take().unwrap().send(wire_bytes(&wire)).unwrap();
        async { Ok(()) }
    }));
    let delivered = tokio::time::timeout(std::time::Duration::from_secs(1), received)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivered, b"audio");

    release.send(()).unwrap();
    drop(lanes);
    main.await.unwrap().unwrap();
    fast.await.unwrap().unwrap();
    let mut main_rx = main_rx;
    while let Ok(bytes) = main_rx.try_recv() {
        main_lane.push(bytes);
    }
    assert_eq!(main_lane, [b"tile".to_vec(), b"cursor".to_vec()]);
    assert_eq!(budget.available_permits(), BYTE_LIMIT);
}

/// Everything the main lane delivers once the lanes are dropped.
async fn main_lane_frames(lanes: EgressLanes, reliable: ReliableLane) -> Vec<Vec<u8>> {
    drop(lanes);
    let mut delivered = Vec::new();
    reliable
        .run(|wire| {
            delivered.push(wire_bytes(&wire));
            async { Ok(()) }
        })
        .await
        .unwrap();
    delivered
}

#[tokio::test]
async fn urgent_frames_move_to_the_main_lane_for_good_when_the_urgent_writer_ends() {
    let (mut lanes, reliable, _video) = EgressLanes::new();
    let urgent = lanes.urgent_lane();
    lanes.urgent(Bytes::from_static(b"lost")).unwrap();
    lanes.reliable(Bytes::from_static(b"tile"), false).unwrap();
    // The writer failed (stream stopped or reset by the viewer, or broken):
    // its lane and the frame still queued on it are gone.
    drop(urgent);
    lanes.urgent(Bytes::from_static(b"cursor")).unwrap();
    lanes
        .reliable(Bytes::from_static(b"tile 2"), false)
        .unwrap();
    lanes.urgent(Bytes::from_static(b"audio")).unwrap();
    let budget = lanes.budget.clone();
    assert_eq!(
        main_lane_frames(lanes, reliable).await,
        [&b"tile"[..], b"cursor", b"tile 2", b"audio"]
    );
    assert_eq!(budget.available_permits(), BYTE_LIMIT);
}

#[tokio::test]
async fn a_full_urgent_lane_is_abandoned_and_its_frames_move_to_the_main_lane() {
    let (mut lanes, reliable, _video) = EgressLanes::new();
    let UrgentLane { lane, abandoned } = lanes.urgent_lane();
    // A viewer that does not read the urgent stream: its writer is stuck and
    // the queue fills up. This must not close the viewer.
    for _ in 0..URGENT_PACKETS {
        lanes.urgent(Bytes::from_static(b"queued")).unwrap();
    }
    let budget = lanes.budget.clone();
    assert_eq!(budget.available_permits(), BYTE_LIMIT - 6 * URGENT_PACKETS);
    lanes.urgent(Bytes::from_static(b"cursor")).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), abandoned)
        .await
        .expect("the stuck writer is told to give up")
        .unwrap_err();
    lanes.urgent(Bytes::from_static(b"audio")).unwrap();
    // Once unstuck, the writer delivers none of the frames the main lane has
    // overtaken.
    let mut stale = Vec::new();
    lane.run(|wire| {
        stale.push(wire_bytes(&wire));
        async { Ok(()) }
    })
    .await
    .unwrap();
    assert!(stale.is_empty(), "{} stale frames delivered", stale.len());
    assert_eq!(
        budget.available_permits(),
        BYTE_LIMIT - b"cursor".len() - b"audio".len(),
        "the abandoned queue's bytes are released"
    );
    assert_eq!(
        main_lane_frames(lanes, reliable).await,
        [&b"cursor"[..], b"audio"]
    );
    assert_eq!(budget.available_permits(), BYTE_LIMIT);
}

#[tokio::test]
async fn an_urgent_frame_that_finds_both_lanes_full_still_fails_the_viewer_closed() {
    let (mut lanes, _reliable, _video) = EgressLanes::new();
    let _urgent = lanes.urgent_lane();
    for _ in 0..URGENT_PACKETS {
        lanes.urgent(Bytes::from_static(b"u")).unwrap();
    }
    for _ in 0..RELIABLE_PACKETS {
        lanes.reliable(Bytes::from_static(b"r"), false).unwrap();
    }
    assert!(lanes.urgent(Bytes::from_static(b"cursor")).is_err());
}
