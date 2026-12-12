//! Opt-in encoded-byte bridge. No pixel capture, hashing or encoding in Rust.
//! The display-side worker owns both leases and releases them on EOF/termination.
use crate::cdp_video::PageHintState;
use anyhow::{bail, ensure, Context};
use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{Frame, Message, MAX_TILE_GROUP_COMMANDS};
use bpane_protocol::{ControlMessage, TileMessage};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

pub fn enabled() -> anyhow::Result<bool> {
    match std::env::var("BPANE_GPU_TAIL").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("0") => Ok(false),
        Ok("1") => Ok(true),
        _ => bail!("BPANE_GPU_TAIL must be 0 or 1"),
    }
}

pub fn start(
    from_gateway: mpsc::Receiver<Frame>,
    tiles: mpsc::Sender<Frame>,
    video_hints: Option<Arc<Mutex<PageHintState>>>,
    width: u32,
    height: u32,
) -> (
    mpsc::Receiver<Frame>,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let (tx, rx) = mpsc::channel(32);
    let task = tokio::spawn(async move {
        let stream = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::UnixStream::connect("/tmp/.X11-unix/bpane-gpu-tail.sock"),
        )
        .await?
        .context("connect GPU tail")?;
        ensure!(
            stream.peer_cred()?.uid() == 10000,
            "unexpected GPU worker UID"
        );
        let (output, input) = stream.into_split();
        // With BPANE_TILE_GROUP a run of draw commands is held until the
        // command that ends it and leaves in a compressed group
        // (tiles::group). With `zstd` a dense tile ends the run and leaves
        // at once, as it is: photographs gain least from a group and would
        // cost its compression here and its expansion in the viewer.
        let video = Arc::new(crate::gpu_video::TailVideo::from_env());
        let grouper = match crate::config::tile_group_from_env() {
            crate::config::TileGroup::Off => None,
            crate::config::TileGroup::Zstd => {
                crate::tiles::group::TileGrouper::leaving_dense_tiles()
            }
            crate::config::TileGroup::ZstdAll => crate::tiles::group::TileGrouper::new(),
        };
        let hints = video_hints.map(|shared| (shared, video.clone()));
        let result = tokio::select! {
            result = receive(output, tiles, grouper, video.clone()) => result,
            result = route(from_gateway, tx, input, hints, width, height) => result,
        };
        // The rest of the last minute, at the end of the session.
        let size = (width.clamp(32, 1920) as u16, height.clamp(32, 1080) as u16);
        if let Some(line) = video.report(video.screen().unwrap_or(size)) {
            tracing::warn!(target: "bpane_video_stats", "{line} closing=true");
        }
        result
    });
    (rx, task)
}

async fn receive(
    mut output: tokio::net::unix::OwnedReadHalf,
    tiles: mpsc::Sender<Frame>,
    mut grouper: Option<crate::tiles::group::TileGrouper>,
    video_out: Arc<crate::gpu_video::TailVideo>,
) -> anyhow::Result<()> {
    let mut state = crate::gpu_output::GpuOutput::default();
    let mut video_id = 0u32;
    let mut held: Vec<Frame> = Vec::new();
    loop {
        let mut header = [0; 5];
        output
            .read_exact(&mut header)
            .await
            .context("GPU worker closed")?;
        let length = u32::from_le_bytes(header[1..5].try_into()?) as usize;
        if header[0] == 0x80 {
            state.video_header(length)?;
            let mut bytes = vec![0; length];
            tokio::time::timeout(Duration::from_secs(5), output.read_exact(&mut bytes)).await??;
            let video = crate::gpu_video::EncodedVideo::parse(&bytes)?;
            state.video(video.tile)?;
            video_out.count_access_unit(length);
            video.forward(&mut video_id, &tiles).await?;
            continue;
        }
        ensure!(
            header[0] == 11 && (1..=16428).contains(&length),
            "invalid GPU output frame"
        );
        let mut payload = vec![0; length];
        tokio::time::timeout(Duration::from_secs(5), output.read_exact(&mut payload)).await??;
        let message = TileMessage::decode(&payload)?;
        state.tile(message, length)?;
        if let Some((width, height)) = state.screen() {
            video_out.set_screen(width, height);
        }
        let frame = Frame::new(ChannelId::Tiles, payload);
        let Some(active) = grouper.as_ref() else {
            forward(&tiles, frame).await?;
            continue;
        };
        if active.holds(&frame) {
            held.push(frame);
            if held.len() < usize::from(MAX_TILE_GROUP_COMMANDS) {
                continue;
            }
            send_run(&mut grouper, &mut held, &tiles).await?;
            continue;
        }
        // Everything else ends the run: the run leaves first, then this.
        send_run(&mut grouper, &mut held, &tiles).await?;
        forward(&tiles, frame).await?;
    }
}

