<script lang="ts">
  import { resolve } from '$app/paths';
  const base = resolve('/').replace(/\/$/, '');
  import { onMount } from 'svelte';
  import { ControlApiError, type ControlClient } from '../api/control-client';
  import type {
    BrowserContextResource,
    SessionFileBindingResource,
    SessionFileResource,
    SessionResource,
    SessionTemplateResource,
  } from '../api/control-types';
  import type { SessionRecordingPlaybackResource, SessionRecordingResource } from '../api/recording-types';
  import type { SessionStatus } from '../api/session-status-types';
  import AdminMessage from '../presentation/AdminMessage.svelte';
  import type { AdminMessageFeedback } from '../presentation/admin-message-types';
  import SessionDetailPanel from '../presentation/SessionDetailPanel.svelte';
  import { SessionViewModelBuilder } from '../presentation/session-view-model';
  import SessionFileBindingsSurface from './SessionFileBindingsSurface.svelte';

  type AdminSessionDetailRouteProps = {
    readonly controlClient: ControlClient;
    readonly sessionId: string;
  };

  let { controlClient, sessionId }: AdminSessionDetailRouteProps = $props();
  let session = $state<SessionResource | null>(null);
  let sessionTemplates = $state<readonly SessionTemplateResource[]>([]);
  let browserContexts = $state<readonly BrowserContextResource[]>([]);
  let status = $state<SessionStatus | null>(null);
  let files = $state<readonly SessionFileResource[]>([]);
  let bindings = $state<readonly SessionFileBindingResource[]>([]);
  let recordings = $state<readonly SessionRecordingResource[]>([]);
  let playback = $state<SessionRecordingPlaybackResource | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let relatedError = $state<string | null>(null);
  let actionFeedback = $state<AdminMessageFeedback | null>(null);
  let lastRefreshedAt = $state<string | null>(null);
  const connected = $derived(
    (status?.connection_counts.total_clients ?? session?.status.connection_counts.total_clients ?? 0) > 0,
  );

  const viewModel = $derived(SessionViewModelBuilder.detail({
    session,
    sessionTemplates,
    browserContexts,
    status,
    connected,
    loading,
    error,
  }));

  onMount(() => {
    void refreshInspector(false);
  });

  async function refreshInspector(showFeedback = true): Promise<void> {
    const previousState = session?.state ?? null;
    loading = true;
    error = null;
    relatedError = null;
    actionFeedback = null;
    try {
      const [nextSession, nextStatus] = await Promise.all([
        controlClient.getSession(sessionId),
        controlClient.getSessionStatus(sessionId),
      ]);
      session = nextSession;
      status = nextStatus;
      const [templateLoadError, browserContextLoadError] = await Promise.all([
        loadSessionTemplates(),
        loadBrowserContexts(),
      ]);
      await loadRelatedResources([templateLoadError, browserContextLoadError].filter((message): message is string => Boolean(message)));
      lastRefreshedAt = new Date().toISOString();
      if (showFeedback) {
        actionFeedback = lifecycleFeedback(
          'success',
          'Session refreshed',
          previousState && previousState !== nextSession.state
            ? `Session state changed from ${previousState} to ${nextSession.state}.`
            : 'Session detail refreshed.',
        );
      }
    } catch (refreshError) {
      error = errorMessage(refreshError, 'Unexpected session detail error');
      actionFeedback = null;
    } finally {
      loading = false;
    }
  }

  async function loadBrowserContexts(): Promise<string | null> {
    try {
      browserContexts = (await controlClient.listBrowserContexts()).contexts;
      return null;
    } catch (browserContextLoadError) {
      browserContexts = [];
      return errorMessage(browserContextLoadError, 'Browser context catalog summary failed');
    }
  }

  async function loadRelatedResources(initialErrors: readonly string[] = []): Promise<void> {
    const [fileResult, bindingResult, recordingResult, playbackResult] = await Promise.allSettled([
      controlClient.listSessionFiles(sessionId),
      controlClient.listSessionFileBindings(sessionId),
      controlClient.listSessionRecordings(sessionId),
      controlClient.getSessionRecordingPlayback(sessionId),
    ]);
    const errors: string[] = [...initialErrors];
    if (fileResult.status === 'fulfilled') {
      files = fileResult.value.files;
    } else {
      files = [];
      errors.push(errorMessage(fileResult.reason, 'Session file summary failed'));
    }
    if (bindingResult.status === 'fulfilled') {
      bindings = bindingResult.value.bindings;
    } else {
      bindings = [];
      errors.push(errorMessage(bindingResult.reason, 'Session file binding summary failed'));
    }
    if (recordingResult.status === 'fulfilled') {
      recordings = recordingResult.value.recordings;
    } else {
      recordings = [];
      errors.push(errorMessage(recordingResult.reason, 'Recording summary failed'));
    }
    if (playbackResult.status === 'fulfilled') {
      playback = playbackResult.value;
    } else {
      playback = null;
      errors.push(errorMessage(playbackResult.reason, 'Recording playback summary failed'));
    }
    relatedError = errors.length > 0 ? errors.join(' | ') : null;
  }

  async function loadSessionTemplates(): Promise<string | null> {
    try {
      sessionTemplates = (await controlClient.listSessionTemplates()).templates;
      return null;
    } catch (templateLoadError) {
      sessionTemplates = [];
      return errorMessage(templateLoadError, 'Template catalog summary failed');
    }
  }

  async function stopSession(): Promise<void> {
    await mutateSession(
      'Stopping selected session...',
      'Selected session stopped.',
      () => controlClient.stopSession(sessionId),
    );
  }

  async function cancelQueuedSession(): Promise<void> {
    await mutateSession(
      'Cancelling queued session...',
      'Queued session cancelled.',
      () => controlClient.cancelQueuedSession(sessionId),
    );
  }

  async function releaseSessionRuntime(): Promise<void> {
    await mutateSession(
      'Releasing selected session runtime...',
      'Selected session runtime was released.',
      () => controlClient.releaseSessionRuntime(sessionId),
    );
  }

  async function killSession(): Promise<void> {
    await mutateSession(
      'Killing selected session...',
      'Selected session was force killed.',
      () => controlClient.killSession(sessionId),
    );
  }

  async function disconnectConnection(connectionId: number): Promise<void> {
    await mutateStatus(
      `Disconnecting client #${connectionId}...`,
      `Disconnected client #${connectionId}.`,
      () => controlClient.disconnectSessionConnection(sessionId, connectionId),
    );
  }

  async function disconnectAllConnections(): Promise<void> {
    await mutateStatus(
      'Disconnecting all live clients...',
      'Disconnected all live clients.',
      () => controlClient.disconnectAllSessionConnections(sessionId),
    );
  }

  async function runEgressProbe(): Promise<void> {
    loading = true;
    error = null;
    actionFeedback = lifecycleFeedback('loading', 'Egress probe', 'Running browser egress probe...');
    try {
      const diagnostics = await controlClient.runSessionEgressDiagnosticsProbe(sessionId);
      session = await controlClient.getSession(sessionId);
      status = await controlClient.getSessionStatus(sessionId);
      lastRefreshedAt = new Date().toISOString();
      actionFeedback = lifecycleFeedback(
        diagnostics.proof.active_probe_collected ? 'success' : 'warning',
        diagnostics.proof.active_probe_collected ? 'Egress probe collected' : 'Egress probe failed',
        diagnostics.proof.active_probe_collected
          ? `Observed ${diagnostics.proof.observed_public_ip ?? 'egress'}${diagnostics.proof.observed_tls_issuer ? ` via ${diagnostics.proof.observed_tls_issuer}` : ''}.`
          : diagnostics.proof.last_failure_reason ?? 'The browser egress probe did not collect evidence.',
      );
    } catch (probeError) {
      error = errorMessage(probeError, 'Unexpected egress probe error');
      actionFeedback = null;
    } finally {
      loading = false;
    }
  }

  async function mutateSession(
    progressMessage: string,
    successMessage: string,
    action: () => Promise<SessionResource>,
  ): Promise<void> {
    loading = true;
    error = null;
    actionFeedback = lifecycleFeedback('loading', 'Lifecycle operation', progressMessage);
    try {
      session = await action();
      status = await controlClient.getSessionStatus(sessionId);
      await loadRelatedResources();
      lastRefreshedAt = new Date().toISOString();
      actionFeedback = lifecycleFeedback('success', 'Lifecycle updated', successMessage);
    } catch (mutationError) {
      error = errorMessage(mutationError, 'Unexpected session action error');
      actionFeedback = null;
    } finally {
      loading = false;
    }
  }

  async function mutateStatus(
    progressMessage: string,
    successMessage: string,
    action: () => Promise<SessionStatus>,
  ): Promise<void> {
    loading = true;
    error = null;
    actionFeedback = lifecycleFeedback('loading', 'Connection operation', progressMessage);
    try {
      status = await action();
      session = await controlClient.getSession(sessionId);
      lastRefreshedAt = new Date().toISOString();
      actionFeedback = lifecycleFeedback('success', 'Connections updated', successMessage);
    } catch (mutationError) {
      error = errorMessage(mutationError, 'Unexpected connection action error');
      actionFeedback = null;
    } finally {
      loading = false;
    }
  }

  function errorMessage(value: unknown, fallback: string): string {
    if (value instanceof ControlApiError && value.status === 404) {
      return `Session ${sessionId} was not found.`;
    }
    return value instanceof Error ? value.message : fallback;
  }

  function formatDate(value: string | null): string {
    if (!value) {
      return 'not refreshed';
    }
    return new Date(value).toLocaleString();
  }

  function byteLabel(value: number): string {
    if (value < 1024) {
      return `${value} B`;
    }
    if (value < 1024 * 1024) {
      return `${(value / 1024).toFixed(1)} KiB`;
    }
    return `${(value / 1024 / 1024).toFixed(1)} MiB`;
  }

  function lifecycleFeedback(
    variant: AdminMessageFeedback['variant'],
    title: string,
    message: string,
  ): AdminMessageFeedback {
    return { variant, title, message, testId: 'session-detail-action-message' };
  }

  const readyRecordingCount = $derived(recordings.filter((entry) => entry.state === 'ready').length);
  const activeRecordingCount = $derived(recordings.filter((entry) => entry.state === 'recording').length);
  const fileBytes = $derived(files.reduce((total, file) => total + file.byte_count, 0));
  const bindingBytes = $derived(bindings.reduce((total, binding) => total + binding.byte_count, 0));
