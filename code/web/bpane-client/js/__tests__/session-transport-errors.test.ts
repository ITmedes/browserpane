import { afterEach, describe, expect, it, vi } from 'vitest';
import { SessionTransportRuntime } from '../session-transport-runtime.js';

function stream<T>() {
  let controller!: ReadableStreamDefaultController<T>;
  const readable = new ReadableStream<T>({ start(value) { controller = value; } });
  return { readable, get controller() { return controller; } };
}

function fixture() {
  const bidi = stream<WebTransportBidirectionalStream>();
  const uni = stream<ReadableStream<Uint8Array>>();
  const datagrams = stream<Uint8Array>();
  let rejectClosed!: (error: unknown) => void;
  let resolveClosed!: () => void;
  const transport = {
    ready: Promise.resolve(),
    closed: new Promise<void>((resolve, reject) => { resolveClosed = resolve; rejectClosed = reject; }),
    close: vi.fn(), incomingBidirectionalStreams: bidi.readable,
    incomingUnidirectionalStreams: uni.readable, datagrams: { readable: datagrams.readable },
  };
  const createTransport = vi.fn(() => transport as unknown as WebTransport);
  return { bidi, uni, datagrams, createTransport, reject: (error: unknown) => rejectClosed(error), close: () => resolveClosed() };
}

const connect = { gatewayUrl: 'https://test.invalid/session', token: 'test-ticket' };
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

describe('transport failure boundaries', () => {
  it.each(['bidi', 'uni', 'datagrams'] as const)('reports an active %s reader error and ignores one after disconnect', async (kind) => {
    for (const disconnected of [false, true]) {
      const f = fixture();
      const onError = vi.fn();
      const onDatagramReadError = vi.fn();
      const runtime = new SessionTransportRuntime({ createTransport: f.createTransport, onError,
        onDatagramReadError, onUniStream: vi.fn() });
      await runtime.connect(connect);
      if (disconnected) runtime.disconnect();
      f[kind].controller.error('reader failed');
      await new Promise((resolve) => setTimeout(resolve, 0));
      if (disconnected) {
        expect(onError).not.toHaveBeenCalled(); expect(onDatagramReadError).not.toHaveBeenCalled();
      } else if (kind === 'datagrams') expect(onDatagramReadError).toHaveBeenCalledWith('reader failed');
      else expect(onError).toHaveBeenCalledWith(expect.objectContaining({ message: 'reader failed' }));
      runtime.disconnect();
    }
  });

  it.each(['close', 'error'] as const)('does not notify again for %s after disconnect', async (kind) => {
    const f = fixture();
    const onDisconnect = vi.fn(); const onError = vi.fn();
    const runtime = new SessionTransportRuntime({ createTransport: f.createTransport, onDisconnect, onError });
    await runtime.connect(connect); runtime.disconnect();
    if (kind === 'close') f.close(); else f.reject('closed after disconnect');
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(onDisconnect).not.toHaveBeenCalled(); expect(onError).not.toHaveBeenCalled();
  });

  it.each(['http', 'empty', 'network', 'malformed'] as const)('omits certificate pin options when loading fails: %s', async (failure) => {
    const f = fixture();
    const fetchFn = vi.fn(async () => {
      if (failure === 'network') throw new Error('offline');
      return new Response(failure === 'malformed' ? 'not valid base64!' : '', { status: failure === 'http' ? 503 : 200 });
    });
    const runtime = new SessionTransportRuntime({ createTransport: f.createTransport, fetchFn });
    await runtime.connect({ ...connect, certHashUrl: 'https://test.invalid/cert' });
    expect(f.createTransport).toHaveBeenCalledWith(expect.any(String), {});
    runtime.disconnect();
  });

  it('normalizes non-Error connection failures and rejects missing credentials before creation', async () => {
    const onError = vi.fn(); const createTransport = vi.fn(() => { throw 'unavailable'; });
    const runtime = new SessionTransportRuntime({ createTransport, onError });
    await expect(runtime.connect({ gatewayUrl: connect.gatewayUrl })).rejects.toThrow('missing connect credential');
    expect(createTransport).not.toHaveBeenCalled();
    await expect(runtime.connect(connect)).rejects.toThrow('unavailable');
    expect(onError).toHaveBeenCalledWith(expect.objectContaining({ message: 'unavailable' }));
    runtime.disconnect();
  });

  it('allows absent callbacks and ignores queued pings after disconnect', async () => {
    const f = fixture();
    let ping!: () => void;
    const runtime = new SessionTransportRuntime({ createTransport: f.createTransport,
      setIntervalFn: ((handler: () => void) => { ping = handler; return 1; }) as Window['setInterval'],
      clearIntervalFn: vi.fn() });
    await runtime.connect(connect);
    ping(); f.bidi.controller.enqueue({} as WebTransportBidirectionalStream);
    f.datagrams.controller.enqueue(new Uint8Array([1]));
    await new Promise((resolve) => setTimeout(resolve, 0));
    runtime.disconnect(); ping();
    expect(f.createTransport).toHaveBeenCalledOnce();
  });
});
