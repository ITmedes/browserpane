import { beforeEach, describe, expect, it, vi } from 'vitest';

import { ZstdTileRenderer } from '../render/zstd-tile-renderer.js';
import { TileCache } from '../tile-cache.js';
import { installCanvasGetContextMock } from './canvas-test-helpers.js';

function createCanvasContext(): CanvasRenderingContext2D {
  return {
    putImageData: vi.fn(),
  } as unknown as CanvasRenderingContext2D;
}

function createWebGLRenderer() {
  return {
    drawTileImageData: vi.fn(),
  };
}

function createCompressedRgbaPixel(): Uint8Array {
  return new Uint8Array([
    0x28, 0xb5, 0x2f, 0xfd, 0x24, 0x04, 0x21, 0x00,
    0x00, 0x11, 0x22, 0x33, 0x44, 0x98, 0xcb, 0x4d, 0x84,
  ]);
}

describe('ZstdTileRenderer', () => {
  beforeEach(() => {
    installCanvasGetContextMock();
    (globalThis as any).ImageData = class MockImageData {
      data: Uint8ClampedArray;
      width: number;
      height: number;

      constructor(data: Uint8ClampedArray, width: number, height: number) {
        this.data = data;
        this.width = width;
        this.height = height;
      }
    };
  });

  it('decompresses, caches, and draws a zstd tile to canvas output', () => {
    const cache = new TileCache();
    const ctx = createCanvasContext();
    const renderer = new ZstdTileRenderer();

    const result = renderer.draw({
      cache,
      hash: 1n,
      data: createCompressedRgbaPixel(),
      rect: { x: 5, y: 6, w: 1, h: 1 },
      ctx,
      glRenderer: null,
    });

    expect(result).toEqual({
      kind: 'drawn',
      redundant: false,
      encodedBytes: createCompressedRgbaPixel().byteLength,
    });
    expect(cache.get(1n)).toBeInstanceOf(ImageData);
    expect(ctx.putImageData).toHaveBeenCalledWith(expect.any(ImageData), 5, 6);
  });

  it('draws through WebGL when that output is active', () => {
    const cache = new TileCache();
    const glRenderer = createWebGLRenderer();
    const renderer = new ZstdTileRenderer();

    const result = renderer.draw({
      cache,
      hash: 2n,
      data: createCompressedRgbaPixel(),
      rect: { x: 10, y: 20, w: 1, h: 1 },
      ctx: null,
      glRenderer: glRenderer as any,
    });

    expect(result.kind).toBe('drawn');
    expect(glRenderer.drawTileImageData).toHaveBeenCalledWith(10, 20, 1, 1, expect.any(ImageData));
  });

  it('marks redundant draws when the tile hash already exists in cache', () => {
    const cache = new TileCache();
    cache.set(3n, { width: 1, height: 1, data: new Uint8ClampedArray(4) } as unknown as ImageData);
    const renderer = new ZstdTileRenderer();

    const result = renderer.draw({
      cache,
      hash: 3n,
      data: createCompressedRgbaPixel(),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx: createCanvasContext(),
      glRenderer: null,
    });

    expect(result).toEqual({
      kind: 'drawn',
      redundant: true,
      encodedBytes: createCompressedRgbaPixel().byteLength,
    });
  });

  it('does not decode or cache stale work from a retired grid epoch', () => {
    const cache = new TileCache();
    const ctx = createCanvasContext();
    const decode = vi.fn();
    const renderer = new ZstdTileRenderer(decode);

    const result = renderer.draw({
      cache,
      hash: 4n,
      data: createCompressedRgbaPixel(),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx,
      glRenderer: null,
      shouldDraw: () => false,
    });

    expect(result).toEqual({ kind: 'skipped', reason: 'stale' });
    expect(decode).not.toHaveBeenCalled();
    expect(cache.has(4n)).toBe(false);
    expect(ctx.putImageData).not.toHaveBeenCalled();
  });

  it('rechecks the epoch after decode before touching the cache or canvas', () => {
    let current = true;
    const decode = vi.fn(() => { current = false; return new Uint8Array([1, 2, 3, 255]); });
    const cache = new TileCache();
    const ctx = createCanvasContext();
    const result = new ZstdTileRenderer(decode).draw({
      cache, hash: 91n, data: createCompressedRgbaPixel(),
      rect: { x: 0, y: 0, w: 1, h: 1 }, ctx, glRenderer: null,
      shouldDraw: () => current,
    });
    expect(result).toEqual({ kind: 'skipped', reason: 'stale' });
    expect(cache.size).toBe(0);
    expect(ctx.putImageData).not.toHaveBeenCalled();
  });

  it.each(['exception', 'wrong-size'] as const)('does not report a retired epoch %s as a new-grid cache miss', (failure) => {
    let current = true;
    const decode = () => {
      current = false;
      if (failure === 'exception') throw new Error('old decode failed');
      return new Uint8Array();
    };
    const result = new ZstdTileRenderer(decode).draw({
      cache: new TileCache(), hash: 91n, data: createCompressedRgbaPixel(),
      rect: { x: 0, y: 0, w: 1, h: 1 }, ctx: createCanvasContext(), glRenderer: null,
      shouldDraw: () => current,
    });
    expect(result).toEqual({ kind: 'skipped', reason: 'stale' });
  });

  it('does not cache tiles with a zero hash', () => {
    const cache = new TileCache();
    const ctx = createCanvasContext();
    const renderer = new ZstdTileRenderer();

    const result = renderer.draw({
      cache,
      hash: 0n,
      data: createCompressedRgbaPixel(),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx,
      glRenderer: null,
    });

    expect(result).toEqual({
      kind: 'drawn',
      redundant: false,
      encodedBytes: createCompressedRgbaPixel().byteLength,
    });
    expect(cache.size).toBe(0);
    expect(ctx.putImageData).toHaveBeenCalledWith(expect.any(ImageData), 0, 0);
  });

  it('reports decode failure for malformed payloads', () => {
    const renderer = new ZstdTileRenderer();

    const result = renderer.draw({
      cache: new TileCache(),
      hash: 5n,
      data: new Uint8Array([1, 2, 3]),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx: createCanvasContext(),
      glRenderer: null,
    });

    expect(result).toEqual({ kind: 'miss', reason: 'decode-failed' });
  });

  it('keeps zero-hash repair tiles out of the GPU cache too', () => {
    const glRenderer = createWebGLRenderer();
    new ZstdTileRenderer().draw({
      cache: new TileCache(), hash: 0n, data: createCompressedRgbaPixel(),
      rect: { x: 0, y: 0, w: 1, h: 1 }, ctx: null, glRenderer: glRenderer as any,
    });
    expect(glRenderer.drawTileImageData).toHaveBeenCalledWith(0, 0, 1, 1, expect.any(ImageData), false);
  });

  it('reports a size mismatch when decompressed bytes do not match the target rect', () => {
    const renderer = new ZstdTileRenderer();

    const result = renderer.draw({
      cache: new TileCache(),
      hash: 6n,
      data: createCompressedRgbaPixel(),
      rect: { x: 0, y: 0, w: 2, h: 1 },
      ctx: createCanvasContext(),
      glRenderer: null,
    });

    expect(result).toEqual({ kind: 'miss', reason: 'size-mismatch' });
  });

  it('skips drawing when the tile is offscreen or there is no active output', () => {
    const renderer = new ZstdTileRenderer();

    expect(renderer.draw({
      cache: new TileCache(),
      hash: 7n,
      data: createCompressedRgbaPixel(),
      rect: null,
      ctx: createCanvasContext(),
      glRenderer: null,
    })).toEqual({ kind: 'skipped', reason: 'offscreen' });

    expect(renderer.draw({
      cache: new TileCache(),
      hash: 8n,
      data: createCompressedRgbaPixel(),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx: null,
      glRenderer: null,
    })).toEqual({ kind: 'skipped', reason: 'no-output' });
  });

  it('reuses the decompressed buffer when creating ImageData', () => {
    const decompressed = new Uint8Array([0x11, 0x22, 0x33, 0x44]);
    const cache = new TileCache();
    const renderer = new ZstdTileRenderer(() => decompressed);

    const result = renderer.draw({
      cache,
      hash: 9n,
      data: new Uint8Array([0x28, 0xb5]),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx: createCanvasContext(),
      glRenderer: null,
    });

    expect(result.kind).toBe('drawn');
    const imageData = cache.get(9n) as ImageData;
    expect(imageData.data.buffer).toBe(decompressed.buffer);
    expect(imageData.data.byteOffset).toBe(decompressed.byteOffset);
  });

  it('skips decompression for dimension-matched nonzero hashes but not repair tiles', () => {
    const decompress = vi.fn(() => new Uint8Array([1, 2, 3, 255]));
    const renderer = new ZstdTileRenderer(decompress);
    const cache = new TileCache();
    const ctx = createCanvasContext();
    const args = { cache, hash: 25n, data: createCompressedRgbaPixel(), rect: { x: 0, y: 0, w: 1, h: 1 }, ctx, glRenderer: null };
    renderer.draw(args);
    const original = cache.get(25n);
    renderer.draw(args);
    expect(decompress).toHaveBeenCalledTimes(1);
    expect(cache.get(25n)).toBe(original);
    expect(ctx.putImageData).toHaveBeenLastCalledWith(original, 0, 0);
    renderer.draw({ ...args, hash: 0n });
    renderer.draw({ ...args, hash: 0n });
    expect(decompress).toHaveBeenCalledTimes(3);
  });

  it('decodes again when the cached content ID has a different shape', () => {
    const decompress = vi.fn(() => new Uint8Array(8));
    const cache = new TileCache();
    const renderer = new ZstdTileRenderer(decompress);
    const args = { cache, hash: 26n, data: createCompressedRgbaPixel(), rect: { x: 0, y: 0, w: 2, h: 1 }, ctx: createCanvasContext(), glRenderer: null };
    renderer.draw(args);
    renderer.draw({ ...args, rect: { x: 0, y: 0, w: 1, h: 2 } });
    expect(decompress).toHaveBeenCalledTimes(2);
    expect(cache.get(26n)?.height).toBe(2);
  });
});
