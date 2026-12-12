import browserFixtures from '../../../../shared/bpane-protocol/tests/fixtures/hermes-browser.json';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { decodeQoi } from '../qoi.js';
import { QoiTileRenderer } from '../render/qoi-tile-renderer.js';
import { parseTileMessage } from '../render/tile-message-parser.js';
import {
  TILE_GROUP_OFFER,
  UNDRAWABLE_TILE_COMMAND,
  expandTileGroup,
  isTileGroup,
} from '../render/tile-group.js';
import { SessionFrameRouterRuntime } from '../session-frame-router-runtime.js';
import { CH_TILES, TileCompositor } from '../tile-compositor.js';
import { installCanvasGetContextMock } from './canvas-test-helpers.js';

const hex = (text: string): Uint8Array => Uint8Array.from(text.match(/../g)!.map((pair) => parseInt(pair, 16)));

// Made by the Rust side (qoi 0.4.1 and zstd 0.13.3 at level 1, the host's
// crates): a Fill, a QOI tile of an 8x8 gradient and a CacheHit, grouped.
const RUST_GROUP = hex(browserFixtures.tileGroup);
const RUST_FILL = hex('0300000000996633ff');
const RUST_HIT = hex('02020000008877665544332211');

function pack(members: Uint8Array[]): Uint8Array {
  const raw = new Uint8Array(members.reduce((sum, member) => sum + 4 + member.length, 0));
  const view = new DataView(raw.buffer);
  let at = 0;
  for (const member of members) {
    view.setUint32(at, member.length, true);
    raw.set(member, at + 4);
    at += 4 + member.length;
  }
  return raw;
}

// A single raw Zstd block keeps malformed-input fixtures independent of Node's
// experimental compressor. RUST_GROUP above exercises actual compressed data.
function rawZstdFrame(raw: Uint8Array): Uint8Array {
  if (raw.length >= 128 * 1024) throw new Error('Fixture exceeds one Zstd block');
  const data = new Uint8Array(12 + raw.length);
  data.set([0x28, 0xb5, 0x2f, 0xfd, 0xa0]);
  new DataView(data.buffer).setUint32(5, raw.length, true);
  const blockHeader = (raw.length << 3) | 1;
  data.set([blockHeader & 255, (blockHeader >>> 8) & 255, blockHeader >>> 16], 9);
  data.set(raw, 12);
  return data;
}

function group(members: Uint8Array[], overrides: { count?: number; rawLength?: number; codec?: number } = {}): Uint8Array {
  const raw = pack(members);
  const data = rawZstdFrame(raw);
  const payload = new Uint8Array(12 + data.length);
  const view = new DataView(payload.buffer);
  payload[0] = 0x0F;
  payload[1] = overrides.codec ?? 1;
  view.setUint16(2, overrides.count ?? members.length, true);
  view.setUint32(4, overrides.rawLength ?? raw.length, true);
  view.setUint32(8, data.length, true);
  payload.set(data, 12);
  return payload;
}

function fill(col: number): Uint8Array {
  const payload = new Uint8Array(9);
  payload[0] = 0x03;
  payload[1] = col;
  new DataView(payload.buffer).setUint32(5, 0xff00ff00, true);
  return payload;
}