/// Sends the held run of draw commands, as a group where that is smaller.
async fn send_run(
    grouper: &mut Option<crate::tiles::group::TileGrouper>,
    held: &mut Vec<Frame>,
    tiles: &mpsc::Sender<Frame>,
) -> anyhow::Result<()> {
    let mut run = std::mem::take(held);
    if run.len() >= 2 {
        let mut active = grouper.take().context("tile grouper")?;
        // Compression is CPU work of a few milliseconds on the Pi for a full
        // frame; it must not hold a runtime thread.
        let (active, grouped) = tokio::task::spawn_blocking(move || {
            let grouped = active.group(run);
            (active, grouped)
        })
        .await?;
        *grouper = Some(active);
        run = grouped;
    }
    for frame in run {
        forward(tiles, frame).await?;
    }
    Ok(())
}

async fn forward(tiles: &mpsc::Sender<Frame>, frame: Frame) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), tiles.send(frame)).await??;
    Ok(())
}

/// The worker command that pauses (third byte 1) or resumes (0) capture.
const COMMAND_PICTURE: u8 = 0x11;

fn command(frame: &Frame) -> anyhow::Result<Option<[u8; 16]>> {
    let mut bytes = [0u8; 16];
    // Sent by the gateway only under its hidden-viewer pause: no viewer can
    // see the picture, or one can again. Paused, the worker drops what is in
    // flight, captures nothing and waits for no acknowledgement; resumed, its
    // next packet is a full refresh.
    if frame.channel == ChannelId::Control && frame.payload.first() == Some(&0x0D) {
        let Ok(Message::Control(ControlMessage::ViewerVisibility { hidden })) =
            Message::from_frame(frame)
        else {
            return Ok(None); // the host's decoder reports it
        };
        bytes[0] = COMMAND_PICTURE;
        bytes[1] = 1;
        bytes[2] = u8::from(hidden);
        return Ok(Some(bytes));
    }
    if frame.channel != ChannelId::Tiles {
        return Ok(None);
    }
    match TileMessage::decode(&frame.payload)? {
        TileMessage::GpuAck { .. } => bytes[..15].copy_from_slice(&frame.payload),
        TileMessage::CacheMiss { .. } => {
            bytes[0] = 9;
            bytes[1] = 1;
        }
        _ => bail!("unexpected client GPU tile command"),
    }
    Ok(Some(bytes))
}

