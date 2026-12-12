//! A hidden viewer over a real loopback QUIC connection: with the hidden-
//! viewer pause it gets sound, pointer and control frames but no picture
//! until it is shown again; without it, everything as before.
use std::sync::Arc;
use std::time::Duration;

use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{Frame, FrameDecoder};
use bpane_protocol::{ControlMessage, CursorMessage, SessionFlags, TileMessage};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, Mutex};
use wtransport::{ClientConfig, Endpoint, Identity};

use super::super::bitrate::DatagramStats;
use super::super::link::QuicLinkSettings;
use super::super::negotiation::ConnectionProtocol;
use super::super::policy::SessionTransportPolicy;
use super::super::session::Session;
use super::{spawn_agent_to_browser_task, EgressTaskContext};
use crate::session_hub::{BrowserClientRole, SessionHub};

const WAIT: Duration = Duration::from_secs(10);

struct Viewer {
    host: mpsc::UnboundedSender<Frame>,
    /// Channels of the frames the viewer read on its stream, in order.
    read: mpsc::UnboundedReceiver<ChannelId>,
    hub: Arc<SessionHub>,
    client_id: u64,
    _keep: (
        tempfile::TempDir,
        Endpoint<wtransport::endpoint::endpoint_side::Server>,
        wtransport::Connection,
    ),
}

async fn synthetic_host(listener: UnixListener, mut frames: mpsc::UnboundedReceiver<Frame>) {
    let (stream, _) = listener.accept().await.unwrap();
    let (mut reader, mut writer) = stream.into_split();
    tokio::spawn(async move {
        let mut sink = vec![0u8; 16 * 1024];
        while matches!(reader.read(&mut sink).await, Ok(read) if read > 0) {}
    });
    let ready = ControlMessage::SessionReady {
        version: 1,
        flags: SessionFlags::empty(),
    };
    writer.write_all(&ready.to_frame().encode()).await.unwrap();
    while let Some(frame) = frames.recv().await {
        if writer.write_all(&frame.encode()).await.is_err() {
            return;
        }
    }
}

async fn viewer(pause: bool, hidden: bool) -> Viewer {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("host.sock");
    let (host, frames) = mpsc::unbounded_channel();
    tokio::spawn(synthetic_host(UnixListener::bind(&socket).unwrap(), frames));
    let hub = Arc::new(
        SessionHub::new(socket.to_str().unwrap(), 4, false)
            .await
            .unwrap(),
    );
    hub.set_hidden_viewer_pause(pause);
    let client = hub
        .subscribe_with_visibility(BrowserClientRole::Interactive, hidden)
        .await
        .unwrap();

    let identity = Identity::self_signed(["localhost", "127.0.0.1"]).unwrap();
    let certificate = identity.certificate_chain().as_slice()[0].hash();
    let server = Endpoint::server(
        QuicLinkSettings::default().server_config("127.0.0.1:0".parse().unwrap(), identity),
    )
    .unwrap();
    let port = server.local_addr().unwrap().port();
    let config = ClientConfig::builder()
        .with_bind_default()
        .with_server_certificate_hashes([certificate])
        .build();
    let viewer_endpoint = Endpoint::client(config).unwrap();
    let (viewer, gateway) = tokio::join!(
        async {
            viewer_endpoint
                .connect(format!("https://127.0.0.1:{port}/"))
                .await
                .unwrap()
        },
        async { server.accept().await.await.unwrap().accept().await.unwrap() },
    );
    let (main, _) = gateway.open_bi().await.unwrap().await.unwrap();
    let session = Arc::new(Session::new(1, Duration::from_secs(3600)));
    let client_id = client.client_id;
    spawn_agent_to_browser_task(
        EgressTaskContext {
            session,
            hub: hub.clone(),
            session_id: 1,
            client_id,
            send_stream: Arc::new(Mutex::new(main)),
            connection: gateway,
            dgram_stats: Arc::new(DatagramStats::new()),
            transport_policy: SessionTransportPolicy::default(),
            protocol: ConnectionProtocol::Legacy,
            urgent_stream: false,
            tile_groups: false,
            presence: client.presence.clone(),
        },
        client.from_host,
    );
    let (channels, read) = mpsc::unbounded_channel();
    let reader = viewer.clone();
    tokio::spawn(async move {
        let (_, mut main) = reader.accept_bi().await.unwrap();
        let mut decoder = FrameDecoder::new();
        let mut buffer = vec![0u8; 16 * 1024];
        while let Ok(Some(count)) = main.read(&mut buffer).await {
            decoder.push(&buffer[..count]).unwrap();
            while let Some(frame) = decoder.next_frame().unwrap() {
                let _ = channels.send(frame.channel);
            }
        }
    });
    Viewer {
        host,
        read,
        hub,
        client_id,
        _keep: (directory, server, viewer),
    }
}

/// One frame of each kind; the cursor move last, as a marker.
fn burst(host: &mpsc::UnboundedSender<Frame>) {
    let tile = TileMessage::Fill {
        col: 0,
        row: 0,
        rgba: 0xFF00_0000,
    };
    host.send(tile.to_frame()).unwrap();
    // A video keyframe (byte 8 set) travels on the reliable stream.
    host.send(Frame::new(ChannelId::Video, vec![1u8; 32]))
        .unwrap();
    host.send(Frame::new(ChannelId::AudioOut, vec![0u8; 24]))
        .unwrap();
    let marker = CursorMessage::CursorMove { x: 1, y: 2 };
    host.send(Frame::new(ChannelId::Cursor, marker.encode()))
        .unwrap();
}

/// Channels read up to and including the next cursor frame.
async fn until_cursor(read: &mut mpsc::UnboundedReceiver<ChannelId>) -> Vec<ChannelId> {
    tokio::time::timeout(WAIT, async {
        let mut channels = Vec::new();
        while let Some(channel) = read.recv().await {
            if channel == ChannelId::Control {
                continue; // SessionReady and the like
            }
            channels.push(channel);
            if channel == ChannelId::Cursor {
                return channels;
            }
        }
        panic!("the viewer's stream ended");
    })
    .await
    .expect("the cursor frame arrives")
}

#[tokio::test]
async fn a_hidden_viewer_gets_sound_and_pointer_but_no_picture_until_shown() {
    let mut viewer = viewer(true, true).await;
    burst(&viewer.host);
    assert_eq!(
        until_cursor(&mut viewer.read).await,
        [ChannelId::AudioOut, ChannelId::Cursor]
    );
    viewer.hub.set_viewer_hidden(viewer.client_id, false).await;
    burst(&viewer.host);
    assert_eq!(
        until_cursor(&mut viewer.read).await,
        [
            ChannelId::Tiles,
            ChannelId::Video,
            ChannelId::AudioOut,
            ChannelId::Cursor
        ]
    );
    assert_eq!(viewer.hub.presence_counts().present, 1);
}

#[tokio::test]
async fn without_the_pause_a_hidden_viewer_gets_everything() {
    let mut viewer = viewer(false, true).await;
    burst(&viewer.host);
    assert_eq!(
        until_cursor(&mut viewer.read).await,
        [
            ChannelId::Tiles,
            ChannelId::Video,
            ChannelId::AudioOut,
            ChannelId::Cursor
        ]
    );
    // Sound was queued for it: hidden but audible counts as present.
    assert_eq!(viewer.hub.presence_counts().present, 1);
}
