use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc as std_mpsc;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, str::FromStr};

use crate::encode::EncodedFrame;

// Both supported servers expose the same exact DUMMY0 geometry contract.
fn validate_virtual_backend(value: Option<&std::ffi::OsStr>) -> anyhow::Result<()> {
    match value {
        None => Ok(()),
        Some(value) if value == "dummy" || value == "gpu-dummy" => Ok(()),
        Some(_) => anyhow::bail!("BPANE_X11_BACKEND must be dummy or gpu-dummy"),
    }
}

#[cfg(test)]
mod backend_tests {
    use super::validate_virtual_backend;
    use std::ffi::OsStr;

    #[test]
    fn backend_selection_is_explicit_and_fail_closed() {
        assert!(validate_virtual_backend(None).is_ok());
        for value in ["dummy", "gpu-dummy"] {
            assert!(validate_virtual_backend(Some(OsStr::new(value))).is_ok());
        }
        for value in ["", "auto", "GPU-DUMMY", " gpu-dummy", "unsupported"] {
            assert!(validate_virtual_backend(Some(OsStr::new(value))).is_err());
        }
        use std::os::unix::ffi::OsStrExt;
        assert!(validate_virtual_backend(Some(OsStr::from_bytes(&[0xff]))).is_err());
    }
}

/// Pixel-space capture region for x11grab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureRegion {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Command sent to the FFmpeg pipeline thread.
pub enum PipelineCmd {
    /// Resize to (width, height). Sends the actual applied (w, h) back via the oneshot.
    Resize(u32, u32, tokio::sync::oneshot::Sender<(u16, u16)>),
    BitrateHint(u32),
    /// Enable/disable the H.264 encoder process while keeping the pipeline
    /// control thread alive for resize and future re-enable.
    SetEnabled(bool),
    /// Restrict x11grab capture to a screen sub-rectangle.
    /// `None` restores full-screen capture.
    SetRegion(Option<CaptureRegion>),
    Stop,
}

/// Runs the FFmpeg capture+encode pipeline in a dedicated thread.
/// Communicates via channels: receives resize commands, sends encoded NAL units.
pub fn spawn_pipeline(
    display: String,
    initial_w: u32,
    initial_h: u32,
    fps: u32,
    start_enabled: bool,
) -> anyhow::Result<(
    std_mpsc::Sender<PipelineCmd>,
    std_mpsc::Receiver<EncodedFrame>,
)> {
    validate_virtual_backend(env::var_os("BPANE_X11_BACKEND").as_deref())?;
    let (cmd_tx, cmd_rx) = std_mpsc::channel::<PipelineCmd>();
    let (nal_tx, nal_rx) = std_mpsc::sync_channel::<EncodedFrame>(64);

    std::thread::Builder::new()
        .name("ffmpeg-pipeline".into())
        .spawn(move || {
            pipeline_thread(
                display,
                initial_w,
                initial_h,
                fps,
                start_enabled,
                cmd_rx,
                nal_tx,
            );
        })?;

    Ok((cmd_tx, nal_rx))
}

