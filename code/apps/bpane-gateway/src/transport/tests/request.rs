use super::*;
use std::collections::HashMap;
use std::time::Duration;

use uuid::Uuid;

use crate::auth::AuthenticatedPrincipal;
use crate::session_access::{SessionConnectTicketError, SessionConnectTicketManager};
use crate::session_control::{
    CreateSessionRequest, SessionOwnerMode, SessionRecordingPolicy, SessionStore,
};
use crate::session_hub::BrowserClientRole;
use crate::transport::policy::SessionTransportPolicy;

fn empty_request() -> CreateSessionRequest {
    CreateSessionRequest {
        project_id: None,
        template_id: None,
        browser_context: None,
        network_identity: None,
        owner_mode: None,
        viewport: None,
        capabilities: Default::default(),
        idle_timeout_sec: None,
        labels: HashMap::new(),
        integration_context: None,
        extension_ids: Vec::new(),
        extensions: Vec::new(),
        recording: SessionRecordingPolicy::default(),
    }
}

#[test]
fn extract_token_from_path() {
    assert_eq!(
        extract_token("/session?token=abc123&session_id=0195bf4d-d091-7000-8000-000000000001"),
        Some("abc123".to_string())
    );
    assert_eq!(
        extract_token(
            "/session?access_token=jwt123&session_id=0195bf4d-d091-7000-8000-000000000001"
        ),
        Some("jwt123".to_string())
    );
    assert_eq!(
        extract_token("/session?session_ticket=ticket123"),
        Some("ticket123".to_string())
    );
    assert_eq!(
        extract_token("/?token=xyz&other=1&session_id=0195bf4d-d091-7000-8000-000000000001"),
        Some("xyz".to_string())
    );
    assert_eq!(extract_token("/session"), None);
    assert_eq!(extract_token("/session?other=1"), None);
}

#[test]
fn sanitizes_request_targets_before_logging() {
    assert_eq!(
        sanitized_request_path_for_log(
            "/session?access_token=owner-secret&session_id=0195bf4d-d091-7000-8000-000000000001"
        ),
        "/session"
    );
    assert_eq!(
        sanitized_request_path_for_log("/session?session_ticket=scoped-secret"),
        "/session"
    );
    assert_eq!(
        sanitized_request_path_for_log("/session#fragment-secret"),
        "/session"
    );
    assert_eq!(
        sanitized_request_path_for_log("/session\r\nforged-log?token=secret"),
        "/sessionforged-log"
    );
    assert_eq!(
        sanitized_request_path_for_log("not-a-path?token=secret"),
        "/"
    );
    assert_eq!(
        sanitized_request_path_for_log(&format!("/{}?token=secret", "a".repeat(300))).len(),
        256
    );
}

#[tokio::test]
async fn validate_request_path_accepts_valid_token() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let token = validator.generate_token().unwrap();
    let store = SessionStore::in_memory();
    let principal = validator.authenticate(&token).await.unwrap();
    let session = store
        .create_session(&principal, empty_request(), SessionOwnerMode::Collaborative)
        .await
        .unwrap();
    let path = format!("/session?token={token}&session_id={}", session.id);

    assert_eq!(
        validate_request_path(&path, &validator, &ticket_manager, &store).await,
        Ok(ValidatedConnectRequest {
            session_id: session.id,
            client_role: BrowserClientRole::Interactive,
            transport_policy: SessionTransportPolicy::default(),
            urgent_stream: false,
            tile_groups: false,
            starts_hidden: false,
        })
    );
}

#[tokio::test]
async fn validate_request_path_accepts_recorder_client_role() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let token = validator.generate_token().unwrap();
    let store = SessionStore::in_memory();
    let principal = validator.authenticate(&token).await.unwrap();
    let session = store
        .create_session(&principal, empty_request(), SessionOwnerMode::Collaborative)
        .await
        .unwrap();
    let path = format!(
        "/session?token={token}&session_id={}&client_role=recorder",
        session.id
    );

    assert_eq!(
        validate_request_path(&path, &validator, &ticket_manager, &store).await,
        Ok(ValidatedConnectRequest {
            session_id: session.id,
            client_role: BrowserClientRole::Recorder,
            transport_policy: SessionTransportPolicy::default(),
            urgent_stream: false,
            tile_groups: false,
            starts_hidden: false,
        })
    );
}

#[tokio::test]
async fn validate_request_path_reads_the_urgent_stream_request_exactly() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let token = validator.generate_token().unwrap();
    let store = SessionStore::in_memory();
    let principal = validator.authenticate(&token).await.unwrap();
    let session = store
        .create_session(&principal, empty_request(), SessionOwnerMode::Collaborative)
        .await
        .unwrap();
    for (suffix, requested) in [
        ("&urgent_stream=1", true),
        ("&urgent_stream=1&_=7", true),
        ("&urgent_stream=0", false),
        ("&urgent_stream=10", false),
        ("&urgent_streams=1", false),
        ("&x_urgent_stream=1", false),
        ("", false),
    ] {
        let path = format!("/session?token={token}&session_id={}{suffix}", session.id);
        let request = validate_request_path(&path, &validator, &ticket_manager, &store)
            .await
            .unwrap();
        assert_eq!(request.urgent_stream, requested, "{suffix}");
    }
}