describe('tile groups', () => {
  it('is offered by name on the connect URL', () => {
    expect(TILE_GROUP_OFFER).toBe('tile_group=zstd');
  });

  it('expands a group made by the Rust host to its commands and exact QOI pixels', () => {
    expect(isTileGroup(RUST_GROUP)).toBe(true);
    const members = expandTileGroup(RUST_GROUP);
    expect(members).toHaveLength(3);
    expect(members[0]).toEqual(RUST_FILL);
    expect(members[2]).toEqual(RUST_HIT);
    const tile = parseTileMessage(members[1]);
    expect(tile).toMatchObject({ type: 'qoi', col: 1, row: 0, hash: 0x1122334455667788n });
    const decoded = decodeQoi((tile as { data: Uint8Array }).data)!;
    expect([decoded.width, decoded.height]).toEqual([8, 8]);
    for (let y = 0; y < 8; y++) {
      for (let x = 0; x < 8; x++) {
        const at = (y * 8 + x) * 4;
        expect(Array.from(decoded.pixels.subarray(at, at + 4))).toEqual([x * 30, y * 30, (x ^ y) * 20, 255]);
      }
    }
  });

  it('round-trips commands compressed here', () => {
    const members = [fill(0), RUST_HIT, fill(1)];
    expect(expandTileGroup(group(members))).toEqual(members);
  });

  it('turns every malformed group into one undrawable command', () => {
    const members = [fill(0), fill(1)];
    const bad = [
      group(members, { codec: 2 }),
      group(members, { count: 1 }),
      group(members, { count: 3 }),
      group(members, { count: 0 }),
      group(members, { rawLength: pack(members).length + 1 }),
      group(members, { rawLength: pack(members).length - 1 }),
      group([fill(0), new Uint8Array([0x06, 1, 0, 0, 0])]),
      group([fill(0), group(members)]),
      group([fill(0), new Uint8Array(0)]),
      group(members).subarray(0, 20),
      new Uint8Array([0x0F, 1, 1, 0]),
    ];
    // A zstd frame whose own content size disagrees with the group, and one
    // that is not a zstd frame. (Bytes inside the compressed data are not
    // checked: the transport is authenticated, and QOI tiles are not either.)
    const resized = group(members);
    resized[12 + 5] ^= 0x01;
    const foreign = group(members);
    foreign[12] ^= 0xff;
    bad.push(resized, foreign);
    for (const payload of bad) {
      expect(expandTileGroup(payload)).toEqual([UNDRAWABLE_TILE_COMMAND]);
    }
    const thrown = vi.fn(() => {
      throw new Error('broken');
    });
    expect(expandTileGroup(group(members), thrown)).toEqual([UNDRAWABLE_TILE_COMMAND]);
  });

  it('makes the undrawable command one that fails to decode', () => {
    const command = parseTileMessage(UNDRAWABLE_TILE_COMMAND);
    expect(command).toMatchObject({ type: 'qoi', col: 0, row: 0, hash: 0n });
    expect(decodeQoi((command as { data: Uint8Array }).data)).toBeNull();
  });

  it('hands each command of a group to the compositor in order, in its place', () => {
    const seen: number[][] = [];
    const runtime = new SessionFrameRouterRuntime({
      tileCompositor: {
        handlePayload: vi.fn((payload: Uint8Array) => {
          seen.push(Array.from(payload.subarray(0, 2)));
          return null;
        }),
        getGridConfig: vi.fn(),
      },
      stats: {
        tileCommandBytes: 0,
        tileCommandCounts: { unknown: 0 } as never,
        pendingTileBatch: {} as never,
        resetPendingTileBatch: vi.fn(),
        finalizePendingTileBatch: vi.fn(),
        recordHostScrollStats: vi.fn(),
      },
      handleVideoFrame: vi.fn(),
      handleAudioFrame: vi.fn(),
      handleCursorUpdate: vi.fn(),
      handleClipboardUpdate: vi.fn(),
      handleControlMessage: vi.fn(),
      handleFileDownloadFrame: vi.fn(),
      clearVideoOverlay: vi.fn(),
      markDisplayDirty: vi.fn(),
    });
    runtime.handleFrame(CH_TILES, new Uint8Array([0x0B, 0]));
    runtime.handleFrame(CH_TILES, group([fill(1), fill(2), fill(3)]));
    runtime.handleFrame(CH_TILES, new Uint8Array([0x06, 1, 0, 0, 0]));
    expect(seen).toEqual([[0x0B, 0], [0x03, 1], [0x03, 2], [0x03, 3], [0x06, 1]]);
  });
});

