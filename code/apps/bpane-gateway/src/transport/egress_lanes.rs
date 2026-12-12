//! Bounded delivery lanes. Slow reliable writes must not stop video datagrams.
//! All reliable bytes retain order; video waits for its preceding codec/IDR
//! writes, not unrelated tiles. Overflow fails the viewer closed, never drops
//! a dependent tile or a random H.264 delta and continues with corrupt history.
//! The optional urgent lane carries only frames nothing depends on; when it
//! overflows or its writer fails, those frames move to the main lane instead.
use bpane_protocol::frame::Frame;
use bytes::Bytes;
use std::{future::Future, sync::Arc};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot, watch, OwnedSemaphorePermit, Semaphore};

const BYTE_LIMIT: usize = 16 * 1024 * 1024 + 5; // one maximum legal wire frame
                                                // A GPU tile batch is at most 515 messages (510 tiles at 1920x1080 and its
                                                // framing), and the capture worker may have two unacknowledged at once. The
                                                // queue holds both with room for control messages; memory stays bounded by
                                                // BYTE_LIMIT, which counts queued and in-flight bytes whatever their number.
const GPU_TILE_BATCH_MESSAGES: usize = 515;
const RELIABLE_PACKETS: usize = 2048;
const _: () = assert!(RELIABLE_PACKETS >= 3 * GPU_TILE_BATCH_MESSAGES);
const VIDEO_PACKETS: usize = 256;
// Cursor and audio frames: small, paced by the host, never a burst of tiles.
const URGENT_PACKETS: usize = 256;
// Below this a frame stays one contiguous write: copying it is cheaper than a
// second stream write. At or above it the payload buffer is shared instead.
const SHARED_BODY_MIN_BYTES: usize = 1024;

/// The reliable wire bytes of one frame: `head` immediately followed by `body`.
/// Their concatenation is exactly `Frame::encode()`. For a large frame `body`
/// is the host frame's own payload buffer, shared by every viewer and never
/// copied here; `head` is then only the 5-byte frame header.
pub(super) struct WireFrame {
    pub head: Bytes,
    pub body: Bytes,
}

impl WireFrame {
    pub fn new(frame: &Frame) -> Self {
        if frame.payload.len() < SHARED_BODY_MIN_BYTES {
            return frame.encode().into();
        }
        Self {
            head: Bytes::copy_from_slice(&frame.encode_header()),
            body: frame.payload.clone(),
        }
    }

    /// Callers hold the stream lock across both parts so that no other writer
    /// can interleave bytes between a frame's header and its payload.
    pub async fn write_to<S>(&self, stream: &mut S) -> std::io::Result<()>
    where
        S: AsyncWrite + Unpin,
    {
        stream.write_all(&self.head).await?;
        if !self.body.is_empty() {
            stream.write_all(&self.body).await?;
        }
        Ok(())
    }
}

impl From<Bytes> for WireFrame {
    fn from(head: Bytes) -> Self {
        Self {
            head,
            body: Bytes::new(),
        }
    }
}

struct Packet {
    bytes: Bytes,
    body: Bytes,
    barrier: u64,
    video_sequence: u64,
    _permit: OwnedSemaphorePermit,
}

pub(super) struct EgressLanes {
    reliable: mpsc::Sender<Packet>,
    video: mpsc::Sender<Packet>,
    urgent: Option<UrgentSender>,
    budget: Arc<Semaphore>,
    barrier: u64,
    video_sequence: u64,
}

pub(super) struct ReliableLane {
    input: mpsc::Receiver<Packet>,
    completed: watch::Sender<u64>,
    video_sent: watch::Receiver<u64>,
    /// Stop at once, without the queued frames, when the queue is closed: an
    /// abandoned urgent lane must not deliver frames older than the ones the
    /// main lane has taken over. The main lane drains its queue.
    discard_when_closed: bool,
}

/// The queue side of an urgent lane. Dropping it closes the queue and
/// resolves [`UrgentLane::abandoned`].
struct UrgentSender {
    packets: mpsc::Sender<Packet>,
    _abandon: oneshot::Sender<()>,
}

/// The writer side of an urgent lane: its frames, and a signal that resolves
/// once [`EgressLanes`] has stopped queuing on it (it fell a full queue
/// behind, or egress ended), so that a writer stuck on a stream the viewer
/// does not read can give up instead of holding its frames.
pub(super) struct UrgentLane {
    pub lane: ReliableLane,
    pub abandoned: oneshot::Receiver<()>,
}

pub(super) struct VideoLane {
    input: mpsc::Receiver<Packet>,
    completed: watch::Receiver<u64>,
    sent: watch::Sender<u64>,
}