fn pipeline_thread(
    display: String,
    mut width: u32,
    mut height: u32,
    fps: u32,
    mut pipeline_enabled: bool,
    cmd_rx: std_mpsc::Receiver<PipelineCmd>,
    nal_tx: std_mpsc::SyncSender<EncodedFrame>,
) {
    let mut child: Option<Child> = None;
    let mut nal_buf = Vec::with_capacity(256 * 1024);
    let mut read_buf = vec![0u8; 128 * 1024];
    let mut bitrate_override: Option<String> = None;
    let mut maxrate_override: Option<String> = None;
    let mut capture_region: Option<CaptureRegion> = None;
    let mut nal_backpressure = NalBackpressure::default();

    // Ensure even dimensions for H.264
    width &= !1;
    height &= !1;
    let mut active_capture = effective_capture_region(width, height, capture_region);
    if pipeline_enabled {
        child = start_ffmpeg(
            &display,
            width,
            height,
            capture_region,
            fps,
            bitrate_override.as_deref(),
            maxrate_override.as_deref(),
        );
    }

    loop {
        // Check for commands (non-blocking)
        match cmd_rx.try_recv() {
            Ok(PipelineCmd::Resize(w, h, ack_tx)) => {
                // H.264 requires even dimensions
                let (w, h) = normalized_resize_dimensions(w, h);
                let mut applied = Some((width, height));
                if display_resize_needed((width, height), (w, h), || {
                    dummy_display_size(&display).ok()
                }) {
                    tracing::debug!(from = %format!("{width}x{height}"), to = %format!("{w}x{h}"), "pipeline resize");
                    stop_ffmpeg(&mut child);
                    applied = resize_display_or_previous(&display, (width, height), (w, h));
                    if let Some((actual_w, actual_h)) = applied {
                        width = actual_w;
                        height = actual_h;
                    }
                    capture_region = capture_region
                        .and_then(|region| clamp_capture_region(region, width, height));
                    active_capture = effective_capture_region(width, height, capture_region);
                    nal_buf.clear();
                    if pipeline_enabled {
                        child = start_ffmpeg(
                            &display,
                            width,
                            height,
                            capture_region,
                            fps,
                            bitrate_override.as_deref(),
                            maxrate_override.as_deref(),
                        );
                    }
                }
                // Notify caller of actual applied dimensions
                if let Some((actual_w, actual_h)) = applied {
                    let _ = ack_tx.send((actual_w as u16, actual_h as u16));
                }
            }
            Ok(PipelineCmd::BitrateHint(target_bps)) => {
                tracing::debug!(
                    target_bps,
                    "pipeline bitrate hint (stored for next restart)"
                );
                bitrate_override = Some(format!("{}k", target_bps / 1000));
                maxrate_override = Some(format!("{}k", maxrate_kbps(target_bps)));
                // Don't restart FFmpeg just for a bitrate change — it causes
                // visible glitches. The new bitrate will take effect on the
                // next resize or natural restart.
            }
            Ok(PipelineCmd::SetEnabled(enabled)) => {
                if enabled != pipeline_enabled {
                    pipeline_enabled = enabled;
                    if pipeline_enabled {
                        tracing::debug!("pipeline enabled");
                        active_capture = effective_capture_region(width, height, capture_region);
                        nal_buf.clear();
                        child = start_ffmpeg(
                            &display,
                            width,
                            height,
                            capture_region,
                            fps,
                            bitrate_override.as_deref(),
                            maxrate_override.as_deref(),
                        );
                    } else {
                        tracing::debug!("pipeline disabled");
                        stop_ffmpeg(&mut child);
                        nal_buf.clear();
                    }
                }
            }
            Ok(PipelineCmd::SetRegion(region)) => {
                let normalized = region.and_then(|r| clamp_capture_region(r, width, height));
                if normalized != capture_region {
                    tracing::debug!(
                        old = ?capture_region,
                        new = ?normalized,
                        "pipeline capture region changed"
                    );
                    capture_region = normalized;
                    active_capture = effective_capture_region(width, height, capture_region);
                    if pipeline_enabled {
                        stop_ffmpeg(&mut child);
                        nal_buf.clear();
                        child = start_ffmpeg(
                            &display,
                            width,
                            height,
                            capture_region,
                            fps,
                            bitrate_override.as_deref(),
                            maxrate_override.as_deref(),
                        );
                    }
                }
            }
            Ok(PipelineCmd::Stop) => {
                stop_ffmpeg(&mut child);
                return;
            }
            Err(std_mpsc::TryRecvError::Disconnected) => {
                stop_ffmpeg(&mut child);
                return;
            }
            Err(std_mpsc::TryRecvError::Empty) => {}
        }

        if !pipeline_enabled {
            // Encoder disabled: block on command channel instead of polling.
            match cmd_rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(cmd) => {
                    // Re-process command by pushing it back through the loop.
                    // We need to handle it inline since we already consumed it.
                    match cmd {
                        PipelineCmd::Resize(w, h, ack_tx) => {
                            let (w, h) = normalized_resize_dimensions(w, h);
                            let mut applied = Some((width, height));
                            if display_resize_needed((width, height), (w, h), || {
                                dummy_display_size(&display).ok()
                            }) {
                                tracing::debug!(from = %format!("{width}x{height}"), to = %format!("{w}x{h}"), "pipeline resize (disabled)");
                                applied =
                                    resize_display_or_previous(&display, (width, height), (w, h));
                                if let Some((actual_w, actual_h)) = applied {
                                    width = actual_w;
                                    height = actual_h;
                                }
                                capture_region = capture_region
                                    .and_then(|region| clamp_capture_region(region, width, height));
                                active_capture =
                                    effective_capture_region(width, height, capture_region);
                                nal_buf.clear();
                            }
                            if let Some((actual_w, actual_h)) = applied {
                                let _ = ack_tx.send((actual_w as u16, actual_h as u16));
                            }
                        }
                        PipelineCmd::BitrateHint(target_bps) => {
                            bitrate_override = Some(format!("{}k", target_bps / 1000));
                            maxrate_override = Some(format!("{}k", maxrate_kbps(target_bps)));
                        }
                        PipelineCmd::SetEnabled(enabled) => {
                            if enabled {
                                pipeline_enabled = true;
                                tracing::debug!("pipeline enabled");
                                active_capture =
                                    effective_capture_region(width, height, capture_region);
                                nal_buf.clear();
                                child = start_ffmpeg(
                                    &display,
                                    width,
                                    height,
                                    capture_region,
                                    fps,
                                    bitrate_override.as_deref(),
                                    maxrate_override.as_deref(),
                                );
                            }
                        }
                        PipelineCmd::SetRegion(region) => {
                            let normalized =
                                region.and_then(|r| clamp_capture_region(r, width, height));
                            if normalized != capture_region {
                                capture_region = normalized;
                                active_capture =
                                    effective_capture_region(width, height, capture_region);
                            }
                        }
                        PipelineCmd::Stop => {
                            return;
                        }
                    }
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                Err(std_mpsc::RecvTimeoutError::Disconnected) => return,
            }
            continue;
        }

        // Read from FFmpeg stdout
        let Some(ref mut proc) = child else {
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        };
        let Some(ref mut stdout) = proc.stdout else {
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        };

        match stdout.read(&mut read_buf) {
            Ok(0) => {
                // FFmpeg exited — check stderr and restart
                if let Some(ref mut c) = child {
                    if let Some(ref mut stderr) = c.stderr {
                        let mut err = String::new();
                        let _ = stderr.read_to_string(&mut err);
                        if !err.is_empty() {
                            tracing::error!(stderr = %err.trim(), "ffmpeg stderr");
                        }
                    }
                }
                tracing::warn!("ffmpeg stdout closed, restarting");
                stop_ffmpeg(&mut child);
                nal_buf.clear();
                std::thread::sleep(std::time::Duration::from_millis(500));
                child = start_ffmpeg(
                    &display,
                    width,
                    height,
                    capture_region,
                    fps,
                    bitrate_override.as_deref(),
                    maxrate_override.as_deref(),
                );
            }
            Ok(n) => {
                nal_buf.extend_from_slice(&read_buf[..n]);

                // Extract complete NAL units and send them
                while let Some(nal) = extract_nal(&mut nal_buf) {
                    let nal_type = nal_unit_type(&nal);
                    // Mark non-VCL NALs as keyframes so they're never dropped
                    // by the damage gate. SPS(7), PPS(8), SEI(6), and IDR(5)
                    // are all essential for decoder init and must always be sent.
                    let is_keyframe = matches!(nal_type, 5 | 6 | 7 | 8);

                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_micros() as u64;

                    let frame = EncodedFrame {
                        data: nal,
                        is_keyframe,
                        pts_us: ts,
                        width: active_capture.w,
                        height: active_capture.h,
                    };

                    // Receiver dropped or full — session ended or backpressure.
                    // Backpressure still drops, but never leaves the viewer a
                    // stream that it cannot decode.
                    nal_backpressure.forward(&nal_tx, nal_type, frame);
                }
            }
            Err(e) => {
                tracing::error!("ffmpeg read error: {e}");
                stop_ffmpeg(&mut child);
                std::thread::sleep(std::time::Duration::from_millis(500));
                child = start_ffmpeg(
                    &display,
                    width,
                    height,
                    capture_region,
                    fps,
                    bitrate_override.as_deref(),
                    maxrate_override.as_deref(),
                );
            }
        }
    }
}