describe('tile groups through the compositor that decodes ahead', () => {
  beforeEach(() => {
    // jsdom has no ImageData; the renderers only need its three fields.
    vi.stubGlobal('ImageData', class {
      constructor(public data: Uint8ClampedArray, public width: number, public height: number) {}
    });
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  const u16 = (value: number): number[] => [value & 0xff, value >> 8];
  const u64 = (value: bigint): number[] => Array.from({ length: 8 }, (_, at) => Number((value >> BigInt(8 * at)) & 0xffn));
  // A 1x1 grid of 4 tiles, as the decode-ahead tests use.
  const gridConfig = new Uint8Array([0x01, ...u16(1), ...u16(4), ...u16(1), ...u16(4), ...u16(1)]);
  const batchEnd = new Uint8Array([0x06, 1, 0, 0, 0]);
  function qoiTile(col: number, hash: bigint, r: number, g: number, b: number): Uint8Array {
    const image = [0x71, 0x6f, 0x69, 0x66, 0, 0, 0, 1, 0, 0, 0, 1, 4, 0, 0xfe, r, g, b, 0, 0, 0, 0, 0, 0, 0, 1];
    return new Uint8Array([0x04, ...u16(col), ...u16(0), ...u64(hash), image.length, 0, 0, 0, ...image]);
  }
  const cacheHit = (col: number, hash: bigint) => new Uint8Array([0x02, ...u16(col), ...u16(0), ...u64(hash)]);

  async function draw(layout: 'one by one' | 'one group' | 'groups between tiles') {
    installCanvasGetContextMock();
    const tasks: (() => void)[] = [];
    const qoi = new QoiTileRenderer();
    const decode = vi.spyOn(qoi, 'decode');
    const compositor = new TileCompositor(undefined, undefined, undefined, qoi, undefined, undefined,
      { predecodeScheduler: (run) => { tasks.push(run); } });
    const ctx = { putImageData: vi.fn(), fillRect: vi.fn(), fillStyle: '', canvas: { width: 4, height: 1 } };
    compositor.setContext(ctx as unknown as CanvasRenderingContext2D);
    const router = new SessionFrameRouterRuntime({
      tileCompositor: compositor,
      stats: {
        tileCommandBytes: 0,
        tileCommandCounts: {} as never,
        pendingTileBatch: {} as never,
        resetPendingTileBatch: vi.fn(),
        finalizePendingTileBatch: vi.fn(),
        recordHostScrollStats: vi.fn(),
      },
      handleVideoFrame: vi.fn(),
      handleAudioFrame: vi.fn(),
      handleCursorUpdate: vi.fn(),
      handleClipboardUpdate: vi.fn(),
      handleControlMessage: vi.fn(),
      handleFileDownloadFrame: vi.fn(),
      clearVideoOverlay: vi.fn(),
      markDisplayDirty: vi.fn(),
    });
    router.handleFrame(CH_TILES, gridConfig);
    const commands = [qoiTile(0, 11n, 9, 8, 7), qoiTile(1, 12n, 1, 2, 3), fill(2), cacheHit(3, 11n)];
    const [first, second, third, fourth] = commands as [Uint8Array, Uint8Array, Uint8Array, Uint8Array];
    // A host that leaves dense tiles out of groups sends groups between
    // tiles that travel on their own.
    const sent = {
      'one by one': commands,
      'one group': [group(commands)],
      'groups between tiles': [first, group([second, third]), fourth],
    }[layout];
    for (const payload of sent) router.handleFrame(CH_TILES, payload);
    while (tasks.length) tasks.shift()!();
    const decodedAhead = decode.mock.calls.length;
    router.handleFrame(CH_TILES, batchEnd);
    await new Promise<void>((resolve) => { setTimeout(resolve, 0); });
    const puts = ctx.putImageData.mock.calls.map(([image, x, y]) => [Array.from((image as ImageData).data), x, y]);
    return { decodedAhead, decodes: decode.mock.calls.length, puts, fills: ctx.fillRect.mock.calls, stats: { ...compositor.stats } };
  }

  it('decodes a group\'s tiles ahead and draws exactly what the same commands one by one draw', async () => {
    const plain = await draw('one by one');
    const grouped = await draw('one group');
    expect(grouped).toEqual(plain);
    expect(await draw('groups between tiles')).toEqual(plain);
    // Expanded on arrival, so both QOI tiles were decoded before the BatchEnd
    // and not again when the batch was applied.
    expect(grouped.decodedAhead).toBe(2);
    expect(grouped.decodes).toBe(2);
    expect(grouped.puts).toEqual([[[9, 8, 7, 255], 0, 0], [[1, 2, 3, 255], 1, 0], [[9, 8, 7, 255], 3, 0]]);
  });
});
