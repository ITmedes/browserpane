//! Scroll frame emission: send ScrollCopy, GridOffset, ScrollStats
//! frames via tile_tx, plus diagnostic logging.

use super::frame_types::{DetectedScrollFrame, ScrollEmitResult};
use crate::scroll::should_emit_scroll_copy;

use super::scroll_residual::ScrollResidualResult;

impl super::TileCaptureThread {
    /// Emit ScrollCopy, GridOffset, and ScrollStats frames via tile_tx.
    /// Returns the final `ScrollEmitResult`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_scroll_frames(
        &mut self,
        detected_scroll_frame: Option<DetectedScrollFrame>,
        pending_scrolls: i32,
        pending_scroll_dy_sum: i32,
        input_scroll_dir: i32,
        cdp_scroll_dy_px: Option<i16>,
        residual: ScrollResidualResult,
    ) -> ScrollEmitResult {
        let emit_scroll_copy = should_emit_scroll_copy(
            residual.scroll_residual_fallback_full,
            residual.scroll_saved_tiles_frame,
        );
        if detected_scroll_frame.is_some()
            && !residual.scroll_residual_fallback_full
            && matches!(residual.scroll_saved_tiles_frame, Some(0))
        {
            self.scroll_zero_saved_batches_total =
                self.scroll_zero_saved_batches_total.saturating_add(1);
        }
        if let Some(ref dsf) = detected_scroll_frame {
            if emit_scroll_copy {
                self.emitter.apply_scroll_copy_to_hashes(
                    &self.grid,
                    dsf.dy,
                    self.grid_offset_y,
                    crate::tiles::Rect::new(
                        0,
                        dsf.region_top,
                        dsf.region_right,
                        dsf.region_bottom.saturating_sub(dsf.region_top),
                    ),
                );
                let scroll_frame = bpane_protocol::TileMessage::ScrollCopy {
                    dx: 0,
                    dy: dsf.dy,
                    region_top: dsf.region_top,
                    region_bottom: dsf.region_bottom,
                    region_right: dsf.region_right,
                }
                .to_frame();
                if self.tile_tx.blocking_send(scroll_frame).is_err() {
                    return ScrollEmitResult {
                        all_dirty: residual.all_dirty,
                        detected_scroll_frame,
                        scroll_residual_ratio: residual.scroll_residual_ratio,
                        scroll_residual_fallback_full: residual.scroll_residual_fallback_full,
                        scroll_residual_tiles_frame: residual.scroll_residual_tiles_frame,
                        scroll_potential_tiles_frame: residual.scroll_potential_tiles_frame,
                        scroll_saved_tiles_frame: residual.scroll_saved_tiles_frame,
                        scroll_saved_ratio_frame: residual.scroll_saved_ratio_frame,
                        scroll_emit_ratio_frame: residual.scroll_emit_ratio_frame,
                        scroll_thin_mode_frame: residual.scroll_thin_mode_frame,
                        scroll_thin_repair_frame: residual.scroll_thin_repair_frame,
                    };
                }
            }

            let offset_frame = bpane_protocol::TileMessage::GridOffset {
                offset_x: 0,
                offset_y: self.grid_offset_y as i16,
            }
            .to_frame();
            if self.tile_tx.blocking_send(offset_frame).is_err() {
                return ScrollEmitResult {
                    all_dirty: residual.all_dirty,
                    detected_scroll_frame,
                    scroll_residual_ratio: residual.scroll_residual_ratio,
                    scroll_residual_fallback_full: residual.scroll_residual_fallback_full,
                    scroll_residual_tiles_frame: residual.scroll_residual_tiles_frame,
                    scroll_potential_tiles_frame: residual.scroll_potential_tiles_frame,
                    scroll_saved_tiles_frame: residual.scroll_saved_tiles_frame,
                    scroll_saved_ratio_frame: residual.scroll_saved_ratio_frame,
                    scroll_emit_ratio_frame: residual.scroll_emit_ratio_frame,
                    scroll_thin_mode_frame: residual.scroll_thin_mode_frame,
                    scroll_thin_repair_frame: residual.scroll_thin_repair_frame,
                };
            }

            let cdp_scroll_dir = cdp_scroll_dy_px.map(|dy| (dy as i32).signum()).unwrap_or(0);
            let min_scroll_dy_px = if pending_scrolls > 0 { 4 } else { 2 };
            tracing::debug!(
                source = dsf.source,
                dy = dsf.dy,
                confidence = format!("{:.2}", dsf.confidence),
                offset_y = self.grid_offset_y,
                row_shift = dsf.row_shift,
                scroll_copy = emit_scroll_copy,
                scrolls = pending_scrolls,
                input_dy_sum = pending_scroll_dy_sum,
                input_dir = input_scroll_dir,
                cdp_dir = cdp_scroll_dir,
                dir_match = dsf.direction_matches,
                min_scroll_dy_px,
                min_confidence = dsf.min_confidence.map(|c| format!("{:.2}", c)),
                "scroll detected"
            );
        }

        // Export cumulative host-side residual telemetry to client.
        if !self.send_scroll_stats_if_due(self.last_capture) {
            return ScrollEmitResult {
                all_dirty: residual.all_dirty,
                detected_scroll_frame,
                scroll_residual_ratio: residual.scroll_residual_ratio,
                scroll_residual_fallback_full: residual.scroll_residual_fallback_full,
                scroll_residual_tiles_frame: residual.scroll_residual_tiles_frame,
                scroll_potential_tiles_frame: residual.scroll_potential_tiles_frame,
                scroll_saved_tiles_frame: residual.scroll_saved_tiles_frame,
                scroll_saved_ratio_frame: residual.scroll_saved_ratio_frame,
                scroll_emit_ratio_frame: residual.scroll_emit_ratio_frame,
                scroll_thin_mode_frame: residual.scroll_thin_mode_frame,
                scroll_thin_repair_frame: residual.scroll_thin_repair_frame,
            };
        }

        ScrollEmitResult {
            all_dirty: residual.all_dirty,
            detected_scroll_frame,
            scroll_residual_ratio: residual.scroll_residual_ratio,
            scroll_residual_fallback_full: residual.scroll_residual_fallback_full,
            scroll_residual_tiles_frame: residual.scroll_residual_tiles_frame,
            scroll_potential_tiles_frame: residual.scroll_potential_tiles_frame,
            scroll_saved_tiles_frame: residual.scroll_saved_tiles_frame,
            scroll_saved_ratio_frame: residual.scroll_saved_ratio_frame,
            scroll_emit_ratio_frame: residual.scroll_emit_ratio_frame,
            scroll_thin_mode_frame: residual.scroll_thin_mode_frame,
            scroll_thin_repair_frame: residual.scroll_thin_repair_frame,
        }
    }

    /// Send the cumulative ScrollStats telemetry when the gate allows it: a
    /// counter changed since the last frame sent and the minimum interval has
    /// elapsed. Called for every admitted capture and from the idle wait, so
    /// the latest values still reach viewers once the page settles.
    ///
    /// Returns `false` if the tile channel is closed.
    pub(crate) fn send_scroll_stats_if_due(&mut self, now: std::time::Instant) -> bool {
        let scroll_stats = self.scroll_stats_message();
        match self.scroll_stats_gate.take_due(scroll_stats, now) {
            Some(scroll_stats) => self.tile_tx.blocking_send(scroll_stats.to_frame()).is_ok(),
            None => true,
        }
    }

    fn scroll_stats_message(&self) -> bpane_protocol::TileMessage {
        let to_u32_sat = |v: u64| -> u32 { v.min(u32::MAX as u64) as u32 };
        bpane_protocol::TileMessage::ScrollStats {
            scroll_batches_total: to_u32_sat(self.scroll_residual_batches_total),
            scroll_full_fallbacks_total: to_u32_sat(self.scroll_residual_fallback_full_total),
            scroll_potential_tiles_total: to_u32_sat(self.scroll_potential_tiles_total),
            scroll_saved_tiles_total: to_u32_sat(self.scroll_saved_tiles_total),
            scroll_non_quantized_fallbacks_total: to_u32_sat(
                self.scroll_fallback_non_quantized_total,
            ),
            scroll_residual_full_repaints_total: to_u32_sat(
                self.scroll_fallback_residual_full_repaint_total,
            ),
            scroll_residual_interior_limit_fallbacks_total: to_u32_sat(
                self.scroll_fallback_residual_interior_limit_total,
            ),
            scroll_residual_low_saved_ratio_fallbacks_total: to_u32_sat(
                self.scroll_fallback_residual_low_saved_ratio_total,
            ),
            scroll_residual_large_row_shift_fallbacks_total: to_u32_sat(
                self.scroll_fallback_residual_large_row_shift_total,
            ),
            scroll_residual_other_fallbacks_total: to_u32_sat(
                self.scroll_fallback_residual_other_total,
            ),
            scroll_zero_saved_batches_total: to_u32_sat(self.scroll_zero_saved_batches_total),
            scroll_split_region_batches_total: to_u32_sat(
                self.scroll_partition_split_batches_total,
            ),
            scroll_sticky_band_batches_total: to_u32_sat(
                self.scroll_partition_sticky_band_batches_total,
            ),
            scroll_chrome_tiles_total: to_u32_sat(self.scroll_chrome_tiles_total),
            scroll_exposed_strip_tiles_total: to_u32_sat(self.scroll_exposed_strip_tiles_total),
            scroll_interior_residual_tiles_total: to_u32_sat(
                self.scroll_interior_residual_tiles_total,
            ),
            scroll_edge_strip_residual_tiles_total: to_u32_sat(
                self.scroll_edge_strip_residual_tiles_total,
            ),
            scroll_small_edge_strip_residual_tiles_total: to_u32_sat(
                self.scroll_small_edge_strip_residual_tiles_total,
            ),
            scroll_small_edge_strip_residual_rows_total: to_u32_sat(
                self.scroll_small_edge_strip_residual_rows_total,
            ),
            scroll_small_edge_strip_residual_area_px_total: to_u32_sat(
                self.scroll_small_edge_strip_residual_area_px_total,
            ),
            host_sent_hash_entries: to_u32_sat(self.emitter.sent_hash_entries() as u64),
            host_sent_hash_evictions_total: to_u32_sat(self.emitter.sent_hash_evictions_total()),
            host_cache_miss_reports_total: to_u32_sat(self.client_cache_miss_reports_total),
        }
    }
}

