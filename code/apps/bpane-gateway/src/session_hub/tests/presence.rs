use std::sync::Arc;
use std::time::Duration;

use bpane_protocol::frame::Frame;
use tokio::sync::mpsc;

use super::*;
use crate::session_hub::{BrowserClientRole, PresenceCounts};

/// A host that records what the gateway sends it.
async fn recording_agent(sock_path: &str) -> mpsc::UnboundedReceiver<Frame> {
    let listener = UnixListener::bind(sock_path).unwrap();
    let (frames, received) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let mut decoder = FrameDecoder::new();
        loop {
            let n = match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            decoder.push(&buf[..n]).unwrap();
            while let Ok(Some(frame)) = decoder.next_frame() {
                let _ = frames.send(frame);
            }
        }
    });
    received
}

async fn hub_with_agent(
    dir: &tempfile::TempDir,
    pause: bool,
) -> (SessionHub, mpsc::UnboundedReceiver<Frame>) {
    let sock = dir.path().join("host.sock");
    let sock = sock.to_str().unwrap();
    let received = recording_agent(sock).await;
    let hub = SessionHub::new(sock, 10, false).await.unwrap();
    hub.set_hidden_viewer_pause(pause);
    let grid = TileMessage::GridConfig {
        tile_size: 64,
        cols: 3,
        rows: 2,
        screen_w: 192,
        screen_h: 128,
    }
    .to_frame();
    *hub.cached_grid_config.lock().await = Some(Arc::new(grid));
    (hub, received)
}

/// What the host was sent so far: visibility values and full refresh requests.
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Picture { paused: bool },
    FullRefresh,
}

async fn sent(received: &mut mpsc::UnboundedReceiver<Frame>) -> Vec<Sent> {
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut sent = Vec::new();
    while let Ok(frame) = received.try_recv() {
        if let Ok(ControlMessage::ViewerVisibility { hidden }) =
            ControlMessage::decode(&frame.payload)
        {
            if frame.channel == ChannelId::Control {
                sent.push(Sent::Picture { paused: hidden });
            }
        }
        if let Ok(TileMessage::CacheMiss {
            col: u16::MAX,
            row: u16::MAX,
            ..
        }) = TileMessage::decode(&frame.payload)
        {
            if frame.channel == ChannelId::Tiles {
                sent.push(Sent::FullRefresh);
            }
        }
    }
    sent
}

#[tokio::test]
async fn pause_follows_whether_any_viewer_can_see_and_refreshes_a_shown_one() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, mut received) = hub_with_agent(&dir, true).await;

    // Joining hidden: the host pauses, and no join repaint is asked for.
    let first = hub
        .subscribe_with_visibility(BrowserClientRole::Interactive, true)
        .await
        .unwrap();
    assert!(first.presence.skips_picture());
    assert_eq!(sent(&mut received).await, [Sent::Picture { paused: true }]);

    // Shown: capture resumes before the refresh is asked for.
    hub.set_viewer_hidden(first.client_id, false).await;
    assert!(!first.presence.skips_picture());
    assert_eq!(
        sent(&mut received).await,
        [Sent::Picture { paused: false }, Sent::FullRefresh]
    );

    // The same state again changes nothing.
    hub.set_viewer_hidden(first.client_id, false).await;
    assert_eq!(sent(&mut received).await, []);

    // A second, visible viewer keeps the picture wanted while the first hides.
    let second = hub.subscribe().await.unwrap();
    assert_eq!(sent(&mut received).await, [Sent::FullRefresh]);
    hub.set_viewer_hidden(first.client_id, true).await;
    assert_eq!(sent(&mut received).await, []);
    // The first is shown again: only its refresh, no resume.
    hub.set_viewer_hidden(first.client_id, false).await;
    assert_eq!(sent(&mut received).await, [Sent::FullRefresh]);

    // Both hidden, then the last one leaves: paused once, and stays paused.
    hub.set_viewer_hidden(first.client_id, true).await;
    hub.set_viewer_hidden(second.client_id, true).await;
    assert_eq!(sent(&mut received).await, [Sent::Picture { paused: true }]);
    hub.unsubscribe(first.client_id).await;
    hub.unsubscribe(second.client_id).await;
    assert_eq!(sent(&mut received).await, []);

    // A visible viewer joining resumes capture before its join repaint.
    let _third = hub.subscribe().await.unwrap();
    assert_eq!(
        sent(&mut received).await,
        [Sent::Picture { paused: false }, Sent::FullRefresh]
    );
}

#[tokio::test]
async fn last_visible_viewer_leaving_pauses_the_host() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, mut received) = hub_with_agent(&dir, true).await;
    let viewer = hub.subscribe().await.unwrap();
    assert_eq!(sent(&mut received).await, [Sent::FullRefresh]);
    hub.unsubscribe(viewer.client_id).await;
    assert_eq!(sent(&mut received).await, [Sent::Picture { paused: true }]);
}

#[tokio::test]
async fn without_the_pause_visibility_is_only_counted() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, mut received) = hub_with_agent(&dir, false).await;

    let hidden = hub
        .subscribe_with_visibility(BrowserClientRole::Interactive, true)
        .await
        .unwrap();
    assert!(
        !hidden.presence.skips_picture(),
        "it still gets the picture"
    );
    // As before: the join repaint, and nothing about the picture.
    assert_eq!(sent(&mut received).await, [Sent::FullRefresh]);
    assert_eq!(
        hub.presence_counts(),
        PresenceCounts {
            viewers: 1,
            present: 0
        }
    );

    let visible = hub.subscribe().await.unwrap();
    hub.set_viewer_hidden(hidden.client_id, false).await;
    hub.set_viewer_hidden(visible.client_id, true).await;
    hub.set_viewer_hidden(visible.client_id, false).await;
    assert_eq!(sent(&mut received).await, [Sent::FullRefresh]);
    assert_eq!(
        hub.presence_counts(),
        PresenceCounts {
            viewers: 2,
            present: 2
        }
    );

    hub.set_viewer_hidden(visible.client_id, true).await;
    visible.presence.note_audio();
    assert_eq!(
        hub.presence_counts(),
        PresenceCounts {
            viewers: 2,
            present: 2
        },
        "hidden but audible is present"
    );
    hub.unsubscribe(hidden.client_id).await;
    hub.unsubscribe(visible.client_id).await;
    assert_eq!(hub.presence_counts(), PresenceCounts::default());
    assert_eq!(sent(&mut received).await, []);
}
