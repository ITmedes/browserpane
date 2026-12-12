import { describe, expect, it } from 'vitest';
import { AdminRequestCoordinator } from './admin-request-coordinator';

describe('AdminRequestCoordinator', () => {
  it('only accepts the newest response in the same context', () => {
    const requests = new AdminRequestCoordinator();
    const old = requests.begin('B', 'refresh')!;
    const latest = requests.begin('B', 'refresh')!;
    expect(requests.isCurrent(old, 'B')).toBe(false);
    requests.finish(old);
    expect(requests.isCurrent(latest, 'B')).toBe(true);
  });

  it('keeps a mutation busy when an older read finishes or an event requests a refresh', () => {
    const requests = new AdminRequestCoordinator();
    const old = requests.begin('B', 'refresh')!;
    const mutation = requests.begin('B', 'mutation')!;
    expect(requests.begin('B', 'refresh')).toBeUndefined();
    expect(requests.begin('B', 'mutation')).toBeUndefined();
    requests.finish(old);
    expect(requests.isCurrent(old, 'B')).toBe(false);
    expect(requests.isCurrent(mutation, 'B')).toBe(true);
    requests.finish(mutation);
    expect(requests.begin('B', 'refresh')).toBeDefined();
  });

  it('rejects a response immediately after selection changes, before effects run', () => {
    const requests = new AdminRequestCoordinator();
    const responseForB = requests.begin('B', 'refresh')!;
    expect(requests.isCurrent(responseForB, 'A')).toBe(false);
  });

  it('does not resurrect old responses when a user returns to the same selection', () => {
    const requests = new AdminRequestCoordinator();
    const old = requests.begin('A', 'mutation')!;
    requests.setContext('B');
    requests.setContext('A');
    expect(requests.isCurrent(old, 'A')).toBe(false);
  });

  it('invalidates pending work when the surface is destroyed', () => {
    const requests = new AdminRequestCoordinator();
    const request = requests.begin('A', 'refresh')!;
    requests.invalidate();
    expect(requests.isCurrent(request, 'A')).toBe(false);
  });
});
