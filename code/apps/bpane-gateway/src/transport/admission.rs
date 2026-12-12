//! Bounded, concurrent admission of incoming WebTransport connections.
//!
//! A connection finishes its QUIC and HTTP/3 handshake in its own task and under a
//! deadline. The accept loop used to await each handshake in turn, so a single peer
//! that stalled (a closed tab, a lost packet, a hostile sender) kept every viewer
//! queued behind it out until the transport idle timeout expired.

use std::fmt::Display;
use std::future::Future;
use std::time::Duration;

use tokio::task::JoinSet;
use tracing::{error, warn};

/// Handshakes and refusals in flight at once; further connections wait in the endpoint.
pub(super) const MAX_PENDING_ADMISSIONS: usize = 64;
/// Longest a peer may take to present its request, or to take a refusal or acceptance.
pub(super) const ADMISSION_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct PendingAdmissions<T> {
    tasks: JoinSet<Option<T>>,
    limit: usize,
    timeout: Duration,
}

impl<T: Send + 'static> PendingAdmissions<T> {
    pub(super) fn new(limit: usize, timeout: Duration) -> Self {
        Self {
            tasks: JoinSet::new(),
            limit,
            timeout,
        }
    }

    pub(super) fn has_capacity(&self) -> bool {
        self.tasks.len() < self.limit
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Drives one handshake to its request; drops the connection at the deadline.
    pub(super) fn admit<F, E>(&mut self, handshake: F)
    where
        F: Future<Output = Result<T, E>> + Send + 'static,
        E: Display,
    {
        let timeout = self.timeout;
        self.tasks.spawn(async move {
            match tokio::time::timeout(timeout, handshake).await {
                Ok(Ok(request)) => Some(request),
                Ok(Err(error)) => {
                    warn!("failed to accept incoming connection: {error}");
                    None
                }
                Err(_) => {
                    warn!("incoming connection did not finish its handshake in time; dropped");
                    None
                }
            }
        });
    }

    /// Delivers a refusal without making the accept loop wait for that peer.
    pub(super) fn settle<F>(&mut self, reply: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let timeout = self.timeout;
        self.tasks.spawn(async move {
            let _ = tokio::time::timeout(timeout, reply).await;
            None
        });
    }

    /// Waits for one admission to end. `None` means it ended without a request.
    /// Call only while `is_empty()` is false.
    pub(super) async fn next(&mut self) -> Option<T> {
        match self.tasks.join_next().await {
            Some(Ok(request)) => request,
            Some(Err(error)) => {
                if !error.is_cancelled() {
                    error!("incoming connection task failed: {error}");
                }
                None
            }
            None => None,
        }
    }
}

#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;
