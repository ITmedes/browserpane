//! Which viewers can see the picture, and pausing it while none can.
//!
//! A viewer says when its page is hidden (`ControlMessage::ViewerVisibility`,
//! or `hidden=1` when it connects). That is always recorded, for the presence
//! counts. Only with the hidden-viewer pause on does it change what happens:
//! a hidden viewer gets no tile or video frames, and while no connected viewer
//! wants the picture the host is told so (the same message, gateway to host)
//! and stops capturing. A viewer shown again gets a full refresh, as a viewer
//! that joins does.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::Frame;
use bpane_protocol::ControlMessage;
use tracing::info;

use super::SessionHub;

/// A hidden viewer that was sent a sound frame this recently still counts as
/// present: its page is playing what the browser plays.
pub(crate) const AUDIBLE_WINDOW: Duration = Duration::from_secs(3);

/// What one connected viewer has said about its page, and when it last got sound.
#[derive(Debug)]
pub struct ViewerPresence {
    since: Instant,
    pause_enabled: bool,
    hidden: AtomicBool,
    /// Milliseconds after `since`, plus one, when a sound frame was last
    /// queued for this viewer; zero for never.
    audio_at: AtomicU64,
}

impl ViewerPresence {
    pub fn new(hidden: bool, pause_enabled: bool) -> Self {
        Self {
            since: Instant::now(),
            pause_enabled,
            hidden: AtomicBool::new(hidden),
            audio_at: AtomicU64::new(0),
        }
    }

    pub fn is_hidden(&self) -> bool {
        self.hidden.load(Ordering::Relaxed)
    }

    /// Whether this viewer's tile and video frames are dropped.
    pub fn skips_picture(&self) -> bool {
        self.pause_enabled && self.is_hidden()
    }

    /// A sound frame was queued for this viewer.
    pub fn note_audio(&self) {
        let elapsed = u64::try_from(self.since.elapsed().as_millis()).unwrap_or(u64::MAX - 1);
        self.audio_at.store(elapsed + 1, Ordering::Relaxed);
    }

    /// Visible, or hidden while sound reaches it.
    pub fn is_present(&self) -> bool {
        if !self.is_hidden() {
            return true;
        }
        let audio_at = self.audio_at.load(Ordering::Relaxed);
        audio_at != 0
            && self.since.elapsed().as_millis()
                < u128::from(audio_at - 1) + AUDIBLE_WINDOW.as_millis()
    }

    /// Records the page state; `true` if it changed.
    fn set_hidden(&self, hidden: bool) -> bool {
        self.hidden.swap(hidden, Ordering::Relaxed) != hidden
    }
}

/// Frames that only draw the picture. Everything else (sound, pointer,
/// control, files, clipboard) still reaches a hidden viewer.
pub(crate) fn is_picture_frame(frame: &Frame) -> bool {
    matches!(frame.channel, ChannelId::Tiles | ChannelId::Video)
}

/// Connected viewers, and of those how many are present: visible, or hidden
/// but sent sound within [`AUDIBLE_WINDOW`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct PresenceCounts {
    pub viewers: usize,
    pub present: usize,
}

impl std::ops::AddAssign for PresenceCounts {
    fn add_assign(&mut self, other: Self) {
        self.viewers += other.viewers;
        self.present += other.present;
    }
}

#[derive(Debug, Default)]
pub(super) struct PresenceState {
    pause_enabled: AtomicBool,
    viewers: std::sync::Mutex<HashMap<u64, Arc<ViewerPresence>>>,
    /// What the host was last told: `true` while it is told no viewer wants
    /// the picture. Held across the send, so that the host gets the changes
    /// in the order they were decided.
    picture_paused: tokio::sync::Mutex<bool>,
}