/// `-maxrate` for a bitrate hint: twice the target, without `u32` overflow.
fn maxrate_kbps(target_bps: u32) -> u32 {
    target_bps.saturating_mul(2) / 1000
}

/// H.264 NAL unit type of one Annex B unit as returned by `extract_nal`.
/// x264 writes a three-byte start code before a keyframe slice that follows
/// its parameter sets, so the header is not always at offset 4.
fn nal_unit_type(nal: &[u8]) -> u8 {
    let header = if nal.starts_with(&[0, 0, 1]) { 3 } else { 4 };
    nal.get(header).map_or(0, |byte| byte & 0x1F)
}

/// What the pipeline does with encoded NAL units when the bridge is slow.
///
/// The channel is bounded and this thread must keep serving commands, so a
/// full channel still drops. Dropping any unit leaves the viewer without a
/// reference picture, and forwarding what follows would only be decoded into
/// garbage. After a drop every unit is therefore withheld until a complete
/// keyframe group (repeated parameter sets and IDR slice) has been queued, so
/// the viewer holds its last good picture and resumes on that keyframe. If a
/// parameter set or the IDR slice itself does not fit, the rest of its group
/// and the deltas up to the next complete group are withheld with it.
///
/// The encoder cannot be asked for a keyframe (it is a child process without
/// a control channel), so recovery waits for the next one: at most one GOP.
#[derive(Default)]
struct NalBackpressure {
    /// A unit was dropped; delta slices now depend on a picture never sent.
    awaiting_keyframe: bool,
    /// Part of the current keyframe group was dropped; its IDR cannot resume.
    keyframe_group_broken: bool,
    dropped_delta_nals: u64,
    dropped_keyframe_nals: u64,
    last_reported: Option<std::time::Instant>,
}

impl NalBackpressure {
    fn forward(
        &mut self,
        nal_tx: &std_mpsc::SyncSender<EncodedFrame>,
        nal_type: u8,
        frame: EncodedFrame,
    ) {
        // IDR slice, SEI, SPS, PPS: the units marked `is_keyframe` above.
        if !matches!(nal_type, 5 | 6 | 7 | 8) {
            // Any other unit ends the keyframe group that preceded it.
            self.keyframe_group_broken = false;
            if self.awaiting_keyframe {
                self.dropped_delta_nals += 1;
            } else if let Err(std_mpsc::TrySendError::Full(_)) = nal_tx.try_send(frame) {
                self.awaiting_keyframe = true;
                self.dropped_delta_nals += 1;
                tracing::debug!("video backpressure: dropping until the next keyframe");
            }
            return;
        }
        if nal_type == 7 {
            // repeat-headers=1: an SPS opens every keyframe group.
            self.keyframe_group_broken = false;
        }
        if self.keyframe_group_broken {
            self.dropped_keyframe_nals += 1;
            return;
        }
        match nal_tx.try_send(frame) {
            Ok(()) => {
                if nal_type == 5 && self.awaiting_keyframe {
                    self.awaiting_keyframe = false;
                    // A slow viewer can repeat this every GOP; report in bulk.
                    if self
                        .last_reported
                        .is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(10))
                    {
                        self.last_reported = Some(std::time::Instant::now());
                        tracing::warn!(
                            dropped_delta_nals = self.dropped_delta_nals,
                            dropped_keyframe_nals = self.dropped_keyframe_nals,
                            "video backpressure: NAL units were dropped; resumed at a keyframe"
                        );
                        self.dropped_delta_nals = 0;
                        self.dropped_keyframe_nals = 0;
                    }
                }
            }
            Err(std_mpsc::TrySendError::Full(_)) => {
                self.awaiting_keyframe = true;
                self.keyframe_group_broken = true;
                self.dropped_keyframe_nals += 1;
            }
            Err(std_mpsc::TrySendError::Disconnected(_)) => {}
        }
    }
}

fn clamp_capture_region(
    region: CaptureRegion,
    screen_w: u32,
    screen_h: u32,
) -> Option<CaptureRegion> {
    if screen_w < 2 || screen_h < 2 {
        return None;
    }

    let mut x = region.x.min(screen_w.saturating_sub(2));
    let mut y = region.y.min(screen_h.saturating_sub(2));
    x &= !1;
    y &= !1;

    let max_w = screen_w.saturating_sub(x);
    let max_h = screen_h.saturating_sub(y);
    if max_w < 2 || max_h < 2 {
        return None;
    }

    let mut w = region.w.max(2).min(max_w);
    let mut h = region.h.max(2).min(max_h);
    w &= !1;
    h &= !1;
    if w < 2 {
        w = max_w & !1;
    }
    if h < 2 {
        h = max_h & !1;
    }
    if w < 2 || h < 2 {
        return None;
    }

    Some(CaptureRegion { x, y, w, h })
}

fn effective_capture_region(
    screen_w: u32,
    screen_h: u32,
    capture_region: Option<CaptureRegion>,
) -> CaptureRegion {
    if let Some(region) = capture_region.and_then(|r| clamp_capture_region(r, screen_w, screen_h)) {
        return region;
    }
    let mut w = (screen_w.max(2)) & !1;
    let mut h = (screen_h.max(2)) & !1;
    if w < 2 {
        w = 2;
    }
    if h < 2 {
        h = 2;
    }
    CaptureRegion { x: 0, y: 0, w, h }
}

