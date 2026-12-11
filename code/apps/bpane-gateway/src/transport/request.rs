use uuid::Uuid;

use super::policy::SessionTransportPolicy;
use crate::auth::{AuthError, AuthValidator, AuthenticatedPrincipal};
use crate::session_access::{SessionConnectTicketError, SessionConnectTicketManager};
use crate::session_control::{session_project_policy, SessionStore, StoredSession};
use crate::session_hub::BrowserClientRole;

const MAX_LOG_PATH_CHARS: usize = 256;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RequestValidationError {
    MissingCredential,
    MissingSessionId,
    InvalidToken(AuthError),
    InvalidSessionTicket(SessionConnectTicketError),
    SessionNotVisible,
    SessionLookupFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ValidatedConnectRequest {
    pub session_id: Uuid,
    pub client_role: BrowserClientRole,
    pub transport_policy: SessionTransportPolicy,
    /// The viewer reads a server-opened unidirectional stream for cursor and
    /// audio frames (`urgent_stream=1`). Older viewers never ask for it.
    pub urgent_stream: bool,
    /// The viewer offered compressed tile groups (`tile_group=zstd`).
    pub tile_groups: bool,
    /// The viewer's page was hidden when it connected (`hidden=1`).
    pub starts_hidden: bool,
}

pub(super) async fn validate_request_path(
    path: &str,
    auth_validator: &AuthValidator,
    connect_ticket_manager: &SessionConnectTicketManager,
    session_store: &SessionStore,
) -> Result<ValidatedConnectRequest, RequestValidationError> {
    let client_role = parsed_client_role(path);
    let urgent_stream = query_flag(path, "urgent_stream");
    let starts_hidden = query_flag(path, "hidden");
    let tile_groups = super::tile_group::offers_tile_groups(path);
    match extract_connect_request(path)? {
        ConnectRequest::SessionTicket { ticket } => {
            let claims = connect_ticket_manager
                .validate_ticket(&ticket)
                .map_err(RequestValidationError::InvalidSessionTicket)?;
            let principal = AuthenticatedPrincipal {
                subject: claims.subject,
                issuer: claims.issuer,
                display_name: None,
                client_id: claims.client_id,
                safe_claims: Default::default(),
            };
            let session = session_store
                .get_session_for_principal(&principal, claims.session_id)
                .await
                .map_err(|_| RequestValidationError::SessionLookupFailed)?;
            if session
                .as_ref()
                .is_none_or(|stored| !stored.state.is_runtime_candidate())
            {
                return Err(RequestValidationError::SessionNotVisible);
            }
            let session = session.ok_or(RequestValidationError::SessionNotVisible)?;
            let transport_policy = transport_policy(session_store, &session).await?;
            Ok(ValidatedConnectRequest {
                session_id: claims.session_id,
                client_role,
                transport_policy,
                urgent_stream,
                tile_groups,
                starts_hidden,
            })
        }
        ConnectRequest::BearerToken { token, session_id } => {
            let principal = auth_validator
                .authenticate(&token)
                .await
                .map_err(RequestValidationError::InvalidToken)?;
            let session = session_store
                .get_session_for_principal(&principal, session_id)
                .await
                .map_err(|_| RequestValidationError::SessionLookupFailed)?;
            if session
                .as_ref()
                .is_none_or(|stored| !stored.state.is_runtime_candidate())
            {
                return Err(RequestValidationError::SessionNotVisible);
            }
            let session = session.ok_or(RequestValidationError::SessionNotVisible)?;
            let transport_policy = transport_policy(session_store, &session).await?;
            Ok(ValidatedConnectRequest {
                session_id,
                client_role,
                transport_policy,
                urgent_stream,
                tile_groups,
                starts_hidden,
            })
        }
    }
}

pub(super) fn sanitized_request_path_for_log(request_target: &str) -> String {
    let path = request_target
        .split('?')
        .next()
        .unwrap_or_default()
        .split('#')
        .next()
        .unwrap_or_default();
    if !path.starts_with('/') {
        return "/".to_string();
    }
    let sanitized: String = path
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_LOG_PATH_CHARS)
        .collect();
    if sanitized.is_empty() {
        "/".to_string()
    } else {
        sanitized
    }
}

async fn transport_policy(
    session_store: &SessionStore,
    session: &StoredSession,
) -> Result<SessionTransportPolicy, RequestValidationError> {
    let policy = session_project_policy(session_store, session)
        .await
        .map_err(|_| RequestValidationError::SessionLookupFailed)?;
    Ok(
        SessionTransportPolicy::from_project_policy_and_capabilities(
            policy.as_ref(),
            session.capabilities.clone(),
        ),
    )
}

enum ConnectRequest {
    SessionTicket { ticket: String },
    BearerToken { token: String, session_id: Uuid },
}

fn extract_connect_request(path: &str) -> Result<ConnectRequest, RequestValidationError> {
    let query = path
        .split('?')
        .nth(1)
        .ok_or(RequestValidationError::MissingCredential)?;
    let mut session_ticket: Option<String> = None;
    let mut bearer_token: Option<String> = None;
    let mut session_id: Option<Uuid> = None;

    for param in query.split('&') {
        if let Some(value) = param.strip_prefix("session_ticket=") {
            session_ticket = Some(value.to_string());
            continue;
        }
        if let Some(value) = param.strip_prefix("access_token=") {
            bearer_token = Some(value.to_string());
            continue;
        }
        if let Some(value) = param.strip_prefix("token=") {
            bearer_token = Some(value.to_string());
            continue;
        }
        if let Some(value) = param.strip_prefix("session_id=") {
            session_id = Uuid::parse_str(value).ok();
        }
    }

    if let Some(ticket) = session_ticket {
        return Ok(ConnectRequest::SessionTicket { ticket });
    }

    let token = bearer_token.ok_or(RequestValidationError::MissingCredential)?;
    let session_id = session_id.ok_or(RequestValidationError::MissingSessionId)?;
    Ok(ConnectRequest::BearerToken { token, session_id })
}

fn query_flag(path: &str, name: &str) -> bool {
    path.split('?').nth(1).is_some_and(|query| {
        query.split('&').any(|param| {
            param
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix('='))
                == Some("1")
        })
    })
}

fn parsed_client_role(path: &str) -> BrowserClientRole {
    let Some(query) = path.split('?').nth(1) else {
        return BrowserClientRole::Interactive;
    };

    for param in query.split('&') {
        if let Some(value) = param.strip_prefix("client_role=") {
            if value.eq_ignore_ascii_case("recorder") {
                return BrowserClientRole::Recorder;
            }
        }
    }

    BrowserClientRole::Interactive
}

#[cfg(test)]
pub(super) fn extract_token(path: &str) -> Option<String> {
    extract_connect_request(path)
        .ok()
        .map(|request| match request {
            ConnectRequest::SessionTicket { ticket } => ticket,
            ConnectRequest::BearerToken { token, .. } => token,
        })
}
