use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::RwLock;
use tokio::sync::{broadcast, mpsc, Mutex};

use bpane_protocol::frame::Frame;
use bpane_protocol::ControlMessage;

use crate::relay::Relay;
use crate::session_files::SessionFileRecorder;

mod membership;
mod policy;
mod presence;
mod pump;
mod refresh;
mod telemetry;
mod types;

pub(crate) use self::presence::is_picture_frame;
pub use self::presence::{PresenceCounts, ViewerPresence};
#[cfg(test)]
pub use self::telemetry::SessionConnectionTelemetry;
pub use self::telemetry::{SessionConnectionTelemetryRole, SessionTelemetrySnapshot};
pub use self::types::{
    BrowserClientRole, ClientHandle, ResizeResult, SessionTerminationReason, SubscribeError,
};

/// Broadcast channel capacity, in frames of any kind. A viewer whose task has
/// not taken this many is closed for a snapshot reconnect. It is not smaller
/// than a viewer's reliable queue, so that two unacknowledged GPU tile batches
/// (up to 1030 frames) written in one burst are judged by that queue's bound.
pub(crate) const BROADCAST_CAPACITY: usize = 2048;

/// Central fan-out/merge coordinator for a single host agent session.
///
/// Maintains exactly ONE connection to the host agent and broadcasts
/// all host-to-client frames to N subscribers. Client-to-host input
/// is naturally merged via cloned mpsc senders.
pub struct SessionHub {
    broadcast_tx: broadcast::Sender<Arc<Frame>>,
    to_agent: mpsc::Sender<Frame>,
    max_viewers: u32,
    exclusive_browser_owner: bool,
    gpu_single_viewer: bool,
    current_resolution: Arc<Mutex<(u16, u16)>>,
    connected_clients: Mutex<Vec<u64>>,
    client_roles: RwLock<HashMap<u64, BrowserClientRole>>,
    client_control_txs: Mutex<HashMap<u64, mpsc::Sender<ControlMessage>>>,
    client_termination_txs:
        Mutex<HashMap<u64, tokio::sync::oneshot::Sender<SessionTerminationReason>>>,
    client_counter: AtomicU64,
    client_count: AtomicU32,
    owner_id: AtomicU64,
    active: Arc<AtomicBool>,
    cached_session_ready: Arc<Mutex<Option<Arc<Frame>>>>,
    cached_keyframe: Arc<Mutex<Option<Vec<Arc<Frame>>>>>,
    cached_grid_config: Arc<Mutex<Option<Arc<Frame>>>>,
    /// When true, MCP automation is active for the session.
    mcp_is_owner: AtomicBool,
    /// When true, the MCP agent was the initial active connector and controls
    /// the session resolution until MCP ownership is cleared.
    mcp_controls_resolution: AtomicBool,
    /// Resolution seeded by the MCP agent when it controls resolution.
    mcp_resolution: Mutex<Option<(u16, u16)>>,
    joins_accepted: AtomicU64,
    joins_rejected_viewer_cap: AtomicU64,
    total_join_latency_ms: AtomicU64,
    last_join_latency_ms: AtomicU64,
    max_join_latency_ms: AtomicU64,
    full_refresh_requests: AtomicU64,
    full_refresh_tiles_requested: AtomicU64,
    last_full_refresh_tiles: AtomicU64,
    max_full_refresh_tiles: AtomicU64,
    egress_send_stream_lock_wait_us_total: AtomicU64,
    egress_send_stream_lock_wait_us_max: AtomicU64,
    egress_send_stream_lock_acquires_total: AtomicU64,
    egress_lagged_receives_total: AtomicU64,
    egress_lagged_frames_total: AtomicU64,
    /// What each viewer said about its page; see `presence.rs`.
    presence: presence::PresenceState,
    _relay_handle: tokio::task::JoinHandle<()>,
    _pump_handle: tokio::task::JoinHandle<()>,
}

impl SessionHub {
    /// Create a new hub by connecting to the host agent Unix socket.
    /// Spawns a pump task that reads from the agent and broadcasts to all subscribers.
    pub async fn new(
        agent_socket_path: &str,
        max_viewers: u32,
        exclusive_browser_owner: bool,
    ) -> anyhow::Result<Self> {
        Self::new_with_file_recorder(
            agent_socket_path,
            max_viewers,
            exclusive_browser_owner,
            None,
        )
        .await
    }

