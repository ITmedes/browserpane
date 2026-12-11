use std::collections::HashSet;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::{Json, Router};
use chrono::Utc;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::{info, warn};
use uuid::Uuid;

use crate::auth::{AuthValidator, AuthenticatedPrincipal};
use crate::automation_tasks::{
    AutomationTaskEventListResponse, AutomationTaskListResponse, AutomationTaskLogListResponse,
    AutomationTaskResource, AutomationTaskSessionSource, AutomationTaskState,
    AutomationTaskTransitionRequest, PersistAutomationTaskRequest,
};
use crate::credentials::{
    CredentialBindingListResponse, CredentialBindingResource, CredentialProvider,
    PersistCredentialBindingRequest, ResolvedWorkflowRunCredentialBindingResource,
    StoreCredentialSecretRequest, StoredCredentialBinding, WorkflowRunCredentialBinding,
};
use crate::extensions::{
    AppliedExtension, ExtensionDefinitionListResponse, ExtensionDefinitionResource,
    ExtensionVersionResource, PersistExtensionDefinitionRequest, PersistExtensionVersionRequest,
};
use crate::idle_stop::schedule_idle_session_stop;
use crate::lifecycle::GatewayLifecycle;
use crate::readiness::GatewayReadiness;
use crate::recording::{
    prepare_session_recording_playback, FinalizeRecordingArtifactRequest,
    PreparedSessionRecordingPlayback, RecordingObservabilitySnapshot,
    SessionRecordingPlaybackManifest, SessionRecordingPlaybackResource,
};
use crate::session_access::SessionAutomationAccessTokenClaims;
use crate::session_control::{
    session_project_policy, validate_project_manual_recording_policy, BrowserContextListResponse,
    BrowserContextPersistenceMode, BrowserContextResource, BrowserContextState,
    CompleteSessionRecordingRequest, CreateSessionRequest, EgressDiagnosticsResource,
    EgressProfileListResponse, EgressProfileResource, EgressProfileState,
    FailSessionRecordingRequest, IdentityMappingKind, IdentityMappingListResponse,
    IdentityMappingResource, IdentityMappingState, PersistBrowserContextRequest,
    PersistCompletedSessionRecordingRequest, PersistEgressDiagnosticsProbeResult,
    PersistEgressProfileReachabilityProbeResult, PersistEgressProfileRequest,
    PersistIdentityMappingRequest, PersistProjectRequest, PersistServicePrincipalRequest,
    PersistSessionFileBindingRequest, PersistSessionTemplateRequest, ProjectAdmissionDecision,
    ProjectAdmissionReasonCode, ProjectListResponse, ProjectPolicy, ProjectResource, ProjectState,
    ProjectUsageResource, ReportSessionEgressUsageRequest, ServicePrincipalListResponse,
    ServicePrincipalResource, ServicePrincipalState, SessionBrowserContextMode,
    SessionCapabilities, SessionEffectiveEgress, SessionEgressUsageResource, SessionLifecycleState,
    SessionListResponse, SessionNetworkIdentity, SessionOwnerMode, SessionProjectResource,
    SessionQueueInfo, SessionRecordingFormat, SessionRecordingListResponse, SessionRecordingMode,
    SessionRecordingPolicy, SessionRecordingResource, SessionRecordingState,
    SessionRecordingTerminationReason, SessionResource, SessionStore, SessionStoreError,
    SessionTemplateDefaults, SessionTemplateListResponse, SessionTemplateResource,
    SetAutomationDelegateRequest, StoredBrowserContext, StoredEgressProfile,
    StoredEgressProfileReachabilityProbeResult, StoredIdentityMapping, StoredProject,
    StoredServicePrincipal, StoredSession, StoredSessionRecording,
};
use crate::session_files::{
    SessionFileBindingListResponse, SessionFileBindingResource, SessionFileListResponse,
    SessionFileResource,
};
use crate::session_hub::SessionTelemetrySnapshot;
use crate::session_manager::{SessionManagerError, SessionRuntime, SessionRuntimeAssignmentStatus};
use crate::workflow::{
    derive_workflow_run_admission_resource, derive_workflow_run_intervention_resource,
    derive_workflow_run_runtime_resource, PersistWorkflowDefinitionRequest,
    PersistWorkflowDefinitionVersionRequest, PersistWorkflowRunEventRequest,
    PersistWorkflowRunLogRequest, PersistWorkflowRunProducedFileRequest, PersistWorkflowRunRequest,
    StoredWorkflowDefinition, StoredWorkflowDefinitionVersion, StoredWorkflowRun,
    WorkflowDefinitionListResponse, WorkflowDefinitionResource,
    WorkflowDefinitionSourceFileListResponse, WorkflowDefinitionSourcePreviewResource,
    WorkflowDefinitionSourceValidationResponse, WorkflowDefinitionVersionListResponse,
    WorkflowDefinitionVersionResource, WorkflowPackageManifest, WorkflowRunEventListResponse,
    WorkflowRunEventResource, WorkflowRunInterventionResource, WorkflowRunListResponse,
    WorkflowRunLogListResponse, WorkflowRunLogResource, WorkflowRunProducedFileResource,
    WorkflowRunRecordingResource, WorkflowRunResource, WorkflowRunRetentionResource,
    WorkflowRunSourceSnapshot, WorkflowRunState, WorkflowRunTransitionRequest,
    WorkflowRunWorkspaceInput,
};
use crate::workflow::{WorkflowObservabilitySnapshot, WorkflowSourceArchive};
use crate::workflow_endpoints::{
    PersistWorkflowEndpointGrantRequest, PersistWorkflowEndpointRequest,
    ReserveWorkflowEndpointInvocationRequest, StoredWorkflowEndpoint,
    StoredWorkflowEndpointInvocation, WorkflowEndpointArtifactResource,
    WorkflowEndpointGrantListResponse, WorkflowEndpointGrantOperation,
    WorkflowEndpointGrantResource, WorkflowEndpointInvocationLinks,
    WorkflowEndpointInvocationResource, WorkflowEndpointListResponse, WorkflowEndpointResource,
    WorkflowEndpointRunContext, WorkflowEndpointState, WorkflowOutcomeCategory, WorkflowRunOutcome,
    WorkflowSideEffectState,
};
use crate::workflow_event_delivery::{
    group_attempts_by_delivery, validate_workflow_event_subscription_request,
    PersistWorkflowEventSubscriptionRequest, WorkflowEventDeliveryListResponse,
    WorkflowEventSubscriptionListResponse, WorkflowEventSubscriptionResource,
};
use crate::workspaces::{
    FileWorkspaceFileListResponse, FileWorkspaceFileResource, FileWorkspaceListResponse,
    FileWorkspaceResource, PersistFileWorkspaceFileRequest, PersistFileWorkspaceRequest,
    StoreWorkspaceFileRequest, WorkspaceFileStoreError,
};

