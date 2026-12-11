use std::collections::VecDeque;
use std::sync::Arc;

use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{Frame, FrameDecoder, Message, ProtocolFailure};
use bpane_protocol::{ControlMessage, InputMessage, Modifiers, MouseButton};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, error, warn};
use wtransport::RecvStream;

use super::negotiation::{map_decoder_error, ConnectionProtocol};
use super::policy::{client_can_forward_frame, SessionTransportPolicy};
use crate::session_files::{new_active_transfer_map, SessionFileRecorder};
use crate::session_hub::{ResizeResult, SessionHub};

use super::session::Session;

pub(super) struct IngressTaskContext {
    pub session: Arc<Session>,
    pub hub: Arc<SessionHub>,
    pub client_id: u64,
    pub recv_stream: RecvStream,
    pub initial_frames: Vec<Frame>,
    pub initial_bytes: Vec<u8>,
    pub to_host: mpsc::Sender<Frame>,
    pub file_recorder: SessionFileRecorder,
    pub transport_policy: SessionTransportPolicy,
    pub protocol: ConnectionProtocol,
}

pub(super) fn spawn_browser_to_agent_task(
    context: IngressTaskContext,
) -> JoinHandle<Option<ProtocolFailure>> {
    tokio::spawn(async move {
        let IngressTaskContext {
            session,
            hub,
            client_id,
            mut recv_stream,
            initial_frames,
            initial_bytes,
            to_host,
            file_recorder,
            transport_policy,
            protocol,
        } = context;
        let mut buf = vec![0u8; 64 * 1024];
        let (mut decoder, mut ready_frames) =
            match initialize_decoder(initial_frames, &initial_bytes) {
                Ok(initialized) => initialized,
                Err(failure) => return Some(failure),
            };
        let mut active_file_transfers = new_active_transfer_map();
        // Dropped on every exit from this task, including abort and panic.
        let mut host_input = HostInputLink::new(to_host);

        loop {
            if !session.is_active() {
                return None;
            }

            if ready_frames.is_empty() {
                match recv_stream.read(&mut buf).await {
                    Ok(Some(n)) => {
                        session.update_heartbeat().await;

                        if let Err(e) = decoder.push(&buf[..n]) {
                            error!("frame decode error from browser: {e}");
                            return Some(map_decoder_error(e));
                        }

                        loop {
                            match decoder.next_frame() {
                                Ok(Some(frame)) => ready_frames.push_back(frame),
                                Ok(None) => break,
                                Err(e) => {
                                    error!("frame decode error from browser: {e}");
                                    return Some(map_decoder_error(e));
                                }
                            }
                        }
                    }
                    Ok(None) => return None,
                    Err(e) => {
                        warn!("browser read error: {e}");
                        return None;
                    }
                }
            }

            let Some(frame) = ready_frames.pop_front() else {
                continue;
            };
            if let Err(failure) = protocol.validate_client_frame(&frame) {
                return Some(failure);
            }
            // The gateway's own business, never forwarded: the host hears
            // only whether any viewer wants the picture (session_hub/presence.rs).
            if let Some(visibility) = viewer_visibility(&frame) {
                // A malformed one (a legacy viewer is not validated) is dropped.
                if let Some(hidden) = visibility {
                    session.set_heartbeat_exempt(hidden && hub.pauses_hidden_viewers());
                    hub.set_viewer_hidden(client_id, hidden).await;
                }
                continue;
            }
            let is_owner = hub.is_browser_owner(client_id);

            if let Some((req_w, req_h)) = resolution_request(&frame) {
                if !transport_policy.capabilities.resize {
                    continue;
                }
                match hub.request_resize(client_id, req_w, req_h).await {
                    ResizeResult::Applied => {}
                    ResizeResult::Locked(width, height) => {
                        debug!(
                            client_id,
                            requested_width = req_w,
                            requested_height = req_h,
                            locked_width = width,
                            locked_height = height,
                            "ignored resize request because the session resolution is locked"
                        );
                    }
                }
                continue;
            }

            let forwarded = match host_input.forward(frame, is_owner, &transport_policy).await {
                Ok(Some(forwarded)) => forwarded,
                Ok(None) => continue,
                Err(()) => return None,
            };
            if let Err(error) = file_recorder
                .observe_frame(&mut active_file_transfers, &forwarded)
                .await
            {
                warn!("session file upload metadata recording failed: {error}");
            }
        }
    })
}

/// Most keys and buttons one connection is remembered to hold. A keyboard and
/// mouse hold far fewer; the bound only limits what a client can make us keep.
const MAX_HELD_INPUTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldInput {
    /// `key_char` is `Some` when the key went down as a `KeyEventEx`.
    Key {
        keycode: u32,
        modifiers: u8,
        key_char: Option<u32>,
    },
    Button(MouseButton),
}

