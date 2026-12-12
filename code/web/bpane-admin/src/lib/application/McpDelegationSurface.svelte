<script lang="ts">
  import { onDestroy } from 'svelte';
  import { AdminRequestCoordinator, type AdminRequest } from './admin-request-coordinator';
  import { McpBridgeClient } from '../api/mcp-bridge-client';
  import type { ControlClient } from '../api/control-client';
  import type { McpBridgeHealth } from '../api/mcp-bridge-client';
  import type { SessionResource } from '../api/control-types';
  import type { McpBridgeConfig } from '../auth/auth-config';
  import type { AdminMessageFeedback } from '../presentation/admin-message-types';
  import McpDelegationPanel from '../presentation/McpDelegationPanel.svelte';
  import { McpDelegationViewModelBuilder } from '../presentation/mcp-delegation-view-model';

  type McpDelegationSurfaceProps = {
    readonly controlClient: ControlClient;
    readonly selectedSession: SessionResource | null;
    readonly mcpBridge: McpBridgeConfig | null;
    readonly refreshVersion: number;
    readonly onRefreshSessions: () => Promise<void>;
    readonly onRefreshSelectedSession: () => Promise<void>;
  };

  let {
    controlClient,
    selectedSession,
    mcpBridge,
    refreshVersion,
    onRefreshSessions,
    onRefreshSelectedSession,
  }: McpDelegationSurfaceProps = $props();
  const requests = new AdminRequestCoordinator();
  onDestroy(() => requests.invalidate());
  let currentKey = $state('');
  let lastRefreshVersion = $state(0);
  let health = $state<McpBridgeHealth | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let feedback = $state<AdminMessageFeedback | null>(null);
  const bridgeClient = $derived(
    mcpBridge
      ? new McpBridgeClient({
          controlUrl: mcpBridge.controlUrl,
          accessTokenProvider: () => controlClient.getAccessToken(),
        })
      : null,
  );
  const viewModel = $derived(McpDelegationViewModelBuilder.build({
    bridge: mcpBridge,
    session: selectedSession,
    health,
    busy: loading,
    error,
  }));

  $effect(() => {
    const nextKey = contextKey();
    if (nextKey === currentKey) {
      return;
    }
    currentKey = nextKey;
    requests.setContext(nextKey);
    health = null;
    loading = false;
    error = null;
    feedback = null;
    if (bridgeClient) {
      void refreshBridge(false);
    }
  });

  $effect(() => {
    if (refreshVersion === lastRefreshVersion) {
      return;
    }
    lastRefreshVersion = refreshVersion;
    if (bridgeClient) {
      void refreshBridge(false);
    }
  });

  async function refreshBridge(showFeedback = true): Promise<void> {
    const client = bridgeClient;
    if (!client) {
      return;
    }
    const request = requests.begin(contextKey(), 'refresh');
    if (!request) return;
    loading = true;
    error = null;
    feedback = null;
    try {
      const nextHealth = await client.getHealth();
      if (!isCurrentRequest(request)) {
        return;
      }
      health = nextHealth;
      if (showFeedback) {
        feedback = successFeedback('MCP bridge status refreshed.');
      }
    } catch (refreshError) {
      if (isCurrentRequest(request)) {
        error = errorMessage(refreshError);
        feedback = null;
      }
    } finally {
      if (isCurrentRequest(request)) {
        loading = false;
      }
      requests.finish(request);
    }
  }

  async function authorizeSelectedSession(): Promise<void> {
    const session = selectedSession;
    const bridge = mcpBridge;
    if (!session || !bridge) return;
    await mutate(() => authorizeSession(session.id, bridge), 'MCP authorized for the selected session.');
  }

  async function revokeSelectedSession(): Promise<void> {
    const session = selectedSession;
    if (!session) return;
    if (health?.control_session_id === session.id) {
      error = 'Clear the default MCP session before revoking this authorization.';
      feedback = null;
      return;
    }
    await mutate(() => controlClient.clearAutomationDelegate(session.id),
      'MCP authorization was revoked for the selected session.');
  }

  async function setDefaultSession(): Promise<void> {
    const session = selectedSession;
    const bridge = mcpBridge;
    const client = bridgeClient;
    if (!session || !bridge || !client) return;
    await mutate(async () => {
      if (!isDelegatedToBridge(session, bridge)) await authorizeSession(session.id, bridge);
      await client.setControlSession(session.id);
    }, 'Selected session is now the default MCP session.');
  }

  async function clearDefaultSession(): Promise<void> {
    const client = bridgeClient;
    if (!client) return;
    await mutate(() => client.clearControlSession(), 'Default MCP session was cleared.');
  }

  async function mutate(action: () => Promise<unknown>, message: string): Promise<void> {
    const client = bridgeClient;
    if (!client) return;
    const request = requests.begin(contextKey(), 'mutation');
    if (!request) return;
    loading = true;
    error = null;
    feedback = null;
    try {
      await action();
      if (!isCurrentRequest(request)) return;
      await onRefreshSessions();
      if (!isCurrentRequest(request)) return;
      await onRefreshSelectedSession();
      if (!isCurrentRequest(request)) return;
      const nextHealth = await client.getHealth();
      if (!isCurrentRequest(request)) return;
      health = nextHealth;
      feedback = successFeedback(message);
    } catch (mutationError) {
      if (isCurrentRequest(request)) error = errorMessage(mutationError);
    } finally {
      if (isCurrentRequest(request)) loading = false;
      requests.finish(request);
    }
  }

  async function copyEndpoint(): Promise<void> {
    const endpointUrl = viewModel.endpointUrl;
    if (!endpointUrl) {
      return;
    }
    if (loading) return;
    const request = requests.begin(contextKey(), 'mutation');
    if (!request) return;
    loading = true;
    error = null;
    feedback = null;
    try {
      await navigator.clipboard.writeText(endpointUrl);
      if (isCurrentRequest(request)) {
        feedback = successFeedback('Session MCP endpoint copied.');
      }
    } catch (copyError) {
      if (isCurrentRequest(request)) {
        error = errorMessage(copyError);
      }
    } finally {
      if (isCurrentRequest(request)) loading = false;
      requests.finish(request);
    }
  }

  async function authorizeSession(sessionId: string, bridge: McpBridgeConfig): Promise<void> {
    await controlClient.setAutomationDelegate(sessionId, {
      client_id: bridge.clientId,
      issuer: bridge.issuer,
      display_name: bridge.displayName,
    });
  }

  function isDelegatedToBridge(session: SessionResource, bridge = mcpBridge): boolean {
    const delegate = session.automation_delegate;
    return Boolean(delegate && bridge && delegate.client_id === bridge.clientId && (!bridge.issuer || delegate.issuer === bridge.issuer));
  }

  function contextKey(): string {
    return `${mcpBridge?.controlUrl ?? 'none'}:${selectedSession?.id ?? 'none'}`;
  }

  function isCurrentRequest(request: AdminRequest): boolean {
    return requests.isCurrent(request, contextKey());
  }

  function errorMessage(value: unknown): string {
    return value instanceof Error ? value.message : 'Unexpected MCP delegation error';
  }

  function successFeedback(message: string): AdminMessageFeedback {
    return { variant: 'success', title: 'MCP updated', message, testId: 'mcp-message' };
  }
</script>

<McpDelegationPanel
  {viewModel}
  {feedback}
  onRefresh={() => void refreshBridge()}
  onAuthorize={() => void authorizeSelectedSession()}
  onRevoke={() => void revokeSelectedSession()}
  onSetDefault={() => void setDefaultSession()}
  onClearDefault={() => void clearDefaultSession()}
  onCopyEndpoint={() => void copyEndpoint()}
/>
