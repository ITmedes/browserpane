//! What the video hint probe did, as one line a minute with BPANE_VIDEO_STATS=1.
//!
//! The GPU tail drops a video region whose hint has not been refreshed for
//! `gpu_video::HINT_FRESHNESS` (1200 ms), so the line counts the gaps between
//! two video hints that were longer than that, besides the probes, retries,
//! failures, target scans and switches that decide how often a hint arrives.

use std::time::{Duration, Instant};

use super::{HintRegionKind, PageHintState};

const REPORT_INTERVAL: Duration = Duration::from_secs(60);
/// The GPU tail's hint freshness; a longer gap withdraws the region there.
const FRESHNESS: Duration = Duration::from_millis(1200);

/// Counters since the last line; all zero and silent unless enabled.
#[derive(Debug, Default)]
pub(super) struct ProbeStats {
    enabled: bool,
    since: Option<Instant>,
    /// Polls of the followed target.
    pub(super) polls: u32,
    /// Hints published with a video region, and without one.
    video: u32,
    other: u32,
    /// Probes that missed their deadline and were retried once.
    pub(super) retries: u32,
    /// Polls whose retry missed too: the hint was withdrawn and the target
    /// reconnected after a backoff, unless the hint was held.
    pub(super) failures: u32,
    /// Failed polls that repeated the active tab's last video hint
    /// (BPANE_CDP_HINT_HOLD_MS).
    pub(super) held: u32,
    /// Target scans, and the targets they connected to and probed.
    pub(super) rescans: u32,
    pub(super) probed: u32,
    /// Changes of the followed target.
    pub(super) switches: u32,
    /// Gaps between two video hints, with no hint without video between
    /// them, that were longer than the GPU tail's freshness; the longest.
    stale_gaps: u32,
    max_gap: Duration,
    last_video: Option<Instant>,
}

impl ProbeStats {
    /// Enabled by `BPANE_VIDEO_STATS=1`; any other value leaves it off.
    pub(super) fn from_env() -> Self {
        Self::new(std::env::var("BPANE_VIDEO_STATS").as_deref() == Ok("1"))
    }

    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    /// Records a hint the probe publishes.
    pub(super) fn published(&mut self, hint: &PageHintState) {
        self.published_at(hint, Instant::now());
    }

    pub(super) fn published_at(&mut self, hint: &PageHintState, now: Instant) {
        let video = hint.visible
            && hint.region_kind == HintRegionKind::Video
            && hint.video_region.is_some();
        if !video {
            self.other += 1;
            // The page itself has no video now: the next video hint starts anew.
            self.last_video = None;
            return;
        }
        self.video += 1;
        if let Some(previous) = self.last_video.replace(now) {
            let gap = now.saturating_duration_since(previous);
            self.max_gap = self.max_gap.max(gap);
            if gap >= FRESHNESS {
                self.stale_gaps += 1;
            }
        }
    }

    /// Logs and restarts the counters once a minute while enabled.
    pub(super) fn report_if_due(&mut self) {
        if let Some(line) = self.report_at(Instant::now()) {
            // Warning level so that a deployment's RUST_LOG=warn shows it; it
            // is printed only when the operator asked for it.
            tracing::warn!(target: "bpane_video_stats", "{line}");
        }
    }

    pub(super) fn report_at(&mut self, now: Instant) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let since = *self.since.get_or_insert(now);
        if now.saturating_duration_since(since) < REPORT_INTERVAL {
            return None;
        }
        let line = format!(
            "video hint probe: polls={} video={} other={} retries={} failures={} held={} rescans={} probed={} switches={} staleGaps={} maxGapMs={}",
            self.polls,
            self.video,
            self.other,
            self.retries,
            self.failures,
            self.held,
            self.rescans,
            self.probed,
            self.switches,
            self.stale_gaps,
            self.max_gap.as_millis()
        );
        *self = Self {
            enabled: true,
            since: Some(now),
            last_video: self.last_video,
            ..Self::default()
        };
        Some(line)
    }
}

/// The active tab's last video hint, repeated for at most `hold` after its
/// last answer while its probes miss their deadline. Off by default: a missed
/// probe withdraws the region at once, and a tab that stays busy longer than
/// the hold loses it as before.
#[derive(Debug, Default)]
pub(super) struct HintHold {
    hold: Duration,
    last: Option<(Instant, PageHintState)>,
}

impl HintHold {
    /// Longest hold `BPANE_CDP_HINT_HOLD_MS` may ask for.
    const MAX: Duration = Duration::from_millis(3000);

