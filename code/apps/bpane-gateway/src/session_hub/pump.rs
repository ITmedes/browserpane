use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::Frame;
use bpane_protocol::{ControlMessage, TileMessage, VideoDatagram, VideoTileInfo};
use tokio::sync::{broadcast, mpsc, Mutex};
use tracing::{info, warn};

use crate::session_files::{new_active_transfer_map, SessionFileRecorder};

pub(super) struct PumpState {
    pub(super) active: Arc<AtomicBool>,
    pub(super) cached_grid_config: Arc<Mutex<Option<Arc<Frame>>>>,
    pub(super) cached_keyframe: Arc<Mutex<Option<Vec<Arc<Frame>>>>>,
    pub(super) cached_session_ready: Arc<Mutex<Option<Arc<Frame>>>>,
    pub(super) current_resolution: Arc<Mutex<(u16, u16)>>,
}

#[derive(Default)]
struct BootstrapVideoState {
    tile_screen: Option<(u16, u16)>,
    region: Option<VideoTileInfo>,
    pending_keyframe: Option<PendingKeyframe>,
    sps: Option<ParameterSet>,
    pps: Option<ParameterSet>,
    invalidated: bool,
}

// Bootstrap is an optional latency optimization, not a second video stream.
// Keep at most one bounded in-progress NAL, two parameter sets, and the last
// complete three-frame SPS/PPS/IDR bootstrap bundle.
const MAX_BOOTSTRAP_KEYFRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_BOOTSTRAP_KEYFRAME_FRAGMENTS: u16 = 4096;
const MAX_BOOTSTRAP_PARAMETER_BYTES: usize = 64 * 1024;

struct ParameterSet {
    frame: Arc<Frame>,
    nal_id: u32,
    pts_us: u64,
}

struct PendingKeyframe {
    video: VideoDatagram,
    next_fragment: u16,
}

impl BootstrapVideoState {
    fn invalidate(&mut self) {
        self.pending_keyframe = None;
        self.sps = None;
        self.pps = None;
        self.invalidated = true;
    }

    fn bundle(&mut self, complete: Frame) -> Option<Vec<Arc<Frame>>> {
        let video = VideoDatagram::decode(&complete.payload).ok()?;
        let follows = |previous: &ParameterSet| {
            let delta = video.nal_id.wrapping_sub(previous.nal_id);
            delta > 0 && delta < 0x8000_0000 && video.pts_us >= previous.pts_us
        };
        let nal_type = annex_b_nal_type(&video.data);
        if matches!(nal_type, Some(7 | 8)) {
            // Parameters can change before the next IDR. Never replay an old
            // IDR with new parameters, or retain arbitrary SEI/user payloads.
            self.invalidated = true;
            if video.data.len() > MAX_BOOTSTRAP_PARAMETER_BYTES {
                self.invalidate();
                return None;
            }
            let parameter = ParameterSet {
                frame: Arc::new(complete),
                nal_id: video.nal_id,
                pts_us: video.pts_us,
            };
            if nal_type == Some(7) {
                self.sps = Some(parameter);
                self.pps = None;
            } else if self.sps.as_ref().is_some_and(follows) {
                self.pps = Some(parameter);
            } else {
                self.invalidate();
            }
            return None;
        }
        if nal_type != Some(5) {
            return None;
        }
        let (sps, pps) = (self.sps.as_ref()?, self.pps.as_ref()?);
        if !follows(pps) {
            self.invalidate();
            return None;
        }
        Some(vec![
            sps.frame.clone(),
            pps.frame.clone(),
            Arc::new(complete),
        ])
    }

    fn owns(&self, video: &VideoDatagram) -> bool {
        match self.tile_screen {
            Some(_) => self.region.is_some() && video.tile_info == self.region,
            None => video.tile_info.is_none(),
        }
    }