#[tokio::test]
async fn validate_request_path_reads_a_hidden_page_exactly() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let token = validator.generate_token().unwrap();
    let store = SessionStore::in_memory();
    let principal = validator.authenticate(&token).await.unwrap();
    let session = store
        .create_session(&principal, empty_request(), SessionOwnerMode::Collaborative)
        .await
        .unwrap();
    for (suffix, hidden) in [
        ("&hidden=1", true),
        ("&urgent_stream=1&hidden=1&tile_group=zstd&_=7", true),
        ("&hidden=0", false),
        ("&hidden=true", false),
        ("&hiddens=1", false),
        ("&x_hidden=1", false),
        ("", false),
    ] {
        let path = format!("/session?token={token}&session_id={}{suffix}", session.id);
        let request = validate_request_path(&path, &validator, &ticket_manager, &store)
            .await
            .unwrap();
        assert_eq!(request.starts_hidden, hidden, "{suffix}");
    }
}

#[tokio::test]
async fn validate_request_path_reads_the_tile_group_offer_beside_the_urgent_stream() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let token = validator.generate_token().unwrap();
    let store = SessionStore::in_memory();
    let principal = validator.authenticate(&token).await.unwrap();
    let session = store
        .create_session(&principal, empty_request(), SessionOwnerMode::Collaborative)
        .await
        .unwrap();
    // As the viewer writes them: either offer alone, both, in either order,
    // after the recorder role and before the cache-busting nonce.
    for (suffix, urgent, groups) in [
        ("&tile_group=zstd", false, true),
        ("&tile_group=zstd&_=7", false, true),
        ("&urgent_stream=1&tile_group=zstd&_=7", true, true),
        ("&tile_group=zstd&urgent_stream=1", true, true),
        (
            "&client_role=recorder&urgent_stream=1&tile_group=zstd&_=7",
            true,
            true,
        ),
        ("&urgent_stream=1", true, false),
        ("&tile_group=lz4", false, false),
        ("&tile_group=ZSTD", false, false),
        ("&tile_group=zstd1", false, false),
        ("&tile_groups=zstd", false, false),
        ("&x_tile_group=zstd", false, false),
        ("", false, false),
    ] {
        let path = format!("/session?token={token}&session_id={}{suffix}", session.id);
        let request = validate_request_path(&path, &validator, &ticket_manager, &store)
            .await
            .unwrap();
        assert_eq!(
            (request.urgent_stream, request.tile_groups),
            (urgent, groups),
            "{suffix}"
        );
        assert_eq!(request.session_id, session.id, "{suffix}");
    }
}

#[tokio::test]
async fn validate_request_path_accepts_valid_session_ticket() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let store = SessionStore::in_memory();
    let principal = AuthenticatedPrincipal {
        subject: "demo".to_string(),
        issuer: "issuer".to_string(),
        display_name: Some("demo".to_string()),
        client_id: None,
        safe_claims: Default::default(),
    };
    let session = store
        .create_session(&principal, empty_request(), SessionOwnerMode::Collaborative)
        .await
        .unwrap();
    let ticket = ticket_manager
        .issue_ticket(session.id, &principal)
        .unwrap()
        .token;
    let path = format!("/session?session_ticket={ticket}");

    assert_eq!(
        validate_request_path(&path, &validator, &ticket_manager, &store).await,
        Ok(ValidatedConnectRequest {
            session_id: session.id,
            client_role: BrowserClientRole::Interactive,
            transport_policy: SessionTransportPolicy::default(),
            urgent_stream: false,
            tile_groups: false,
            starts_hidden: false,
        })
    );
}

#[tokio::test]
async fn validate_request_path_rejects_missing_token() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let store = SessionStore::in_memory();

    assert_eq!(
        validate_request_path("/session?other=1", &validator, &ticket_manager, &store).await,
        Err(RequestValidationError::MissingCredential)
    );
}

#[tokio::test]
async fn validate_request_path_rejects_invalid_token() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let store = SessionStore::in_memory();
    let session_id = Uuid::now_v7();

    assert_eq!(
        validate_request_path(
            &format!("/session?token=not-a-token&session_id={session_id}"),
            &validator,
            &ticket_manager,
            &store
        )
        .await,
        Err(RequestValidationError::InvalidToken(
            AuthError::MalformedToken
        ))
    );
}

#[tokio::test]
async fn validate_request_path_rejects_invalid_session_ticket() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let store = SessionStore::in_memory();

    assert_eq!(
        validate_request_path(
            "/session?session_ticket=not-a-ticket",
            &validator,
            &ticket_manager,
            &store
        )
        .await,
        Err(RequestValidationError::InvalidSessionTicket(
            SessionConnectTicketError::Malformed
        ))
    );
}

#[tokio::test]
async fn validate_request_path_rejects_missing_session_id_for_bearer_connect() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let store = SessionStore::in_memory();
    let token = validator.generate_token().unwrap();

    assert_eq!(
        validate_request_path(
            &format!("/session?token={token}"),
            &validator,
            &ticket_manager,
            &store
        )
        .await,
        Err(RequestValidationError::MissingSessionId)
    );
}

#[tokio::test]
async fn validate_request_path_rejects_session_not_visible() {
    let validator = AuthValidator::from_hmac_secret(b"transport-request-secret".to_vec());
    let ticket_manager = SessionConnectTicketManager::new(
        b"transport-request-secret".to_vec(),
        Duration::from_secs(300),
    );
    let store = SessionStore::in_memory();
    let token = validator.generate_token().unwrap();
    let principal = validator.authenticate(&token).await.unwrap();
    let other_principal = AuthenticatedPrincipal {
        subject: "other".to_string(),
        issuer: principal.issuer.clone(),
        display_name: None,
        client_id: None,
        safe_claims: Default::default(),
    };
    let session = store
        .create_session(
            &other_principal,
            empty_request(),
            SessionOwnerMode::Collaborative,
        )
        .await
        .unwrap();

    assert_eq!(
        validate_request_path(
            &format!("/session?token={token}&session_id={}", session.id),
            &validator,
            &ticket_manager,
            &store
        )
        .await,
        Err(RequestValidationError::SessionNotVisible)
    );
}
