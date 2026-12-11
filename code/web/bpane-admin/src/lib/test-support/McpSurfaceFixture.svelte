<script lang="ts">
  import type { ControlClient } from '../api/control-client';
  import McpDelegationSurface from '../application/McpDelegationSurface.svelte';
  import { BRIDGE, sessionResource } from './mcp-session-fixture';
  let { controlClient, onRefreshSessions = async () => {} }: {
    controlClient: ControlClient;
    onRefreshSessions?: () => Promise<void>;
  } = $props();
  let selectedSession = $state(sessionResource('A', true));
  let refreshVersion = $state(0);
  export function select(id: string): void { selectedSession = sessionResource(id, true); }
  export function refresh(): void { refreshVersion += 1; }
</script>
<McpDelegationSurface {controlClient} {selectedSession} {refreshVersion}
  mcpBridge={BRIDGE} {onRefreshSessions} onRefreshSelectedSession={async () => {}} />