impl PresenceState {
    fn viewers(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<ViewerPresence>>> {
        self.viewers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub(super) fn set_pause_enabled(hub: &SessionHub, enabled: bool) {
    hub.presence.pause_enabled.store(enabled, Ordering::Relaxed);
}

pub(super) fn pause_enabled(hub: &SessionHub) -> bool {
    hub.presence.pause_enabled.load(Ordering::Relaxed)
}

pub(super) fn register(hub: &SessionHub, client_id: u64, hidden: bool) -> Arc<ViewerPresence> {
    let presence = Arc::new(ViewerPresence::new(hidden, pause_enabled(hub)));
    hub.presence.viewers().insert(client_id, presence.clone());
    presence
}

pub(super) fn unregister(hub: &SessionHub, client_id: u64) {
    hub.presence.viewers().remove(&client_id);
}

pub(super) fn counts(hub: &SessionHub) -> PresenceCounts {
    let viewers = hub.presence.viewers();
    PresenceCounts {
        viewers: viewers.len(),
        present: viewers
            .values()
            .filter(|viewer| viewer.is_present())
            .count(),
    }
}

/// Tells the host whether any viewer wants the picture, if that changed and
/// the pause is on. Returns `true` when the host was told to capture again.
pub(super) async fn update_picture_demand(hub: &SessionHub) -> bool {
    if !pause_enabled(hub) {
        return false;
    }
    let mut paused = hub.presence.picture_paused.lock().await;
    let (viewers, wanted) = {
        let viewers = hub.presence.viewers();
        let wanted = viewers.values().any(|viewer| !viewer.is_hidden());
        (viewers.len(), wanted)
    };
    if *paused != wanted {
        return false;
    }
    let pause = !wanted;
    let message = ControlMessage::ViewerVisibility { hidden: pause };
    if hub.to_agent.send(message.to_frame()).await.is_err() {
        return false;
    }
    *paused = pause;
    if pause {
        info!(
            viewers,
            "no viewer can see the picture; host capture paused"
        );
    } else {
        info!(
            viewers,
            "a viewer can see the picture again; host capture resumed"
        );
    }
    !pause
}

/// Records what a viewer said about its page. With the pause on, a viewer
/// shown again gets a full refresh: it was sent no picture while hidden.
pub(super) async fn set_viewer_hidden(hub: &SessionHub, client_id: u64, hidden: bool) {
    let presence = hub.presence.viewers().get(&client_id).cloned();
    let Some(presence) = presence else {
        return;
    };
    if !presence.set_hidden(hidden) || !pause_enabled(hub) {
        return;
    }
    update_picture_demand(hub).await;
    if !hidden {
        let tiles_requested = hub.request_full_refresh().await;
        if tiles_requested > 0 {
            hub.record_refresh_burst(tiles_requested);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_viewer_is_present_only_while_sound_reaches_it() {
        let presence = ViewerPresence::new(false, true);
        assert!(presence.is_present());
        assert!(!presence.skips_picture());
        assert!(presence.set_hidden(true));
        assert!(!presence.set_hidden(true), "same state is no change");
        assert!(presence.skips_picture());
        assert!(!presence.is_present(), "hidden and silent");
        presence.note_audio();
        assert!(presence.is_present(), "hidden but audible");
        assert!(presence.set_hidden(false));
        assert!(!presence.skips_picture());
    }

    #[test]
    fn sound_older_than_the_window_does_not_count() {
        let presence = ViewerPresence {
            since: Instant::now() - Duration::from_secs(10),
            pause_enabled: true,
            hidden: AtomicBool::new(true),
            // Sound at 0 ms after `since`: ten seconds ago.
            audio_at: AtomicU64::new(1),
        };
        assert!(!presence.is_present());
        // Sound at 9 s after `since`: about one second ago.
        presence.audio_at.store(9_001, Ordering::Relaxed);
        assert!(presence.is_present());
    }

    #[test]
    fn pause_off_records_visibility_but_keeps_the_picture() {
        let presence = ViewerPresence::new(true, false);
        assert!(presence.is_hidden());
        assert!(!presence.skips_picture());
        assert!(!presence.is_present());
    }

    #[test]
    fn only_tiles_and_video_are_picture() {
        for channel in [
            ChannelId::Control,
            ChannelId::AudioOut,
            ChannelId::Cursor,
            ChannelId::Clipboard,
            ChannelId::FileDown,
        ] {
            assert!(!is_picture_frame(&Frame::new(channel, vec![0])));
        }
        assert!(is_picture_frame(&Frame::new(ChannelId::Tiles, vec![0])));
        assert!(is_picture_frame(&Frame::new(ChannelId::Video, vec![0])));
    }
}
