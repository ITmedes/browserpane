use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{Frame, ProtocolFailure};
use tokio::sync::{broadcast, Mutex};
use tokio::task::JoinHandle;
use tracing::{debug, warn};
use wtransport::{Connection, SendStream};

use super::bitrate::DatagramStats;
use super::egress_lanes::{EgressLanes, ReliableLane, UrgentLane, WireFrame};
use super::negotiation::ConnectionProtocol;
use super::policy::{
    adapt_frame_for_client_with_protocol, client_can_receive_frame, SessionTransportPolicy,
};
use super::tile_group::{expand_tile_group, is_tile_group};
use crate::session_hub::{is_picture_frame, SessionHub, ViewerPresence};

use super::session::Session;

pub(super) struct EgressTaskContext {
    pub session: Arc<Session>,
    pub hub: Arc<SessionHub>,
    pub session_id: u64,
    pub client_id: u64,
    pub send_stream: Arc<Mutex<SendStream>>,
    pub connection: Connection,
    pub dgram_stats: Arc<DatagramStats>,
    pub transport_policy: SessionTransportPolicy,
    pub protocol: ConnectionProtocol,
    /// Open a unidirectional stream for cursor and audio frames.
    pub urgent_stream: bool,
    /// Tile groups go to this viewer as they are; otherwise they are
    /// expanded into the commands they stand for (tile_group.rs).
    pub tile_groups: bool,
    /// What the viewer says about its page: a hidden one under the
    /// hidden-viewer pause gets no picture, and its sound is noted.
    pub presence: Arc<ViewerPresence>,
}

/// Transmission priority of the urgent stream over the main stream (0): QUIC
/// sends its buffered bytes first, and a loss on either stream delays only
/// that stream's later bytes.
const URGENT_STREAM_PRIORITY: i32 = 1;
const URGENT_STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(1);

pub(super) fn spawn_agent_to_browser_task(
    ctx: EgressTaskContext,
    from_host: broadcast::Receiver<Arc<Frame>>,
) -> JoinHandle<Option<ProtocolFailure>> {
    let session = ctx.session.clone();
    tokio::spawn(until_deactivated(session, async move {
        let (mut lanes, reliable, video) = EgressLanes::new();
        // Urgent frames queue while their stream opens; nothing waits for it.
        let urgent = ctx.urgent_stream.then(|| lanes.urgent_lane());
        let context = &ctx;
        // Structured concurrency: returning/cancelling drops all four futures,
        // their queued bytes and any pending write. No detached send task.
        tokio::select! {
            result = dispatch(&ctx, from_host, lanes) => result,
            // Never completes: a failed urgent stream only moves its frames.
            _ = run_urgent(&ctx, urgent) => None,
            _ = reliable.run(|wire| async move {
                let started = Instant::now();
                let mut stream = context.send_stream.lock().await;
                context.hub.record_egress_send_stream_lock_wait(started.elapsed());
                wire.write_to(&mut *stream).await.map_err(|_| ())
            }) => None,
            _ = video.run(|payload| {
                match ctx.connection.send_datagram(payload) {
                    Ok(()) => ctx.dgram_stats.record_success(),
                    Err(_) => ctx.dgram_stats.record_failure(),
                }
            }) => None,
        }
    }))
}

async fn open_urgent_stream(connection: &Connection) -> Option<SendStream> {
    // A viewer that asked grants the stream at once.
    let stream = tokio::time::timeout(URGENT_STREAM_OPEN_TIMEOUT, async {
        connection.open_uni().await.ok()?.await.ok()
    })
    .await
    .ok()
    .flatten()?;
    stream.set_priority(URGENT_STREAM_PRIORITY);
    Some(stream)
}

/// Writes the urgent lane to a stream of its own for as long as that works.
/// When the stream cannot be opened, a write fails (the viewer stopped or
/// reset the stream, dropped it unread, or the connection broke) or the viewer
/// leaves the lane a full queue behind, this logs one warning, resets the
/// stream and stops for good; [`EgressLanes::urgent`] then puts cursor and
/// audio frames on the main lane. It never returns, so it never ends the
/// viewer's egress: the `select!` it runs in is decided by the other lanes.
async fn run_urgent(ctx: &EgressTaskContext, urgent: Option<UrgentLane>) {
    if let Some(UrgentLane { lane, abandoned }) = urgent {
        let stream = Mutex::new(None);
        let reason = tokio::select! {
            reason = write_urgent(&ctx.connection, &stream, lane) => reason,
            _ = abandoned => URGENT_FELL_BEHIND,
        };
        if let Some(mut stream) = stream.into_inner() {
            // What the viewer has not read is stale; it must not arrive after
            // the newer frames that now take the main stream.
            let _ = stream.reset(wtransport::VarInt::from_u32(0));
        }
        warn!(
            ctx.session_id,
            ctx.client_id,
            reason,
            "urgent stream given up; cursor and audio continue on the main stream"
        );
    }
    std::future::pending().await
}

