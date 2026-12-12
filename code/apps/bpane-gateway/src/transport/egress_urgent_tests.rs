//! The urgent stream over a real loopback QUIC connection: whatever the viewer
//! does with it, cursor and audio frames keep arriving and the viewer's
//! egress keeps running.
use std::sync::Arc;
use std::time::Duration;

use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{Frame, FrameDecoder};
use bpane_protocol::{ControlMessage, CursorMessage, SessionFlags};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;
use wtransport::quinn::TransportConfig;
use wtransport::{ClientConfig, Connection, Endpoint, Identity, RecvStream, VarInt};

use super::super::bitrate::DatagramStats;
use super::super::link::QuicLinkSettings;
use super::super::negotiation::ConnectionProtocol;
use super::super::policy::SessionTransportPolicy;
use super::super::session::Session;
use super::{spawn_agent_to_browser_task, EgressTaskContext};
use crate::session_hub::SessionHub;

const WAIT: Duration = Duration::from_secs(10);

/// One viewer of a synthetic host, with the gateway's egress task running.
struct Harness {
    /// Encoded frames for the host to send.
    host: mpsc::UnboundedSender<Vec<u8>>,
    viewer: Connection,
    /// Cursor ids the viewer read on the main stream.
    main_cursors: mpsc::UnboundedReceiver<u16>,
    session: Arc<Session>,
    egress: JoinHandle<Option<bpane_protocol::frame::ProtocolFailure>>,
    _keep: (
        tempfile::TempDir,
        Endpoint<wtransport::endpoint::endpoint_side::Server>,
        Arc<SessionHub>,
    ),
}

fn cursor(id: u16) -> Vec<u8> {
    Frame::new(
        ChannelId::Cursor,
        CursorMessage::CursorMove { x: id, y: 0 }.encode(),
    )
    .encode()
    .to_vec()
}

fn cursor_ids(decoder: &mut FrameDecoder, bytes: &[u8]) -> Vec<u16> {
    decoder.push(bytes).unwrap();
    let mut ids = Vec::new();
    while let Some(frame) = decoder.next_frame().unwrap() {
        if frame.channel == ChannelId::Cursor {
            if let Ok(CursorMessage::CursorMove { x, .. }) = CursorMessage::decode(&frame.payload) {
                ids.push(x);
            }
        }
    }
    ids
}

async fn synthetic_host(listener: UnixListener, mut frames: mpsc::UnboundedReceiver<Vec<u8>>) {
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
        if writer.write_all(&frame).await.is_err() {
            return;
        }
    }
}

/// `stream_window`: the viewer's per-stream receive window, to make a stream
/// it does not read block the gateway's writes quickly.
async fn harness(stream_window: Option<u32>) -> Harness {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("host.sock");
    let (host, frames) = mpsc::unbounded_channel();
    tokio::spawn(synthetic_host(UnixListener::bind(&socket).unwrap(), frames));
    let hub = Arc::new(
        SessionHub::new(socket.to_str().unwrap(), 4, false)
            .await
            .unwrap(),
    );
    let client = hub.subscribe().await.unwrap();

    let identity = Identity::self_signed(["localhost", "127.0.0.1"]).unwrap();
    let certificate = identity.certificate_chain().as_slice()[0].hash();
    let server = Endpoint::server(
        QuicLinkSettings::default().server_config("127.0.0.1:0".parse().unwrap(), identity),
    )
    .unwrap();
    let port = server.local_addr().unwrap().port();
    let mut config = ClientConfig::builder()
        .with_bind_default()
        .with_server_certificate_hashes([certificate])
        .build();
    if let Some(window) = stream_window {
        let mut transport = TransportConfig::default();
        transport.stream_receive_window(window.into());
        config
            .quic_config_mut()
            .transport_config(Arc::new(transport));
    }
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
    let egress = spawn_agent_to_browser_task(
        EgressTaskContext {
            session: session.clone(),
            hub: hub.clone(),
            session_id: 1,
            client_id: client.client_id,
            send_stream: Arc::new(Mutex::new(main)),
            connection: gateway,
            dgram_stats: Arc::new(DatagramStats::new()),
            transport_policy: SessionTransportPolicy::default(),
            protocol: ConnectionProtocol::Legacy,
            urgent_stream: true,
            tile_groups: false,
            presence: client.presence.clone(),
        },
        client.from_host,
    );

    let (cursors, main_cursors) = mpsc::unbounded_channel();
    let main_viewer = viewer.clone();
    tokio::spawn(async move {
        let (_, mut main) = main_viewer.accept_bi().await.unwrap();
        let mut decoder = FrameDecoder::new();
        let mut buffer = vec![0u8; 16 * 1024];
        while let Ok(Some(read)) = main.read(&mut buffer).await {
            for id in cursor_ids(&mut decoder, &buffer[..read]) {
                let _ = cursors.send(id);
            }
        }
    });
    Harness {
        host,
        viewer,
        main_cursors,
        session,
        egress,
        _keep: (directory, server, hub),
    }
}