    pub async fn new_with_file_recorder(
        agent_socket_path: &str,
        max_viewers: u32,
        exclusive_browser_owner: bool,
        file_recorder: Option<SessionFileRecorder>,
    ) -> anyhow::Result<Self> {
        let relay = Relay::new(agent_socket_path.to_string());
        let (from_agent_rx, to_agent_tx, relay_handle) = relay.connect().await?;

        let (broadcast_tx, _) = broadcast::channel::<Arc<Frame>>(BROADCAST_CAPACITY);
        let current_resolution = Arc::new(Mutex::new((0u16, 0u16)));
        let cached_session_ready: Arc<Mutex<Option<Arc<Frame>>>> = Arc::new(Mutex::new(None));
        let cached_keyframe = Arc::new(Mutex::new(None));
        let cached_grid_config: Arc<Mutex<Option<Arc<Frame>>>> = Arc::new(Mutex::new(None));
        let active = Arc::new(AtomicBool::new(true));

        let pump_handle = pump::spawn(
            from_agent_rx,
            broadcast_tx.clone(),
            pump::PumpState {
                active: active.clone(),
                cached_grid_config: cached_grid_config.clone(),
                cached_keyframe: cached_keyframe.clone(),
                cached_session_ready: cached_session_ready.clone(),
                current_resolution: current_resolution.clone(),
            },
            file_recorder,
        );

        Ok(Self {
            broadcast_tx,
            to_agent: to_agent_tx,
            max_viewers,
            exclusive_browser_owner,
            current_resolution,
            gpu_single_viewer: std::env::var("BPANE_GPU_TAIL").as_deref() == Ok("1"),
            connected_clients: Mutex::new(Vec::new()),
            client_roles: RwLock::new(HashMap::new()),
            client_control_txs: Mutex::new(HashMap::new()),
            client_termination_txs: Mutex::new(HashMap::new()),
            client_counter: AtomicU64::new(0),
            client_count: AtomicU32::new(0),
            owner_id: AtomicU64::new(0),
            active,
            mcp_is_owner: AtomicBool::new(false),
            mcp_controls_resolution: AtomicBool::new(false),
            mcp_resolution: Mutex::new(None),
            cached_session_ready,
            cached_keyframe,
            cached_grid_config,
            joins_accepted: AtomicU64::new(0),
            joins_rejected_viewer_cap: AtomicU64::new(0),
            total_join_latency_ms: AtomicU64::new(0),
            last_join_latency_ms: AtomicU64::new(0),
            max_join_latency_ms: AtomicU64::new(0),
            full_refresh_requests: AtomicU64::new(0),
            full_refresh_tiles_requested: AtomicU64::new(0),
            last_full_refresh_tiles: AtomicU64::new(0),
            max_full_refresh_tiles: AtomicU64::new(0),
            egress_send_stream_lock_wait_us_total: AtomicU64::new(0),
            egress_send_stream_lock_wait_us_max: AtomicU64::new(0),
            egress_send_stream_lock_acquires_total: AtomicU64::new(0),
            egress_lagged_receives_total: AtomicU64::new(0),
            egress_lagged_frames_total: AtomicU64::new(0),
            presence: presence::PresenceState::default(),
            _relay_handle: relay_handle,
            _pump_handle: pump_handle,
        })
    }

    /// Subscribe a new client with an explicit runtime role.
    #[cfg(test)]
    pub async fn subscribe_with_role(
        &self,
        client_role: BrowserClientRole,
    ) -> Result<ClientHandle, SubscribeError> {
        membership::subscribe(self, client_role, false).await
    }

    /// Subscribe a client whose page may already be hidden (`hidden=1`).
    pub async fn subscribe_with_visibility(
        &self,
        client_role: BrowserClientRole,
        hidden: bool,
    ) -> Result<ClientHandle, SubscribeError> {
        membership::subscribe(self, client_role, hidden).await
    }

