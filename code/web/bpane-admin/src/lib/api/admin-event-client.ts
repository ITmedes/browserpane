import {
  AdminEventStreamAccessMapper,
  AdminEventStreamClient,
  type AdminEventConnectionStatus,
  type AdminEventStreamAccess,
  type AdminEventSubscription,
  type AdminEventWebSocket,
  type AdminEventWebSocketFactory,
} from '@browserpane/admin-auth';
import { AdminEventMapper, type AdminEvent } from './admin-event-mapper';
import {
  sendAuthenticatedRequest,
  type AccessTokenProvider,
  type AuthenticationFailureHandler,
  type FetchLike,
} from './authenticated-api';

export type {
  AdminEventConnectionStatus,
  AdminEventSubscription,
  AdminEventWebSocket,
  AdminEventWebSocketFactory,
};

export type AdminEventClientOptions = {
  readonly baseUrl: string | URL;
  readonly accessTokenProvider: AccessTokenProvider;
  readonly onAuthenticationFailure?: AuthenticationFailureHandler;
  readonly fetchImpl?: FetchLike;
  readonly webSocketFactory?: AdminEventWebSocketFactory;
  readonly reconnectDelayMs?: number;
};

export type AdminEventHandlers = {
  readonly onEvent: (event: AdminEvent) => void;
  readonly onStatus?: (status: AdminEventConnectionStatus) => void;
  readonly onError?: (error: Error) => void;
};

export class AdminEventClient {
  readonly #baseUrl: URL;
  readonly #accessTokenProvider: AccessTokenProvider;
  readonly #onAuthenticationFailure: AuthenticationFailureHandler | undefined;
  readonly #fetchImpl: FetchLike;
  readonly #stream: AdminEventStreamClient<AdminEvent>;

  constructor(options: AdminEventClientOptions) {
    this.#baseUrl = new URL(options.baseUrl);
    this.#accessTokenProvider = options.accessTokenProvider;
    this.#onAuthenticationFailure = options.onAuthenticationFailure;
    this.#fetchImpl = options.fetchImpl ?? globalThis.fetch.bind(globalThis);
    this.#stream = new AdminEventStreamClient({
      baseUrl: this.#baseUrl,
      issueAccessToken: () => this.#issueAccessToken(),
      mapEvent: (payload) => AdminEventMapper.toEvent(payload),
      probeAuthentication: () => this.#probeAuthentication(),
      ...(options.webSocketFactory === undefined
        ? {}
        : { webSocketFactory: options.webSocketFactory }),
      ...(options.reconnectDelayMs === undefined
        ? {}
        : { reconnectDelayMs: options.reconnectDelayMs }),
    });
  }

  subscribe(handlers: AdminEventHandlers): AdminEventSubscription {
    return this.#stream.subscribe(handlers);
  }

  async #issueAccessToken(): Promise<AdminEventStreamAccess> {
    const response = await sendAuthenticatedRequest({
      baseUrl: this.#baseUrl,
      accessTokenProvider: this.#accessTokenProvider,
      fetchImpl: this.#fetchImpl,
      onAuthenticationFailure: this.#onAuthenticationFailure,
      method: 'POST',
      path: '/api/v1/admin/events/access-tokens',
      accept: 'application/json',
    });
    return AdminEventStreamAccessMapper.fromResponse(await response.json());
  }

  async #probeAuthentication(): Promise<void> {
    if (!this.#onAuthenticationFailure) {
      return;
    }
    try {
      const response = await sendAuthenticatedRequest({
        baseUrl: this.#baseUrl,
        accessTokenProvider: this.#accessTokenProvider,
        fetchImpl: this.#fetchImpl,
        onAuthenticationFailure: this.#onAuthenticationFailure,
        method: 'GET',
        path: '/api/v1/sessions',
        accept: 'application/json',
      });
      await response.body?.cancel();
    } catch {
      // The stream error remains visible; the probe only routes HTTP 401s
      // through the shared authentication-failure handler.
    }
  }
}