const URGENT_FELL_BEHIND: &str = "the viewer fell a full queue behind";

async fn write_urgent(
    connection: &Connection,
    slot: &Mutex<Option<SendStream>>,
    lane: ReliableLane,
) -> &'static str {
    let Some(stream) = open_urgent_stream(connection).await else {
        return "it could not be opened";
    };
    *slot.lock().await = Some(stream);
    let written = lane
        .run(|wire| async move {
            let mut stream = slot.lock().await;
            let stream = stream.as_mut().ok_or(())?;
            wire.write_to(stream)
                .await
                .map_err(|error| debug!(%error, "urgent stream write failed"))
        })
        .await;
    match written {
        Err(()) => "a write failed",
        // Its queue closes only when dispatch has dropped the lane as full.
        Ok(()) => URGENT_FELL_BEHIND,
    }
}

/// Ends `egress` with the session. On an idle page no host frame arrives to
/// make dispatch re-check `is_active`, so without this a disconnected viewer's
/// task, queues, stream handle and broadcast receiver would outlive it.
async fn until_deactivated<T>(
    session: Arc<Session>,
    egress: impl Future<Output = Option<T>>,
) -> Option<T> {
    tokio::select! {
        // Completion first: a failure reported in the same poll that
        // deactivated the session must not be replaced by the cancellation.
        biased;
        result = egress => result,
        _ = session.deactivated() => None,
    }
}

async fn dispatch(
    ctx: &EgressTaskContext,
    mut from_host: broadcast::Receiver<Arc<Frame>>,
    mut lanes: EgressLanes,
) -> Option<ProtocolFailure> {
    while ctx.session.is_active() {
        match from_host.recv().await {
            // Dropped before any expansion or copy: a hidden page draws
            // nothing, and is sent a full refresh when it is shown again.
            Ok(frame) if is_picture_frame(&frame) && ctx.presence.skips_picture() => {}
            Ok(frame) if ctx.tile_groups || !is_tile_group(&frame) => {
                if let Some(end) = deliver(ctx, &mut lanes, &frame) {
                    return end;
                }
            }
            Ok(group) => match expand_tile_group(&group) {
                Ok(frames) => {
                    for frame in &frames {
                        if let Some(end) = deliver(ctx, &mut lanes, frame) {
                            return end;
                        }
                    }
                }
                Err(error) => {
                    warn!(
                        ctx.session_id,
                        ctx.client_id, %error, "tile group does not expand; closing viewer"
                    );
                    ctx.session.deactivate();
                    return Some(ProtocolFailure::UnexpectedProtocolFrame);
                }
            },
            Err(broadcast::error::RecvError::Lagged(n)) => {
                ctx.hub.record_egress_lagged(n);
                warn!(
                    ctx.session_id,
                    ctx.client_id, n, "client lagged; closing render stream for snapshot reconnect"
                );
                // Tile frames are dependent deltas: dropping a ScrollCopy,
                // GridOffset or cache insertion and continuing silently can
                // leave persistent corruption. Only this viewer reconnects;
                // the shared host/browser/profile remain running.
                close_lagged_session(&ctx.session, || {
                    ctx.connection.close(
                        wtransport::VarInt::from_u32(0),
                        b"render stream fell behind; reconnect required",
                    );
                });
                return None;
            }
            Err(broadcast::error::RecvError::Closed) => return None,
        }
    }
    None
}

/// Checks and queues one host frame for this viewer. `Some` ends the
/// viewer's egress with that result; `None` goes on to the next frame,
/// whether this one was queued or suppressed.
fn deliver(
    ctx: &EgressTaskContext,
    lanes: &mut EgressLanes,
    frame: &Frame,
) -> Option<Option<ProtocolFailure>> {
    let is_owner = ctx.hub.is_browser_owner(ctx.client_id);
    if !client_can_receive_frame(frame, is_owner, &ctx.transport_policy) {
        return None;
    }
    match ctx.protocol.server_frame_delivery(frame) {
        Ok(true) => {}
        Ok(false) => {
            debug!("suppressed optional host frame outside negotiated protocol upper bound");
            return None;
        }
        Err(failure) => {
            warn!(
                ctx.session_id,
                ctx.client_id, "invalid or unnegotiated dependent tile command; closing viewer"
            );
            ctx.session.deactivate();
            return Some(Some(failure));
        }
    }

    let queued = if frame.channel == ChannelId::Video {
        if is_video_keyframe_payload(&frame.payload) {
            lanes.reliable(WireFrame::new(frame), true)
        } else {
            lanes.datagram(frame.payload.clone())
        }
    } else {
        let wire = client_wire_frame(frame, is_owner, &ctx.transport_policy, &ctx.protocol);
        if is_urgent_channel(frame.channel) {
            lanes.urgent(wire)
        } else {
            lanes.reliable(wire, false)
        }
    };
    if queued.is_ok() && frame.channel == ChannelId::AudioOut {
        ctx.presence.note_audio();
    }
    if queued.is_err() {
        ctx.hub.record_egress_lagged(1);
        warn!("bounded egress lane full; closing viewer for snapshot reconnect");
        close_lagged_session(&ctx.session, || {
            ctx.connection.close(
                wtransport::VarInt::from_u32(0),
                b"render backlog; reconnect required",
            );
        });
        return Some(None);
    }
    None
}