</script>

<section class="grid gap-5" data-testid="session-inspector-detail">
  <div class="admin-panel mt-0">
    <div class="admin-header">
      <div class="min-w-0">
        <p class="admin-eyebrow">Session detail</p>
        <h1 class="m-0 truncate font-mono text-xl font-bold text-admin-ink" data-testid="session-inspector-title">
          {session?.id ?? sessionId}
        </h1>
      </div>
      <div class="admin-actions">
        <a class="admin-button-ghost" href={`${base}/sessions`}>Sessions</a>
        <a class="admin-button-ghost" href={`${base}/browser-contexts`}>Browser contexts</a>
        <a class="admin-button-ghost" href={`${base}/files/workspaces`}>File workspaces</a>
        <a class="admin-button-ghost" href={`${base}/`}>Live workspace</a>
        <button
          class="admin-button-primary"
          type="button"
          data-testid="session-inspector-detail-refresh"
          disabled={loading}
          onclick={() => void refreshInspector()}
        >
          Refresh
        </button>
      </div>
    </div>
    <p class="m-0 mt-3 text-sm text-admin-ink/62" data-testid="session-inspector-last-refresh">
      Last refreshed {formatDate(lastRefreshedAt)}
    </p>
  </div>

  {#if loading && !session}
    <section class="admin-panel mt-0">
      <AdminMessage variant="loading" message="Loading session..." compact={true} />
    </section>
  {:else if error && !session}
    <section class="admin-panel mt-0">
      <AdminMessage variant="error" message={error} testId="session-inspector-detail-error" compact={true} />
    </section>
  {:else}
    <section class="admin-panel mt-0">
      <SessionDetailPanel
        {viewModel}
        feedback={actionFeedback}
        onRefresh={() => void refreshInspector()}
        onRelease={() => void releaseSessionRuntime()}
        onStop={() => void stopSession()}
        onCancelQueue={() => void cancelQueuedSession()}
        onKill={() => void killSession()}
        onRunEgressProbe={() => void runEgressProbe()}
        onDisconnectConnection={(connectionId) => void disconnectConnection(connectionId)}
        onDisconnectAll={() => void disconnectAllConnections()}
      />
    </section>

    <section class="grid gap-3 md:grid-cols-4" aria-label="Related session resources">
      <article class="rounded-2xl border border-admin-ink/10 bg-admin-panel/82 p-4">
        <p class="admin-eyebrow">Runtime files</p>
        <strong class="block text-2xl text-admin-ink" data-testid="session-inspector-files-count">
          {files.length}
        </strong>
        <p class="m-0 mt-2 text-sm text-admin-ink/62">{byteLabel(fileBytes)} retained runtime data</p>
      </article>

      <article class="rounded-2xl border border-admin-ink/10 bg-admin-panel/82 p-4">
        <p class="admin-eyebrow">Input bindings</p>
        <strong class="block text-2xl text-admin-ink" data-testid="session-inspector-binding-count">
          {bindings.length}
        </strong>
        <p class="m-0 mt-2 text-sm text-admin-ink/62">{byteLabel(bindingBytes)} mounted workspace inputs</p>
      </article>

      <article class="rounded-2xl border border-admin-ink/10 bg-admin-panel/82 p-4">
        <p class="admin-eyebrow">Recordings</p>
        <strong class="block text-2xl text-admin-ink" data-testid="session-inspector-recording-count">
          {recordings.length}
        </strong>
        <p class="m-0 mt-2 text-sm text-admin-ink/62">
          {readyRecordingCount} ready | {activeRecordingCount} active
        </p>
      </article>

      <article class="rounded-2xl border border-admin-ink/10 bg-admin-panel/82 p-4">
        <p class="admin-eyebrow">Playback</p>
        <strong class="block text-2xl text-admin-ink" data-testid="session-inspector-playback-count">
          {playback?.included_segment_count ?? status?.playback.included_segment_count ?? 0}
        </strong>
        <p class="m-0 mt-2 text-sm text-admin-ink/62">
          of {playback?.segment_count ?? status?.playback.segment_count ?? 0} retained segments
        </p>
      </article>
    </section>

    {#if relatedError}
      <AdminMessage variant="error" message={relatedError} testId="session-inspector-related-error" compact={true} />
    {/if}

    <SessionFileBindingsSurface
      {controlClient}
      {sessionId}
      onBindingCountChange={(count) => {
        if (count === bindings.length) {
          return;
        }
        void loadRelatedResources();
      }}
    />
  {/if}
</section>