    fn observe_video(&mut self, frame: &Frame) -> Option<Frame> {
        // Reject before decoding a malicious/oversized encoded fragment. Live
        // forwarding is unaffected; this is only the optional bootstrap cache.
        if frame.payload.len() > MAX_BOOTSTRAP_KEYFRAME_BYTES + 34 {
            self.invalidate();
            return None;
        }
        let Ok(video) = VideoDatagram::decode(&frame.payload) else {
            self.invalidate();
            return None;
        };
        if !video.is_keyframe
            || !self.owns(&video)
            || video.fragment_total == 0
            || video.fragment_total > MAX_BOOTSTRAP_KEYFRAME_FRAGMENTS
            || video.fragment_seq >= video.fragment_total
            || video.data.len() > MAX_BOOTSTRAP_KEYFRAME_BYTES
        {
            self.invalidate();
            return None;
        }
        if video.fragment_total == 1 {
            self.pending_keyframe = None;
            return Some(frame.clone());
        }
        if video.fragment_seq == 0 {
            self.pending_keyframe = Some(PendingKeyframe {
                video,
                next_fragment: 1,
            });
            return None;
        }
        let pending = self.pending_keyframe.as_mut()?;
        if video.fragment_seq != pending.next_fragment
            || video.nal_id != pending.video.nal_id
            || video.pts_us != pending.video.pts_us
            || video.fragment_total != pending.video.fragment_total
            || video.tile_info != pending.video.tile_info
            || pending.video.data.len() + video.data.len() > MAX_BOOTSTRAP_KEYFRAME_BYTES
        {
            self.invalidate();
            return None;
        }
        let next_len = pending.video.data.len() + video.data.len();
        if next_len > pending.video.data.capacity() {
            let capacity = pending
                .video
                .data
                .capacity()
                .saturating_mul(2)
                .max(next_len)
                .min(MAX_BOOTSTRAP_KEYFRAME_BYTES);
            pending
                .video
                .data
                .reserve_exact(capacity - pending.video.data.len());
        }
        pending.video.data.extend_from_slice(&video.data);
        pending.next_fragment += 1;
        if pending.next_fragment != pending.video.fragment_total {
            return None;
        }
        let mut complete = self.pending_keyframe.take()?.video;
        complete.fragment_seq = 0;
        complete.fragment_total = 1;
        // Reliable bootstrap frames need not fit the datagram MTU. Repacking
        // the complete NAL keeps each bundle member one-frame/bounded and lets
        // the existing client decoder consume parameters and IDR in order.
        Some(Frame::new(ChannelId::Video, complete.encode()))
    }
}

fn annex_b_nal_type(data: &[u8]) -> Option<u8> {
    if data.starts_with(&[0, 0, 0, 1]) {
        data.get(4).map(|byte| byte & 0x1F)
    } else if data.starts_with(&[0, 0, 1]) {
        data.get(3).map(|byte| byte & 0x1F)
    } else {
        None
    }
}

pub(super) fn spawn(
    mut from_agent: mpsc::Receiver<Frame>,
    broadcast_tx: broadcast::Sender<Arc<Frame>>,
    state: PumpState,
    file_recorder: Option<SessionFileRecorder>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut active_file_transfers = new_active_transfer_map();
        let mut video_state = BootstrapVideoState::default();
        while let Some(frame) = from_agent.recv().await {
            if let Some(recorder) = &file_recorder {
                if let Err(error) = recorder
                    .observe_frame(&mut active_file_transfers, &frame)
                    .await
                {
                    warn!("session file download metadata recording failed: {error}");
                }
            }
            cache_frame(&state, &frame, &mut video_state).await;

            let arc_frame = Arc::new(frame);
            let _ = broadcast_tx.send(arc_frame);
        }

        state.active.store(false, Ordering::Relaxed);
        info!("session hub pump ended (agent disconnected)");
    })
}

