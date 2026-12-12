use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::Frame;
use bpane_protocol::ControlMessage;
use tokio::sync::{mpsc, oneshot};
use tracing::debug;

use super::{
    BrowserClientRole, ClientHandle, SessionHub, SessionTerminationReason, SubscribeError,
};

pub(super) async fn subscribe(
    hub: &SessionHub,
    client_role: BrowserClientRole,
    hidden: bool,
) -> Result<ClientHandle, SubscribeError> {
    let join_started = Instant::now();
    let client_id = hub.client_counter.fetch_add(1, Ordering::Relaxed) + 1;
    let mut connected_clients = hub.connected_clients.lock().await;
    let prev_count = connected_clients.len() as u32;
    // The experimental lease ACK represents one receiver, not a quorum.
    // This lock makes admission atomic; MCP/CDP does not consume a viewer slot.
    if hub.gpu_single_viewer && (prev_count != 0 || client_role != BrowserClientRole::Interactive) {
        return Err(SubscribeError::ViewerLimitReached { max_viewers: 0 });
    }
    let current_owner_id = hub.owner_id.load(Ordering::Relaxed);
    let exclusive_browser_owner = hub.exclusive_browser_owner;
    let should_claim_browser_owner =
        client_role == BrowserClientRole::Interactive && current_owner_id == 0;
    let (control_tx, control_rx) = mpsc::channel::<ControlMessage>(8);
    let (termination_tx, termination_rx) = oneshot::channel::<SessionTerminationReason>();

    let is_owner = if client_role == BrowserClientRole::Recorder {
        false
    } else if !exclusive_browser_owner {
        true
    } else {
        current_owner_id == 0
    };

    if client_role == BrowserClientRole::Interactive && !is_owner {
        let owner_connected = current_owner_id != 0 && prev_count > 0;
        let current_viewers = {
            let roles = hub.client_roles.read().unwrap();
            connected_clients
                .iter()
                .filter(|id| roles.get(id) == Some(&BrowserClientRole::Interactive))
                .count() as u32
        };
        let current_viewers = if owner_connected {
            current_viewers.saturating_sub(1)
        } else {
            current_viewers
        };
        if current_viewers >= hub.max_viewers {
            hub.joins_rejected_viewer_cap
                .fetch_add(1, Ordering::Relaxed);
            return Err(SubscribeError::ViewerLimitReached {
                max_viewers: hub.max_viewers,
            });
        }
    }

    connected_clients.push(client_id);
    if should_claim_browser_owner {
        hub.owner_id.store(client_id, Ordering::Relaxed);
    }
    hub.client_count
        .store(connected_clients.len() as u32, Ordering::Relaxed);
    drop(connected_clients);

    hub.client_roles
        .write()
        .unwrap()
        .insert(client_id, client_role);

    hub.client_control_txs
        .lock()
        .await
        .insert(client_id, control_tx);
    hub.client_termination_txs
        .lock()
        .await
        .insert(client_id, termination_tx);

    let from_host = hub.broadcast_tx.subscribe();
    let mut initial_frames = gather_initial_frames(hub).await;
    retain_ordered_video_bootstrap(&mut initial_frames, &from_host);
    let initial_access_state = super::policy::initial_access_state(hub, client_id).await;

    let presence = super::presence::register(hub, client_id, hidden);
    // Before the join repaint: a paused host captures nothing to repaint with.
    super::presence::update_picture_demand(hub).await;
    // A viewer that joins hidden asks for its picture when it is shown.
    let picture_waits = presence.skips_picture();
    if !picture_waits && should_request_join_repaint(hub, client_role, prev_count).await {
        let tiles_requested = hub.request_full_refresh().await;
        if tiles_requested > 0 {
            hub.record_refresh_burst(tiles_requested);
        }
    }

    hub.record_join_latency(join_started.elapsed());
    hub.joins_accepted.fetch_add(1, Ordering::Relaxed);

    Ok(ClientHandle {
        from_host,
        to_host: hub.to_agent.clone(),
        client_id,
        is_owner,
        client_role,
        initial_frames,
        initial_access_state,
        control_rx,
        termination_rx,
        presence,
    })
}

async fn should_request_join_repaint(
    hub: &SessionHub,
    client_role: BrowserClientRole,
    prev_count: u32,
) -> bool {
    if hub.gpu_single_viewer {
        return true;
    }
    match client_role {
        BrowserClientRole::Interactive => {
            if prev_count > 0 || hub.mcp_is_owner.load(Ordering::Relaxed) {
                return true;
            }
        }
        BrowserClientRole::Recorder => {
            if prev_count > 0 {
                return true;
            }
        }
    }
    hub.cached_grid_config.lock().await.is_some()
}