fn start_ffmpeg(
    x_display: &str,
    screen_w: u32,
    screen_h: u32,
    capture_region: Option<CaptureRegion>,
    fps: u32,
    bitrate_override: Option<&str>,
    maxrate_override: Option<&str>,
) -> Option<Child> {
    let capture = effective_capture_region(screen_w, screen_h, capture_region);
    let size = format!("{}x{}", capture.w, capture.h);
    let input_spec = if capture.x == 0 && capture.y == 0 {
        x_display.to_string()
    } else {
        format!("{x_display}+{},{}", capture.x, capture.y)
    };
    let fps_str = fps.to_string();
    // Default GOP: keyframe every ~250ms for fast artifact recovery.
    // BPANE_H264_GOP overrides the absolute value; BPANE_H264_GOP_MULT
    // multiplies fps (legacy, kept for compat).
    let gop = if let Ok(g) = std::env::var("BPANE_H264_GOP") {
        g
    } else {
        let gop_mult = env_or_parse("BPANE_H264_GOP_MULT", 2u32).max(1);
        // If someone explicitly sets GOP_MULT, respect it. Otherwise default
        // to ~250ms keyframe interval (fps/4, minimum 8).
        if std::env::var("BPANE_H264_GOP_MULT").is_ok() {
            (fps.saturating_mul(gop_mult)).to_string()
        } else {
            (fps / 4).max(8).to_string()
        }
    };
    let bitrate = bitrate_override
        .map(String::from)
        .unwrap_or_else(|| env_or_default("BPANE_H264_BITRATE", "2M"));
    let maxrate = maxrate_override
        .map(String::from)
        .unwrap_or_else(|| env_or_default("BPANE_H264_MAXRATE", "4M"));
    let bufsize = env_or_default("BPANE_H264_BUFSIZE", "1M");
    let preset = env_or_default("BPANE_H264_PRESET", "ultrafast");
    let profile = env_or_default("BPANE_H264_PROFILE", "baseline");
    let level = env_or_default("BPANE_H264_LEVEL", "4.2");
    let tune = env_or_default("BPANE_H264_TUNE", "zerolatency");
    let bframes = env_or_default("BPANE_H264_BFRAMES", "0");
    let crf = env::var("BPANE_H264_CRF").ok();

    tracing::info!(
        x_display,
        size = %size,
        fps,
        region_x = capture.x,
        region_y = capture.y,
        "starting ffmpeg"
    );

    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-draw_mouse",
        "0",
        // Minimize capture/decoder latency
        "-fflags",
        "nobuffer",
        "-flags",
        "low_delay",
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-use_wallclock_as_timestamps",
        "1",
        "-thread_queue_size",
        "4",
        "-f",
        "x11grab",
        "-framerate",
        &fps_str,
        "-video_size",
        &size,
        "-i",
        &input_spec,
        // Convert to yuv420p (4:2:0) — required for H.264 Baseline
        "-pix_fmt",
        "yuv420p",
        "-c:v",
        "libx264",
        "-profile:v",
        &profile,
        "-level",
        &level,
        "-preset",
        &preset,
        // Disable slice-based threading — WebCodecs expects one slice per access unit.
        // `tune=zerolatency` turns on sliced-threads by default, which caused the
        // client to receive multiple slice NALs per frame and fail decoding when
        // each NAL was fed as a separate EncodedVideoChunk. For our low-latency
        // pipeline, keep zerolatency but override sliced-threads to force a single
        // slice per frame.
        "-tune",
        &tune,
        "-x264-params",
        "sliced-threads=0:repeat-headers=1",
        "-g",
        &gop,
        "-bf",
        &bframes,
    ])
    .env("DISPLAY", x_display)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    if let Some(crf) = crf {
        cmd.args(["-crf", &crf]);
    }

    cmd.args([
        "-b:v", &bitrate, "-maxrate", &maxrate, "-bufsize", &bufsize, "-f", "h264", "-",
    ]);

    match cmd.spawn() {
        Ok(c) => {
            tracing::info!(pid = c.id(), "ffmpeg started");
            Some(c)
        }
        Err(e) => {
            tracing::error!("failed to start ffmpeg: {e}");
            None
        }
    }
}

fn stop_ffmpeg(child: &mut Option<Child>) {
    if let Some(mut c) = child.take() {
        let _ = c.kill();
        let _ = c.wait();
        tracing::debug!("ffmpeg stopped");
    }
}

fn normalized_resize_dimensions(w: u32, h: u32) -> (u32, u32) {
    ((w.clamp(320, 3840)) & !1, (h.clamp(200, 2160)) & !1)
}

fn display_resize_needed(
    previous: (u32, u32),
    requested: (u32, u32),
    observe: impl FnOnce() -> Option<(u32, u32)>,
) -> bool {
    // A previous failed/partial resize or an external RandR change may make
    // cached dimensions stale. Even a no-op ACK needs current observed truth.
    previous != requested || observe() != Some(requested)
}

