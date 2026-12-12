//! H.264 region management and video tile info updates per frame.

use std::sync::atomic::Ordering;

use bpane_protocol::VideoTileInfo;

use crate::capture::ffmpeg::CaptureRegion;
use crate::config::H264Mode;

fn end_h264_region(
    region: &mut crate::video_region::RegionCommitter,
    enabled: &mut bool,
    last_toggle_at: &mut std::time::Instant,
    tiles_active: &std::sync::atomic::AtomicBool,
    cmd_tx: &std::sync::mpsc::Sender<crate::capture::ffmpeg::PipelineCmd>,
    now: std::time::Instant,
) {
    tiles_active.store(true, Ordering::Release);
    if *enabled {
        *enabled = false;
        *last_toggle_at = now;
        let _ = cmd_tx.send(crate::capture::ffmpeg::PipelineCmd::SetEnabled(false));
    }
    if region.active.is_some() {
        region.clear(now);
        let _ = cmd_tx.send(crate::capture::ffmpeg::PipelineCmd::SetRegion(None));
    }
}

impl super::TileCaptureThread {
    /// Turns the encoder off and gives up the video region while the
    /// picture is paused; the next update after it starts from nothing.
    pub(super) fn stop_h264_for_pause(&mut self, now: std::time::Instant) {
        end_h264_region(
            &mut self.region_committer,
            &mut self.h264_enabled,
            &mut self.last_h264_toggle_at,
            &self.tiles_active,
            &self.cmd_tx,
            now,
        );
    }

    /// Update the FFmpeg capture region and H.264 enable/disable state.
    pub(crate) fn update_h264_region(
        &mut self,
        cdp_video_region_hint: Option<CaptureRegion>,
        cdp_has_video: bool,
        now: std::time::Instant,
        region_reconfig_stable_frames: u8,
        region_reconfig_min_interval_ms: u64,
    ) {
        let desired_h264 = match self.h264_mode {
            H264Mode::Always => true,
            H264Mode::VideoTiles => cdp_has_video && cdp_video_region_hint.is_some(),
            H264Mode::Off => false,
        };

        // Revoke video ownership before clearing crop metadata or enqueueing
        // the reliable lossless repair. Stop before SetRegion(None), which
        // otherwise briefly restarts FFmpeg as a full-screen lossy encoder.
        // A removed video must not be kept alive by a minimum-on timer: an
        // idle page may never provide another capture to expire that timer.
        if !desired_h264 {
            end_h264_region(
                &mut self.region_committer,
                &mut self.h264_enabled,
                &mut self.last_h264_toggle_at,
                &self.tiles_active,
                &self.cmd_tx,
                now,
            );
        }

        let next_capture_region = if matches!(self.h264_mode, H264Mode::VideoTiles) {
            cdp_has_video.then_some(cdp_video_region_hint).flatten()
        } else {
            None
        };
        if desired_h264 {
            let committed = self
                .region_committer
                .commit(next_capture_region, region_reconfig_stable_frames);
            if committed != self.region_committer.active
                && self.region_committer.should_reconfig(
                    committed,
                    now,
                    region_reconfig_min_interval_ms,
                )
            {
                self.region_committer.apply_reconfig(committed, now);
                let _ = self
                    .cmd_tx
                    .send(crate::capture::ffmpeg::PipelineCmd::SetRegion(committed));
            }
        }

        // Update shared video tile info
        let next_tile_info = if matches!(self.h264_mode, H264Mode::VideoTiles) {
            self.region_committer.active.map(|region| VideoTileInfo {
                tile_x: region.x as u16,
                tile_y: region.y as u16,
                tile_w: region.w as u16,
                tile_h: region.h as u16,
                screen_w: self.screen_w,
                screen_h: self.screen_h,
            })
        } else {
            None
        };
        {
            let mut guard = match self.video_tile_info.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            *guard = next_tile_info;
        }

        // Enable only after the new crop has been committed and published.
        let effective_h264 = desired_h264;
        if effective_h264 != self.h264_enabled {
            self.h264_enabled = effective_h264;
            self.last_h264_toggle_at = now;
            let _ = self
                .cmd_tx
                .send(crate::capture::ffmpeg::PipelineCmd::SetEnabled(
                    effective_h264,
                ));
        }

        let tiles_cover_screen = if matches!(self.h264_mode, H264Mode::Off) {
            true
        } else {
            !effective_h264 || self.region_committer.active.is_none()
        };
        self.tiles_active
            .store(tiles_cover_screen, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::ffmpeg::PipelineCmd;
    use crate::video_region::RegionCommitter;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    #[test]
    fn video_exit_stops_encoder_before_restoring_full_screen_region() {
        let now = Instant::now();
        let mut last_toggle = now;
        let mut region = RegionCommitter::new();
        region.apply_reconfig(
            Some(CaptureRegion {
                x: 0,
                y: 64,
                w: 640,
                h: 360,
            }),
            now,
        );
        let mut enabled = true;
        let tiles_active = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        end_h264_region(
            &mut region,
            &mut enabled,
            &mut last_toggle,
            &tiles_active,
            &tx,
            now,
        );
        assert!(tiles_active.load(Ordering::Acquire));
        assert!(!enabled);
        assert_eq!(region.active, None);
        assert!(matches!(rx.try_recv(), Ok(PipelineCmd::SetEnabled(false))));
        assert!(matches!(rx.try_recv(), Ok(PipelineCmd::SetRegion(None))));
        assert!(rx.try_recv().is_err());

        // No extra damage/capture is needed to expire a minimum-on timer, and
        // subsequent idle iterations cannot restart the full-screen encoder.
        end_h264_region(
            &mut region,
            &mut enabled,
            &mut last_toggle,
            &tiles_active,
            &tx,
            now,
        );
        assert!(rx.try_recv().is_err());
    }
}
