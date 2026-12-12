use axum::extract::State;
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::routing::get;

use super::*;

async fn get_workflow_operations(
    headers: HeaderMap,
    State(state): State<Arc<ApiState>>,
) -> Result<Json<WorkflowObservabilitySnapshot>, (StatusCode, Json<ErrorResponse>)> {
    authorize_api_request(&headers, &state.auth_validator)
        .await
        .map_err(|error| (StatusCode::UNAUTHORIZED, Json(ErrorResponse { error })))?;
    Ok(Json(state.workflow_observability.snapshot().await))
}

pub(crate) fn build_api_router(state: Arc<ApiState>) -> Router {
    Router::new()
        .merge(admin_events::admin_event_routes())
        .merge(sessions::session_routes())
        .merge(browser_contexts::browser_context_routes())
        .merge(extensions::extension_routes())
        .merge(identity::identity_routes())
        .merge(identity_mappings::identity_mapping_routes())
        .merge(projects::project_routes())
        .merge(service_principals::service_principal_routes())
        .merge(egress_profiles::egress_profile_routes())
        .merge(credential_bindings::credential_binding_routes())
        .merge(file_workspaces::file_workspace_routes())
        .merge(mcp_bridge_control::mcp_bridge_control_routes())
        .merge(workflow_events::workflow_event_subscription_routes())
        .merge(workflow_definitions::workflow_definition_routes())
        .merge(workflow_endpoints::workflow_endpoint_routes())
        .merge(workflows::workflow_routes())
        .merge(workflow_files::workflow_file_routes())
        .merge(credential_bindings::workflow_run_credential_binding_routes())
        .merge(workflow_run_operations::workflow_run_operation_routes())
        .merge(workflow_events::workflow_run_event_routes())
        .merge(automation_tasks::automation_task_routes())
        .merge(recordings::recording_routes())
        .merge(session_files::session_file_routes())
        .merge(session_templates::session_template_routes())
        .merge(sessions::session_operation_routes())
        .merge(recordings::recording_operation_routes())
        .route("/api/v1/workflow/operations", get(get_workflow_operations))
        .merge(sessions::legacy_session_routes())
        .with_state(state)
}

pub(crate) fn build_gateway_api_router(
    state: Arc<ApiState>,
    lifecycle: Arc<GatewayLifecycle>,
    readiness: Arc<GatewayReadiness>,
    metrics: Arc<crate::metrics::GatewayMetrics>,
) -> Router {
    let session_manager = state.session_manager.clone();
    let registry = state.registry.clone();
    let protected = build_api_router(state).route_layer(middleware::from_fn_with_state(
        lifecycle.clone(),
        reject_during_drain,
    ));
    let instrumented = health::health_routes(lifecycle, readiness)
        .merge(presence::presence_routes(registry))
        .merge(protected)
        .layer(middleware::from_fn_with_state(
            metrics.clone(),
            crate::metrics::instrument_http_request,
        ));
    crate::metrics::metrics_routes(metrics, session_manager).merge(instrumented)
}

async fn reject_during_drain(
    State(lifecycle): State<Arc<GatewayLifecycle>>,
    request: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    if lifecycle.accepts_new_work() {
        return next.run(request).await;
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse {
            error: "gateway is not accepting new work".to_string(),
        }),
    )
        .into_response()
}
