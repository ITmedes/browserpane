use std::future::{pending, ready};
use std::time::Duration;

use super::PendingAdmissions;

const DEADLINE: Duration = Duration::from_secs(10);

fn admissions(limit: usize) -> PendingAdmissions<u32> {
    PendingAdmissions::new(limit, DEADLINE)
}

#[tokio::test(start_paused = true)]
async fn a_stalled_handshake_does_not_delay_the_connection_behind_it() {
    let mut admissions = admissions(8);
    admissions.admit(pending::<Result<u32, &str>>());
    admissions.admit(ready(Ok::<u32, &str>(7)));

    let started = tokio::time::Instant::now();
    assert_eq!(admissions.next().await, Some(7));
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert!(
        !admissions.is_empty(),
        "the stalled handshake is still held"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stalled_handshake_is_dropped_at_the_deadline() {
    let mut admissions = admissions(8);
    admissions.admit(pending::<Result<u32, &str>>());

    let started = tokio::time::Instant::now();
    assert_eq!(admissions.next().await, None);
    assert_eq!(started.elapsed(), DEADLINE);
    assert!(admissions.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_failed_handshake_yields_no_request_and_later_ones_still_arrive() {
    let mut admissions = admissions(8);
    admissions.admit(ready(Err::<u32, &str>("connection timed out")));
    assert_eq!(admissions.next().await, None);

    admissions.admit(ready(Ok::<u32, &str>(3)));
    assert_eq!(admissions.next().await, Some(3));
    assert!(admissions.is_empty());
}

#[tokio::test(start_paused = true)]
async fn capacity_is_bounded_and_returns_when_an_admission_ends() {
    let mut admissions = admissions(2);
    assert!(admissions.has_capacity());
    admissions.admit(pending::<Result<u32, &str>>());
    assert!(admissions.has_capacity());
    admissions.admit(ready(Ok::<u32, &str>(1)));
    assert!(!admissions.has_capacity());

    assert_eq!(admissions.next().await, Some(1));
    assert!(admissions.has_capacity());
}

#[tokio::test(start_paused = true)]
async fn a_refusal_the_peer_never_takes_ends_at_the_deadline_without_a_request() {
    let mut admissions = admissions(8);
    admissions.settle(pending::<()>());
    admissions.admit(ready(Ok::<u32, &str>(9)));

    assert_eq!(admissions.next().await, Some(9));
    let started = tokio::time::Instant::now();
    assert_eq!(admissions.next().await, None);
    assert_eq!(started.elapsed(), DEADLINE);
    assert!(admissions.is_empty());
}