pub(super) async fn unsubscribe(hub: &SessionHub, client_id: u64) {
    let mut connected_clients = hub.connected_clients.lock().await;
    connected_clients.retain(|id| *id != client_id);
    hub.client_count
        .store(connected_clients.len() as u32, Ordering::Relaxed);

    let remaining_clients = connected_clients.clone();
    let next_owner = {
        let roles = hub.client_roles.read().unwrap();
        connected_clients
            .iter()
            .copied()
            .find(|id| roles.get(id) == Some(&BrowserClientRole::Interactive))
            .unwrap_or(0)
    };
    if hub.owner_id.load(Ordering::Relaxed) == client_id {
        hub.owner_id.store(next_owner, Ordering::Relaxed);
        if next_owner != 0 {
            debug!(
                client_id,
                next_owner, "promoted existing viewer to session owner"
            );
        }
    } else if hub.owner_id.load(Ordering::Relaxed) == 0 && next_owner != 0 {
        hub.owner_id.store(next_owner, Ordering::Relaxed);
        debug!(client_id, next_owner, "restored missing session owner");
    }
    drop(connected_clients);

    hub.client_roles.write().unwrap().remove(&client_id);
    hub.client_control_txs.lock().await.remove(&client_id);
    hub.client_termination_txs.lock().await.remove(&client_id);
    super::presence::unregister(hub, client_id);
    super::presence::update_picture_demand(hub).await;
    super::policy::notify_client_access_states(hub, &remaining_clients, None).await;
}

pub(super) async fn terminate_client(
    hub: &SessionHub,
    client_id: u64,
    reason: SessionTerminationReason,
) -> bool {
    let Some(tx) = hub.client_termination_txs.lock().await.remove(&client_id) else {
        return false;
    };
    tx.send(reason).is_ok()
}

pub(super) async fn terminate_all_clients(
    hub: &SessionHub,
    reason: SessionTerminationReason,
) -> usize {
    let termination_txs = {
        let mut termination_txs = hub.client_termination_txs.lock().await;
        termination_txs.drain().collect::<Vec<_>>()
    };
    let mut terminated = 0;
    for (_, tx) in termination_txs {
        if tx.send(reason).is_ok() {
            terminated += 1;
        }
    }
    terminated
}

async fn gather_initial_frames(hub: &SessionHub) -> Vec<Arc<Frame>> {
    let mut initial_frames = Vec::new();
    if let Some(sr) = hub.cached_session_ready.lock().await.as_ref() {
        initial_frames.push(sr.clone());
    }
    if let Some(gc) = hub.cached_grid_config.lock().await.as_ref() {
        initial_frames.push(gc.clone());
    }
    if let Some(kf) = hub.cached_keyframe.lock().await.as_ref() {
        initial_frames.extend(kf.iter().cloned());
    }
    initial_frames
}

fn retain_ordered_video_bootstrap(
    initial_frames: &mut Vec<Arc<Frame>>,
    from_host: &tokio::sync::broadcast::Receiver<Arc<Frame>>,
) {
    // subscribe() precedes async cache gathering. A newer IDR may be cached
    // while older P frames are already queued for this viewer; prepending it
    // would replay those old deltas against the wrong reference picture.
    // Without an atomic GOP snapshot, only an empty queue proves the optional
    // bootstrap bundle can safely precede all future live video frames.
    if !from_host.is_empty() {
        initial_frames.retain(|frame| frame.channel != ChannelId::Video);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn initial_frames() -> Vec<Arc<Frame>> {
        vec![
            Arc::new(Frame::new(ChannelId::Control, vec![0x03, 1, 0])),
            Arc::new(Frame::new(ChannelId::Tiles, vec![0x01])),
            Arc::new(Frame::new(ChannelId::Video, vec![7])),
            Arc::new(Frame::new(ChannelId::Video, vec![8])),
            Arc::new(Frame::new(ChannelId::Video, vec![5])),
        ]
    }

    #[test]
    fn newer_cached_idr_is_not_prepended_to_already_queued_old_p_frames() {
        let (tx, mut rx) = tokio::sync::broadcast::channel(8);
        let old_delta = Arc::new(Frame::new(ChannelId::Video, vec![1]));
        tx.send(old_delta.clone()).unwrap();
        // Model the pump completing/caching a newer IDR while gather awaits.
        let mut frames = initial_frames();
        tx.send(frames.last().unwrap().clone()).unwrap();
        retain_ordered_video_bootstrap(&mut frames, &rx);
        assert_eq!(
            frames.iter().map(|frame| frame.channel).collect::<Vec<_>>(),
            [ChannelId::Control, ChannelId::Tiles]
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            old_delta,
            "live ordering and nonvideo bootstrap remain untouched"
        );
    }

    #[test]
    fn empty_live_queue_preserves_complete_bootstrap_before_future_deltas() {
        let (tx, mut rx) = tokio::sync::broadcast::channel(8);
        let mut frames = initial_frames();
        retain_ordered_video_bootstrap(&mut frames, &rx);
        assert_eq!(frames.len(), 5);
        assert_eq!(
            frames[2..]
                .iter()
                .map(|frame| frame.payload[0])
                .collect::<Vec<_>>(),
            [7, 8, 5]
        );
        let future_delta = Arc::new(Frame::new(ChannelId::Video, vec![1]));
        tx.send(future_delta.clone()).unwrap();
        assert_eq!(rx.try_recv().unwrap(), future_delta);
    }
}