/// Per-viewer wire bytes of a reliable non-video host frame. Only SessionReady
/// is rewritten per client; every other payload keeps the host frame's buffer.
pub(super) fn client_wire_frame(
    frame: &Frame,
    is_owner: bool,
    policy: &SessionTransportPolicy,
    protocol: &ConnectionProtocol,
) -> WireFrame {
    WireFrame::new(&adapt_frame_for_client_with_protocol(
        frame, is_owner, policy, protocol,
    ))
}

/// Frames that no tile, video or control frame depends on and that a viewer
/// notices when they arrive late: pointer shape and position, and sound.
fn is_urgent_channel(channel: ChannelId) -> bool {
    matches!(channel, ChannelId::Cursor | ChannelId::AudioOut)
}

fn close_lagged_session(session: &Session, close_connection: impl FnOnce()) {
    // Deactivate first so other tasks stop producing dependent output even if
    // transport shutdown is not observed until their next scheduling turn.
    session.deactivate();
    close_connection();
}

fn is_video_keyframe_payload(payload: &[u8]) -> bool {
    payload.len() > 8 && payload[8] != 0
}

#[cfg(test)]
#[path = "egress_urgent_tests.rs"]
mod urgent_tests;

#[cfg(test)]
#[path = "egress_hidden_tests.rs"]
mod hidden_tests;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bpane_protocol::channel::ChannelId;
    use bpane_protocol::frame::{Frame, ProtocolFailure};
    use bpane_protocol::TileMessage;
    use tokio::sync::broadcast;

    use super::super::egress_lanes::{EgressLanes, WireFrame};
    use super::super::negotiation::tests::{host_frame_corpus, protocol_modes};
    use super::super::negotiation::ConnectionProtocol;
    use super::super::policy::{
        adapt_frame_for_client_with_protocol, SessionFileTransportPolicy, SessionTransportPolicy,
    };
    use super::{
        client_wire_frame, close_lagged_session, is_video_keyframe_payload, until_deactivated,
        Session,
    };
    use crate::session_control::SessionCapabilities;

    fn transport_policies() -> Vec<SessionTransportPolicy> {
        vec![
            SessionTransportPolicy::default(),
            // View-only, resize-locked and stripped of every optional channel.
            SessionTransportPolicy::from_project_policy_and_capabilities(
                None,
                SessionCapabilities {
                    browser_input: false,
                    clipboard: false,
                    audio: false,
                    microphone: false,
                    camera: false,
                    file_transfer: false,
                    resize: false,
                },
            ),
            SessionTransportPolicy::with_file_transfer_policy(SessionFileTransportPolicy {
                allow_browser_uploads: false,
                allow_browser_downloads: true,
            }),
        ]
    }

    fn written(wire: &WireFrame) -> Vec<u8> {
        [&wire.head[..], &wire.body[..]].concat()
    }

    #[tokio::test]
    async fn shared_wire_frames_are_byte_identical_to_the_per_viewer_encode() {
        let frames = host_frame_corpus();
        let mut rewritten = 0;
        let mut shared = 0;
        for protocol in protocol_modes() {
            for policy in transport_policies() {
                for is_owner in [true, false] {
                    for frame in &frames {
                        // What egress and bootstrap wrote before sharing.
                        let adapted = adapt_frame_for_client_with_protocol(
                            frame, is_owner, &policy, &protocol,
                        );
                        let old_style = adapted.encode();
                        let wire = client_wire_frame(frame, is_owner, &policy, &protocol);
                        assert_eq!(written(&wire), old_style, "{protocol:?} {frame:?}");
                        let mut stream = Vec::new();
                        wire.write_to(&mut stream).await.unwrap();
                        assert_eq!(stream, old_style);
                        rewritten += usize::from(adapted != *frame);
                        shared += usize::from(!wire.body.is_empty());
                        // Reliable video keyframes are never adapted.
                        assert_eq!(written(&WireFrame::new(frame)), frame.encode());
                    }
                }
            }
        }
        assert!(
            rewritten > 0,
            "per-client SessionReady rewrites were covered"
        );
        assert!(shared > 0, "shared-payload frames were covered");
    }

    #[tokio::test]
    async fn large_payloads_are_shared_across_viewers_not_copied() {
        let host_frame = Arc::new(
            TileMessage::Qoi {
                col: 3,
                row: 4,
                hash: 5,
                data: vec![0xAB; 16 * 1024],
            }
            .to_frame(),
        );
        let keyframe = Arc::new(Frame::new(ChannelId::Video, vec![1u8; 8 * 1024]));
        assert!(is_video_keyframe_payload(&keyframe.payload));
        let restricted = transport_policies().swap_remove(1);
        let viewers = [
            (
                true,
                SessionTransportPolicy::default(),
                ConnectionProtocol::Legacy,
            ),
            (false, restricted, protocol_modes().pop().unwrap()),
        ];
        for (is_owner, policy, protocol) in viewers {
            assert_eq!(protocol.server_frame_delivery(&host_frame), Ok(true));
            let (mut lanes, reliable, _video) = EgressLanes::new();
            lanes
                .reliable(
                    client_wire_frame(&host_frame, is_owner, &policy, &protocol),
                    false,
                )
                .unwrap();
            lanes.reliable(WireFrame::new(&keyframe), true).unwrap();
            drop(lanes);
            let mut delivered = Vec::new();
            reliable
                .run(|wire| {
                    delivered.push(wire);
                    async { Ok(()) }
                })
                .await
                .unwrap();
            assert_eq!(delivered.len(), 2);
            for (wire, source) in delivered.iter().zip([&host_frame, &keyframe]) {
                assert_eq!(wire.head[..], source.encode_header());
                assert_eq!(
                    wire.body.as_ptr(),
                    source.payload.as_ptr(),
                    "every viewer writes the host frame's own buffer"
                );
                assert_eq!(wire.body.len(), source.payload.len());
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn deactivated_session_ends_its_egress_without_another_host_frame() {
        let session = Arc::new(Session::new(7, std::time::Duration::from_secs(10)));
        let (host, mut from_host) = broadcast::channel::<Arc<Frame>>(8);
        // The shape of dispatch(): parked on the next host frame and only
        // re-checking the session once one arrives.
        let dispatch = {
            let session = session.clone();
            async move {
                while session.is_active() {
                    if from_host.recv().await.is_err() {
                        break;
                    }
                }
                None::<ProtocolFailure>
            }
        };
        let egress = tokio::spawn(until_deactivated(session.clone(), dispatch));
        tokio::task::yield_now().await;
        assert!(!egress.is_finished());
        assert_eq!(host.receiver_count(), 1);

        session.deactivate();
        // The idle page never emits another frame.
        let result = tokio::time::timeout(std::time::Duration::from_secs(60), egress).await;
        assert_eq!(result.expect("egress outlived its session").unwrap(), None);
        assert_eq!(
            host.receiver_count(),
            0,
            "its broadcast receiver is released"
        );
    }

    #[tokio::test]
    async fn failure_reported_while_deactivating_survives_cancellation() {
        let session = Arc::new(Session::new(7, std::time::Duration::from_secs(10)));
        let failing = {
            let session = session.clone();
            async move {
                session.deactivate();
                Some(ProtocolFailure::UnexpectedProtocolFrame)
            }
        };
        assert_eq!(
            until_deactivated(session, failing).await,
            Some(ProtocolFailure::UnexpectedProtocolFrame)
        );
    }

    #[test]
    fn lagged_viewer_is_deactivated_before_its_connection_closes() {
        let session = Session::new(7, std::time::Duration::from_secs(10));
        let independent_viewer = Session::new(8, std::time::Duration::from_secs(10));
        let mut closed = false;
        close_lagged_session(&session, || {
            assert!(!session.is_active());
            closed = true;
        });
        assert!(closed);
        assert!(!session.is_active());
        assert!(independent_viewer.is_active());
    }

    #[test]
    fn video_keyframe_payload_detects_keyframes() {
        let mut payload = vec![0u8; 9];
        payload[8] = 1;
        assert!(is_video_keyframe_payload(&payload));
    }

    #[test]
    fn video_keyframe_payload_rejects_delta_frames() {
        let payload = vec![0u8; 9];
        assert!(!is_video_keyframe_payload(&payload));
    }

    #[test]
    fn video_keyframe_payload_rejects_short_payloads() {
        let payload = vec![0u8; 8];
        assert!(!is_video_keyframe_payload(&payload));
    }
}