/// What this connection's own forwarded input currently leaves pressed on the
/// shared host session, oldest first.
#[derive(Debug, Default)]
struct HeldInputs {
    held: Vec<HeldInput>,
    pointer: (u16, u16),
}

impl HeldInputs {
    /// Reads only Input-channel frames, and of those only the fixed fields.
    /// A payload the host decoder would reject (wrong length, unknown button)
    /// never pressed anything and is not tracked.
    fn observe(&mut self, frame: &Frame) {
        if frame.channel != ChannelId::Input {
            return;
        }
        let payload = &frame.payload[..];
        let u16_at = |at: usize| u16::from_le_bytes([payload[at], payload[at + 1]]);
        let u32_at = |at: usize| {
            u32::from_le_bytes([
                payload[at],
                payload[at + 1],
                payload[at + 2],
                payload[at + 3],
            ])
        };
        match (payload.first().copied(), payload.len()) {
            (Some(0x01), 5) => self.pointer = (u16_at(1), u16_at(3)),
            (Some(0x02), 7) => {
                let Ok(button) = MouseButton::try_from(payload[1]) else {
                    return;
                };
                self.pointer = (u16_at(3), u16_at(5));
                self.set(
                    |held| *held == HeldInput::Button(button),
                    (payload[2] != 0).then_some(HeldInput::Button(button)),
                );
            }
            (Some(tag @ 0x04), 7) | (Some(tag @ 0x05), 11) => {
                let keycode = u32_at(1);
                let pressed = HeldInput::Key {
                    keycode,
                    modifiers: payload[6],
                    key_char: (tag == 0x05).then(|| u32_at(7)),
                };
                self.set(
                    |held| matches!(held, HeldInput::Key { keycode: other, .. } if *other == keycode),
                    (payload[5] != 0).then_some(pressed),
                );
            }
            _ => {}
        }
    }

    fn set(&mut self, same: impl Fn(&HeldInput) -> bool, pressed: Option<HeldInput>) {
        let existing = self.held.iter().position(same);
        match (existing, pressed) {
            // Auto-repeat: keep its place, remember the latest press.
            (Some(index), Some(pressed)) => self.held[index] = pressed,
            (Some(index), None) => {
                self.held.remove(index);
            }
            (None, Some(pressed)) => {
                if self.held.len() == MAX_HELD_INPUTS {
                    self.held.remove(0);
                }
                self.held.push(pressed);
            }
            (None, None) => {}
        }
    }

    /// Releases for everything still held, most recently pressed first. A key
    /// is released with the variant, modifiers and character of its press:
    /// the host picks physical or character injection from those fields and
    /// must take the same path to release the key it actually pressed.
    fn release_frames(&self) -> impl Iterator<Item = Frame> + '_ {
        let (x, y) = self.pointer;
        self.held.iter().rev().map(move |held| {
            match *held {
                HeldInput::Key {
                    keycode,
                    modifiers,
                    key_char: None,
                } => InputMessage::KeyEvent {
                    keycode,
                    down: false,
                    modifiers: Modifiers::new(modifiers),
                },
                HeldInput::Key {
                    keycode,
                    modifiers,
                    key_char: Some(key_char),
                } => InputMessage::KeyEventEx {
                    keycode,
                    down: false,
                    modifiers: Modifiers::new(modifiers),
                    key_char,
                },
                HeldInput::Button(button) => InputMessage::MouseButton {
                    button,
                    down: false,
                    x,
                    y,
                },
            }
            .to_frame()
        })
    }
}

/// This connection's sender to the host. Neither the host nor the hub knows
/// which viewer holds a key, so a viewer that vanishes mid-press would leave
/// it down for every other viewer and the automation agent. Dropping the link
/// (clean close, read error, protocol failure, abort or panic of the ingress
/// task) releases exactly what this connection pressed and nothing else.
struct HostInputLink {
    to_host: mpsc::Sender<Frame>,
    held: HeldInputs,
}

impl HostInputLink {
    fn new(to_host: mpsc::Sender<Frame>) -> Self {
        Self {
            to_host,
            held: HeldInputs::default(),
        }
    }

