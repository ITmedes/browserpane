//! QUIC settings of the viewer link. Every default is the transport library's
//! own, so a gateway started without these settings behaves as before.
use std::sync::Arc;
use std::time::Duration;

use wtransport::quinn::congestion::{BbrConfig, CubicConfig, NewRenoConfig};
use wtransport::quinn::TransportConfig;
use wtransport::{Identity, ServerConfig};

/// Keep-alive that holds an idle viewer's connection and NAT binding open.
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(3);
/// Ten packets of the smallest QUIC datagram, the library default for every
/// controller but BBR, which would otherwise start at 200 packets.
const MIN_INITIAL_WINDOW: u64 = 2 * 1200;
/// An initial window beyond this is a burst no shared link absorbs.
const MAX_INITIAL_WINDOW: u64 = 4 * 1024 * 1024;

/// Congestion controller of the gateway's sending side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum CongestionController {
    /// The library default: CUBIC, which backs off on every loss.
    #[default]
    Cubic,
    /// The library's experimental BBR: paces at the measured bottleneck rate
    /// and does not treat random loss as congestion.
    Bbr,
    /// NewReno, the conservative reference controller.
    NewReno,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuicLinkSettings {
    pub congestion: CongestionController,
    /// Initial congestion window in bytes; `None` keeps the controller's default.
    pub initial_window: Option<u64>,
    /// Send cursor and audio frames on a second, higher-priority stream to
    /// viewers that ask for one. Off keeps every frame on the main stream.
    pub urgent_stream: bool,
}

impl QuicLinkSettings {
    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(window) = self.initial_window {
            anyhow::ensure!(
                (MIN_INITIAL_WINDOW..=MAX_INITIAL_WINDOW).contains(&window),
                "QUIC initial window must be {MIN_INITIAL_WINDOW} to {MAX_INITIAL_WINDOW} bytes"
            );
        }
        Ok(())
    }

    pub fn transport_config(&self) -> TransportConfig {
        let mut transport = TransportConfig::default();
        transport.keep_alive_interval(Some(KEEP_ALIVE_INTERVAL));
        match self.congestion {
            // Without an explicit window CUBIC keeps the library's own factory.
            CongestionController::Cubic => {
                if let Some(window) = self.initial_window {
                    let mut cubic = CubicConfig::default();
                    cubic.initial_window(window);
                    transport.congestion_controller_factory(Arc::new(cubic));
                }
            }
            CongestionController::Bbr => {
                let mut bbr = BbrConfig::default();
                if let Some(window) = self.initial_window {
                    bbr.initial_window(window);
                }
                transport.congestion_controller_factory(Arc::new(bbr));
            }
            CongestionController::NewReno => {
                let mut reno = NewRenoConfig::default();
                if let Some(window) = self.initial_window {
                    reno.initial_window(window);
                }
                transport.congestion_controller_factory(Arc::new(reno));
            }
        }
        transport
    }

    pub fn server_config(
        &self,
        bind_addr: std::net::SocketAddr,
        identity: Identity,
    ) -> ServerConfig {
        self.server_config_with(bind_addr, identity, self.transport_config())
    }

    /// For benchmarks that change what the production link does not set.
    pub(super) fn server_config_with(
        &self,
        bind_addr: std::net::SocketAddr,
        identity: Identity,
        transport: TransportConfig,
    ) -> ServerConfig {
        ServerConfig::builder()
            .with_bind_address(bind_addr)
            .with_custom_transport(identity, transport)
            .build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_library_defaults_with_the_existing_keep_alive() {
        let settings = QuicLinkSettings::default();
        settings.validate().unwrap();
        let ours = format!("{:?}", settings.transport_config());
        let mut library = TransportConfig::default();
        library.keep_alive_interval(Some(Duration::from_secs(3)));
        assert_eq!(ours, format!("{library:?}"));
    }

    #[test]
    fn initial_window_is_bounded() {
        for window in [0, MIN_INITIAL_WINDOW - 1, MAX_INITIAL_WINDOW + 1] {
            let settings = QuicLinkSettings {
                initial_window: Some(window),
                ..Default::default()
            };
            assert!(settings.validate().is_err(), "{window}");
        }
        for window in [MIN_INITIAL_WINDOW, 64 * 1024, MAX_INITIAL_WINDOW] {
            let settings = QuicLinkSettings {
                congestion: CongestionController::Bbr,
                initial_window: Some(window),
                ..Default::default()
            };
            settings.validate().unwrap();
            settings.transport_config();
        }
    }
}