/// Validate CVT output before adjusting active dimensions for a virtual mode.
/// libxcvt 0.1.2 lib/libxcvt.c:294-299 deliberately substitutes 1366 for
/// 1360x768. Real monitor timings must retain that policy; our DUMMY0 capture
/// instead needs the exact requested pixel rectangle. Clock, sync and totals
/// remain unchanged, and both original and adjusted timings must be ordered.
fn exact_dummy_mode_args(cvt_output: &str, w: u32, h: u32) -> anyhow::Result<Vec<String>> {
    anyhow::ensure!(
        w > 0 && h > 0 && w <= u16::MAX as u32 && h <= u16::MAX as u32,
        "invalid requested dummy dimensions"
    );
    anyhow::ensure!(
        w % 2 == 0 && h % 2 == 0,
        "caller must normalize H.264 dimensions first"
    );
    let mut lines = cvt_output
        .lines()
        .filter(|line| line.split_whitespace().next() == Some("Modeline"));
    let line = lines
        .next()
        .ok_or_else(|| anyhow::anyhow!("cvt returned no Modeline"))?;
    anyhow::ensure!(lines.next().is_none(), "ambiguous cvt Modelines");
    let parts: Vec<_> = line.split_whitespace().collect();
    anyhow::ensure!(parts.len() == 13, "unexpected cvt Modeline fields");
    anyhow::ensure!(
        parts[1].starts_with('"') && parts[1].ends_with('"') && parts[1].len() > 2,
        "invalid cvt mode name"
    );
    let clock: f64 = parts[2].parse()?;
    anyhow::ensure!(
        clock.is_finite() && clock > 0.0 && clock * 1_000_000.0 <= u32::MAX as f64,
        "invalid cvt pixel clock"
    );
    anyhow::ensure!(
        matches!(parts[11], "+hsync" | "-hsync") && matches!(parts[12], "+vsync" | "-vsync"),
        "unsupported cvt sync flags"
    );
    let mut timing = [0u32; 8];
    for (value, field) in timing.iter_mut().zip(&parts[3..11]) {
        *value = u32::from(field.parse::<u16>()?);
    }
    let ordered = |axis: &[u32]| axis[0] > 0 && axis.windows(2).all(|pair| pair[0] < pair[1]);
    anyhow::ensure!(
        ordered(&timing[..4]) && ordered(&timing[4..]),
        "unordered cvt timings"
    );
    timing[0] = w;
    timing[4] = h;
    anyhow::ensure!(
        ordered(&timing[..4]) && ordered(&timing[4..]),
        "requested dimensions exceed cvt porch/sync bounds"
    );
    let mut args = vec![parts[2].to_owned()];
    args.extend(timing.iter().map(u32::to_string));
    args.extend([parts[11].to_owned(), parts[12].to_owned()]);
    Ok(args)
}

/// The capture root must be exactly the sole active DUMMY0 rectangle at 0,0.
/// Do not mistake a misleading mode name for the X server's actual geometry.
fn parse_dummy_display_size(output: &str) -> anyhow::Result<(u32, u32)> {
    let mut root_size = None;
    let mut dummy_size = None;
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.first() == Some(&"Screen") {
            anyhow::ensure!(root_size.is_none(), "ambiguous capture root geometry");
            if let Some(current) = fields.iter().position(|field| *field == "current") {
                anyhow::ensure!(
                    fields.get(current + 2) == Some(&"x"),
                    "invalid root geometry"
                );
                let w = fields
                    .get(current + 1)
                    .ok_or_else(|| anyhow::anyhow!("missing root width"))?
                    .parse::<u32>()?;
                let h = fields
                    .get(current + 3)
                    .ok_or_else(|| anyhow::anyhow!("missing root height"))?
                    .trim_end_matches(',')
                    .parse::<u32>()?;
                root_size = Some((w, h));
            }
        }
        // An active output has a WxH+X+Y (or negative-position) geometry token.
        // Inactive connected outputs have no such token and are harmless.
        let active_geometry = fields.iter().skip(2).any(|field| {
            field.as_bytes().first().is_some_and(u8::is_ascii_digit)
                && field.contains('x')
                && field.contains(['+', '-'])
        });
        if fields.get(1) == Some(&"connected") && active_geometry {
            anyhow::ensure!(
                fields.first() == Some(&"DUMMY0"),
                "another output is active on capture root"
            );
        }
        if fields.first() == Some(&"DUMMY0") && fields.get(1) == Some(&"connected") {
            anyhow::ensure!(dummy_size.is_none(), "ambiguous DUMMY0 geometry");
            for field in &fields[2..] {
                if let Some(geometry) = field.strip_suffix("+0+0") {
                    if let Some((w, h)) = geometry.split_once('x') {
                        dummy_size = Some((w.parse::<u32>()?, h.parse::<u32>()?));
                    }
                }
            }
        }
    }
    let size = dummy_size.ok_or_else(|| anyhow::anyhow!("no active DUMMY0 at origin"))?;
    anyhow::ensure!(
        size.0 > 0 && size.1 > 0 && root_size == Some(size),
        "DUMMY0 does not cover the complete capture root"
    );
    Ok(size)
}

fn dummy_display_size(x_display: &str) -> anyhow::Result<(u32, u32)> {
    let output = Command::new("xrandr")
        .arg("--current")
        .env("DISPLAY", x_display)
        .env("LC_ALL", "C")
        .output()?;
    anyhow::ensure!(output.status.success(), "xrandr geometry query failed");
    parse_dummy_display_size(std::str::from_utf8(&output.stdout)?)
}

fn resize_display_or_previous(
    x_display: &str,
    previous: (u32, u32),
    requested: (u32, u32),
) -> Option<(u32, u32)> {
    if let Err(error) = resize_display(x_display, requested.0, requested.1) {
        tracing::warn!(%error, ?previous, ?requested, "dummy resize failed; preserving capture configuration");
        // A failed command normally leaves the old mode intact. Confirm that
        // before acknowledging it; uncertain/partially applied resizes must
        // not falsely claim the requested size or a successful rollback.
        return (dummy_display_size(x_display).ok() == Some(previous)).then_some(previous);
    }
    Some(requested)
}