    /// Forwards a frame the policy lets this client send and returns a copy,
    /// or `Ok(None)` when it must not reach the host. Only input that was
    /// really forwarded is tracked, so a restricted viewer releases nothing.
    async fn forward(
        &mut self,
        frame: Frame,
        is_owner: bool,
        policy: &SessionTransportPolicy,
    ) -> Result<Option<Frame>, ()> {
        if !client_can_forward_frame(&frame, is_owner, policy) {
            return Ok(None);
        }

        let forwarded = frame.clone();
        self.to_host.send(frame).await.map_err(|_| ())?;
        self.held.observe(&forwarded);
        Ok(Some(forwarded))
    }
}

impl Drop for HostInputLink {
    fn drop(&mut self) {
        for release in self.held.release_frames() {
            // Best effort: never wait for a stalled or closed host channel
            // while a session is shutting down.
            if self.to_host.try_send(release).is_err() {
                break;
            }
        }
    }
}

fn initialize_decoder(
    initial_frames: Vec<Frame>,
    initial_bytes: &[u8],
) -> Result<(FrameDecoder, VecDeque<Frame>), ProtocolFailure> {
    let mut decoder = FrameDecoder::new();
    decoder.push(initial_bytes).map_err(map_decoder_error)?;
    let mut ready_frames = VecDeque::from(initial_frames);
    ready_frames.extend(decoder.drain_frames().map_err(map_decoder_error)?);
    Ok((decoder, ready_frames))
}

fn resolution_request(frame: &Frame) -> Option<(u16, u16)> {
    if frame.channel != ChannelId::Control || frame.payload.len() < 5 || frame.payload[0] != 0x01 {
        return None;
    }

    Some((
        u16::from_le_bytes([frame.payload[1], frame.payload[2]]),
        u16::from_le_bytes([frame.payload[3], frame.payload[4]]),
    ))
}

/// `Some` for a viewer visibility message: `Some(Some(hidden))` when it is
/// well-formed, `Some(None)` when not.
fn viewer_visibility(frame: &Frame) -> Option<Option<bool>> {
    if frame.channel != ChannelId::Control || frame.payload.first() != Some(&0x0D) {
        return None;
    }
    match Message::from_frame(frame) {
        Ok(Message::Control(ControlMessage::ViewerVisibility { hidden })) => Some(Some(hidden)),
        _ => Some(None),
    }
}

#[cfg(test)]
mod tests {
    use bpane_protocol::channel::ChannelId;
    use bpane_protocol::frame::Frame;
    use bpane_protocol::{ControlMessage, InputMessage, Modifiers, MouseButton};
    use tokio::sync::mpsc;

    use super::super::policy::SessionTransportPolicy;
    use super::{
        initialize_decoder, resolution_request, viewer_visibility, HostInputLink, MAX_HELD_INPUTS,
    };
    use crate::session_control::SessionCapabilities;

    fn key(keycode: u32, down: bool) -> Frame {
        InputMessage::KeyEvent {
            keycode,
            down,
            modifiers: Modifiers::SHIFT,
        }
        .to_frame()
    }

    fn key_ex(keycode: u32, down: bool, modifiers: Modifiers, key_char: u32) -> Frame {
        InputMessage::KeyEventEx {
            keycode,
            down,
            modifiers,
            key_char,
        }
        .to_frame()
    }

    fn button(button: MouseButton, down: bool, x: u16, y: u16) -> Frame {
        InputMessage::MouseButton { button, down, x, y }.to_frame()
    }

    /// Forwards `frames` as the interactive owner, then disconnects. Returns
    /// only what the host received after the forwarded frames themselves.
    async fn releases_after(frames: Vec<Frame>) -> Vec<InputMessage> {
        let (to_host, mut host) = mpsc::channel(1024);
        let mut link = HostInputLink::new(to_host);
        for frame in &frames {
            let forwarded = link
                .forward(frame.clone(), true, &SessionTransportPolicy::default())
                .await
                .unwrap();
            assert_eq!(forwarded.as_ref(), Some(frame));
            assert_eq!(host.try_recv().as_ref(), Ok(frame));
        }
        drop(link);
        decoded(&mut host)
    }

    fn decoded(host: &mut mpsc::Receiver<Frame>) -> Vec<InputMessage> {
        let mut messages = Vec::new();
        while let Ok(frame) = host.try_recv() {
            assert_eq!(frame.channel, ChannelId::Input);
            messages.push(InputMessage::decode(&frame.payload).unwrap());
        }
        messages
    }

