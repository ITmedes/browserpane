//! Viewer-link benchmark, ignored by default; the wrapper's
//! `scripts/link-bench.sh` runs it under emulated delay, rate and loss.
//!
//! A synthetic host writes GPU-sized tile batches to a Unix socket one frame
//! per write, as the host's IPC task does, and keeps at most `window`
//! unacknowledged, as the capture worker does. Everything between that socket
//! and QUIC is the real gateway: relay, hub pump and broadcast, egress
//! dispatch and lanes, ingress and the configured QUIC link. A scripted viewer
//! (the same QUIC library standing in for the browser, with Chromium-like
//! receive windows) acknowledges each batch the moment its `BatchEnd` is
//! parsed, so the measured round trip excludes all decode and draw time.
//!
//! A small cursor update is written while the first batch of every page show
//! is being written, and once more while the link is idle; its one-way delay
//! is how long a latency-sensitive message waits behind bulk tile data.
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{Frame, FrameDecoder};
use bpane_protocol::{ControlMessage, CursorMessage, SessionFlags, TileMessage};
use bytes::Bytes;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;
use wtransport::quinn::TransportConfig;
use wtransport::{ClientConfig, Endpoint, Identity};

use super::bitrate::DatagramStats;
use super::bootstrap::{send_initial_frames, InitialFramesContext};
use super::egress::{spawn_agent_to_browser_task, EgressTaskContext};
use super::ingress::{spawn_browser_to_agent_task, IngressTaskContext};
use super::link::{CongestionController, QuicLinkSettings};
use super::negotiation::{negotiate_connection, ProtocolNegotiationConfig};
use super::policy::SessionTransportPolicy;
use super::session::Session;
use crate::metrics::GatewayMetrics;
use crate::session_control::SessionStore;
use crate::session_files::{SessionFileRecorder, SessionFileSource};
use crate::session_hub::BrowserClientRole;
use crate::session_registry::SessionRegistry;
use crate::workspaces::WorkspaceFileStore;

const EPOCH: u64 = 7;
const MAX_QOI_PAYLOAD: usize = 16_384;

#[derive(Clone, Debug)]
struct Params {
    label: String,
    shows: usize,
    batches: usize,
    tiles: usize,
    batch_bytes: usize,
    window: usize,
    gap: Duration,
    probe_after_tiles: usize,
    segmentation_offload: bool,
    urgent_stream: bool,
    link: QuicLinkSettings,
}

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

impl Params {
    fn from_env() -> Self {
        let congestion = match std::env::var("BPANE_LINK_BENCH_CONGESTION").as_deref() {
            Ok("bbr") => CongestionController::Bbr,
            Ok("new-reno") => CongestionController::NewReno,
            _ => CongestionController::Cubic,
        };
        let initial_window = std::env::var("BPANE_LINK_BENCH_INITIAL_WINDOW")
            .ok()
            .and_then(|value| value.parse().ok());
        let tiles = env_or("BPANE_LINK_BENCH_TILES", 510);
        Self {
            label: std::env::var("BPANE_LINK_BENCH_LABEL").unwrap_or_else(|_| "local".into()),
            shows: env_or("BPANE_LINK_BENCH_SHOWS", 12),
            batches: env_or("BPANE_LINK_BENCH_BATCHES", 3).max(1),
            tiles,
            // A 1920x1080 page show measured 2.4-2.6 MB in three batches.
            batch_bytes: env_or("BPANE_LINK_BENCH_BATCH_BYTES", 850_000),
            window: env_or("BPANE_LINK_BENCH_WINDOW", 2),
            gap: Duration::from_millis(env_or("BPANE_LINK_BENCH_GAP_MS", 400)),
            probe_after_tiles: env_or("BPANE_LINK_BENCH_PROBE_AFTER", tiles / 2),
            segmentation_offload: env_or("BPANE_LINK_BENCH_GSO", 1u8) != 0,
            urgent_stream: env_or("BPANE_LINK_BENCH_URGENT", 0u8) != 0,
            link: QuicLinkSettings {
                congestion,
                initial_window,
                ..Default::default()
            },
        }
    }
}