async fn route(
    mut source: mpsc::Receiver<Frame>,
    forward: mpsc::Sender<Frame>,
    mut input: tokio::net::unix::OwnedWriteHalf,
    video_hints: Option<(Arc<Mutex<PageHintState>>, Arc<crate::gpu_video::TailVideo>)>,
    width: u32,
    height: u32,
) -> anyhow::Result<()> {
    let mut width = width.clamp(32, 1920) as u16;
    let mut height = height.clamp(32, 1080) as u16;
    let mut hints = crate::gpu_video::HintTracker::new(std::time::Instant::now());
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut reported_at = std::time::Instant::now();
    loop {
        let frame = tokio::select! {
            frame = source.recv() => frame,
            _ = tick.tick(), if video_hints.is_some() => {
                let (shared, video) = video_hints.as_ref().context("GPU video hints")?;
                let hint = *shared.lock()
                    .map_err(|_| anyhow::anyhow!("GPU video hint lock poisoned"))?;
                // The worker uses a hint only for the frame size it captures.
                // That is the size of its last grid, which can differ from the
                // last request: a request the display could not apply, or none
                // yet in this session, which starts from the host's arguments.
                let size = video.screen().unwrap_or((width, height));
                let now = std::time::Instant::now();
                let command = hints.command(hint, now, size.0, size.1);
                video.count_gate(hints.gate());
                if now.duration_since(reported_at) >= Duration::from_secs(60) {
                    reported_at = now;
                    if let Some(line) = video.report(size) {
                        tracing::warn!(target: "bpane_video_stats", "{line}");
                    }
                }
                tokio::time::timeout(Duration::from_secs(2), input.write_all(&command)).await??;
                continue;
            }
        };
        let Some(mut frame) = frame else {
            break;
        };
        if let Some(command) = command(&frame)? {
            tokio::time::timeout(Duration::from_secs(2), input.write_all(&command)).await??;
            continue;
        }
        if let Ok(Message::Control(ControlMessage::ResolutionRequest {
            width: next_width,
            height: next_height,
        })) = Message::from_frame(&frame)
        {
            // Match the bounded GPU cache, never silently crop a larger display.
            frame = ControlMessage::ResolutionRequest {
                width: next_width.clamp(32, 1920),
                height: next_height.clamp(32, 1080),
            }
            .to_frame();
            width = next_width.clamp(32, 1920) as u16;
            height = next_height.clamp(32, 1080) as u16;
        }
        if forward.send(frame).await.is_err() {
            break;
        }
    }
    input.shutdown().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controls_are_exact_and_bounded() {
        let ack = TileMessage::GpuAck {
            epoch: 42,
            frame_seq: 7,
            rejected: false,
        }
        .to_frame();
        let out = command(&ack).unwrap().unwrap();
        assert_eq!(&out[..15], &ack.payload[..]);
        assert_eq!(out[15], 0);
        let reset = TileMessage::CacheMiss {
            frame_seq: 0,
            col: 65535,
            row: 65535,
            hash: 0,
        }
        .to_frame();
        assert_eq!(
            command(&reset).unwrap().unwrap(),
            [9, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert!(command(&TileMessage::BatchEnd { frame_seq: 2 }.to_frame()).is_err());
        for (hidden, flag) in [(true, 1), (false, 0)] {
            let picture = ControlMessage::ViewerVisibility { hidden }.to_frame();
            assert_eq!(
                command(&picture).unwrap().unwrap(),
                [0x11, 1, flag, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
            );
        }
        let resize = ControlMessage::ResolutionRequest {
            width: 640,
            height: 480,
        };
        assert_eq!(command(&resize.to_frame()).unwrap(), None);
        let mut bad = ack;
        let mut payload = bad.payload.to_vec();
        payload.push(0);
        bad.payload = payload.into();
        assert!(command(&bad).is_err());
    }

    /// One worker packet as the worker writes it: begin, grid, tiles, end.
    fn packet(seq: u32) -> Vec<Frame> {
        let mut frames = vec![
            TileMessage::GpuBegin {
                epoch: 1,
                frame_seq: seq,
            }
            .to_frame(),
            TileMessage::GridConfig {
                tile_size: 64,
                cols: 2,
                rows: 1,
                screen_w: 128,
                screen_h: 64,
            }
            .to_frame(),
        ];
        for col in 0..2 {
            frames.push(
                TileMessage::Qoi {
                    col,
                    row: 0,
                    hash: u64::from(seq) << 8 | u64::from(col),
                    data: [b"qoif".as_slice(), &[0xc0 | 61; 600]].concat(),
                }
                .to_frame(),
            );
        }
        frames.push(TileMessage::BatchEnd { frame_seq: seq }.to_frame());
        frames
    }

    async fn forwarded(grouper: Option<crate::tiles::group::TileGrouper>) -> Vec<Frame> {
        forwarded_from(grouper, (1..=2).flat_map(packet).collect()).await
    }

    /// What the tail forwards of these worker frames, written one by one.
    async fn forwarded_from(
        grouper: Option<crate::tiles::group::TileGrouper>,
        written: Vec<Frame>,
    ) -> Vec<Frame> {
        let (worker, host) = tokio::net::UnixStream::pair().unwrap();
        let (output, _input) = host.into_split();
        let (tx, mut rx) = mpsc::channel(64);
        let task = tokio::spawn(receive(output, tx, grouper, Arc::default()));
        let mut worker = worker;
        for frame in written {
            worker.write_all(&frame.encode()).await.unwrap();
        }
        drop(worker);
        assert!(
            task.await.unwrap().is_err(),
            "the loop ends when the worker closes"
        );
        let mut frames = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            frames.push(frame);
        }
        frames
    }

    #[tokio::test]
    async fn the_worker_grid_is_the_frame_size() {
        let (worker, host) = tokio::net::UnixStream::pair().unwrap();
        let (output, _input) = host.into_split();
        let (tx, _rx) = mpsc::channel(64);
        let video = Arc::new(crate::gpu_video::TailVideo::new(false));
        let seen = video.clone();
        let task = tokio::spawn(receive(output, tx, None, seen));
        let mut worker = worker;
        assert_eq!(video.screen(), None);
        for frame in packet(1) {
            worker.write_all(&frame.encode()).await.unwrap();
        }
        drop(worker);
        assert!(task.await.unwrap().is_err());
        assert_eq!(video.screen(), Some((128, 64)));
    }

    /// The first video hint command the tail writes for a session started
    /// with `arguments` while the worker reported `worker` frames.
    async fn first_hint_command(arguments: (u32, u32), worker: Option<(u16, u16)>) -> [u8; 16] {
        let (mut display, host) = tokio::net::UnixStream::pair().unwrap();
        let (_output, input) = host.into_split();
        let (gateway, source) = mpsc::channel(4);
        let (forward, _forwarded) = mpsc::channel(4);
        let hint = PageHintState {
            visible: true,
            update_seq: 1,
            video_region: Some(crate::capture::ffmpeg::CaptureRegion {
                x: 80,
                y: 200,
                w: 960,
                h: 540,
            }),
            ..PageHintState::default()
        };
        let video = Arc::new(crate::gpu_video::TailVideo::new(true));
        if let Some((width, height)) = worker {
            video.set_screen(width, height);
        }
        let hints = Some((Arc::new(Mutex::new(hint)), video.clone()));
        let task = tokio::spawn(route(
            source,
            forward,
            input,
            hints,
            arguments.0,
            arguments.1,
        ));
        let mut command = [0u8; 16];
        display.read_exact(&mut command).await.unwrap();
        drop(gateway);
        task.await.unwrap().unwrap();
        assert!(video
            .report((0, 0))
            .unwrap()
            .starts_with("GPU video hints: ticks="));
        command
    }

    #[tokio::test]
    async fn hints_name_the_frame_size_the_worker_captures() {
        // The host starts each session from its arguments; the display kept
        // the size of an earlier session and no request arrived yet.
        let command = first_hint_command((1280, 720), Some((1920, 1080))).await;
        assert_eq!(command[0], 0x10);
        assert_eq!(command[10..14], [0x80, 0x07, 0x38, 0x04]);
        // Before the worker's first grid the session's size is all there is.
        let command = first_hint_command((1280, 720), None).await;
        assert_eq!(command[10..14], [0x00, 0x05, 0xd0, 0x02]);
    }

    #[tokio::test]
    async fn without_groups_every_worker_frame_is_forwarded_as_it_came() {
        let expected: Vec<Frame> = (1..=2).flat_map(packet).collect();
        assert_eq!(forwarded(None).await, expected);
    }

    #[tokio::test]
    async fn with_groups_each_packet_leaves_whole_with_its_tiles_grouped() {
        let grouper = crate::tiles::group::TileGrouper::new();
        let frames = forwarded(grouper).await;
        // Begin, grid, one group of both tiles, end; twice.
        assert_eq!(frames.len(), 8);
        for (packet, frames) in (1..=2).map(packet).zip(frames.chunks(4)) {
            assert_eq!(frames[..2], packet[..2]);
            assert_eq!(frames[3], packet[4]);
            let TileMessage::Group {
                count,
                raw_len,
                data,
                ..
            } = TileMessage::decode(&frames[2].payload).unwrap()
            else {
                panic!("the tiles must leave as a group");
            };
            let raw = zstd::bulk::decompress(&data, raw_len as usize).unwrap();
            let members = bpane_protocol::frame::unpack_tile_group(&raw, count).unwrap();
            assert_eq!(members, [&packet[2].payload[..], &packet[3].payload[..]]);
        }
    }

    /// A 64x64 QOI image: the header, `ops` and the end marker.
    fn qoi_image(ops: &[u8]) -> Vec<u8> {
        let mut image = b"qoif".to_vec();
        image.extend_from_slice(&64u32.to_be_bytes());
        image.extend_from_slice(&64u32.to_be_bytes());
        image.extend_from_slice(&[3, 0]);
        image.extend_from_slice(ops);
        image.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
        image
    }

    /// A tile at about one byte a pixel (one QOI_OP_DIFF each), like text.
    fn sparse(col: u16) -> Frame {
        let data = qoi_image(&[0x6a; 4096]);
        assert!(!crate::tiles::group::dense_qoi(
            &[&[4u8; 17][..], &data].concat()
        ));
        TileMessage::Qoi {
            col,
            row: 0,
            hash: 100 + u64::from(col),
            data,
        }
        .to_frame()
    }

    /// A tile of pseudo-random pixels (one QOI_OP_RGB each), the densest the
    /// worker writes, which still fits its frame bound.
    fn dense(col: u16) -> Frame {
        let mut state = 0x9e37_79b9u32 ^ u32::from(col);
        let mut ops = Vec::with_capacity(4 * 4096);
        for _ in 0..4096 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            ops.extend_from_slice(&[0xfe, state as u8, (state >> 8) as u8, (state >> 16) as u8]);
        }
        let frame = TileMessage::Qoi {
            col,
            row: 0,
            hash: 200 + u64::from(col),
            data: qoi_image(&ops),
        }
        .to_frame();
        assert!(crate::tiles::group::dense_qoi(&frame.payload));
        assert!(frame.payload.len() <= 16428);
        frame
    }

    /// Begin, grid, two text-like tiles, a dense one, two more, end.
    fn photo_packet() -> Vec<Frame> {
        vec![
            TileMessage::GpuBegin {
                epoch: 1,
                frame_seq: 1,
            }
            .to_frame(),
            TileMessage::GridConfig {
                tile_size: 64,
                cols: 5,
                rows: 1,
                screen_w: 320,
                screen_h: 64,
            }
            .to_frame(),
            sparse(0),
            sparse(1),
            dense(2),
            sparse(3),
            sparse(4),
            TileMessage::BatchEnd { frame_seq: 1 }.to_frame(),
        ]
    }

    /// The payloads of a group frame.
    fn members(frame: &Frame) -> Vec<Vec<u8>> {
        let TileMessage::Group {
            count,
            raw_len,
            data,
            ..
        } = TileMessage::decode(&frame.payload).unwrap()
        else {
            panic!("expected a group");
        };
        let raw = zstd::bulk::decompress(&data, raw_len as usize).unwrap();
        bpane_protocol::frame::unpack_tile_group(&raw, count)
            .unwrap()
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect()
    }

    #[tokio::test]
    async fn leaving_dense_tiles_each_run_leaves_around_them_in_order() {
        let packet = photo_packet();
        let grouper = crate::tiles::group::TileGrouper::leaving_dense_tiles();
        let frames = forwarded_from(grouper, packet.clone()).await;
        // The same as grouping the whole packet at once.
        let mut whole = crate::tiles::group::TileGrouper::leaving_dense_tiles().unwrap();
        assert_eq!(frames, whole.group(packet.clone()));
        assert_eq!(frames.len(), 6);
        assert_eq!(frames[..2], packet[..2]);
        assert_eq!(
            members(&frames[2]),
            [packet[2].payload.to_vec(), packet[3].payload.to_vec()]
        );
        assert_eq!(frames[3], packet[4], "the dense tile leaves as it came");
        assert_eq!(
            members(&frames[4]),
            [packet[5].payload.to_vec(), packet[6].payload.to_vec()]
        );
        assert_eq!(frames[5], packet[7]);
    }

    #[tokio::test]
    async fn grouping_every_tile_keeps_the_dense_one_in_the_group() {
        let packet = photo_packet();
        let frames = forwarded_from(crate::tiles::group::TileGrouper::new(), packet.clone()).await;
        assert_eq!(frames.len(), 4);
        let inside: Vec<Vec<u8>> = packet[2..7]
            .iter()
            .map(|frame| frame.payload.to_vec())
            .collect();
        assert_eq!(members(&frames[2]), inside);
        assert_eq!(frames[3], packet[7]);
    }

    #[tokio::test]
    async fn a_dense_tile_leaves_before_its_batch_has_ended() {
        let packet = photo_packet();
        let (worker, host) = tokio::net::UnixStream::pair().unwrap();
        let (output, _input) = host.into_split();
        let (tx, mut rx) = mpsc::channel(64);
        let grouper = crate::tiles::group::TileGrouper::leaving_dense_tiles();
        let task = tokio::spawn(receive(output, tx, grouper, Arc::default()));
        let mut worker = worker;
        for frame in &packet[..5] {
            worker.write_all(&frame.encode()).await.unwrap();
        }
        // Begin, grid, the group of the two tiles before it and the dense
        // tile arrive while the worker has not written the rest.
        let mut early = Vec::new();
        for _ in 0..4 {
            let frame = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap();
            early.push(frame.unwrap());
        }
        assert_eq!(early[3], packet[4]);
        assert!(rx.try_recv().is_err());
        drop(worker);
        assert!(task.await.unwrap().is_err());
    }

    /// The tail reading a worker stream: the worker's end, the frames it
    /// forwards and the task. The tail's own write half is shut, so the
    /// stream closes as soon as the task ends.
    fn tail_on_stream(
        grouper: Option<crate::tiles::group::TileGrouper>,
    ) -> (
        tokio::net::UnixStream,
        mpsc::Receiver<Frame>,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let (worker, host) = tokio::net::UnixStream::pair().unwrap();
        let (output, input) = host.into_split();
        drop(input);
        let (tx, rx) = mpsc::channel(1024);
        (
            worker,
            rx,
            tokio::spawn(receive(output, tx, grouper, Arc::default())),
        )
    }

    /// What the tail has forwarded once it has been quiet for a moment.
    async fn quiet(rx: &mut mpsc::Receiver<Frame>) -> Vec<Frame> {
        let mut out = Vec::new();
        while let Ok(Some(frame)) =
            tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
        {
            out.push(frame);
        }
        out
    }

    #[tokio::test]
    async fn commands_that_end_a_run_leave_at_once_and_tiles_wait_only_for_theirs() {
        // A worker packet opens with its begin, grid and video region, then
        // its tiles. Those three leave as soon as they are read; the tiles
        // wait for the command that ends their run, never for anything else.
        let mut packet = photo_packet();
        packet.insert(
            2,
            TileMessage::VideoRegion {
                x: 64,
                y: 0,
                w: 128,
                h: 64,
            }
            .to_frame(),
        );
        packet.remove(5); // the dense tile: one run of four text-like tiles
        for grouper in [
            crate::tiles::group::TileGrouper::new(),
            crate::tiles::group::TileGrouper::leaving_dense_tiles(),
        ] {
            let (mut worker, mut rx, task) = tail_on_stream(grouper);
            for frame in &packet[..7] {
                worker.write_all(&frame.encode()).await.unwrap();
            }
            assert_eq!(quiet(&mut rx).await, packet[..3]);
            worker.write_all(&packet[7].encode()).await.unwrap();
            let rest = quiet(&mut rx).await;
            assert_eq!(rest.len(), 2, "one group of the four tiles, then the end");
            assert_eq!(members(&rest[0]).len(), 4);
            assert_eq!(rest[1], packet[7]);
            drop(worker);
            assert!(task.await.unwrap().is_err());
        }
    }

    #[tokio::test]
    async fn video_inside_a_batch_ends_the_tail_before_held_tiles_could_be_overtaken() {
        // The worker writes video only between batches, under one lock with
        // the batches. Were a video frame to arrive while tiles are held, the
        // output state rejects it: nothing passes the held tiles.
        let packet = photo_packet();
        let grouper = crate::tiles::group::TileGrouper::leaving_dense_tiles();
        let (mut worker, mut rx, task) = tail_on_stream(grouper);
        for frame in &packet[..4] {
            worker.write_all(&frame.encode()).await.unwrap();
        }
        let mut video = vec![0x80];
        video.extend_from_slice(&64u32.to_le_bytes());
        video.extend_from_slice(&[0; 64]);
        worker.write_all(&video).await.unwrap();
        let error = task.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("GPU video framing"), "{error}");
        let mut frames = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            frames.push(frame);
        }
        assert_eq!(frames, packet[..2], "only begin and grid left; no video");
    }

    #[tokio::test]
    async fn held_tiles_never_outlive_their_batch() {
        // A second begin inside an open batch, or more commands than a batch
        // may hold, ends the tail: what is held is at most one batch, and
        // the session's end releases it with the worker.
        let packet = photo_packet();
        for extra in [
            vec![packet[0].clone()],
            (0..520).map(|col| sparse(col % 5)).collect::<Vec<_>>(),
        ] {
            let grouper = crate::tiles::group::TileGrouper::leaving_dense_tiles();
            let (mut worker, mut rx, task) = tail_on_stream(grouper);
            for frame in packet[..4].iter().chain(&extra) {
                if worker.write_all(&frame.encode()).await.is_err() {
                    break;
                }
            }
            let error = task.await.unwrap().unwrap_err().to_string();
            assert!(
                error.contains("overlapping GPU batches")
                    || error.contains("GPU batch bounds exceeded"),
                "{error}"
            );
            let mut frames = Vec::new();
            while let Ok(frame) = rx.try_recv() {
                frames.push(frame);
            }
            assert_eq!(frames, packet[..2]);
        }
    }
}