    #[tokio::test]
    async fn key_held_at_disconnect_is_released_once() {
        assert_eq!(
            releases_after(vec![key(30, true)]).await,
            [InputMessage::KeyEvent {
                keycode: 30,
                down: false,
                modifiers: Modifiers::SHIFT,
            }]
        );
        // Auto-repeat presses are still one held key.
        assert_eq!(
            releases_after(vec![key(30, true), key(30, true), key(30, true)])
                .await
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn released_input_is_not_released_again_at_disconnect() {
        let frames = vec![
            key(30, true),
            button(MouseButton::Left, true, 5, 6),
            key_ex(31, true, Modifiers::empty(), u32::from(b's')),
            key(30, false),
            button(MouseButton::Left, false, 7, 8),
            // The up may arrive as the other key variant; it is the same key.
            key(31, false),
        ];
        assert_eq!(releases_after(frames).await, []);
    }

    #[tokio::test]
    async fn every_held_key_and_button_is_released_exactly_once() {
        let frames = vec![
            key(29, true),
            key_ex(46, true, Modifiers::CTRL, u32::from(b'c')),
            button(MouseButton::Right, true, 100, 200),
            // A drag: the button is released where the pointer was last seen.
            InputMessage::MouseMove { x: 640, y: 360 }.to_frame(),
            // Neither pressed nor held.
            InputMessage::MouseScroll { dx: 0, dy: -3 }.to_frame(),
            key(57, true),
            key(57, false),
        ];
        assert_eq!(
            releases_after(frames).await,
            [
                InputMessage::MouseButton {
                    button: MouseButton::Right,
                    down: false,
                    x: 640,
                    y: 360,
                },
                // Same variant, modifiers and character as the press, so the
                // host releases through the injection path that pressed it.
                InputMessage::KeyEventEx {
                    keycode: 46,
                    down: false,
                    modifiers: Modifiers::CTRL,
                    key_char: u32::from(b'c'),
                },
                InputMessage::KeyEvent {
                    keycode: 29,
                    down: false,
                    modifiers: Modifiers::SHIFT,
                },
            ]
        );
    }

    #[tokio::test]
    async fn input_that_was_not_forwarded_is_never_released() {
        let view_only = SessionTransportPolicy::from_project_policy_and_capabilities(
            None,
            SessionCapabilities {
                browser_input: false,
                ..SessionCapabilities::default()
            },
        );
        for (is_owner, policy) in [
            (false, SessionTransportPolicy::default()),
            (true, view_only),
        ] {
            let (to_host, mut host) = mpsc::channel(16);
            let mut link = HostInputLink::new(to_host);
            for frame in [key(30, true), button(MouseButton::Left, true, 1, 2)] {
                assert_eq!(link.forward(frame, is_owner, &policy).await, Ok(None));
            }
            drop(link);
            assert!(
                host.try_recv().is_err(),
                "a restricted viewer holds nothing"
            );
        }
    }

    #[tokio::test]
    async fn only_this_connections_own_input_is_released() {
        let (to_host, mut host) = mpsc::channel(16);
        let policy = SessionTransportPolicy::default();
        let mut first = HostInputLink::new(to_host.clone());
        let mut second = HostInputLink::new(to_host);
        first.forward(key(30, true), true, &policy).await.unwrap();
        second.forward(key(31, true), true, &policy).await.unwrap();
        assert_eq!(decoded(&mut host).len(), 2);

        drop(first);
        assert_eq!(
            decoded(&mut host),
            [InputMessage::KeyEvent {
                keycode: 30,
                down: false,
                modifiers: Modifiers::SHIFT,
            }],
            "the other connection still holds its key"
        );
        drop(second);
        assert_eq!(decoded(&mut host).len(), 1);
    }

    #[tokio::test]
    async fn held_set_is_bounded_and_keeps_the_most_recent_presses() {
        let extra = 10;
        let frames = (0..(MAX_HELD_INPUTS + extra) as u32)
            .map(|keycode| key(keycode, true))
            .collect();
        let released: Vec<u32> = releases_after(frames)
            .await
            .into_iter()
            .map(|message| match message {
                InputMessage::KeyEvent {
                    keycode,
                    down: false,
                    ..
                } => keycode,
                other => panic!("unexpected release {other:?}"),
            })
            .collect();
        let newest_first: Vec<u32> = (extra as u32..(MAX_HELD_INPUTS + extra) as u32)
            .rev()
            .collect();
        assert_eq!(released, newest_first);
    }

    #[tokio::test]
    async fn malformed_and_non_input_frames_are_not_tracked() {
        let mut short_key = key(30, true).payload.to_vec();
        short_key.pop();
        let mut long_key = key(30, true).payload.to_vec();
        long_key.push(0);
        let frames = vec![
            Frame::new(ChannelId::Input, short_key),
            Frame::new(ChannelId::Input, long_key),
            // Unknown mouse button 9.
            Frame::new(ChannelId::Input, vec![0x02, 9, 1, 0, 0, 0, 0]),
            Frame::new(ChannelId::Input, vec![]),
            // Same bytes as a key press, but not on the input channel.
            Frame::new(ChannelId::Control, key(30, true).payload),
        ];
        assert_eq!(releases_after(frames).await, []);
    }

    #[tokio::test]
    async fn aborted_ingress_task_still_releases_held_input() {
        let (to_host, mut host) = mpsc::channel(16);
        let (pressed, ready) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut link = HostInputLink::new(to_host);
            link.forward(key(30, true), true, &SessionTransportPolicy::default())
                .await
                .unwrap();
            pressed.send(()).unwrap();
            // Parked like the ingress loop on a silent stream.
            std::future::pending::<()>().await;
        });
        ready.await.unwrap();
        assert_eq!(decoded(&mut host).len(), 1);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(
            decoded(&mut host),
            [InputMessage::KeyEvent {
                keycode: 30,
                down: false,
                modifiers: Modifiers::SHIFT,
            }]
        );
    }