/// Deterministic generator; the benchmark must send the same bytes every run.
struct Lcg(u64);

impl Lcg {
    fn next_unit(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// One encoded GPU tile batch of `tiles` tiles, about `bytes` long: 65 % QOI
/// tiles of varied size, 25 % fills and 10 % cache hits, framed by
/// `GpuBegin` and `BatchEnd` as the capture worker frames them.
fn tile_batch(frame_seq: u32, tiles: usize, bytes: usize) -> Vec<Bytes> {
    let mut rng = Lcg(u64::from(frame_seq) * 7_919 + 17);
    let qoi_tiles = (0..tiles).filter(|tile| tile % 20 < 13).count().max(1);
    let average = bytes / qoi_tiles;
    let mut frames = vec![TileMessage::GpuBegin {
        epoch: EPOCH,
        frame_seq,
    }
    .to_frame()
    .encode()];
    for tile in 0..tiles {
        let (col, row) = ((tile % 30) as u16, (tile / 30) as u16);
        let message = match tile % 20 {
            0..=12 => {
                let size = (average as f64 * (0.25 + 1.5 * rng.next_unit())) as usize;
                TileMessage::Qoi {
                    col,
                    row,
                    hash: rng.0,
                    data: vec![(tile & 0xff) as u8; size.clamp(16, MAX_QOI_PAYLOAD)],
                }
            }
            13..=17 => TileMessage::Fill {
                col,
                row,
                rgba: rng.0 as u32,
            },
            _ => TileMessage::CacheHit {
                col,
                row,
                hash: rng.0,
            },
        };
        frames.push(message.to_frame().encode());
    }
    frames.push(TileMessage::BatchEnd { frame_seq }.to_frame().encode());
    frames
}

fn probe(id: u16) -> Bytes {
    Frame::new(
        ChannelId::Cursor,
        CursorMessage::CursorMove { x: id, y: 0 }.encode(),
    )
    .encode()
}

#[derive(Default, Debug)]
struct Record {
    show_ms: Vec<f64>,
    ack_from_begin_ms: Vec<f64>,
    ack_from_end_ms: Vec<f64>,
    busy_probe_sent: HashMap<u16, Instant>,
    idle_probe_sent: HashMap<u16, Instant>,
    probe_received: HashMap<u16, Instant>,
}

async fn synthetic_host(
    listener: UnixListener,
    params: Params,
    viewer_ready: oneshot::Receiver<()>,
    record: Arc<StdMutex<Record>>,
) -> anyhow::Result<()> {
    let (stream, _) = listener.accept().await?;
    let (mut reader, mut writer) = stream.into_split();
    let ready = ControlMessage::SessionReady {
        version: 1,
        flags: SessionFlags::empty(),
    }
    .to_frame()
    .encode();
    writer.write_all(&ready).await?;

    let (ack_tx, mut acks) = mpsc::unbounded_channel::<(u32, Instant)>();
    tokio::spawn(async move {
        let mut decoder = FrameDecoder::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let Ok(read) = reader.read(&mut buffer).await else {
                return;
            };
            if read == 0 || decoder.push(&buffer[..read]).is_err() {
                return;
            }
            while let Ok(Some(frame)) = decoder.next_frame() {
                if let Ok(TileMessage::GpuAck { frame_seq, .. }) =
                    TileMessage::decode(&frame.payload)
                {
                    let _ = ack_tx.send((frame_seq, Instant::now()));
                }
            }
        }
    });

    viewer_ready.await?;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut next_seq = 1u32;
    let mut probe_id = 0u16;
    for _ in 0..params.shows {
        let batches: Vec<_> = (0..params.batches)
            .map(|index| tile_batch(next_seq + index as u32, params.tiles, params.batch_bytes))
            .collect();
        let started = Instant::now();
        let mut in_flight: VecDeque<(u32, Instant, Instant)> = VecDeque::new();
        let mut last_ack = started;
        let settle = |in_flight: &mut VecDeque<(u32, Instant, Instant)>,
                      (seq, at): (u32, Instant)|
         -> anyhow::Result<Instant> {
            let (expected, begin, end) = in_flight
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("acknowledgement without a batch"))?;
            anyhow::ensure!(seq == expected, "acknowledged {seq}, expected {expected}");
            let mut record = record.lock().unwrap();
            record.ack_from_begin_ms.push(ms(at - begin));
            record.ack_from_end_ms.push(ms(at - end));
            Ok(at)
        };
        for (index, batch) in batches.iter().enumerate() {
            while in_flight.len() >= params.window {
                let ack = acks
                    .recv()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("acks ended"))?;
                last_ack = settle(&mut in_flight, ack)?;
            }
            let begin = Instant::now();
            for (frame_index, frame) in batch.iter().enumerate() {
                writer.write_all(frame).await?;
                if index == 0 && frame_index == params.probe_after_tiles {
                    probe_id += 1;
                    record
                        .lock()
                        .unwrap()
                        .busy_probe_sent
                        .insert(probe_id, Instant::now());
                    writer.write_all(&probe(probe_id)).await?;
                }
            }
            in_flight.push_back((next_seq, begin, Instant::now()));
            next_seq += 1;
        }
        while !in_flight.is_empty() {
            let ack = acks
                .recv()
                .await
                .ok_or_else(|| anyhow::anyhow!("acks ended"))?;
            last_ack = settle(&mut in_flight, ack)?;
        }
        record.lock().unwrap().show_ms.push(ms(last_ack - started));
        tokio::time::sleep(params.gap / 2).await;
        probe_id += 1;
        record
            .lock()
            .unwrap()
            .idle_probe_sent
            .insert(probe_id, Instant::now());
        writer.write_all(&probe(probe_id)).await?;
        tokio::time::sleep(params.gap / 2).await;
    }
    Ok(())
}

