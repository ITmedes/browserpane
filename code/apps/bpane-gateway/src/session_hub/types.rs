use std::sync::Arc;

use bpane_protocol::frame::Frame;
use bpane_protocol::ControlMessage;
use tokio::sync::{broadcast, mpsc, oneshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserClientRole {
    Interactive,
    Recorder,
}

impl BrowserClientRole {
    pub fn allows_bitrate_feedback(self) -> bool {
        matches!(self, Self::Interactive)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscribeError {
    ViewerLimitReached { max_viewers: u32 },
}

impl std::fmt::Display for SubscribeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ViewerLimitReached { max_viewers } => {
                write!(f, "viewer limit reached (max {max_viewers})")
            }
        }
    }
}

impl std::error::Error for SubscribeError {}

/// Handle returned to each connecting client.
#[derive(Debug)]
pub struct ClientHandle {
    /// Broadcast receiver for host->client frames.
    pub from_host: broadcast::Receiver<Arc<Frame>>,
    /// Sender for client->host frames (cloned from hub).
    pub to_host: mpsc::Sender<Frame>,
    /// Unique client ID within this session.
    pub client_id: u64,
    /// Whether this client is the session owner (first to connect).
    /// In collaborative mode this stays `true` for interactive late joiners.
    pub is_owner: bool,
    /// Browser client role for policy and telemetry decisions.
    pub client_role: BrowserClientRole,
    /// Frames to send immediately on connect (cached SessionReady + last keyframe).
    pub initial_frames: Vec<Arc<Frame>>,
    /// Optional gateway-managed access state to send immediately on connect.
    pub initial_access_state: Option<ControlMessage>,
    /// Direct per-client gateway control updates (promotion, lock changes, etc.).
    pub control_rx: mpsc::Receiver<ControlMessage>,
    /// One-shot gateway termination signal for this live client transport.
    pub termination_rx: oneshot::Receiver<SessionTerminationReason>,
    /// What this viewer says about its page, shared with its transport tasks.
    pub presence: Arc<super::ViewerPresence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTerminationReason {
    SessionKilled,
    DisconnectedByOwner,
    DisconnectedAllByOwner,
}

impl SessionTerminationReason {
    pub fn close_reason_bytes(self) -> &'static [u8] {
        match self {
            Self::SessionKilled => b"session force killed by owner",
            Self::DisconnectedByOwner => b"session connection disconnected by owner",
            Self::DisconnectedAllByOwner => b"session connections disconnected by owner",
        }
    }

    pub fn transitions_to_idle(self) -> bool {
        match self {
            Self::SessionKilled => false,
            Self::DisconnectedByOwner | Self::DisconnectedAllByOwner => true,
        }
    }
}

/// Result of a resize request.
pub enum ResizeResult {
    /// Request was forwarded to the host agent.
    Applied,
    /// Resolution is locked by the owner — use these dimensions.
    Locked(u16, u16),
}