impl Harness {
    /// Has the host send cursor moves, from `first` on, until the viewer reads
    /// one on the main stream; returns that id.
    async fn cursor_on_main_stream(&mut self, first: u16, burst: u16) -> u16 {
        let mut next = first;
        tokio::time::timeout(WAIT, async {
            loop {
                for _ in 0..burst {
                    let _ = self.host.send(cursor(next));
                    next += 1;
                }
                tokio::select! {
                    id = self.main_cursors.recv() => {
                        return id.expect("the main stream ended: the gateway stopped serving this viewer");
                    }
                    _ = tokio::time::sleep(Duration::from_millis(5)) => {}
                }
            }
        })
        .await
        .expect("cursor frames reach the viewer on the main stream")
    }

    fn assert_viewer_still_served(&self) {
        assert!(self.session.is_active(), "the session was not closed");
        assert!(!self.egress.is_finished(), "egress still runs");
    }
}

async fn read_cursor(urgent: &mut RecvStream, decoder: &mut FrameDecoder) -> Vec<u16> {
    let mut buffer = vec![0u8; 1024];
    let read = urgent.read(&mut buffer).await.unwrap().unwrap();
    cursor_ids(decoder, &buffer[..read])
}

#[tokio::test]
async fn cursor_frames_use_the_urgent_stream_while_the_viewer_reads_it() {
    let mut harness = harness(None).await;
    let mut urgent = harness.viewer.accept_uni().await.unwrap();
    harness.host.send(cursor(1)).unwrap();
    let mut decoder = FrameDecoder::new();
    let ids = tokio::time::timeout(WAIT, read_cursor(&mut urgent, &mut decoder))
        .await
        .unwrap();
    assert_eq!(ids, [1]);
    assert!(harness.main_cursors.try_recv().is_err());
    harness.assert_viewer_still_served();
}

#[tokio::test]
async fn a_viewer_that_stops_the_urgent_stream_mid_session_gets_cursor_frames_on_the_main_stream() {
    let mut harness = harness(None).await;
    let mut urgent = harness.viewer.accept_uni().await.unwrap();
    harness.host.send(cursor(1)).unwrap();
    let mut decoder = FrameDecoder::new();
    let ids = tokio::time::timeout(WAIT, read_cursor(&mut urgent, &mut decoder))
        .await
        .unwrap();
    assert_eq!(ids, [1]);
    // STOP_SENDING: the gateway's next urgent write fails.
    urgent.stop(VarInt::from_u32(7));
    harness.cursor_on_main_stream(2, 1).await;
    harness.assert_viewer_still_served();
}

#[tokio::test]
async fn a_viewer_that_drops_the_urgent_stream_unread_gets_cursor_frames_on_the_main_stream() {
    let mut harness = harness(None).await;
    // As a page whose stream object is collected without being read.
    drop(harness.viewer.accept_uni().await.unwrap());
    harness.cursor_on_main_stream(1, 1).await;
    harness.assert_viewer_still_served();
}

#[tokio::test]
async fn a_viewer_that_never_reads_the_urgent_stream_gets_cursor_frames_on_the_main_stream() {
    let mut harness = harness(Some(1000)).await;
    // Accepted and kept, but never read: the stream's credit runs out, the
    // gateway's writes block and the urgent queue fills up.
    let mut urgent = harness.viewer.accept_uni().await.unwrap();
    harness.cursor_on_main_stream(1, 20).await;
    harness.assert_viewer_still_served();
    // The stuck writer gave up and reset the stream rather than leave it open.
    let reset = tokio::time::timeout(WAIT, async {
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            match urgent.read(&mut buffer).await {
                Ok(Some(_)) => continue,
                other => return other,
            }
        }
    })
    .await
    .expect("the urgent stream ends");
    assert!(reset.is_err(), "{reset:?}");
}