fn record_probe(frame: &Frame, record: &StdMutex<Record>) {
    if let Ok(CursorMessage::CursorMove { x, .. }) = CursorMessage::decode(&frame.payload) {
        record
            .lock()
            .unwrap()
            .probe_received
            .insert(x, Instant::now());
    }
}

/// Reads cursor probes from the gateway's urgent stream, when it opens one.
async fn urgent_reader(
    connection: wtransport::Connection,
    record: Arc<StdMutex<Record>>,
) -> anyhow::Result<()> {
    let mut recv = connection.accept_uni().await?;
    let mut decoder = FrameDecoder::new();
    let mut buffer = vec![0u8; 16 * 1024];
    while let Some(read) = recv.read(&mut buffer).await? {
        decoder.push(&buffer[..read])?;
        while let Some(frame) = decoder.next_frame()? {
            if frame.channel == ChannelId::Cursor {
                record_probe(&frame, &record);
            }
        }
    }
    Ok(())
}

async fn scripted_viewer(
    port: u16,
    certificate: wtransport::tls::Sha256Digest,
    segmentation_offload: bool,
    urgent_stream: bool,
    ready: oneshot::Sender<()>,
    record: Arc<StdMutex<Record>>,
) -> anyhow::Result<()> {
    let mut config = ClientConfig::builder()
        .with_bind_default()
        .with_server_certificate_hashes([certificate])
        .build();
    // Chromium's QUIC receive windows, not this library's 1.25 MB default.
    let mut transport = TransportConfig::default();
    transport
        .stream_receive_window(wtransport::quinn::VarInt::from_u32(6 * 1024 * 1024))
        .receive_window(wtransport::quinn::VarInt::from_u32(15 * 1024 * 1024))
        .enable_segmentation_offload(segmentation_offload);
    config
        .quic_config_mut()
        .transport_config(Arc::new(transport));
    let endpoint = Endpoint::client(config)?;
    let connection = endpoint
        .connect(format!("https://127.0.0.1:{port}/bench"))
        .await?;
    if urgent_stream {
        tokio::spawn(urgent_reader(connection.clone(), record.clone()));
    }
    let (mut send, mut recv) = connection.accept_bi().await?;
    // The viewer's first frame is its resize request (legacy profile).
    send.write_all(
        &ControlMessage::ResolutionRequest {
            width: 1920,
            height: 1080,
        }
        .to_frame()
        .encode(),
    )
    .await?;
    let _ = ready.send(());
    let mut decoder = FrameDecoder::new();
    let mut buffer = vec![0u8; 128 * 1024];
    let mut epoch = 0u64;
    loop {
        let Some(read) = recv.read(&mut buffer).await? else {
            return Ok(());
        };
        decoder.push(&buffer[..read])?;
        while let Some(frame) = decoder.next_frame()? {
            match (frame.channel, frame.payload.first().copied()) {
                (ChannelId::Tiles, Some(0x0D)) => {
                    if let Ok(TileMessage::GpuBegin { epoch: begun, .. }) =
                        TileMessage::decode(&frame.payload)
                    {
                        epoch = begun;
                    }
                }
                (ChannelId::Tiles, Some(0x06)) => {
                    let TileMessage::BatchEnd { frame_seq } = TileMessage::decode(&frame.payload)?
                    else {
                        continue;
                    };
                    let ack = TileMessage::GpuAck {
                        epoch,
                        frame_seq,
                        rejected: false,
                    };
                    send.write_all(&ack.to_frame().encode()).await?;
                }
                (ChannelId::Cursor, _) => record_probe(&frame, &record),
                _ => {}
            }
        }
    }
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn percentile(values: &[f64], quantile: f64) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let index = ((sorted.len() - 1) as f64 * quantile).round() as usize;
    sorted[index]
}

