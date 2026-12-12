use std::sync::Arc;

use bpane_protocol::frame::Frame;
use bpane_protocol::TileMessage;
use tokio::sync::{mpsc, Mutex};
use tracing::{debug, warn};

pub(super) async fn request_full_refresh(
    cached_grid_config: &Mutex<Option<Arc<Frame>>>,
    to_agent: &mpsc::Sender<Frame>,
    gpu: bool,
) -> u64 {
    let gc = cached_grid_config.lock().await;
    if gc.is_none() && gpu {
        drop(gc);
        // A viewer can join before the first encoded grid reaches the hub.
        // Reset unconditionally so that it gets an independent GPU baseline.
        return u64::from(
            to_agent
                .send(
                    TileMessage::CacheMiss {
                        frame_seq: 0,
                        col: u16::MAX,
                        row: u16::MAX,
                        hash: 0,
                    }
                    .to_frame(),
                )
                .await
                .is_ok(),
        );
    }
    let Some(gc_frame) = gc.as_ref() else {
        warn!("no cached GridConfig — cannot request full refresh");
        return 0;
    };

    if gc_frame.payload.len() < 7 {
        warn!("cached GridConfig too short");
        return 0;
    }
    let cols = u16::from_le_bytes([gc_frame.payload[3], gc_frame.payload[4]]);
    let rows = u16::from_le_bytes([gc_frame.payload[5], gc_frame.payload[6]]);
    drop(gc);

    debug!(
        cols,
        rows, "requesting independent tile snapshot for late joiner"
    );

    // Reserved impossible coordinate, understood by this paired host build.
    // One request atomically clears sender assumptions and includes current
    // grid offset/draw mode plus every visible tile (including the extra row).
    // Ordinary per-tile CacheMiss messages keep their existing repair semantics.
    let msg = TileMessage::CacheMiss {
        frame_seq: 0,
        col: u16::MAX,
        row: u16::MAX,
        hash: 0,
    };
    if to_agent.send(msg.to_frame()).await.is_err() {
        warn!("failed to request snapshot from agent");
        return 0;
    }
    // Telemetry counts logical base-grid tiles requested, not IPC messages.
    u64::from(cols) * u64::from(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn full_refresh_is_one_snapshot_request_not_a_repair_flood() {
        let grid = TileMessage::GridConfig {
            tile_size: 64,
            cols: 3,
            rows: 2,
            screen_w: 192,
            screen_h: 128,
        }
        .to_frame();
        let cached = Mutex::new(Some(Arc::new(grid)));
        let (tx, mut rx) = mpsc::channel(1);
        assert_eq!(request_full_refresh(&cached, &tx, false).await, 6);
        let request = rx.try_recv().unwrap();
        assert!(matches!(
            TileMessage::decode(&request.payload).unwrap(),
            TileMessage::CacheMiss {
                frame_seq: 0,
                col: u16::MAX,
                row: u16::MAX,
                hash: 0
            }
        ));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn gpu_first_join_resets_without_a_cached_grid() {
        let (tx, mut rx) = mpsc::channel(1);
        let cached = Mutex::new(None);
        assert_eq!(request_full_refresh(&cached, &tx, false).await, 0);
        assert!(rx.try_recv().is_err());
        assert_eq!(request_full_refresh(&cached, &tx, true).await, 1);
        assert!(matches!(
            TileMessage::decode(&rx.try_recv().unwrap().payload).unwrap(),
            TileMessage::CacheMiss {
                col: u16::MAX,
                row: u16::MAX,
                ..
            }
        ));
    }
}
