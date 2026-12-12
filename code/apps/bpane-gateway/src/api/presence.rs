//! `GET /viewer-presence`: how many viewers are connected, and how many of
//! them are present (visible, or hidden but sent sound in the last seconds).
//!
//! For a supervisor on the same machine deciding whether anyone is watching.
//! It reveals no session, identity or content, needs no token and answers
//! only a peer on a loopback address, whatever address the listener is on.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};

use crate::session_hub::PresenceCounts;
use crate::session_registry::SessionRegistry;

pub(super) fn presence_routes(registry: Arc<SessionRegistry>) -> Router {
    Router::new()
        .route("/viewer-presence", get(get_viewer_presence))
        .with_state(registry)
}

async fn get_viewer_presence(
    State(registry): State<Arc<SessionRegistry>>,
    request: Request,
) -> Result<Json<PresenceCounts>, StatusCode> {
    // Served without the peer address (a router used directly) is refused.
    let loopback = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(peer)| peer.ip().to_canonical().is_loopback());
    if !loopback {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Json(registry.viewer_presence().await))
}

#[cfg(test)]
mod tests {
    use axum::body::{to_bytes, Body};
    use tower::ServiceExt;

    use super::*;

    async fn ask(router: Router, peer: Option<&str>) -> (StatusCode, String) {
        let mut request = axum::http::Request::get("/viewer-presence")
            .body(Body::empty())
            .unwrap();
        if let Some(peer) = peer {
            let address: SocketAddr = peer.parse().unwrap();
            request.extensions_mut().insert(ConnectInfo(address));
        }
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn answers_loopback_peers_with_the_counts_only() {
        let router = presence_routes(Arc::new(SessionRegistry::new(10, false)));
        for peer in ["127.0.0.1:50000", "[::1]:50000", "[::ffff:127.0.0.1]:50000"] {
            let (status, body) = ask(router.clone(), Some(peer)).await;
            assert_eq!(status, StatusCode::OK, "{peer}");
            assert_eq!(body, r#"{"viewers":0,"present":0}"#);
        }
    }

    #[tokio::test]
    async fn refuses_other_peers_and_an_unknown_peer() {
        let router = presence_routes(Arc::new(SessionRegistry::new(10, false)));
        for peer in [Some("192.0.2.7:50000"), Some("[2001:db8::7]:50000"), None] {
            let (status, body) = ask(router.clone(), peer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{peer:?}");
            assert!(body.is_empty());
        }
    }
}