mod admin_events;
mod authz;
mod automation_tasks;
mod browser_context_archive;
mod browser_contexts;
mod credential_bindings;
mod egress_profiles;
mod errors;
mod extensions;
mod file_workspaces;
mod health;
mod http_helpers;
mod identity;
mod identity_mappings;
mod mcp_bridge_control;
mod presence;
mod projects;
mod recordings;
mod resources;
mod router;
mod runtime_access;
mod service_principals;
mod session_bindings;
mod session_files;
mod session_templates;
mod sessions;
mod types;
mod workflow_definitions;
mod workflow_endpoints;
mod workflow_events;
mod workflow_files;
mod workflow_run_operations;
mod workflows;

use authz::*;
pub(crate) use browser_context_archive::{
    BrowserContextImportArchiveLimits, BrowserContextImportService,
};
use errors::*;
use http_helpers::*;
use resources::*;
#[cfg(test)]
use router::build_api_router;
use router::build_gateway_api_router;
use runtime_access::*;
use session_bindings::*;
use types::*;
pub(crate) use types::{ApiServerConfig, McpBridgeControlConfig};

/// Runs the HTTP API server for MCP bridge communication.
pub async fn run_api_server(
    config: ApiServerConfig,
    lifecycle: Arc<GatewayLifecycle>,
    readiness: Arc<GatewayReadiness>,
    shutdown_readiness_grace: std::time::Duration,
) -> anyhow::Result<()> {
    let bind_addr = config.bind_addr;
    let metrics = config.metrics;
    let state = Arc::new(ApiState {
        registry: config.registry,
        auth_validator: config.auth_validator,
        admin_event_access_token_manager: config.admin_event_access_token_manager,
        connect_ticket_manager: config.connect_ticket_manager,
        automation_access_token_manager: config.automation_access_token_manager,
        recording_worker_access_token_manager: config.recording_worker_access_token_manager,
        session_store: config.session_store,
        session_manager: config.session_manager,
        credential_provider: config.credential_provider,
        recording_artifact_store: config.recording_artifact_store,
        workspace_file_store: config.workspace_file_store,
        workflow_source_resolver: config.workflow_source_resolver,
        recording_observability: config.recording_observability,
        recording_lifecycle: config.recording_lifecycle,
        workflow_lifecycle: config.workflow_lifecycle,
        workflow_observability: config.workflow_observability,
        workflow_event_destination_policy: config.workflow_event_destination_policy,
        workflow_log_retention: config.workflow_log_retention,
        workflow_output_retention: config.workflow_output_retention,
        idle_stop_timeout: config.idle_stop_timeout,
        public_gateway_url: config.public_gateway_url,
        default_owner_mode: config.default_owner_mode,
        browser_context_import: config.browser_context_import,
        mcp_bridge_control: config.mcp_bridge_control,
    });

    let app = build_gateway_api_router(state, lifecycle.clone(), readiness, metrics);

    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    info!("HTTP API listening on {bind_addr}");

    // The peer address lets `/viewer-presence` answer loopback callers only.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        lifecycle.wait_for_draining().await;
        tokio::time::sleep(shutdown_readiness_grace).await;
        info!("HTTP API listener stopped accepting new connections");
    })
    .await?;

    Ok(())
}

#[cfg(test)]
mod tests;