/// Minimum spacing between ScrollStats telemetry frames.
pub(crate) const SCROLL_STATS_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// Decides when the cumulative ScrollStats counters are worth a frame.
///
/// They used to accompany every admitted capture. They are now sent only when
/// a value differs from the last frame sent, and at most once per
/// `SCROLL_STATS_MIN_INTERVAL`; a change inside the interval is not lost, it
/// goes out with the first check after the interval.
#[derive(Default)]
pub(crate) struct ScrollStatsGate {
    last_sent: Option<bpane_protocol::TileMessage>,
    last_sent_at: Option<std::time::Instant>,
}

impl ScrollStatsGate {
    /// Returns `stats` when it should be sent now, and records it as sent.
    pub(crate) fn take_due(
        &mut self,
        stats: bpane_protocol::TileMessage,
        now: std::time::Instant,
    ) -> Option<bpane_protocol::TileMessage> {
        if self
            .last_sent_at
            .is_some_and(|at| now.saturating_duration_since(at) < SCROLL_STATS_MIN_INTERVAL)
            || self.last_sent.as_ref() == Some(&stats)
        {
            return None;
        }
        self.last_sent = Some(stats.clone());
        self.last_sent_at = Some(now);
        Some(stats)
    }

    /// A viewer may have joined or lost its state: repeat the current values
    /// at the next opportunity even if no counter moved, still rate limited.
    pub(crate) fn request_resend(&mut self) {
        self.last_sent = None;
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use bpane_protocol::TileMessage;

    use super::{ScrollStatsGate, SCROLL_STATS_MIN_INTERVAL};

    fn stats(scroll_batches_total: u32, host_sent_hash_entries: u32) -> TileMessage {
        TileMessage::ScrollStats {
            scroll_batches_total,
            scroll_full_fallbacks_total: 0,
            scroll_potential_tiles_total: 0,
            scroll_saved_tiles_total: 0,
            scroll_non_quantized_fallbacks_total: 0,
            scroll_residual_full_repaints_total: 0,
            scroll_residual_interior_limit_fallbacks_total: 0,
            scroll_residual_low_saved_ratio_fallbacks_total: 0,
            scroll_residual_large_row_shift_fallbacks_total: 0,
            scroll_residual_other_fallbacks_total: 0,
            scroll_zero_saved_batches_total: 0,
            scroll_split_region_batches_total: 0,
            scroll_sticky_band_batches_total: 0,
            scroll_chrome_tiles_total: 0,
            scroll_exposed_strip_tiles_total: 0,
            scroll_interior_residual_tiles_total: 0,
            scroll_edge_strip_residual_tiles_total: 0,
            scroll_small_edge_strip_residual_tiles_total: 0,
            scroll_small_edge_strip_residual_rows_total: 0,
            scroll_small_edge_strip_residual_area_px_total: 0,
            host_sent_hash_entries,
            host_sent_hash_evictions_total: 0,
            host_cache_miss_reports_total: 0,
        }
    }

    #[test]
    fn unchanged_scroll_stats_are_sent_once_not_per_capture() {
        let mut gate = ScrollStatsGate::default();
        let start = Instant::now();
        let frame = Duration::from_millis(33);
        let sent = (0..300u32)
            .filter(|n| gate.take_due(stats(0, 0), start + frame * *n).is_some())
            .count();
        assert_eq!(sent, 1, "the initial values go out with the first capture");
    }

    #[test]
    fn changing_scroll_stats_are_sent_at_most_once_per_interval() {
        let mut gate = ScrollStatsGate::default();
        let start = Instant::now();
        let frame = Duration::from_millis(33);
        let mut sent_at = Vec::new();
        // Ten seconds of captures, each of which moves a counter.
        for n in 0..300u32 {
            let now = start + frame * n;
            if gate.take_due(stats(n, n), now).is_some() {
                sent_at.push(now);
            }
        }
        assert_eq!(sent_at[0], start, "the first capture is not delayed");
        assert!(sent_at.len() <= 10, "sent {} frames", sent_at.len());
        assert!(sent_at.len() >= 9, "sent {} frames", sent_at.len());
        assert!(sent_at
            .windows(2)
            .all(|pair| pair[1] - pair[0] >= SCROLL_STATS_MIN_INTERVAL));
    }

    #[test]
    fn latest_scroll_stats_are_flushed_once_the_page_goes_idle() {
        let mut gate = ScrollStatsGate::default();
        let start = Instant::now();
        assert_eq!(gate.take_due(stats(1, 10), start), Some(stats(1, 10)));
        // Two more captures inside the interval, then the page is idle.
        let ms = Duration::from_millis;
        assert_eq!(gate.take_due(stats(2, 20), start + ms(33)), None);
        assert_eq!(gate.take_due(stats(3, 30), start + ms(66)), None);
        // The idle wait polls with the latest counters every 50 ms.
        let mut flushed = Vec::new();
        for n in 2..100u64 {
            let now = start + ms(50 * n);
            if let Some(message) = gate.take_due(stats(3, 30), now) {
                flushed.push((now - start, message));
            }
        }
        assert_eq!(flushed, [(SCROLL_STATS_MIN_INTERVAL, stats(3, 30))]);
    }

    #[test]
    fn snapshot_repeats_unchanged_scroll_stats_for_a_new_viewer() {
        let mut gate = ScrollStatsGate::default();
        let start = Instant::now();
        assert!(gate.take_due(stats(4, 40), start).is_some());
        let later = start + SCROLL_STATS_MIN_INTERVAL * 5;
        assert_eq!(gate.take_due(stats(4, 40), later), None);
        gate.request_resend();
        assert_eq!(gate.take_due(stats(4, 40), later), Some(stats(4, 40)));
        // The repeat is rate limited like any other frame.
        gate.request_resend();
        assert_eq!(
            gate.take_due(stats(4, 40), later + Duration::from_millis(100)),
            None
        );
        assert!(gate
            .take_due(stats(4, 40), later + SCROLL_STATS_MIN_INTERVAL)
            .is_some());
    }
}