    /// `BPANE_CDP_HINT_HOLD_MS`, 0 to 3000 milliseconds; unset, 0 or not a
    /// number leaves it off, and a larger number is capped.
    pub(super) fn from_env() -> Self {
        let ms = std::env::var("BPANE_CDP_HINT_HOLD_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0);
        Self::new(Duration::from_millis(ms))
    }

    pub(super) fn new(hold: Duration) -> Self {
        Self {
            hold: hold.min(Self::MAX),
            last: None,
        }
    }

    /// Remembers a published hint with a video region of the active tab; any
    /// other published hint ends what was remembered.
    pub(super) fn published(&mut self, hint: &PageHintState, active: bool, now: Instant) {
        let video = hint.visible
            && !hint.focus_ambiguous
            && hint.region_kind == HintRegionKind::Video
            && hint.video_region.is_some();
        self.last = (active && video && !self.hold.is_zero()).then_some((now, *hint));
    }

    /// The hint to repeat after a missed probe of the active tab, while its
    /// last answer is at most `hold` old.
    pub(super) fn repeat(&self, active: bool, now: Instant) -> Option<PageHintState> {
        let (at, hint) = self.last?;
        (active && now.saturating_duration_since(at) <= self.hold).then_some(hint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::ffmpeg::CaptureRegion;

    fn video_hint() -> PageHintState {
        PageHintState {
            visible: true,
            video_region: Some(CaptureRegion {
                x: 0,
                y: 0,
                w: 640,
                h: 360,
            }),
            ..PageHintState::default()
        }
    }

    #[test]
    fn disabled_counters_never_report() {
        let start = Instant::now();
        let mut stats = ProbeStats::new(false);
        stats.published_at(&video_hint(), start);
        assert_eq!(stats.report_at(start + Duration::from_secs(600)), None);
    }

    #[test]
    fn gaps_count_only_within_a_video_spell() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut stats = ProbeStats::new(true);
        assert_eq!(stats.report_at(start), None);
        stats.published_at(&video_hint(), at(0));
        stats.published_at(&video_hint(), at(100));
        // A withdrawn probe publishes nothing: this gap is a stale region.
        stats.published_at(&video_hint(), at(1500));
        // The page stopped its video; the long pause before it plays again
        // is not a loss.
        stats.published_at(&PageHintState::default(), at(1600));
        stats.published_at(&video_hint(), at(9000));
        stats.retries = 2;
        stats.failures = 1;
        assert_eq!(stats.report_at(at(59_000)), None);
        let line = stats.report_at(at(60_000)).unwrap();
        assert!(
            line.contains(" video=4 other=1 retries=2 failures=1 held=0 "),
            "{line}"
        );
        assert!(line.ends_with(" staleGaps=1 maxGapMs=1400"), "{line}");
        // The next minute starts from zero but keeps the open video spell.
        stats.published_at(&video_hint(), at(61_300));
        let line = stats.report_at(at(120_000)).unwrap();
        assert!(line.contains(" video=1 other=0 "), "{line}");
        assert!(line.ends_with(" staleGaps=1 maxGapMs=52300"), "{line}");
    }

    #[test]
    fn a_hold_repeats_only_the_active_tabs_recent_video_hint() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut off = HintHold::new(Duration::ZERO);
        off.published(&video_hint(), true, at(0));
        assert_eq!(off.repeat(true, at(1)), None, "off by default");

        let mut hold = HintHold::new(Duration::from_millis(1500));
        assert_eq!(hold.repeat(true, at(0)), None, "nothing answered yet");
        hold.published(&video_hint(), true, at(0));
        assert_eq!(hold.repeat(true, at(1500)), Some(video_hint()));
        assert_eq!(hold.repeat(true, at(1501)), None, "the hold ended");
        assert_eq!(hold.repeat(false, at(100)), None, "another tab is active");
        // A page that answered without video, or a background tab, is not held.
        hold.published(&PageHintState::default(), true, at(2000));
        assert_eq!(hold.repeat(true, at(2001)), None);
        hold.published(&video_hint(), false, at(3000));
        assert_eq!(hold.repeat(true, at(3001)), None);
        let ambiguous = PageHintState {
            focus_ambiguous: true,
            ..video_hint()
        };
        hold.published(&ambiguous, true, at(4000));
        assert_eq!(hold.repeat(true, at(4001)), None);
        assert_eq!(
            HintHold::new(Duration::from_secs(60)).hold,
            Duration::from_millis(3000)
        );
    }
}
