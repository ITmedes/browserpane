import type { SessionResource } from '../api/control-types';
import type { McpBridgeConfig } from '../auth/auth-config';
export const BRIDGE: McpBridgeConfig = {
  controlUrl: 'http://localhost:8080/api/v1/mcp-bridge/control-session',
  endpointBaseUrl: 'http://localhost:8931',
  clientId: 'bpane-mcp-bridge',
  issuer: 'http://localhost:8091/realms/bpane',
  displayName: 'BrowserPane MCP bridge',
};

export function sessionResource(id: string, delegated = false): SessionResource {
  return {
    id,
    state: 'active',
    browser_context: { mode: 'fresh', context_id: null },
    owner_mode: 'shared',
    capabilities: {
      browser_input: true,
      clipboard: true,
      audio: true,
      microphone: true,
      camera: true,
      file_transfer: true,
      resize: true,
    },
    automation_delegate: delegated ? {
      client_id: BRIDGE.clientId,
      issuer: BRIDGE.issuer,
      display_name: BRIDGE.displayName,
    } : null,
    connect: {
      gateway_url: 'https://localhost:4433',
      transport_path: '/session',
      auth_type: 'session_connect_ticket',
      compatibility_mode: 'session_runtime_pool',
    },
    runtime: { binding: 'docker_runtime_pool', compatibility_mode: 'session_runtime_pool' },
    status: {
      runtime_state: 'running',
      runtime_resume_mode: 'exact_live',
      presence_state: 'connected',
      connection_counts: {
        interactive_clients: 0,
        owner_clients: 0,
        viewer_clients: 0,
        recorder_clients: 0,
        automation_clients: 0,
        total_clients: 0,
      },
      stop_eligibility: { allowed: true, blockers: [] },
    },
    created_at: '2026-05-04T19:00:00Z',
    updated_at: '2026-05-04T19:01:00Z',
    stopped_at: null,
  };
}
