import { afterEach, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import { ControlClient } from '../api/control-client';
import { McpBridgeClient, type McpBridgeHealth } from '../api/mcp-bridge-client';
import Fixture from '../test-support/McpSurfaceFixture.svelte';

class Deferred<T> {
  public readonly promise: Promise<T>;
  public resolve!: (value: T) => void;
  constructor() { this.promise = new Promise((resolve) => { this.resolve = resolve; }); }
}

function health(id: string | null): McpBridgeHealth {
  return { status: 'ok', clients: 0, control_session_id: id, control_session_state: 'active',
    control_session_backend_delegated: true, bridge_alignment: 'aligned', managed_sessions: [] };
}

async function settle(): Promise<void> {
  flushSync();
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  flushSync();
}

function start(onRefreshSessions = async (): Promise<void> => {}) {
  const target = document.createElement('div');
  document.body.append(target);
  const component = mount(Fixture, { target, props: {
    controlClient: new ControlClient({ baseUrl: 'http://localhost', accessTokenProvider: () => 'test' }),
    onRefreshSessions,
  } });
  flushSync();
  return { component, target, status: () => target.querySelector('[data-testid="mcp-status"]')?.textContent?.trim(),
    button: (id: string) => target.querySelector<HTMLButtonElement>(`[data-testid="${id}"]`)! };
}

afterEach(() => { vi.restoreAllMocks(); document.body.replaceChildren(); });

it('keeps the newest bridge response when older same-session health arrives last', async () => {
  const old = new Deferred<McpBridgeHealth>();
  vi.spyOn(McpBridgeClient.prototype, 'getHealth').mockReturnValueOnce(old.promise).mockResolvedValue(health('A'));
  const app = start();
  app.component.refresh();
  await settle();
  expect(app.status()).toBe('Authorized default');
  old.resolve(health(null));
  await settle();
  expect(app.status()).toBe('Authorized default');
  await unmount(app.component);
});

it('does not let an event refresh clear mutation busy state or overwrite its health', async () => {
  const action = new Deferred<void>();
  const getHealth = vi.spyOn(McpBridgeClient.prototype, 'getHealth').mockResolvedValue(health(null));
  vi.spyOn(McpBridgeClient.prototype, 'setControlSession').mockImplementation(async () => {
    await action.promise; return { session_id: 'A', cdp_endpoint: null };
  });
  const app = start();
  await settle();
  app.button('mcp-set-default').click();
  await settle();
  app.component.refresh();
  await settle();
  expect(app.button('mcp-set-default').disabled).toBe(true);
  expect(getHealth).toHaveBeenCalledTimes(1);
  getHealth.mockResolvedValue(health('A'));
  action.resolve();
  await settle();
  expect(app.status()).toBe('Authorized default');
  expect(app.button('mcp-clear').disabled).toBe(false);
  await unmount(app.component);
});

it('ignores a mutation health response after selection changes', async () => {
  const late = new Deferred<McpBridgeHealth>();
  const getHealth = vi.spyOn(McpBridgeClient.prototype, 'getHealth').mockResolvedValue(health(null));
  vi.spyOn(McpBridgeClient.prototype, 'setControlSession').mockResolvedValue({ session_id: 'A', cdp_endpoint: null });
  const app = start();
  await settle();
  getHealth.mockReturnValueOnce(late.promise);
  app.button('mcp-set-default').click();
  await settle();
  app.component.select('B');
  await settle();
  late.resolve(health('B'));
  await settle();
  expect(app.status()).toBe('Authorized');
  expect(app.target.querySelector('[data-testid="mcp-message"]')).toBeNull();
  await unmount(app.component);
});