fn summary(values: &[f64]) -> String {
    format!(
        "{{\"n\":{},\"p50\":{:.1},\"p90\":{:.1},\"max\":{:.1}}}",
        values.len(),
        percentile(values, 0.5),
        percentile(values, 0.9),
        percentile(values, 1.0)
    )
}

/// CPU seconds of the threads whose name starts with `prefix` (Linux only).
fn thread_cpu_seconds(prefix: &str) -> Option<f64> {
    let tasks = std::fs::read_dir("/proc/self/task").ok()?;
    let ticks_per_second = 100.0; // USER_HZ on every supported Linux target
    let mut total = 0u64;
    for task in tasks.flatten() {
        let comm = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
        if !comm.starts_with(prefix) {
            continue;
        }
        let stat = std::fs::read_to_string(task.path().join("stat")).ok()?;
        let fields: Vec<&str> = stat.rsplit(')').next()?.split_whitespace().collect();
        total += fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?;
    }
    Some(total as f64 / ticks_per_second)
}

fn runtime(name: &str, workers: usize) -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .thread_name(name)
        .enable_all()
        .build()
        .unwrap()
}

#[test]
#[ignore = "benchmark; run through scripts/link-bench.sh"]
fn viewer_link_page_show_and_probe_latency() {
    let params = Params::from_env();
    params.link.validate().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("host.sock");
    let record = Arc::new(StdMutex::new(Record::default()));

    // Three runtimes so that host, gateway and viewer threads can be told apart.
    let host_runtime = runtime("bench-host", 1);
    let gateway_runtime = runtime("bench-gw", 2);
    let viewer_runtime = runtime("bench-viewer", 2);

    let listener = host_runtime
        .block_on(async { UnixListener::bind(&socket) })
        .unwrap();
    let (ready_tx, ready_rx) = oneshot::channel();
    let host = host_runtime.spawn(synthetic_host(
        listener,
        params.clone(),
        ready_rx,
        record.clone(),
    ));

    let identity = Identity::self_signed(["localhost", "127.0.0.1"]).unwrap();
    let certificate = identity.certificate_chain().as_slice()[0].hash();
    let mut transport = params.link.transport_config();
    transport.enable_segmentation_offload(params.segmentation_offload);
    let server_config =
        params
            .link
            .server_config_with("127.0.0.1:0".parse().unwrap(), identity, transport);
    let endpoint = gateway_runtime
        .block_on(async { Endpoint::server(server_config) })
        .unwrap();
    let port = endpoint.local_addr().unwrap().port();

    let socket_path = socket.to_str().unwrap().to_string();
    let workspace = directory.path().join("files");
    let (connection_tx, connection_rx) = std::sync::mpsc::channel();
    let urgent_stream = params.urgent_stream;
    let gateway = gateway_runtime.spawn(async move {
        let request = endpoint.accept().await.await?;
        let connection = request.accept().await?;
        let _ = connection_tx.send(connection.clone());
        let metrics = GatewayMetrics::default();
        let negotiated = negotiate_connection(
            &connection,
            &ProtocolNegotiationConfig {
                timeout: Duration::from_secs(3),
                legacy_compatibility: true,
            },
            &metrics,
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("negotiation refused"))?;
        let registry = Arc::new(SessionRegistry::new(10, false));
        let session_id = Uuid::now_v7();
        let (client, hub) = registry
            .join_with_role(
                session_id,
                &socket_path,
                BrowserClientRole::Interactive,
                false,
                false,
            )
            .await?;
        let policy = SessionTransportPolicy::default();
        send_initial_frames(
            &negotiated.send_stream,
            &client.initial_frames,
            InitialFramesContext {
                joined_as_owner: client.is_owner,
                initial_access_state: client.initial_access_state.clone(),
                policy: policy.clone(),
                protocol: negotiated.protocol.clone(),
                session_id: 1,
                client_id: client.client_id,
            },
        )
        .await?;
        let session = Arc::new(Session::new(1, Duration::from_secs(3600)));
        let egress = spawn_agent_to_browser_task(
            EgressTaskContext {
                session: session.clone(),
                hub: hub.clone(),
                session_id: 1,
                client_id: client.client_id,
                send_stream: negotiated.send_stream.clone(),
                connection: connection.clone(),
                dgram_stats: Arc::new(DatagramStats::new()),
                transport_policy: policy.clone(),
                protocol: negotiated.protocol.clone(),
                urgent_stream,
                // The scripted viewer reads plain tile commands only.
                tile_groups: false,
                presence: client.presence.clone(),
            },
            client.from_host,
        );
        let store = SessionStore::in_memory();
        let ingress = spawn_browser_to_agent_task(IngressTaskContext {
            session: session.clone(),
            hub,
            client_id: client.client_id,
            recv_stream: negotiated.recv_stream,
            initial_frames: negotiated.initial_client_frames,
            initial_bytes: negotiated.initial_client_bytes,
            to_host: client.to_host,
            file_recorder: SessionFileRecorder::new(
                session_id,
                SessionFileSource::BrowserUpload,
                store,
                Arc::new(WorkspaceFileStore::local_fs(workspace)),
            ),
            transport_policy: policy,
            protocol: negotiated.protocol,
        });
        let _ = tokio::join!(egress, ingress);
        anyhow::Ok(())
    });

    let viewer = viewer_runtime.spawn(scripted_viewer(
        port,
        certificate,
        params.segmentation_offload,
        params.urgent_stream,
        ready_tx,
        record.clone(),
    ));

    let cpu_before: Vec<_> = ["bench-host", "bench-gw", "bench-viewer"]
        .iter()
        .map(|prefix| thread_cpu_seconds(prefix))
        .collect();
    let wall = Instant::now();
    host_runtime
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(600), host)
                .await
                .expect("benchmark finished in time")
        })
        .unwrap()
        .unwrap();
    let elapsed = wall.elapsed();
    let cpu: Vec<String> = ["bench-host", "bench-gw", "bench-viewer"]
        .iter()
        .zip(cpu_before)
        .map(
            |(prefix, before)| match (thread_cpu_seconds(prefix), before) {
                (Some(after), Some(before)) => format!("{:.3}", after - before),
                _ => "null".into(),
            },
        )
        .collect();
    let connection = connection_rx.recv().unwrap();
    let stats = connection.quic_connection().stats();
    assert!(
        !gateway.is_finished() && !viewer.is_finished(),
        "link failed"
    );

    let record = record.lock().unwrap();
    let delays = |sent: &HashMap<u16, Instant>| -> Vec<f64> {
        sent.iter()
            .filter_map(|(id, at)| record.probe_received.get(id).map(|got| ms(*got - *at)))
            .collect()
    };
    let busy = delays(&record.busy_probe_sent);
    let idle = delays(&record.idle_probe_sent);
    assert_eq!(busy.len(), record.busy_probe_sent.len(), "busy probe lost");
    let shows = params.shows as f64;
    println!(
        "LINK_BENCH {{\"label\":\"{}\",\"congestion\":\"{:?}\",\"initial_window\":{},\
         \"urgent_stream\":{},\
         \"tiles\":{},\"batch_bytes\":{},\"window\":{},\"shows\":{},\"batches\":{},\
         \"show_ms\":{},\"ack_from_begin_ms\":{},\"ack_from_end_ms\":{},\
         \"busy_probe_ms\":{},\"idle_probe_ms\":{},\
         \"cpu_s_per_show\":{{\"host\":{},\"gateway\":{},\"viewer\":{}}},\"wall_s\":{:.2},\
         \"udp_tx\":{{\"datagrams\":{},\"ios\":{},\"bytes\":{}}},\
         \"path\":{{\"rtt_ms\":{:.1},\"cwnd\":{},\"lost_packets\":{},\"congestion_events\":{},\"mtu\":{}}}}}",
        params.label,
        params.link.congestion,
        params
            .link
            .initial_window
            .map_or("null".into(), |window| window.to_string()),
        params.urgent_stream,
        params.tiles,
        params.batch_bytes,
        params.window,
        params.shows,
        params.batches,
        summary(&record.show_ms),
        summary(&record.ack_from_begin_ms),
        summary(&record.ack_from_end_ms),
        summary(&busy),
        summary(&idle),
        per_show(&cpu[0], shows),
        per_show(&cpu[1], shows),
        per_show(&cpu[2], shows),
        elapsed.as_secs_f64(),
        stats.udp_tx.datagrams,
        stats.udp_tx.ios,
        stats.udp_tx.bytes,
        ms(stats.path.rtt),
        stats.path.cwnd,
        stats.path.lost_packets,
        stats.path.congestion_events,
        stats.path.current_mtu,
    );
    drop(record);
    gateway.abort();
    viewer.abort();
}

fn per_show(seconds: &str, shows: f64) -> String {
    seconds
        .parse::<f64>()
        .map_or("null".into(), |value| format!("{:.4}", value / shows))
}

#[test]
fn synthetic_batches_have_the_recorded_shape() {
    let batch = tile_batch(3, 510, 850_000);
    assert_eq!(batch.len(), 512, "GpuBegin, 510 tiles, BatchEnd");
    let bytes: usize = batch.iter().map(Bytes::len).sum();
    assert!((700_000..1_000_000).contains(&bytes), "{bytes}");
    assert_eq!(batch, tile_batch(3, 510, 850_000), "deterministic");
    for frame in &batch {
        let (frame, _) = Frame::decode(frame).unwrap();
        assert!(frame.payload.len() <= 16_428, "fits the GPU tail bound");
        TileMessage::decode(&frame.payload).unwrap();
    }
}