async fn cache_frame(state: &PumpState, frame: &Frame, video_state: &mut BootstrapVideoState) {
    if frame.channel == ChannelId::Control {
        match ControlMessage::decode(&frame.payload) {
            Ok(ControlMessage::ResolutionAck { width, height }) => {
                let mut resolution = state.current_resolution.lock().await;
                if *resolution != (width, height) {
                    video_state.region = None;
                    video_state.invalidate();
                    *state.cached_keyframe.lock().await = None;
                }
                *resolution = (width, height);
            }
            Ok(ControlMessage::SessionReady { .. }) => {
                *state.cached_session_ready.lock().await = Some(Arc::new(frame.clone()));
            }
            _ => {}
        }
    }

    if frame.channel == ChannelId::Tiles && matches!(frame.payload.first(), Some(0x01 | 0x05)) {
        match TileMessage::decode(&frame.payload) {
            Ok(TileMessage::GridConfig {
                screen_w, screen_h, ..
            }) => {
                // GridConfig also starts an independent snapshot at unchanged
                // dimensions. Old ROI ownership must not survive that reset.
                video_state.tile_screen = Some((screen_w, screen_h));
                video_state.region = None;
                video_state.invalidate();
                *state.cached_keyframe.lock().await = None;
                *state.cached_grid_config.lock().await = Some(Arc::new(frame.clone()));
            }
            Ok(TileMessage::VideoRegion { x, y, w, h }) => {
                let next = video_state.tile_screen.and_then(|(screen_w, screen_h)| {
                    (w > 0
                        && h > 0
                        && u32::from(x) + u32::from(w) <= u32::from(screen_w)
                        && u32::from(y) + u32::from(h) <= u32::from(screen_h))
                    .then_some(VideoTileInfo {
                        tile_x: x,
                        tile_y: y,
                        tile_w: w,
                        tile_h: h,
                        screen_w,
                        screen_h,
                    })
                });
                if next != video_state.region || next.is_none() {
                    video_state.invalidate();
                    *state.cached_keyframe.lock().await = None;
                }
                video_state.region = next;
            }
            _ => {}
        }
    }

    if frame.channel == ChannelId::Video {
        video_state.invalidated = false;
        // Ordinary delta packets never become bootstrap candidates; avoid
        // parsing/copying their encoded data on this hot forwarding path.
        if frame.payload.len() > 8 && frame.payload[8] == 0 {
            // Replaying an old IDR followed by mid-GOP live P frames omits
            // required reference frames. Bootstrap reuse is opportunistic at
            // a fresh IDR boundary only, never a substitute for a GOP cache.
            // This runs before broadcast; subscribe-before-gather guarantees
            // any later delta is queued behind the accepted bootstrap bundle.
            *state.cached_keyframe.lock().await = None;
            if video_state.pending_keyframe.is_some() {
                video_state.invalidate();
            }
        } else if let Some(complete) = video_state.observe_video(frame) {
            let bundle = video_state.bundle(complete);
            if bundle.is_some() || video_state.invalidated {
                *state.cached_keyframe.lock().await = bundle;
            }
        }
        if video_state.invalidated {
            *state.cached_keyframe.lock().await = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> PumpState {
        PumpState {
            active: Arc::new(AtomicBool::new(true)),
            cached_grid_config: Arc::new(Mutex::new(None)),
            cached_keyframe: Arc::new(Mutex::new(None)),
            cached_session_ready: Arc::new(Mutex::new(None)),
            current_resolution: Arc::new(Mutex::new((0, 0))),
        }
    }

    fn grid(width: u16, height: u16) -> Frame {
        TileMessage::GridConfig {
            tile_size: 64,
            cols: width.div_ceil(64),
            rows: height.div_ceil(64),
            screen_w: width,
            screen_h: height,
        }
        .to_frame()
    }

    fn region(x: u16) -> Frame {
        TileMessage::VideoRegion {
            x,
            y: 64,
            w: 128,
            h: 128,
        }
        .to_frame()
    }

    fn keyframe(tile_info: Option<VideoTileInfo>, fragment_seq: u16, fragment_total: u16) -> Frame {
        Frame::new(
            ChannelId::Video,
            VideoDatagram {
                nal_id: 1,
                fragment_seq,
                fragment_total,
                is_keyframe: true,
                pts_us: 100,
                data: vec![0, 0, 1, 0x65],
                tile_info,
            }
            .encode(),
        )
    }

    async fn seed_parameters(state: &PumpState, ownership: &mut BootstrapVideoState) {
        for (nal_type, nal_id) in [(7, u32::MAX - 1), (8, u32::MAX)] {
            let mut video =
                VideoDatagram::decode(&keyframe(ownership.region, 0, 1).payload).unwrap();
            video.data = vec![0, 0, 1, nal_type];
            video.nal_id = nal_id;
            video.pts_us = 99;
            cache_frame(
                state,
                &Frame::new(ChannelId::Video, video.encode()),
                ownership,
            )
            .await;
        }
    }

    async fn cached_idr(state: &PumpState) -> Option<Arc<Frame>> {
        state
            .cached_keyframe
            .lock()
            .await
            .as_ref()
            .and_then(|bundle| bundle.last().cloned())
    }

    #[tokio::test]
    async fn cleared_video_ownership_cannot_be_repopulated_by_late_keyframes() {
        let state = state();
        let mut ownership = BootstrapVideoState::default();
        cache_frame(&state, &grid(640, 480), &mut ownership).await;
        cache_frame(&state, &region(0), &mut ownership).await;
        seed_parameters(&state, &mut ownership).await;
        let old = keyframe(ownership.region, 0, 1);
        cache_frame(&state, &old, &mut ownership).await;
        assert!(state.cached_keyframe.lock().await.is_some());

        cache_frame(
            &state,
            &TileMessage::VideoRegion {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            }
            .to_frame(),
            &mut ownership,
        )
        .await;
        assert!(state.cached_keyframe.lock().await.is_none());
        assert!(ownership.sps.is_none() && ownership.pps.is_none());
        cache_frame(&state, &old, &mut ownership).await;
        cache_frame(&state, &keyframe(None, 0, 1), &mut ownership).await;
        assert!(
            state.cached_keyframe.lock().await.is_none(),
            "late cropped/fullscreen encoder output must not revive cleared ownership"
        );
    }

    #[tokio::test]
    async fn changing_roi_retires_old_keyframe_and_rejects_old_geometry() {
        let state = state();
        let mut ownership = BootstrapVideoState::default();
        cache_frame(&state, &grid(640, 480), &mut ownership).await;
        cache_frame(&state, &region(0), &mut ownership).await;
        seed_parameters(&state, &mut ownership).await;
        let old = keyframe(ownership.region, 0, 1);
        cache_frame(&state, &old, &mut ownership).await;
        cache_frame(&state, &region(192), &mut ownership).await;
        cache_frame(&state, &old, &mut ownership).await;
        assert!(state.cached_keyframe.lock().await.is_none());
        seed_parameters(&state, &mut ownership).await;
        let current = keyframe(ownership.region, 0, 1);
        cache_frame(&state, &current, &mut ownership).await;
        assert_eq!(cached_idr(&state).await.as_deref(), Some(&current));
    }

    #[tokio::test]
    async fn snapshot_and_resize_retire_video_even_at_unchanged_grid_dimensions() {
        let state = state();
        let mut ownership = BootstrapVideoState::default();
        cache_frame(&state, &grid(640, 480), &mut ownership).await;
        cache_frame(&state, &region(0), &mut ownership).await;
        seed_parameters(&state, &mut ownership).await;
        let old = keyframe(ownership.region, 0, 1);
        cache_frame(&state, &old, &mut ownership).await;
        cache_frame(&state, &grid(640, 480), &mut ownership).await;
        cache_frame(&state, &old, &mut ownership).await;
        assert!(state.cached_keyframe.lock().await.is_none());
        cache_frame(&state, &region(0), &mut ownership).await;
        seed_parameters(&state, &mut ownership).await;
        cache_frame(&state, &old, &mut ownership).await;
        assert!(state.cached_keyframe.lock().await.is_some());

        cache_frame(
            &state,
            &ControlMessage::ResolutionAck {
                width: 800,
                height: 600,
            }
            .to_frame(),
            &mut ownership,
        )
        .await;
        cache_frame(&state, &old, &mut ownership).await;
        assert!(state.cached_keyframe.lock().await.is_none());
        cache_frame(&state, &grid(800, 600), &mut ownership).await;
        cache_frame(&state, &region(0), &mut ownership).await;
        cache_frame(&state, &old, &mut ownership).await;
        assert!(
            state.cached_keyframe.lock().await.is_none(),
            "old framebuffer metadata is not valid for the resized ROI"
        );
        seed_parameters(&state, &mut ownership).await;
        let resized = keyframe(ownership.region, 0, 1);
        cache_frame(&state, &resized, &mut ownership).await;
        assert_eq!(cached_idr(&state).await.as_deref(), Some(&resized));
    }

    #[tokio::test]
    async fn fragmented_idr_bootstraps_as_one_complete_bounded_reliable_frame() {
        let state = state();
        let mut ownership = BootstrapVideoState::default();
        seed_parameters(&state, &mut ownership).await;
        cache_frame(&state, &keyframe(None, 0, 2), &mut ownership).await;
        assert!(state.cached_keyframe.lock().await.is_none());
        cache_frame(&state, &keyframe(None, 1, 2), &mut ownership).await;
        let cached = state.cached_keyframe.lock().await.clone().unwrap();
        assert_eq!(cached.len(), 3);
        let types: Vec<_> = cached
            .iter()
            .map(|frame| annex_b_nal_type(&VideoDatagram::decode(&frame.payload).unwrap().data))
            .collect();
        assert_eq!(
            types,
            [Some(7), Some(8), Some(5)],
            "fresh decoders receive separate SPS/PPS before the complete IDR"
        );
        let reassembled = VideoDatagram::decode(&cached[2].payload).unwrap();
        assert_eq!(reassembled.fragment_seq, 0);
        assert_eq!(reassembled.fragment_total, 1);
        assert_eq!(reassembled.data, [0, 0, 1, 0x65, 0, 0, 1, 0x65]);
        assert!(ownership.pending_keyframe.is_none());
        let complete = keyframe(None, 0, 1);
        cache_frame(&state, &complete, &mut ownership).await;
        assert_eq!(cached_idr(&state).await.as_deref(), Some(&complete));
        cache_frame(&state, &grid(640, 480), &mut ownership).await;
        cache_frame(&state, &complete, &mut ownership).await;
        assert!(
            state.cached_keyframe.lock().await.is_none(),
            "tile sessions require explicit current video ownership"
        );
    }

    #[test]
    fn bootstrap_assembly_rejects_gaps_mixed_generations_and_metadata() {
        for (seq, nal_id, pts_us, total) in [
            (2, 1, 100, 3),
            (1, 2, 100, 3),
            (1, 1, 200, 3),
            (1, 1, 100, 4),
        ] {
            let mut ownership = BootstrapVideoState::default();
            assert!(ownership.observe_video(&keyframe(None, 0, 3)).is_none());
            let mut next = VideoDatagram::decode(&keyframe(None, seq, total).payload).unwrap();
            next.nal_id = nal_id;
            next.pts_us = pts_us;
            assert!(ownership
                .observe_video(&Frame::new(ChannelId::Video, next.encode()))
                .is_none());
            assert!(
                ownership.pending_keyframe.is_none(),
                "a broken fragment generation is discarded completely"
            );
            assert!(ownership.observe_video(&keyframe(None, 2, 3)).is_none());
        }
        let mut ownership = BootstrapVideoState::default();
        assert!(ownership.observe_video(&keyframe(None, 0, 2)).is_none());
        assert!(ownership.observe_video(&keyframe(None, 0, 3)).is_none());
        assert_eq!(
            ownership
                .pending_keyframe
                .as_ref()
                .unwrap()
                .video
                .fragment_total,
            3,
            "only one keyframe generation can be retained"
        );
    }

    #[tokio::test]
    async fn fragmented_keyframe_is_retired_mid_assembly_on_region_exit() {
        let state = state();
        let mut ownership = BootstrapVideoState::default();
        cache_frame(&state, &grid(640, 480), &mut ownership).await;
        cache_frame(&state, &region(0), &mut ownership).await;
        let roi = ownership.region;
        cache_frame(&state, &keyframe(roi, 0, 2), &mut ownership).await;
        assert!(ownership.pending_keyframe.is_some());
        cache_frame(
            &state,
            &TileMessage::VideoRegion {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            }
            .to_frame(),
            &mut ownership,
        )
        .await;
        cache_frame(&state, &keyframe(roi, 1, 2), &mut ownership).await;
        assert!(ownership.pending_keyframe.is_none());
        assert!(state.cached_keyframe.lock().await.is_none());
        // Region re-entry does not revive a retired partial generation.
        cache_frame(&state, &region(0), &mut ownership).await;
        cache_frame(&state, &keyframe(roi, 1, 2), &mut ownership).await;
        assert!(state.cached_keyframe.lock().await.is_none());
    }

    #[test]
    fn bootstrap_keyframe_memory_and_fragment_counts_are_bounded() {
        let mut ownership = BootstrapVideoState::default();
        assert!(ownership
            .observe_video(&keyframe(None, 0, MAX_BOOTSTRAP_KEYFRAME_FRAGMENTS + 1))
            .is_none());
        assert!(ownership.pending_keyframe.is_none());
        let mut large = VideoDatagram::decode(&keyframe(None, 0, 2).payload).unwrap();
        large.data = vec![7; MAX_BOOTSTRAP_KEYFRAME_BYTES - 1];
        assert!(ownership
            .observe_video(&Frame::new(ChannelId::Video, large.encode()))
            .is_none());
        assert!(
            ownership
                .pending_keyframe
                .as_ref()
                .unwrap()
                .video
                .data
                .capacity()
                <= MAX_BOOTSTRAP_KEYFRAME_BYTES
        );
        assert!(ownership.observe_video(&keyframe(None, 1, 2)).is_none());
        assert!(ownership.pending_keyframe.is_none());
        large.fragment_total = 1;
        large.data.resize(MAX_BOOTSTRAP_KEYFRAME_BYTES + 1, 7);
        assert!(ownership
            .observe_video(&Frame::new(ChannelId::Video, large.encode()))
            .is_none());
        assert!(ownership.pending_keyframe.is_none());
    }

    #[tokio::test]
    async fn a_fragment_gap_retires_parameters_and_cannot_publish_an_incomplete_bundle() {
        let state = state();
        let mut ownership = BootstrapVideoState::default();
        seed_parameters(&state, &mut ownership).await;
        cache_frame(&state, &keyframe(None, 0, 1), &mut ownership).await;
        assert!(state.cached_keyframe.lock().await.is_some());
        cache_frame(&state, &keyframe(None, 0, 3), &mut ownership).await;
        cache_frame(&state, &keyframe(None, 2, 3), &mut ownership).await;
        assert!(state.cached_keyframe.lock().await.is_none());
        assert!(ownership.sps.is_none() && ownership.pps.is_none());
        cache_frame(&state, &keyframe(None, 0, 1), &mut ownership).await;
        assert!(
            state.cached_keyframe.lock().await.is_none(),
            "IDR without current parameters cannot bootstrap a fresh decoder"
        );
        seed_parameters(&state, &mut ownership).await;
        cache_frame(&state, &keyframe(None, 0, 1), &mut ownership).await;
        assert_eq!(
            state.cached_keyframe.lock().await.as_ref().unwrap().len(),
            3
        );
    }

    #[tokio::test]
    async fn parameter_updates_retire_old_bundle_and_enforce_order_and_size_bounds() {
        let state = state();
        let mut ownership = BootstrapVideoState::default();
        seed_parameters(&state, &mut ownership).await;
        cache_frame(&state, &keyframe(None, 0, 1), &mut ownership).await;
        let mut sps = VideoDatagram::decode(&keyframe(None, 0, 1).payload).unwrap();
        sps.nal_id = 2;
        sps.data = vec![0, 0, 1, 7];
        cache_frame(
            &state,
            &Frame::new(ChannelId::Video, sps.encode()),
            &mut ownership,
        )
        .await;
        assert!(state.cached_keyframe.lock().await.is_none());
        assert!(ownership.sps.is_some() && ownership.pps.is_none());
        cache_frame(&state, &keyframe(None, 0, 1), &mut ownership).await;
        assert!(
            state.cached_keyframe.lock().await.is_none(),
            "an old IDR cannot pair with newer parameters"
        );
        sps.data.resize(MAX_BOOTSTRAP_PARAMETER_BYTES + 1, 0);
        cache_frame(
            &state,
            &Frame::new(ChannelId::Video, sps.encode()),
            &mut ownership,
        )
        .await;
        assert!(ownership.sps.is_none() && ownership.pps.is_none());
        assert!(state.cached_keyframe.lock().await.is_none());
    }

    #[tokio::test]
    async fn first_delta_retires_bootstrap_to_avoid_replaying_an_incomplete_gop_prefix() {
        let state = state();
        let mut ownership = BootstrapVideoState::default();
        seed_parameters(&state, &mut ownership).await;
        cache_frame(&state, &keyframe(None, 0, 1), &mut ownership).await;
        assert!(state.cached_keyframe.lock().await.is_some());
        let mut video = VideoDatagram::decode(&keyframe(None, 0, 1).payload).unwrap();
        video.nal_id = 2;
        video.pts_us = 101;
        video.is_keyframe = false;
        video.data = vec![0, 0, 1, 1];
        cache_frame(
            &state,
            &Frame::new(ChannelId::Video, video.encode()),
            &mut ownership,
        )
        .await;
        assert!(
            state.cached_keyframe.lock().await.is_none(),
            "mid-GOP joiners must await a live IDR instead of decoding against missing references"
        );
        assert!(
            ownership.sps.is_some() && ownership.pps.is_some(),
            "current parameters remain reusable for the next IDR"
        );
        video.nal_id = 3;
        video.pts_us = 102;
        video.is_keyframe = true;
        video.data = vec![0, 0, 1, 5];
        cache_frame(
            &state,
            &Frame::new(ChannelId::Video, video.encode()),
            &mut ownership,
        )
        .await;
        assert_eq!(
            state.cached_keyframe.lock().await.as_ref().unwrap().len(),
            3
        );
    }
}