/// Exact modes are deliberately limited to the virtual DUMMY0 output.
/// The generic X11 backend's physical-monitor timing behavior is unchanged.
fn resize_display(x_display: &str, w: u32, h: u32) -> anyhow::Result<()> {
    // Refuse non-dummy or multi-output capture roots before creating a mode.
    dummy_display_size(x_display)?;
    // Old CVT-derived names can already describe incorrect active dimensions.
    // Keep corrected modes in a separate namespace so those cannot be reused.
    let mode_name = format!("bpane-exact-{w}x{h}_60");
    let cvt = Command::new("cvt")
        .args([w.to_string(), h.to_string(), "60".to_owned()])
        .env("LC_ALL", "C")
        .output()?;
    anyhow::ensure!(cvt.status.success(), "cvt mode generation failed");
    let args = exact_dummy_mode_args(std::str::from_utf8(&cvt.stdout)?, w, h)?;
    // --newmode/--addmode may fail when the same corrected mode already exists.
    // Still attempt the switch, but require both command success and observed
    // exact geometry; neither mode names nor ignored errors establish success.
    let _ = Command::new("xrandr")
        .arg("--newmode")
        .arg(&mode_name)
        .args(&args)
        .env("DISPLAY", x_display)
        .output()?;
    let _ = Command::new("xrandr")
        .args(["--addmode", "DUMMY0", &mode_name])
        .env("DISPLAY", x_display)
        .output()?;
    let switch = Command::new("xrandr")
        .args(["--output", "DUMMY0", "--mode", &mode_name])
        .env("DISPLAY", x_display)
        .output()?;
    anyhow::ensure!(
        switch.status.success(),
        "xrandr mode switch failed: {}",
        String::from_utf8_lossy(&switch.stderr).trim()
    );
    std::thread::sleep(std::time::Duration::from_millis(100));
    let actual = dummy_display_size(x_display)?;
    anyhow::ensure!(
        actual == (w, h),
        "dummy mode geometry mismatch: requested {w}x{h}, observed {}x{}",
        actual.0,
        actual.1
    );
    tracing::debug!(mode = %mode_name, "exact dummy mode switch verified");
    Ok(())
}

/// Extract one complete NAL unit from the buffer (Annex B format).
fn extract_nal(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    if buf.len() < 8 {
        return None;
    }

    let first = find_start_code(buf, 0)?;
    let search_from = first + 3;
    if let Some(second) = find_start_code(buf, search_from) {
        let nal = buf[first..second].to_vec();
        buf.drain(..second);
        return Some(nal);
    }

    if buf.len() > 4 * 1024 * 1024 {
        tracing::warn!(len = buf.len(), "NAL buffer too large, flushing");
        buf.clear();
    }
    None
}

