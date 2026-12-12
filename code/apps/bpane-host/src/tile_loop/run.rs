//! Main run loop for the tile capture thread.
//!
//! The per-frame processing is delegated to methods in sibling files:
//! - `cdp_scroll.rs`: CDP hint processing and scroll detection
//! - `classify.rs`: two-pass video tile classification
//! - `scroll_emit.rs`: scroll residual analysis and dirty-set computation
//! - `emit.rs`: static/content split and tile emission
//! - `h264_region.rs`: H.264 region management
//! - `resize.rs`: screen resize handling

use tracing::warn;

use crate::capture::ffmpeg::CaptureRegion;
use crate::cdp_video::{HintRegionKind, PageHintState};
use crate::scroll::select_capture_frame_interval;

pub(super) fn capture_budget_wait(
    frame_interval: std::time::Duration,
    since_last: std::time::Duration,
) -> std::time::Duration {
    frame_interval.saturating_sub(since_last)
}

fn capture_timings_requested(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

pub(super) fn should_force_refresh_for_video_hint_drop(
    active_region: Option<CaptureRegion>,
    emitted_region: Option<crate::tiles::Rect>,
    hint: &PageHintState,
) -> bool {
    (active_region.is_some() || emitted_region.is_some())
        && (!hint.visible
            || !hint.focused
            || hint.region_kind != HintRegionKind::Video
            || hint.video_region.is_none())
}

impl super::TileCaptureThread {
    /// Run the tile capture loop. Blocks the current thread until the
    /// tile channel is closed or an unrecoverable error occurs.
    pub fn run(mut self) {
        // Explicit diagnostics only: read the environment once, and do not
        // sample phase clocks or log on the ordinary production hot path.
        let timings_enabled =
            capture_timings_requested(std::env::var("BPANE_CAPTURE_TIMINGS").ok().as_deref());
        let mut timed_capture_seq = 0u64;
        self.readback.set_timings(timings_enabled);
        // ── Constants ────────────────────────────────────────────
        const VIDEO_ENTER_SCORE: i8 = 5;
        const VIDEO_EXIT_SCORE: i8 = -1;
        const VIDEO_MAX_SCORE: i8 = 20;
        const VIDEO_DECAY_STREAK: u8 = 18;
        const VIDEO_MIN_HOLD_FRAMES: u8 = 12;
        const MIN_SCROLL_DY_PX: i32 = 2;
        const INPUT_MIN_SCROLL_DY_PX: i32 = 4;
        const MAX_CDP_SCROLL_DY_PX: i64 = crate::scroll::CONTENT_SCROLL_SEARCH_MAX_PX as i64;
        const CDP_CONTENT_DY_DIVERGENCE_LOG_PX: i32 = 3;
        const INPUT_SCROLL_MIN_CONFIDENCE: f32 = 0.80;
        const NO_INPUT_SCROLL_MIN_CONFIDENCE: f32 = 0.86;
        const SCROLL_SUPPRESS_VIDEO_FRAMES: u8 = 14;
        const SCROLL_RESIDUAL_FULL_REPAINT_RATIO: f32 =
            crate::scroll::SCROLL_RESIDUAL_FULL_REPAINT_RATIO_DEFAULT;
        const SCROLL_THIN_MODE_RESIDUAL_RATIO: f32 = 0.14;
        const SCROLL_THIN_REPAIR_QUIET_FRAMES: u8 = 5;
        const REGION_RECONFIG_STABLE_FRAMES: u8 = 2;
        const REGION_RECONFIG_MIN_INTERVAL_MS: u64 = 350;
        const REGION_MIN_CANDIDATES: u32 = 6;
        const REGION_DENSE_CANDIDATES: u32 = 18;
        const MIN_VIDEO_BBOX_WIDTH_TILES: u16 = 4;
        const MIN_VIDEO_BBOX_HEIGHT_TILES: u16 = 3;
        const MIN_VIDEO_BBOX_AREA_RATIO: f32 = 0.10;
        const EDITABLE_QOI_TILE_MARGIN: u16 = 2;
        const EDITABLE_HINT_HOLD_MS: u64 = 450;
        const KEY_INPUT_QOI_BOOST_MS: u64 = 800;

        // Send initial grid config
        let grid_frame = self.emitter.emit_grid_config(&self.grid);
        if self.tile_tx.blocking_send(grid_frame).is_err() {
            return;
        }

        loop {
            if self.tile_tx.is_closed() {
                return;
            }
            if self.picture_pause_turn() {
                continue;
            }
            // ── Frame timing ─────────────────────────────────────
            let frame_interval = select_capture_frame_interval(
                self.base_frame_interval,
                self.scroll_active_frame_interval,
                self.scroll_active_capture_frames_remaining,
            );
            // ── Cache miss handling ──────────────────────────────
            let mut force_refresh = self.prev_frame.is_none();
            while let Ok((frame_seq, col, row, hash)) = self.cache_miss_rx.try_recv() {
                self.emitter.handle_cache_miss(col, row, hash);
                self.client_cache_miss_reports_total =
                    self.client_cache_miss_reports_total.saturating_add(1);
                tracing::trace!(
                    frame_seq,
                    col,
                    row,
                    hash,
                    "tile cache miss reported by client"
                );
            }
            // Requested snapshots are rate limited. One deferred by the limit
            // is admitted by a later pass of this loop, also on an idle page.
            if self
                .emitter
                .admit_requested_snapshot(std::time::Instant::now())
            {
                force_refresh = true;
                // The snapshot may serve a viewer that has no counters yet.
                self.scroll_stats_gate.request_resend();
            }
            if !force_refresh {
                let hint = {
                    let guard = match self.browser_video_hint.lock() {
                        Ok(g) => g,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    *guard
                };
                if should_force_refresh_for_video_hint_drop(
                    self.region_committer.active,
                    self.emitter.current_video_region(),
                    &hint,
                ) {
                    force_refresh = true;
                }
            }

            // ── Damage gating ────────────────────────────────────
            let has_damage = match self.damage.as_mut() {
                Some(dt) => dt.poll(),
                None => true,
            };
            if !has_damage && !force_refresh {
                // Telemetry held back by its rate limit converges while idle.
                if !self.send_scroll_stats_if_due(std::time::Instant::now()) {
                    return;
                }
                if let Some(dt) = self.damage.as_mut() {
                    dt.wait_for_damage(std::time::Duration::from_millis(50));
                }
                continue;
            }

            let now = std::time::Instant::now();
            let budget_wait =
                capture_budget_wait(frame_interval, now.duration_since(self.last_capture));
            if !budget_wait.is_zero() {
                std::thread::sleep(budget_wait);
            }
            let now = std::time::Instant::now();
            self.last_capture = now;

            // ── Resize check ─────────────────────────────────────
            if self.handle_resize(now) {
                continue;
            }

            // ── Capture ──────────────────────────────────────────
            let timing_start = timings_enabled.then(std::time::Instant::now);
            let mut readback_timing = crate::capture::readback_timing::ReadbackTiming {
                enabled: timings_enabled,
                ..Default::default()
            };
            self.frame_damage_bounds = self
                .damage
                .as_mut()
                .and_then(|dt| dt.begin_capture_for_size(self.screen_w, self.screen_h));
            let damage_observation = self
                .damage
                .as_ref()
                .map(|dt| dt.observation())
                .unwrap_or_default();
            let mut rgba = std::mem::take(&mut self.capture_scratch);
            let size = (self.screen_w, self.screen_h);
            // Keep active video ownership on the established capture path.
            let full = force_refresh
                || self.region_committer.active.is_some()
                || self.emitter.current_video_region().is_some();
            let result = self.readback.capture(
                size,
                self.frame_damage_bounds,
                full,
                self.prev_frame.as_deref(),
                &mut rgba,
                |region, target| match region {
                    Some(region) => self.cap.capture_into_frame_timed(
                        region,
                        size,
                        target,
                        &mut readback_timing,
                    ),
                    None => self.cap.capture_region_raw_into_timed(
                        (0, 0, size.0, size.1),
                        target,
                        &mut readback_timing,
                    ),
                },
            );
            let readback = match result {
                Ok(stats) => stats,
                Err(e) => {
                    warn!("tile capture: GetImage failed: {e}");
                    self.capture_scratch = rgba;
                    // Damage was acknowledged before the failed read. Force a
                    // full retry, not only whatever happens to repaint afterward.
                    self.prev_frame = None;
                    if let Some(dt) = self.damage.as_mut() {
                        dt.force_refresh();
                    }
                    continue;
                }
            };
            if readback.fallback {
                force_refresh = true;
                self.frame_damage_bounds = None;
            }
            self.grid.advance_frame();
            let stride = self.screen_w as usize * 4;
            let capture_done = timings_enabled.then(std::time::Instant::now);

            // ── Phase 1: CDP hints + scroll detection ────────────
            let cdp = self.process_cdp_and_scroll(
                &rgba,
                stride,
                now,
                EDITABLE_HINT_HOLD_MS,
                KEY_INPUT_QOI_BOOST_MS,
                EDITABLE_QOI_TILE_MARGIN,
                MAX_CDP_SCROLL_DY_PX,
                CDP_CONTENT_DY_DIVERGENCE_LOG_PX,
                MIN_SCROLL_DY_PX,
                INPUT_MIN_SCROLL_DY_PX,
                INPUT_SCROLL_MIN_CONFIDENCE,
                NO_INPUT_SCROLL_MIN_CONFIDENCE,
                SCROLL_SUPPRESS_VIDEO_FRAMES,
            );
            let scroll_done = timings_enabled.then(std::time::Instant::now);

            // ── Phase 2: Video classification ────────────────────
            let classify = self.classify_tiles(
                &rgba,
                stride,
                readback.verified_region,
                cdp.cdp_video_region_hint,
                cdp.cdp_hint_tile_bounds,
                VIDEO_ENTER_SCORE,
                VIDEO_EXIT_SCORE,
                VIDEO_MAX_SCORE,
                VIDEO_DECAY_STREAK,
                VIDEO_MIN_HOLD_FRAMES,
                REGION_MIN_CANDIDATES,
                REGION_DENSE_CANDIDATES,
                MIN_VIDEO_BBOX_WIDTH_TILES,
                MIN_VIDEO_BBOX_HEIGHT_TILES,
                MIN_VIDEO_BBOX_AREA_RATIO,
            );
            let classify_done = timings_enabled.then(std::time::Instant::now);
            let classification_work = classify.work;

            // ── Phase 3: Scroll residual + dirty set ─────────────
            let scroll = self.compute_scroll_and_dirty(
                &rgba,
                stride,
                force_refresh,
                cdp.detected_scroll_frame,
                cdp.pending_scrolls,
                cdp.pending_scroll_dy_sum,
                cdp.input_scroll_dir,
                cdp.cdp_scroll_dy_px,
                SCROLL_RESIDUAL_FULL_REPAINT_RATIO,
                SCROLL_THIN_MODE_RESIDUAL_RATIO,
                SCROLL_THIN_REPAIR_QUIET_FRAMES,
            );
            let dirty_done = timings_enabled.then(std::time::Instant::now);
            let dirty_tiles = if timings_enabled {
                scroll.all_dirty.len()
            } else {
                0
            };

            // Commit video ownership before emitting this same capture. On
            // removal, the page may never damage again: deferring the clear
            // until after emission strands the last video image indefinitely.
            let cdp_has_video =
                cdp.cdp_video_region_hint.is_some() && self.scroll_cooldown_frames == 0;
            self.update_h264_region(
                cdp.cdp_video_region_hint,
                cdp_has_video,
                now,
                REGION_RECONFIG_STABLE_FRAMES,
                REGION_RECONFIG_MIN_INTERVAL_MS,
            );

            // ── Phase 4: Tile emission ───────────────────────────
            if !self.emit_tiles(
                &rgba,
                stride,
                scroll.all_dirty,
                &scroll.detected_scroll_frame,
                &classify.latched_video_tiles,
                cdp.cdp_video_region_hint,
                classify.cdp_motion_tiles,
                cdp.editable_qoi_tile_bounds,
                cdp.key_input_qoi_boost,
                scroll.scroll_residual_ratio,
                scroll.scroll_residual_fallback_full,
                scroll.scroll_residual_tiles_frame,
                scroll.scroll_potential_tiles_frame,
                scroll.scroll_saved_tiles_frame,
                scroll.scroll_saved_ratio_frame,
                scroll.scroll_emit_ratio_frame,
                scroll.scroll_thin_mode_frame,
                scroll.scroll_thin_repair_frame,
            ) {
                return; // channel closed
            }
            let encode_send_done = timings_enabled.then(std::time::Instant::now);

            // ── Phase 5: Send frames + cleanup ───────────────────
            if let Some(previous) = self.prev_frame.replace(rgba) {
                self.capture_scratch = previous;
            }
            if let (
                Some(start),
                Some(capture),
                Some(scroll),
                Some(classify),
                Some(dirty),
                Some(encode_send),
            ) = (
                timing_start,
                capture_done,
                scroll_done,
                classify_done,
                dirty_done,
                encode_send_done,
            ) {
                timed_capture_seq = timed_capture_seq.wrapping_add(1);
                // Microseconds; total excludes cadence/idle waits and resize
                // checks. Dirty includes scroll sideband sends; encode_send
                // includes video ownership updates and channel backpressure,
                // not final network delivery.
                tracing::warn!(
                    target: "bpane_capture_timings",
                    capture_seq = timed_capture_seq,
                    capture_us = capture.duration_since(start).as_micros() as u64,
                    scroll_us = scroll.duration_since(capture).as_micros() as u64,
                    classify_us = classify.duration_since(scroll).as_micros() as u64,
                    dirty_us = dirty.duration_since(classify).as_micros() as u64,
                    encode_send_us = encode_send.duration_since(dirty).as_micros() as u64,
                    total_us = start.elapsed().as_micros() as u64,
                    budget_wait_us = budget_wait.as_micros() as u64,
                    interval_us = frame_interval.as_micros() as u64,
                    dirty_tiles,
                    readback_regional = readback.regional,
                    readback_choice = readback.choice.label(),
                    damage_reason = damage_observation.reason.label(),
                    damage_rects = damage_observation.rects,
                    damage_area = damage_observation.bounds.map(|(_, _, w, h)| u64::from(w) * u64::from(h)).unwrap_or(0),
                    damage_width = damage_observation.geometry.0,
                    damage_height = damage_observation.geometry.1,
                    classify_current_tiles = classification_work.current_tiles,
                    classify_previous_tiles = classification_work.previous_tiles,
                    classify_reused_tiles = classification_work.reused_tiles,
                    classify_inactive_tiles = classification_work.inactive_tiles,
                    readback_fallback = readback.fallback,
                    readback_requested_pixels = readback.requested_pixels,
                    readback_repair_bytes = readback.repair_bytes,
                    readback_repair_us = readback.repair_us,
                    x11_request_us = readback_timing.request_us,
                    x11_copy_us = readback_timing.copy_us,
                    x11_copy_bytes = readback_timing.copy_bytes,
                    x11_shm_requests = readback_timing.shm_requests,
                    x11_get_image_requests = readback_timing.get_image_requests,
                    force_refresh,
                    "capture timings"
                );
            }
        }
    }
}

#[cfg(test)]
mod timing_tests {
    use super::capture_timings_requested;

    #[test]
    fn phase_timings_are_explicitly_opt_in() {
        for value in [None, Some(""), Some("0"), Some("false"), Some("unexpected")] {
            assert!(!capture_timings_requested(value));
        }
        for value in ["1", "true", "YES", " on "] {
            assert!(capture_timings_requested(Some(value)));
        }
    }
}
