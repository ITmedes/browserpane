use std::path::PathBuf;

use clap::Args;

#[derive(Args, Debug, Clone)]
pub struct GatewayConfig {
    /// TLS certificate file (PEM).
    #[arg(long)]
    pub cert: Option<PathBuf>,

    /// TLS private key file (PEM).
    #[arg(long)]
    pub key: Option<PathBuf>,

    /// Port to listen on for WebTransport connections.
    #[arg(long, default_value_t = 4433)]
    pub port: u16,

    /// Bind address.
    #[arg(long, default_value = "0.0.0.0")]
    pub bind: String,

    /// Port to listen on for the HTTP API (MCP bridge communication).
    #[arg(long, default_value_t = 8932)]
    pub api_port: u16,

    /// HTTP API bind address; defaults to --bind for backward compatibility.
    #[arg(long)]
    pub api_bind: Option<String>,

    /// Public browser-facing gateway URL returned in session connect metadata.
    #[arg(long, default_value = "https://localhost:4433")]
    pub public_gateway_url: String,

    /// Session heartbeat timeout in seconds.
    #[arg(long, default_value_t = 15)]
    pub heartbeat_timeout_secs: u64,

    /// Maximum time allowed for protocol negotiation after opening the
    /// reliable browser stream.
    #[arg(long = "protocol-handshake-timeout-ms", default_value_t = 3_000)]
    pub protocol_handshake_timeout_ms: u64,

    /// Permit the checked current pre-negotiation browser profile during the
    /// initial gateway-first protocol-v1 rollout.
    #[arg(
        long = "protocol-legacy-compatibility",
        action = clap::ArgAction::Set,
        default_value_t = true
    )]
    pub protocol_legacy_compatibility: bool,

    /// Congestion controller of the viewer link's sending side (QUIC).
    /// `cubic` is the transport library's default; `bbr` is its experimental
    /// BBR, which does not back off on random loss.
    #[arg(
        long = "quic-congestion",
        env = "BPANE_GATEWAY_QUIC_CONGESTION",
        value_enum,
        default_value_t = crate::transport::CongestionController::Cubic
    )]
    pub quic_congestion: crate::transport::CongestionController,

    /// Initial QUIC congestion window in bytes (2400 to 4194304). Unset keeps
    /// the controller's default: 12000 for cubic and new-reno, 240000 for bbr.
    #[arg(
        long = "quic-initial-window",
        env = "BPANE_GATEWAY_QUIC_INITIAL_WINDOW"
    )]
    pub quic_initial_window: Option<u64>,

    /// Send cursor and audio frames on a second QUIC stream with a higher
    /// send priority to viewers that ask for one, so that they do not wait
    /// behind queued tile bytes or a lost packet of the main stream. Off by
    /// default: every frame shares the main stream, as before.
    #[arg(
        long = "quic-urgent-stream",
        env = "BPANE_GATEWAY_QUIC_URGENT_STREAM",
        action = clap::ArgAction::Set,
        value_parser = clap::builder::BoolishValueParser::new(),
        default_value_t = false
    )]
    pub quic_urgent_stream: bool,

    /// Send no tile or video frames to a viewer whose page says it is hidden,
    /// tell the host to stop capturing while no connected viewer can see the
    /// picture, and let a hidden viewer's QUIC connection, not the heartbeat
    /// timeout, decide whether it is still there. Sound, pointer and input
    /// are unaffected; a viewer shown again gets a full refresh. Off by
    /// default: a hidden viewer gets everything, as before.
    #[arg(
        long = "pause-hidden-viewers",
        env = "BPANE_GATEWAY_PAUSE_HIDDEN_VIEWERS",
        action = clap::ArgAction::Set,
        value_parser = clap::builder::BoolishValueParser::new(),
        default_value_t = false
    )]
    pub pause_hidden_viewers: bool,

    /// Maximum number of non-owner browser viewers allowed in a shared session.
    #[arg(long, default_value_t = 10)]
    pub max_viewers: u32,

    /// When enabled, the first browser client owns the session and later
    /// browser clients join as restricted viewers.
    #[arg(long, default_value_t = false)]
    pub exclusive_browser_owner: bool,

    /// Internal MCP bridge control-session endpoint used by the gateway proxy.
    #[arg(long = "mcp-bridge-control-url")]
    pub mcp_bridge_control_url: Option<String>,

    /// Bearer token used by the gateway when calling the MCP bridge control endpoint.
    #[arg(long = "mcp-bridge-control-token")]
    pub mcp_bridge_control_token: Option<String>,

    /// File containing the bearer token used for MCP bridge control.
    #[arg(
        long = "mcp-bridge-control-token-file",
        conflicts_with = "mcp_bridge_control_token"
    )]
    pub mcp_bridge_control_token_file: Option<PathBuf>,

    /// Timeout for gateway-to-MCP-bridge control calls.
    #[arg(long = "mcp-bridge-control-timeout-secs", default_value_t = 5)]
    pub mcp_bridge_control_timeout_secs: u64,

    /// Maximum duration of one dependency readiness check.
    #[arg(long = "readiness-check-timeout-secs", default_value_t = 3)]
    pub readiness_check_timeout_secs: u64,

    /// Maximum duration allowed for active work to drain during shutdown.
    #[arg(long = "shutdown-drain-timeout-secs", default_value_t = 15)]
    pub shutdown_drain_timeout_secs: u64,

    /// Time to advertise not-ready before closing the HTTP listener.
    #[arg(long = "shutdown-readiness-grace-secs", default_value_t = 2)]
    pub shutdown_readiness_grace_secs: u64,

    /// Maximum compressed size of one browser-context import request.
    #[arg(
        long = "browser-context-import-max-archive-bytes",
        default_value_t = 536_870_912
    )]
    pub browser_context_import_max_archive_bytes: u64,

    /// Maximum compressed size of profile.tar.gz inside an import archive.
    #[arg(
        long = "browser-context-import-max-profile-archive-bytes",
        default_value_t = 536_870_912
    )]
    pub browser_context_import_max_profile_archive_bytes: u64,

    /// Maximum uncompressed tar stream size accepted from profile.tar.gz.
    #[arg(
        long = "browser-context-import-max-profile-uncompressed-bytes",
        default_value_t = 2_147_483_648
    )]
    pub browser_context_import_max_profile_uncompressed_bytes: u64,

    /// Maximum number of tar entries accepted from profile.tar.gz.
    #[arg(
        long = "browser-context-import-max-profile-entries",
        default_value_t = 100_000
    )]
    pub browser_context_import_max_profile_entries: usize,

    /// Maximum number of browser-context imports admitted concurrently.
    #[arg(long = "browser-context-import-max-concurrent", default_value_t = 2)]
    pub browser_context_import_max_concurrent: usize,
}