fn env_or_default(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_or_parse<T: FromStr>(key: &str, default: T) -> T {
    env::var(key)
        .ok()
        .and_then(|v| v.parse::<T>().ok())
        .unwrap_or(default)
}

fn find_start_code(buf: &[u8], from: usize) -> Option<usize> {
    if buf.len() < from + 3 {
        return None;
    }
    for i in from..buf.len() - 2 {
        if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            if i > 0 && buf[i - 1] == 0 {
                return Some(i - 1);
            }
            return Some(i);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const CVT_1360: &str = "# 1360x768 59.80 Hz\nModeline \"1360x768_60.00\" 84.75 1366 1431 1567 1776 768 771 781 798 -hsync +vsync\n";
    const CVT_1280: &str =
        "Modeline \"1280x720_60.00\" 74.50 1280 1344 1472 1664 720 723 728 748 -hsync +vsync";
    const DUMMY_1360: &str = "Screen 0: minimum 64 x 64, current 1360 x 768, maximum 32767 x 32767\nDUMMY0 connected primary 1360x768+0+0 (normal left inverted right x axis y axis) 0mm x 0mm\n   bpane-exact-1360x768_60 59.80*\nDUMMY1 disconnected (normal left inverted right x axis y axis)\n";

    /// One Annex B unit of the given type; `long` selects a four-byte start code.
    fn nal(nal_type: u8, long: bool) -> EncodedFrame {
        let mut data = if long {
            vec![0, 0, 0, 1]
        } else {
            vec![0, 0, 1]
        };
        // nal_ref_idc 3, then a first payload byte as x264 writes it: the
        // slice header of an I slice (0x88) or of a P slice (0x9a).
        data.extend([0x60 | nal_type, if nal_type == 5 { 0x88 } else { 0x9a }]);
        EncodedFrame {
            data,
            is_keyframe: matches!(nal_type, 5 | 6 | 7 | 8),
            pts_us: 0,
            width: 2,
            height: 2,
        }
    }

    fn forward_all(
        policy: &mut NalBackpressure,
        nal_tx: &std_mpsc::SyncSender<EncodedFrame>,
        nal_types: &[u8],
    ) {
        for &nal_type in nal_types {
            // As x264 does: only the IDR slice after its headers is short.
            let frame = nal(nal_type, nal_type != 5);
            policy.forward(nal_tx, nal_unit_type(&frame.data), frame);
        }
    }

    fn drain(nal_rx: &std_mpsc::Receiver<EncodedFrame>) -> Vec<u8> {
        nal_rx
            .try_iter()
            .map(|frame| nal_unit_type(&frame.data))
            .collect()
    }

    #[test]
    fn nal_type_is_read_behind_three_and_four_byte_start_codes() {
        for nal_type in [1, 5, 6, 7, 8] {
            assert_eq!(nal_unit_type(&nal(nal_type, true).data), nal_type);
            assert_eq!(nal_unit_type(&nal(nal_type, false).data), nal_type);
        }
        assert_eq!(nal_unit_type(&[0, 0, 1]), 0);
        assert_eq!(nal_unit_type(&[0, 0, 0, 1]), 0);
        assert_eq!(nal_unit_type(&[]), 0);
    }

    #[test]
    fn bitrate_hint_maxrate_saturates_instead_of_overflowing() {
        assert_eq!(maxrate_kbps(4_000_000), 8_000);
        assert_eq!(maxrate_kbps(u32::MAX / 2 + 1), u32::MAX / 1000);
        assert_eq!(maxrate_kbps(u32::MAX), u32::MAX / 1000);
    }

    #[test]
    fn backpressure_withholds_deltas_until_the_next_complete_keyframe() {
        let (nal_tx, nal_rx) = std_mpsc::sync_channel(4);
        let mut policy = NalBackpressure::default();
        // The bridge stalls: four deltas fill the channel, the fifth is lost.
        forward_all(&mut policy, &nal_tx, &[1, 1, 1, 1, 1]);
        assert_eq!(drain(&nal_rx), [1, 1, 1, 1]);
        // The bridge has caught up, but these deltas reference the lost one.
        forward_all(&mut policy, &nal_tx, &[1, 1]);
        assert_eq!(drain(&nal_rx), [0u8; 0]);
        // The next keyframe group is delivered whole and the stream resumes.
        forward_all(&mut policy, &nal_tx, &[7, 8, 5, 1]);
        assert_eq!(drain(&nal_rx), [7, 8, 5, 1]);
        forward_all(&mut policy, &nal_tx, &[1, 1, 7, 8]);
        assert_eq!(drain(&nal_rx), [1, 1, 7, 8]);
    }

    #[test]
    fn keyframe_group_dropped_in_part_does_not_resume_the_stream() {
        let (nal_tx, nal_rx) = std_mpsc::sync_channel(2);
        let mut policy = NalBackpressure::default();
        // Channel full exactly when a keyframe group starts: its SPS is lost.
        forward_all(&mut policy, &nal_tx, &[1, 1, 7]);
        assert_eq!(drain(&nal_rx), [1, 1]);
        // Room again, but an IDR without its parameter sets must not resume,
        // nor may the deltas that depend on it.
        forward_all(&mut policy, &nal_tx, &[8, 5, 1, 1]);
        assert_eq!(drain(&nal_rx), [0u8; 0]);
        // Next group: the headers fit, the IDR slice does not.
        forward_all(&mut policy, &nal_tx, &[7, 8, 5, 1]);
        assert_eq!(drain(&nal_rx), [7, 8]);
        // Only a group queued completely restarts the deltas.
        forward_all(&mut policy, &nal_tx, &[7, 8]);
        assert_eq!(drain(&nal_rx), [7, 8]);
        forward_all(&mut policy, &nal_tx, &[5, 1]);
        assert_eq!(drain(&nal_rx), [5, 1]);
    }

    #[test]
    fn keyframe_without_repeated_headers_still_resumes_after_a_lost_one() {
        let (nal_tx, nal_rx) = std_mpsc::sync_channel(1);
        let mut policy = NalBackpressure::default();
        forward_all(&mut policy, &nal_tx, &[1, 5]);
        assert_eq!(drain(&nal_rx), [1]);
        forward_all(&mut policy, &nal_tx, &[1]);
        assert_eq!(drain(&nal_rx), [0u8; 0]);
        forward_all(&mut policy, &nal_tx, &[5]);
        assert_eq!(drain(&nal_rx), [5]);
        forward_all(&mut policy, &nal_tx, &[1]);
        assert_eq!(drain(&nal_rx), [1]);
    }

    #[test]
    fn no_op_resize_rechecks_actual_geometry_after_failed_or_external_resize() {
        let previous = (1360, 768);
        assert!(!display_resize_needed(previous, previous, || Some(
            previous
        )));
        assert!(display_resize_needed(previous, previous, || None));
        assert!(display_resize_needed(previous, previous, || Some((
            1366, 768
        ))));
        assert!(display_resize_needed(previous, (1280, 720), || panic!(
            "changed sizes are verified during the switch"
        )));
    }

    #[test]
    fn exact_dummy_mode_corrects_libxcvt_1366_substitution_without_changing_timings() {
        let args = exact_dummy_mode_args(CVT_1360, 1360, 768).unwrap();
        assert_eq!(
            args,
            [
                "84.75", "1360", "1431", "1567", "1776", "768", "771", "781", "798", "-hsync",
                "+vsync"
            ]
        );
    }

    #[test]
    fn exact_dummy_mode_leaves_ordinary_cvt_timings_unchanged() {
        let args = exact_dummy_mode_args(CVT_1280, 1280, 720).unwrap();
        assert_eq!(
            args.join(" "),
            "74.50 1280 1344 1472 1664 720 723 728 748 -hsync +vsync"
        );
    }

    #[test]
    fn exact_dummy_mode_receives_the_callers_even_clamped_dimensions() {
        let normalized = normalized_resize_dimensions(1361, 769);
        assert_eq!(normalized, (1360, 768));
        let args = exact_dummy_mode_args(CVT_1360, normalized.0, normalized.1).unwrap();
        assert_eq!(
            (&args[1], &args[5]),
            (&"1360".to_owned(), &"768".to_owned())
        );
        assert_eq!(normalized_resize_dimensions(0, 1), (320, 200));
        assert_eq!(
            normalized_resize_dimensions(u32::MAX, u32::MAX),
            (3840, 2160)
        );
        assert!(exact_dummy_mode_args(CVT_1360, 1361, 769).is_err());
    }

    #[test]
    fn exact_dummy_mode_rejects_missing_extra_ambiguous_or_unsupported_fields() {
        for output in [
            "",
            "Modeline",
            "Modeline \"name\"",
            "# no mode",
            "Modeline \"name\" 74.50",
        ] {
            assert!(
                exact_dummy_mode_args(output, 1280, 720).is_err(),
                "{output}"
            );
        }
        for output in [
            format!("{CVT_1280}\n{CVT_1280}"),
            format!("{CVT_1280} interlace"),
            CVT_1280.replace("-hsync", "--output"),
            CVT_1280.replace("+vsync", "+hsync"),
            CVT_1280.replace("\"1280x720_60.00\"", "unquoted"),
        ] {
            assert!(
                exact_dummy_mode_args(&output, 1280, 720).is_err(),
                "{output}"
            );
        }
    }

    #[test]
    fn exact_dummy_mode_rejects_nonfinite_or_overflowing_clocks_and_timings() {
        for clock in ["NaN", "inf", "-1", "0", "1e100", "broken"] {
            assert!(exact_dummy_mode_args(&CVT_1280.replace("74.50", clock), 1280, 720).is_err());
        }
        for value in ["65536", "4294967296", "-1", "1664.5", "bad"] {
            assert!(exact_dummy_mode_args(&CVT_1280.replace("1664", value), 1280, 720).is_err());
        }
        assert!(exact_dummy_mode_args(CVT_1280, 0, 720).is_err());
        assert!(exact_dummy_mode_args(CVT_1280, 1280, u32::MAX).is_err());
    }

    #[test]
    fn exact_dummy_mode_rejects_unordered_source_or_adjusted_porches() {
        for output in [
            CVT_1280.replace("1280 1344", "0 1344"),
            CVT_1280.replace("1280 1344", "1344 1344"),
            CVT_1280.replace("1344 1472", "1473 1472"),
            CVT_1280.replace("1472 1664", "1664 1664"),
            CVT_1280.replace("720 723", "724 723"),
            CVT_1280.replace("723 728", "728 728"),
            CVT_1280.replace("728 748", "749 748"),
        ] {
            assert!(
                exact_dummy_mode_args(&output, 1280, 720).is_err(),
                "{output}"
            );
        }
        assert!(exact_dummy_mode_args(CVT_1280, 1344, 720).is_err());
        assert!(exact_dummy_mode_args(CVT_1280, 1280, 724).is_err());
    }

    #[test]
    fn dummy_geometry_uses_observed_root_and_output_not_mode_names() {
        assert_eq!(parse_dummy_display_size(DUMMY_1360).unwrap(), (1360, 768));
        // The old CVT mode name lies; the active rectangle/root is authoritative.
        let stale = DUMMY_1360
            .replace("current 1360", "current 1366")
            .replace("1360x768+0+0", "1366x768+0+0");
        assert_eq!(parse_dummy_display_size(&stale).unwrap(), (1366, 768));
        assert_eq!(
            parse_dummy_display_size(&DUMMY_1360.replace(" primary", "")).unwrap(),
            (1360, 768)
        );
    }

    #[test]
    fn dummy_geometry_refuses_other_active_outputs_offsets_and_ambiguous_roots() {
        for output in [
            String::new(),
            DUMMY_1360.replace("DUMMY0 connected", "HDMI-1 connected"),
            DUMMY_1360.replace("current 1360", "current 1366"),
            DUMMY_1360.replace("+0+0", "+8+0"),
            DUMMY_1360.replace("+0+0", "-8+0"),
            format!("{DUMMY_1360}HDMI-1 connected 1360x768+0+0\n"),
            format!("{DUMMY_1360}DUMMY1 connected 1360x768+1360+0\n"),
            format!("{DUMMY_1360}DUMMY0 connected 1360x768+0+0\n"),
            format!("{DUMMY_1360}{DUMMY_1360}"),
        ] {
            assert!(parse_dummy_display_size(&output).is_err(), "{output}");
        }
        assert_eq!(
            parse_dummy_display_size(&format!(
                "{DUMMY_1360}DUMMY2 connected (normal left inverted right x axis y axis)\n"
            ))
            .unwrap(),
            (1360, 768)
        );
    }

    #[test]
    fn extract_nal_from_annex_b() {
        let mut buf = vec![
            0x00, 0x00, 0x00, 0x01, 0x67, 0xAA, 0xBB, 0x00, 0x00, 0x00, 0x01, 0x68, 0xCC, 0xDD,
            0x00, 0x00, 0x00, 0x01, 0x65, 0xEE,
        ];
        let nal1 = extract_nal(&mut buf).unwrap();
        assert_eq!(nal1, vec![0x00, 0x00, 0x00, 0x01, 0x67, 0xAA, 0xBB]);
        let nal2 = extract_nal(&mut buf).unwrap();
        assert_eq!(nal2, vec![0x00, 0x00, 0x00, 0x01, 0x68, 0xCC, 0xDD]);
        assert!(extract_nal(&mut buf).is_none());
    }

    #[test]
    fn extract_nal_3byte_start_code() {
        let mut buf = vec![
            0x00, 0x00, 0x01, 0x41, 0x11, 0x22, 0x00, 0x00, 0x01, 0x41, 0x33,
        ];
        let nal = extract_nal(&mut buf).unwrap();
        assert_eq!(nal, vec![0x00, 0x00, 0x01, 0x41, 0x11, 0x22]);
    }

    #[test]
    fn extract_nal_not_enough_data() {
        let mut buf = vec![0x00, 0x00, 0x01, 0x65, 0xAA];
        assert!(extract_nal(&mut buf).is_none());
    }

    #[test]
    fn clamp_capture_region_clips_and_even_aligns() {
        let region = CaptureRegion {
            x: 127,
            y: 63,
            w: 801,
            h: 601,
        };
        let clipped = clamp_capture_region(region, 1280, 720).expect("region should be valid");
        assert_eq!(clipped.x % 2, 0);
        assert_eq!(clipped.y % 2, 0);
        assert_eq!(clipped.w % 2, 0);
        assert_eq!(clipped.h % 2, 0);
        assert!(clipped.x + clipped.w <= 1280);
        assert!(clipped.y + clipped.h <= 720);
    }

    #[test]
    fn effective_capture_region_defaults_to_full_screen() {
        let full = effective_capture_region(1280, 720, None);
        assert_eq!(
            full,
            CaptureRegion {
                x: 0,
                y: 0,
                w: 1280,
                h: 720
            }
        );
    }

    #[test]
    fn effective_capture_region_uses_valid_tile_region() {
        let region = CaptureRegion {
            x: 128,
            y: 64,
            w: 640,
            h: 384,
        };
        let effective = effective_capture_region(1280, 720, Some(region));
        assert_eq!(effective, region);
    }
}