    #[tokio::test]
    async fn release_never_waits_for_a_full_or_closed_host_channel() {
        let policy = SessionTransportPolicy::default();
        let (to_host, mut host) = mpsc::channel(2);
        let mut link = HostInputLink::new(to_host);
        link.forward(key(30, true), true, &policy).await.unwrap();
        link.forward(key(31, true), true, &policy).await.unwrap();
        // The host is stalled: both slots are still occupied by the presses.
        drop(link);
        assert_eq!(
            decoded(&mut host).len(),
            2,
            "nothing was queued, nothing blocked"
        );

        let (to_host, mut host) = mpsc::channel(4);
        let mut link = HostInputLink::new(to_host);
        link.forward(key(30, true), true, &policy).await.unwrap();
        host.close();
        drop(link);
    }

    #[test]
    fn resolution_request_extracts_dimensions() {
        let frame = ControlMessage::ResolutionRequest {
            width: 1280,
            height: 720,
        }
        .to_frame();

        assert_eq!(resolution_request(&frame), Some((1280, 720)));
    }

    #[test]
    fn resolution_request_ignores_other_control_messages() {
        let frame = ControlMessage::Ping {
            seq: 1,
            timestamp_ms: 2,
        }
        .to_frame();

        assert_eq!(resolution_request(&frame), None);
    }

    #[test]
    fn viewer_visibility_is_read_only_from_its_control_message() {
        for hidden in [false, true] {
            let frame = ControlMessage::ViewerVisibility { hidden }.to_frame();
            assert_eq!(viewer_visibility(&frame), Some(Some(hidden)));
        }
        // Malformed: recognised, so that it is dropped, not forwarded.
        assert_eq!(
            viewer_visibility(&Frame::new(ChannelId::Control, vec![0x0D, 2])),
            Some(None)
        );
        assert_eq!(
            viewer_visibility(&Frame::new(ChannelId::Input, vec![0x0D, 1])),
            None
        );
        let ping = ControlMessage::Ping {
            seq: 1,
            timestamp_ms: 2,
        };
        assert_eq!(viewer_visibility(&ping.to_frame()), None);
    }

    #[test]
    fn resolution_request_ignores_non_control_frames() {
        let frame = Frame::new(ChannelId::Input, vec![0x01, 0x00, 0x05, 0x00, 0x07]);

        assert_eq!(resolution_request(&frame), None);
    }

    #[test]
    fn decoder_initialization_preserves_complete_coalesced_frames() {
        let first = ControlMessage::ResolutionRequest {
            width: 1280,
            height: 720,
        }
        .to_frame();
        let second = ControlMessage::Ping {
            seq: 1,
            timestamp_ms: 2,
        }
        .to_frame();

        let (decoder, ready) = initialize_decoder(vec![first.clone()], &second.encode()).unwrap();

        assert_eq!(ready.into_iter().collect::<Vec<_>>(), vec![first, second]);
        assert_eq!(decoder.pending_len(), 0);
    }

    #[test]
    fn decoder_initialization_preserves_partial_coalesced_frame() {
        let first = ControlMessage::ResolutionRequest {
            width: 1280,
            height: 720,
        }
        .to_frame();
        let second = ControlMessage::Ping {
            seq: 1,
            timestamp_ms: 2,
        }
        .to_frame();
        let second_wire = second.encode();

        let (mut decoder, ready) =
            initialize_decoder(vec![first.clone()], &second_wire[..6]).unwrap();

        assert_eq!(ready.into_iter().collect::<Vec<_>>(), vec![first]);
        assert_eq!(decoder.pending_len(), 6);
        decoder.push(&second_wire[6..]).unwrap();
        assert_eq!(decoder.next_frame().unwrap(), Some(second));
    }
}
