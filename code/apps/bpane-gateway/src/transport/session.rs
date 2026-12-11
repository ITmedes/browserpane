use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tracing::warn;

/// Session state for a single connected client.
pub struct Session {
    pub id: u64,
    /// Milliseconds since `session_start` at which the last heartbeat was received.
    /// Using `AtomicU64` instead of `Mutex<Instant>` avoids async lock overhead on the hot path.
    last_heartbeat_ms: Arc<AtomicU64>,
    session_start: Instant,
    active: Arc<AtomicBool>,
    deactivation: Notify,
    heartbeat_timeout: Duration,
    /// A hidden viewer under the hidden-viewer pause: its page may run no
    /// timers and no reads for minutes, so only its QUIC connection (keep-
    /// alive and idle timeout) decides whether it is still there.
    heartbeat_exempt: AtomicBool,
}

impl Session {
    pub fn new(id: u64, heartbeat_timeout: Duration) -> Self {
        let session_start = Instant::now();
        Self {
            id,
            last_heartbeat_ms: Arc::new(AtomicU64::new(0)),
            session_start,
            active: Arc::new(AtomicBool::new(true)),
            deactivation: Notify::new(),
            heartbeat_timeout,
            heartbeat_exempt: AtomicBool::new(false),
        }
    }

    /// Exempts this connection from the heartbeat timeout, or ends that.
    /// Ending it counts as a heartbeat: the timeout starts afresh.
    pub fn set_heartbeat_exempt(&self, exempt: bool) {
        if !self.heartbeat_exempt.swap(exempt, Ordering::Relaxed) || exempt {
            return;
        }
        let ms = self.session_start.elapsed().as_millis() as u64;
        self.last_heartbeat_ms.store(ms, Ordering::Relaxed);
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn deactivate(&self) {
        self.active.store(false, Ordering::Relaxed);
        self.deactivation.notify_waiters();
    }

    /// Resolves once the session is inactive, however long ago that happened.
    /// Lets a task blocked on something else (the next host frame) stop with
    /// the session instead of at its next `is_active` poll.
    pub async fn deactivated(&self) {
        let notified = self.deactivation.notified();
        tokio::pin!(notified);
        // Register before reading the flag: `notify_waiters` stores no permit,
        // so a deactivation between the check and the await would be missed.
        notified.as_mut().enable();
        if self.is_active() {
            notified.await;
        }
    }

    pub async fn update_heartbeat(&self) {
        let ms = self.session_start.elapsed().as_millis() as u64;
        self.last_heartbeat_ms.store(ms, Ordering::Relaxed);
    }

    pub async fn is_heartbeat_expired(&self) -> bool {
        if self.heartbeat_exempt.load(Ordering::Relaxed) {
            return false;
        }
        let last_ms = self.last_heartbeat_ms.load(Ordering::Relaxed);
        let now_ms = self.session_start.elapsed().as_millis() as u64;
        let elapsed_ms = now_ms.saturating_sub(last_ms);
        elapsed_ms > self.heartbeat_timeout.as_millis() as u64
    }

    /// Run a heartbeat monitor that deactivates the session if no heartbeat
    /// is received within the timeout period.
    pub async fn run_heartbeat_monitor(self: Arc<Self>) {
        // Check at 1/3 of the timeout interval for responsiveness
        let check_interval = (self.heartbeat_timeout / 3).max(Duration::from_millis(10));
        loop {
            tokio::time::sleep(check_interval).await;
            if !self.is_active() {
                break;
            }
            if self.is_heartbeat_expired().await {
                warn!(
                    session_id = self.id,
                    "heartbeat timeout, deactivating session"
                );
                self.deactivate();
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn session_lifecycle() {
        let session = Session::new(1, Duration::from_secs(15));
        assert!(session.is_active());
        assert!(!session.is_heartbeat_expired().await);

        session.update_heartbeat().await;
        assert!(!session.is_heartbeat_expired().await);

        session.deactivate();
        assert!(!session.is_active());
    }

    #[tokio::test]
    async fn deactivated_resolves_for_past_and_future_deactivation() {
        let session = Arc::new(Session::new(5, Duration::from_secs(15)));
        let waiter = tokio::spawn({
            let session = session.clone();
            async move { session.deactivated().await }
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "an active session must keep waiting");
        session.deactivate();
        waiter.await.unwrap();
        // Already inactive: no notification will ever follow, yet it resolves.
        session.deactivated().await;
    }

    #[tokio::test]
    async fn session_heartbeat_expires() {
        let session = Session::new(2, Duration::from_millis(50));
        assert!(!session.is_heartbeat_expired().await);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(session.is_heartbeat_expired().await);
    }

    #[tokio::test]
    async fn heartbeat_refresh_prevents_expiry() {
        let session = Session::new(3, Duration::from_millis(100));
        tokio::time::sleep(Duration::from_millis(60)).await;
        session.update_heartbeat().await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!session.is_heartbeat_expired().await);
    }

    #[tokio::test]
    async fn exempt_session_outlives_the_heartbeat_timeout_and_restarts_it() {
        let session = Arc::new(Session::new(6, Duration::from_millis(60)));
        session.set_heartbeat_exempt(true);
        let monitor = tokio::spawn({
            let session = session.clone();
            async move { session.run_heartbeat_monitor().await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(session.is_active(), "a hidden viewer is not timed out");
        session.set_heartbeat_exempt(false);
        assert!(
            !session.is_heartbeat_expired().await,
            "shown again: the timeout starts afresh"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!session.is_active(), "then it applies again");
        monitor.await.unwrap();
    }

    #[tokio::test]
    async fn heartbeat_monitor_deactivates_session() {
        let session = Arc::new(Session::new(4, Duration::from_millis(60)));
        let session_clone = session.clone();
        let handle = tokio::spawn(async move {
            session_clone.run_heartbeat_monitor().await;
        });
        // Wait for check_interval (20ms) + timeout (60ms) + some margin
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!session.is_active());
        handle.await.unwrap();
    }
}
