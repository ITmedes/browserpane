import { beforeEach, describe, expect, it, vi } from 'vitest';

import { QoiTileRenderer } from '../render/qoi-tile-renderer.js';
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

function createPngLikeQoi(): Uint8Array {
  // 1x1 RGBA pixel: QOI header + QOI_OP_RGBA + end marker
  return new Uint8Array([
    0x71, 0x6f, 0x69, 0x66,
    0x00, 0x00, 0x00, 0x01,
    0x00, 0x00, 0x00, 0x01,
    0x04,
    0x00,
    0xff, 0x11, 0x22, 0x33, 0x44,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
  ]);
}

describe('QoiTileRenderer', () => {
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

  it('decodes, caches, and draws a QOI tile to canvas output', () => {
    const cache = new TileCache();
    const ctx = createCanvasContext();
    const renderer = new QoiTileRenderer();

    const result = renderer.draw({
      cache,
      hash: 1n,
      data: createPngLikeQoi(),
      rect: { x: 5, y: 6, w: 1, h: 1 },
      ctx,
      glRenderer: null,
    });

    expect(result).toEqual({
      kind: 'drawn',
      redundant: false,
      decodedBytes: createPngLikeQoi().byteLength,
    });
    expect(cache.get(1n)).toBeInstanceOf(ImageData);
    expect(ctx.putImageData).toHaveBeenCalledWith(expect.any(ImageData), 5, 6);
  });

  it('draws through WebGL when that output is active', () => {
    const cache = new TileCache();
    const glRenderer = createWebGLRenderer();
    const renderer = new QoiTileRenderer();

    const result = renderer.draw({
      cache,
      hash: 2n,
      data: createPngLikeQoi(),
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
    const renderer = new QoiTileRenderer();

    const result = renderer.draw({
      cache,
      hash: 3n,
      data: createPngLikeQoi(),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx: createCanvasContext(),
      glRenderer: null,
    });

    expect(result).toEqual({
      kind: 'drawn',
      redundant: true,
      decodedBytes: createPngLikeQoi().byteLength,
    });
  });

  it('reuses the exact immutable decoded tile on a same-hash resend', () => {
    const cache = new TileCache();
    const ctx = createCanvasContext();
    const renderer = new QoiTileRenderer();
    const args = { cache, hash: 55n, data: createPngLikeQoi(), rect: { x: 0, y: 0, w: 1, h: 1 }, ctx, glRenderer: null };
    renderer.draw(args);
    const original = cache.get(55n);
    const replace = vi.spyOn(cache, 'set');
    expect(renderer.draw(args)).toMatchObject({ redundant: true });
    expect(cache.get(55n)).toBe(original);
    expect(replace).not.toHaveBeenCalled();
    expect(ctx.putImageData).toHaveBeenLastCalledWith(original, 0, 0);
  });

  it('does not reuse a same-hash tile with different dimensions', () => {
    const cache = new TileCache();
    const wrongShape = { width: 2, height: 1, data: new Uint8ClampedArray(8) } as ImageData;
    cache.set(56n, wrongShape);
    const renderer = new QoiTileRenderer();
    renderer.draw({ cache, hash: 56n, data: createPngLikeQoi(), rect: { x: 0, y: 0, w: 1, h: 1 }, ctx: createCanvasContext(), glRenderer: null });
    expect(cache.get(56n)?.width).toBe(1);
    expect(cache.get(56n)).not.toBe(wrongShape);
  });

  it('does not mutate the new epoch cache when shouldDraw rejects stale work', () => {
    const cache = new TileCache();
    const ctx = createCanvasContext();
    const renderer = new QoiTileRenderer();

    const result = renderer.draw({
      cache,
      hash: 8n,
      data: createPngLikeQoi(),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx,
      glRenderer: null,
      shouldDraw: () => false,
    });

    expect(result).toEqual({ kind: 'skipped', reason: 'stale' });
    expect(cache.has(8n)).toBe(false);
    expect(ctx.putImageData).not.toHaveBeenCalled();
  });

  it('does not cache tiles with a zero hash', () => {
    const cache = new TileCache();
    const ctx = createCanvasContext();
    const renderer = new QoiTileRenderer();

    const result = renderer.draw({
      cache,
      hash: 0n,
      data: createPngLikeQoi(),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx,
      glRenderer: null,
    });

    expect(result).toEqual({
      kind: 'drawn',
      redundant: false,
      decodedBytes: createPngLikeQoi().byteLength,
    });
    expect(cache.size).toBe(0);
    expect(ctx.putImageData).toHaveBeenCalledWith(expect.any(ImageData), 0, 0);
  });

  it('reports decode failure for malformed payloads', () => {
    const renderer = new QoiTileRenderer();

    const result = renderer.draw({
      cache: new TileCache(),
      hash: 4n,
      data: new Uint8Array([1, 2, 3]),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx: createCanvasContext(),
      glRenderer: null,
    });

    expect(result).toEqual({ kind: 'miss', reason: 'decode-failed' });
  });

  it('keeps zero-hash repair tiles out of the GPU cache too', () => {
    const glRenderer = createWebGLRenderer();
    new QoiTileRenderer().draw({
      cache: new TileCache(), hash: 0n, data: createPngLikeQoi(),
      rect: { x: 0, y: 0, w: 1, h: 1 }, ctx: null, glRenderer: glRenderer as any,
    });
    expect(glRenderer.drawTileImageData).toHaveBeenCalledWith(0, 0, 1, 1, expect.any(ImageData), false);
  });

  it('reports a size mismatch when decoded dimensions do not match the target rect', () => {
    const renderer = new QoiTileRenderer();

    const result = renderer.draw({
      cache: new TileCache(),
      hash: 5n,
      data: createPngLikeQoi(),
      rect: { x: 0, y: 0, w: 2, h: 1 },
      ctx: createCanvasContext(),
      glRenderer: null,
    });

    expect(result).toEqual({ kind: 'miss', reason: 'size-mismatch' });
  });

  it('skips drawing when the tile is offscreen or there is no active output', () => {
    const renderer = new QoiTileRenderer();

    expect(renderer.draw({
      cache: new TileCache(),
      hash: 6n,
      data: createPngLikeQoi(),
      rect: null,
      ctx: createCanvasContext(),
      glRenderer: null,
    })).toEqual({ kind: 'skipped', reason: 'offscreen' });

    expect(renderer.draw({
      cache: new TileCache(),
      hash: 7n,
      data: createPngLikeQoi(),
      rect: { x: 0, y: 0, w: 1, h: 1 },
      ctx: null,
      glRenderer: null,
    })).toEqual({ kind: 'skipped', reason: 'no-output' });
  });
});