impl EgressLanes {
    pub fn new() -> (Self, ReliableLane, VideoLane) {
        let (reliable, reliable_rx) = mpsc::channel(RELIABLE_PACKETS);
        let (video, video_rx) = mpsc::channel(VIDEO_PACKETS);
        let (completed, completed_rx) = watch::channel(0);
        let (sent, video_sent) = watch::channel(0);
        (
            Self {
                reliable,
                video,
                urgent: None,
                budget: Arc::new(Semaphore::new(BYTE_LIMIT)),
                barrier: 0,
                video_sequence: 0,
            },
            ReliableLane {
                input: reliable_rx,
                completed,
                video_sent,
                discard_when_closed: false,
            },
            VideoLane {
                input: video_rx,
                completed: completed_rx,
                sent,
            },
        )
    }

    fn packet(&self, wire: WireFrame, barrier: u64) -> Result<Packet, ()> {
        let WireFrame { head: bytes, body } = wire;
        let count = bytes.len().checked_add(body.len()).ok_or(())?;
        let count = u32::try_from(count).map_err(|_| ())?;
        let permit = self
            .budget
            .clone()
            .try_acquire_many_owned(count)
            .map_err(|_| ())?;
        Ok(Packet {
            bytes,
            body,
            barrier,
            video_sequence: self.video_sequence,
            _permit: permit,
        })
    }

    pub fn reliable(&mut self, wire: impl Into<WireFrame>, video_key: bool) -> Result<(), ()> {
        let barrier = if video_key {
            self.barrier.checked_add(1).ok_or(())?
        } else {
            0
        };
        let packet = self.packet(wire.into(), barrier)?;
        self.reliable.try_send(packet).map_err(|_| ())?;
        if video_key {
            self.barrier = barrier;
        }
        Ok(())
    }

    /// A second reliable lane, for a stream of its own, that takes the frames
    /// given to [`Self::urgent`]. It shares the byte budget; its frames keep
    /// their order among themselves but not relative to the main lane.
    pub fn urgent_lane(&mut self) -> UrgentLane {
        let (packets, input) = mpsc::channel(URGENT_PACKETS);
        let (abandon, abandoned) = oneshot::channel();
        self.urgent = Some(UrgentSender {
            packets,
            _abandon: abandon,
        });
        let (completed, _) = watch::channel(0);
        let (_, video_sent) = watch::channel(0);
        UrgentLane {
            lane: ReliableLane {
                input,
                completed,
                video_sent,
                discard_when_closed: true,
            },
            abandoned,
        }
    }

    /// Queues a frame that depends on nothing in the main lane (cursor,
    /// audio) on the urgent lane, or on the main lane when there is none.
    /// An urgent lane that no longer takes frames, because its writer gave up
    /// or has fallen a full queue behind, is dropped for good: this frame and
    /// every later one go on the main lane, so the viewer keeps receiving
    /// them. Frames still queued on the dropped lane are lost.
    pub fn urgent(&mut self, wire: impl Into<WireFrame>) -> Result<(), ()> {
        let mut packet = self.packet(wire.into(), 0)?;
        if let Some(urgent) = &self.urgent {
            match urgent.packets.try_send(packet) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(back) | TrySendError::Closed(back)) => {
                    packet = back;
                    self.urgent = None;
                }
            }
        }
        self.reliable.try_send(packet).map_err(|_| ())
    }

    pub fn datagram(&mut self, bytes: Bytes) -> Result<(), ()> {
        let next = self.video_sequence.checked_add(1).ok_or(())?;
        let mut packet = self.packet(bytes.into(), self.barrier)?;
        packet.video_sequence = next;
        self.video.try_send(packet).map_err(|_| ())?;
        self.video_sequence = next;
        Ok(())
    }
}

impl ReliableLane {
    pub async fn run<F, W>(mut self, mut write: F) -> Result<(), ()>
    where
        F: FnMut(WireFrame) -> W,
        W: Future<Output = Result<(), ()>>,
    {
        while let Some(packet) = self.input.recv().await {
            if self.discard_when_closed && self.input.is_closed() {
                return Ok(());
            }
            // Codec transitions must not jump ahead of already queued older
            // deltas. Tiles remain independent; only video keys wait here.
            if packet.barrier != 0 {
                while *self.video_sent.borrow_and_update() < packet.video_sequence {
                    self.video_sent.changed().await.map_err(|_| ())?;
                }
            }
            write(WireFrame {
                head: packet.bytes,
                body: packet.body,
            })
            .await?;
            if packet.barrier != 0 {
                self.completed.send_replace(packet.barrier);
            }
            // The permit covers the in-flight write as well as queued bytes.
        }
        Ok(())
    }
}

impl VideoLane {
    pub async fn run<F>(mut self, mut send: F) -> Result<(), ()>
    where
        F: FnMut(&[u8]),
    {
        while let Some(packet) = self.input.recv().await {
            while *self.completed.borrow_and_update() < packet.barrier {
                self.completed.changed().await.map_err(|_| ())?;
            }
            send(&packet.bytes);
            self.sent.send_replace(packet.video_sequence);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "egress_lanes_tests.rs"]
mod tests;
