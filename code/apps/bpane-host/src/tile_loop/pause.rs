//! No capture while the gateway says no viewer can see the picture.
//!
//! Only a gateway with its hidden-viewer pause on says so; otherwise the flag
//! never changes and the loop runs as before. Paused, the loop reads no
//! pixels, encodes nothing and turns the H.264 encoder off; it wakes ten
//! times a second to see whether the picture is wanted again, and reads the
//! damage events that arrived meanwhile so that they do not queue up. The
//! first capture after it is a full one; the gateway asks for a full refresh
//! for the viewer that wanted the picture again as well.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tracing::info;

/// How often a paused loop looks whether the picture is wanted again.
const PAUSED_POLL: Duration = Duration::from_millis(100);

impl super::TileCaptureThread {
    /// Shares the flag the gateway's messages set (`message_dispatch`).
    pub(crate) fn with_picture_pause(mut self, paused: Arc<AtomicBool>) -> Self {
        self.picture_paused = paused;
        self
    }

    /// `true` while the picture is paused: the loop then captures nothing
    /// this turn, after waiting [`PAUSED_POLL`].
    pub(super) fn picture_pause_turn(&mut self) -> bool {
        if self.picture_paused.load(Ordering::Relaxed) {
            if !self.picture_was_paused {
                self.picture_was_paused = true;
                self.stop_h264_for_pause(Instant::now());
                info!("no viewer can see the picture: tile capture paused");
            }
            std::thread::sleep(PAUSED_POLL);
            if let Some(damage) = self.damage.as_mut() {
                // Read and drop what changed; the full capture covers it.
                damage.poll();
                damage.force_refresh();
            }
            return true;
        }
        if self.picture_was_paused {
            self.picture_was_paused = false;
            // Nothing captured while paused was sent: begin with a full capture.
            self.prev_frame = None;
            if let Some(damage) = self.damage.as_mut() {
                damage.force_refresh();
            }
            info!("a viewer can see the picture again: tile capture resumed");
        }
        false
    }
}