    /// Turns the hidden-viewer pause on or off for viewers that join later.
    pub fn set_hidden_viewer_pause(&self, enabled: bool) {
        presence::set_pause_enabled(self, enabled);
    }

    /// Whether hidden viewers get no picture and the host pauses without them.
    pub fn pauses_hidden_viewers(&self) -> bool {
        presence::pause_enabled(self)
    }

    /// A viewer said its page was hidden or shown again.
    pub async fn set_viewer_hidden(&self, client_id: u64, hidden: bool) {
        presence::set_viewer_hidden(self, client_id, hidden).await;
    }

    /// Connected viewers, and how many of them are visible or audible.
    pub fn presence_counts(&self) -> PresenceCounts {
        presence::counts(self)
    }

    #[cfg(test)]
    pub async fn subscribe(&self) -> Result<ClientHandle, SubscribeError> {
        self.subscribe_with_role(BrowserClientRole::Interactive)
            .await
    }

    /// Called when a client disconnects.
    pub async fn unsubscribe(&self, client_id: u64) {
        membership::unsubscribe(self, client_id).await;
    }

    pub async fn terminate_client(&self, client_id: u64, reason: SessionTerminationReason) -> bool {
        membership::terminate_client(self, client_id, reason).await
    }

    pub async fn terminate_all_clients(&self, reason: SessionTerminationReason) -> usize {
        membership::terminate_all_clients(self, reason).await
    }

    pub fn is_browser_owner(&self, client_id: u64) -> bool {
        policy::is_browser_owner(self, client_id)
    }

    /// Handle a resize request from a client.
    /// Only the owner's requests are forwarded to the host.
    /// Non-owner requests are denied and the current resolution is returned.
    pub async fn request_resize(&self, client_id: u64, width: u16, height: u16) -> ResizeResult {
        policy::request_resize(self, client_id, width, height).await
    }

    /// Get the current session resolution.
    pub async fn current_resolution(&self) -> (u16, u16) {
        *self.current_resolution.lock().await
    }

    /// Send CacheMiss for every tile in the grid to trigger a full refresh.
    /// The host will resend all tiles, which get broadcast to all subscribers.
    async fn request_full_refresh(&self) -> u64 {
        refresh::request_full_refresh(
            &self.cached_grid_config,
            &self.to_agent,
            self.gpu_single_viewer,
        )
        .await
    }

    /// Register MCP automation as active for this session.
    ///
    /// If no interactive browser client has joined yet, MCP seeds the initial
    /// resolution. Existing browser clients keep their current input and resize
    /// policy.
    pub async fn set_mcp_owner(&self, width: u16, height: u16) {
        policy::set_mcp_owner(self, width, height).await;
    }

    /// Remove MCP agent ownership. Next browser client to subscribe becomes owner.
    pub async fn clear_mcp_owner(&self) {
        policy::clear_mcp_owner(self).await;
    }

    /// Whether the MCP agent currently owns the session.
    pub fn mcp_is_owner(&self) -> bool {
        self.mcp_is_owner.load(Ordering::Relaxed)
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn client_count(&self) -> u32 {
        self.client_count.load(Ordering::Relaxed)
    }

    pub fn viewer_count(&self) -> u32 {
        policy::viewer_count(self)
    }

    pub fn recorder_count(&self) -> u32 {
        policy::recorder_count(self)
    }

    pub async fn telemetry_snapshot(&self) -> SessionTelemetrySnapshot {
        let resolution = self.current_resolution().await;
        telemetry::snapshot(self, resolution).await
    }

    fn record_join_latency(&self, elapsed: std::time::Duration) {
        telemetry::record_join_latency(self, elapsed);
    }

    fn record_refresh_burst(&self, tiles_requested: u64) {
        telemetry::record_refresh_burst(self, tiles_requested);
    }

    pub(crate) fn record_egress_send_stream_lock_wait(&self, elapsed: std::time::Duration) {
        telemetry::record_egress_send_stream_lock_wait(self, elapsed);
    }

    pub(crate) fn record_egress_lagged(&self, frames: u64) {
        telemetry::record_egress_lagged(self, frames);
    }
}

#[cfg(test)]
mod tests;
