import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TilePredecoder, createTaskScheduler } from '../render/tile-predecoder.js';
import { TileCompositor } from '../tile-compositor.js';
import { QoiTileRenderer } from '../render/qoi-tile-renderer.js';
import { ZstdTileRenderer } from '../render/zstd-tile-renderer.js';
import { installCanvasGetContextMock } from './canvas-test-helpers.js';

/** Tasks run only when the test says so, to pin down ordering against microtasks. */
function manualScheduler() {
  const tasks: (() => void)[] = [];
  return {
    schedule: (run: () => void) => { tasks.push(run); },
    runAll: () => { while (tasks.length) tasks.shift()!(); },
    runOne: () => { tasks.shift()?.(); },
    get size() { return tasks.length; },
  };
}

/** Lets every queued microtask (batch application included) finish. */
const settle = () => new Promise<void>((resolve) => { setTimeout(resolve, 0); });

// 1x1 opaque QOI pixel (r,g,b) followed by the end marker.
function qoiPixel(r: number, g: number, b: number): Uint8Array {
  return new Uint8Array([0x71, 0x6f, 0x69, 0x66, 0, 0, 0, 1, 0, 0, 0, 1, 4, 0, 0xfe, r, g, b, 0, 0, 0, 0, 0, 0, 0, 1]);
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('TilePredecoder', () => {
  it('decodes in a later task, never while the payload is being parsed', () => {
    const tasks = manualScheduler();
    const decode = vi.fn((data: Uint8Array) => data.length);
    const predecoder = new TilePredecoder({ qoi: decode }, tasks.schedule);
    const a = new Uint8Array(3), b = new Uint8Array(5);
    predecoder.add('qoi', a);
    predecoder.add('qoi', b);
    expect(decode).not.toHaveBeenCalled();
    expect(tasks.size).toBe(1);
    tasks.runAll();
    expect(decode).toHaveBeenCalledTimes(2);
    expect(predecoder.take(a)).toBe(3);
    expect(predecoder.take(b)).toBe(5);
    expect(predecoder.take(b)).toBeUndefined();
    expect(predecoder.stats).toEqual({ predecoded: 2, used: 2, decodedLate: 0 });
  });

  it('leaves payloads taken before their task to the caller and skips them later', () => {
    const tasks = manualScheduler();
    const decode = vi.fn(() => 'pixels');
    const predecoder = new TilePredecoder({ zstd: decode }, tasks.schedule);
    const data = new Uint8Array(1);
    predecoder.add('zstd', data);
    expect(predecoder.take(data)).toBeUndefined();
    tasks.runAll();
    expect(decode).not.toHaveBeenCalled();
    expect(predecoder.stats.decodedLate).toBe(1);
  });

  it('stops each task after its time budget and continues in the next one', () => {
    const tasks = manualScheduler();
    let now = 0;
    const decode = vi.fn(() => { now += 3; return 1; });
    const predecoder = new TilePredecoder({ qoi: decode }, tasks.schedule, () => now);
    for (let i = 0; i < 5; i++) predecoder.add('qoi', new Uint8Array(1));
    expect(tasks.size).toBe(1);
    tasks.runOne();
    expect(decode).toHaveBeenCalledTimes(2);
    expect(tasks.size).toBe(1);
    tasks.runAll();
    expect(decode).toHaveBeenCalledTimes(5);
  });

  it('forgets queued work on clear and ignores tasks of the old generation', () => {
    const tasks = manualScheduler();
    const decode = vi.fn(() => 1);
    const predecoder = new TilePredecoder({ qoi: decode }, tasks.schedule);
    const data = new Uint8Array(1);
    predecoder.add('qoi', data);
    predecoder.clear();
    tasks.runAll();
    expect(decode).not.toHaveBeenCalled();
    expect(predecoder.take(data)).toBeUndefined();
  });

  it('leaves a payload whose decoder throws to be decoded, and reported, in order', () => {
    const tasks = manualScheduler();
    const predecoder = new TilePredecoder({ zstd: () => { throw new Error('corrupt'); } }, tasks.schedule);
    const data = new Uint8Array(1);
    predecoder.add('zstd', data);
    tasks.runAll();
    expect(predecoder.take(data)).toBeUndefined();
  });

  it('ignores kinds without a decoder', () => {
    const tasks = manualScheduler();
    const predecoder = new TilePredecoder({}, tasks.schedule);
    predecoder.add('qoi', new Uint8Array(1));
    expect(tasks.size).toBe(0);
  });

  it('posts real tasks that do not keep a Node test process alive', async () => {
    const schedule = createTaskScheduler();
    const ran = await new Promise<boolean>((resolve) => schedule(() => resolve(true)));
    expect(ran).toBe(true);
  });
});

describe('TileCompositor decoding ahead', () => {
  const grid = { tileSize: 1, cols: 4, rows: 1, screenW: 4, screenH: 1 };

  beforeEach(() => {
    // jsdom has no ImageData; the renderers only need its three fields.
    vi.stubGlobal('ImageData', class {
      constructor(public data: Uint8ClampedArray, public width: number, public height: number) {}
    });
  });
  afterEach(() => { vi.unstubAllGlobals(); });

  function setup(tasks = manualScheduler()) {
    installCanvasGetContextMock();
    const qoi = new QoiTileRenderer();
    const decode = vi.spyOn(qoi, 'decode');
    const compositor = new TileCompositor(undefined, undefined, undefined, qoi, undefined, undefined,
      { predecodeScheduler: tasks.schedule });
    const ctx = { putImageData: vi.fn(), fillRect: vi.fn(), fillStyle: '', canvas: { width: 4, height: 1 } };
    compositor.setContext(ctx as unknown as CanvasRenderingContext2D);
    return { compositor, ctx, decode, tasks };
  }

  it.each(['MessageChannel', 'timer fallback'])('acknowledges a batch before decoding the next batch with %s', async (scheduler) => {
    if (scheduler === 'timer fallback') vi.stubGlobal('MessageChannel', undefined);
    // Keep the real scheduler: timer and MessageChannel task order is unspecified.
    const { compositor, decode } = setup({ schedule: createTaskScheduler() } as ReturnType<typeof manualScheduler>);
    const events: string[] = [];
    decode.mockImplementation((data) => { events.push(`decode ${data[15]}`); return QoiTileRenderer.prototype.decode.call(null, data); });
    compositor.setGpuAckHandler((payload) => events.push(`ack ${payload[10]}`));
    compositor.processCommand({ type: 'grid-config', config: grid });
    compositor.processCommand({ type: 'gpu-begin', epoch: 3n, frameSeq: 1 });
    compositor.processCommand({ type: 'qoi', col: 0, row: 0, hash: 11n, data: qoiPixel(1, 0, 0) });
    // Wait for this read's decode, rather than assuming a timer drains message tasks.
    await vi.waitFor(() => expect(events).toEqual(['decode 1']));
    compositor.processCommand({ type: 'qoi', col: 1, row: 0, hash: 12n, data: qoiPixel(2, 0, 0) });
    compositor.processCommand({ type: 'batch-end', frameSeq: 1 });
    compositor.processCommand({ type: 'gpu-begin', epoch: 3n, frameSeq: 2 });
    compositor.processCommand({ type: 'qoi', col: 2, row: 0, hash: 13n, data: qoiPixel(3, 0, 0) });
    // Tile 2 arrived with its BatchEnd, so the batch decoded it; tile 3 waited for the ACK.
    await vi.waitFor(() => expect(events).toEqual(['decode 1', 'decode 2', 'ack 1', 'decode 3']));
    compositor.processCommand({ type: 'batch-end', frameSeq: 2 });
    await vi.waitFor(() => expect(events).toEqual(['decode 1', 'decode 2', 'ack 1', 'decode 3', 'ack 2']));
    expect(compositor.stats.qoiDecodes).toBe(3);
  });

  it('draws the same pixels and cache state with or without decoding ahead', async () => {
    const draws = async (ahead: boolean) => {
      const { compositor, ctx, tasks } = setup();
      compositor.processCommand({ type: 'grid-config', config: grid });
      const tiles = [qoiPixel(9, 8, 7), qoiPixel(9, 8, 7), new Uint8Array([1, 2, 3]), qoiPixel(5, 5, 5)];
      tiles.forEach((data, col) => compositor.processCommand({ type: 'qoi', col, row: 0, hash: col === 1 ? 21n : BigInt(20 + col), data }));
      compositor.processCommand({ type: 'cache-hit', col: 3, row: 0, hash: 21n });
      if (ahead) tasks.runAll();
      const misses: unknown[] = [];
      compositor.setCacheMissHandler((event) => misses.push(event));
      compositor.processCommand({ type: 'batch-end', frameSeq: 5 });
      await settle();
      const puts = ctx.putImageData.mock.calls.map(([image, x, y]) => [Array.from((image as ImageData).data), x, y]);
      return { puts, misses, size: compositor.getCache().size, stats: { ...compositor.stats } };
    };
    const late = await draws(false);
    const early = await draws(true);
    expect(early).toEqual(late);
    expect(late.misses).toEqual([{ frameSeq: 5, col: 2, row: 0, hash: 22n }]);
  });

  it('does not decode ahead while waiting for a snapshot, and drops queued work on a new grid', async () => {
    const { compositor, decode, tasks } = setup();
    compositor.setCacheMissHandler(vi.fn());
    compositor.processCommand({ type: 'grid-config', config: grid });
    compositor.processCommand({ type: 'cache-hit', col: 0, row: 0, hash: 404n });
    compositor.processCommand({ type: 'batch-end', frameSeq: 1 });
    await settle();
    compositor.processCommand({ type: 'qoi', col: 1, row: 0, hash: 31n, data: qoiPixel(1, 1, 1) });
    expect(tasks.size).toBe(0);
    compositor.processCommand({ type: 'grid-config', config: grid });
    compositor.processCommand({ type: 'qoi', col: 1, row: 0, hash: 32n, data: qoiPixel(2, 2, 2) });
    compositor.processCommand({ type: 'grid-config', config: grid });
    tasks.runAll();
    expect(decode).not.toHaveBeenCalled();
  });

  it('decodes Zstd payloads ahead with the renderer’s own decompressor', async () => {
    installCanvasGetContextMock();
    const tasks = manualScheduler();
    const decompress = vi.fn(() => new Uint8Array([1, 2, 3, 255]));
    const compositor = new TileCompositor(undefined, undefined, undefined, undefined, new ZstdTileRenderer(decompress),
      undefined, { predecodeScheduler: tasks.schedule });
    const ctx = { putImageData: vi.fn(), canvas: { width: 4, height: 1 } };
    compositor.setContext(ctx as unknown as CanvasRenderingContext2D);
    compositor.processCommand({ type: 'grid-config', config: grid });
    compositor.processCommand({ type: 'zstd', col: 0, row: 0, hash: 41n, data: new Uint8Array([7]) });
    tasks.runAll();
    expect(decompress).toHaveBeenCalledTimes(1);
    compositor.processCommand({ type: 'batch-end', frameSeq: 1 });
    await settle();
    expect(decompress).toHaveBeenCalledTimes(1);
    expect(ctx.putImageData).toHaveBeenCalledTimes(1);
  });

  it('can be turned off, decoding only while applying', async () => {
    installCanvasGetContextMock();
    const qoi = new QoiTileRenderer();
    const decode = vi.spyOn(qoi, 'decode');
    const compositor = new TileCompositor(undefined, undefined, undefined, qoi, undefined, undefined, { predecodeScheduler: null });
    compositor.setContext({ putImageData: vi.fn(), canvas: { width: 4, height: 1 } } as unknown as CanvasRenderingContext2D);
    compositor.processCommand({ type: 'grid-config', config: grid });
    compositor.processCommand({ type: 'qoi', col: 0, row: 0, hash: 51n, data: qoiPixel(1, 2, 3) });
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(decode).not.toHaveBeenCalled();
    compositor.processCommand({ type: 'batch-end', frameSeq: 1 });
    await settle();
    expect(decode).toHaveBeenCalledTimes(1);
  });
});
