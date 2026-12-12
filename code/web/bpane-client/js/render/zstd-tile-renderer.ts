import { decompress } from 'fzstd';

import type { TileCache } from '../tile-cache.js';
import type { WebGLTileRenderer } from '../webgl-compositor.js';
import { drawCachedTile } from './cache-hit-tile-renderer.js';

export type ZstdTileDrawResult =
  | { kind: 'drawn'; redundant: boolean; encodedBytes: number }
  | { kind: 'cached'; redundant: boolean; encodedBytes: number }
  | { kind: 'miss'; reason: 'decode-failed' | 'size-mismatch' }
  | { kind: 'skipped'; reason: 'offscreen' | 'no-output' | 'stale' };

export class ZstdTileRenderer {
  private readonly decompressFn: (data: Uint8Array) => Uint8Array;

  constructor(decompressFn: (data: Uint8Array) => Uint8Array = decompress) {
    this.decompressFn = decompressFn;
  }

  /** Pure decompression of one payload; null when it fails. Safe to run ahead of drawing. */
  decode(data: Uint8Array): Uint8Array | null {
    try {
      return this.decompressFn(data);
    } catch {
      return null;
    }
  }

  draw(args: {
    cache: TileCache;
    hash: bigint;
    data: Uint8Array;
    rect: { x: number; y: number; w: number; h: number } | null;
    ctx: CanvasRenderingContext2D | null;
    glRenderer: WebGLTileRenderer | null;
    shouldDraw?: () => boolean;
    /** `decode(data)` done earlier; undefined decodes here. */
    predecoded?: Uint8Array | null;
  }): ZstdTileDrawResult {
    const { cache, hash, data, rect, ctx, glRenderer, shouldDraw, predecoded } = args;
    if (!ctx && !glRenderer) {
      return { kind: 'skipped', reason: 'no-output' };
    }
    if (!rect) {
      return { kind: 'skipped', reason: 'offscreen' };
    }
    if (shouldDraw && !shouldDraw()) return { kind: 'skipped', reason: 'stale' };

    // Match the protocol's CacheHit invariant: nonzero immutable content ID
    // plus dimensions. Zero-hash repair tiles must always be decoded afresh.
    const cached = hash !== 0n && cache.has(hash) ? cache.get(hash) : null;
    if (cached && cached.width === rect.w && cached.height === rect.h) {
      drawCachedTile(cached, rect, ctx, glRenderer);
      return { kind: 'drawn', redundant: true, encodedBytes: data.byteLength };
    }

    const decompressed = predecoded !== undefined ? predecoded : this.decode(data);
    if (shouldDraw && !shouldDraw()) return { kind: 'skipped', reason: 'stale' };
    if (!decompressed) return { kind: 'miss', reason: 'decode-failed' };

    const expectedBytes = rect.w * rect.h * 4;
    if (decompressed.length !== expectedBytes) {
      return { kind: 'miss', reason: 'size-mismatch' };
    }
    const pixels = decompressed.buffer instanceof ArrayBuffer
      ? new Uint8ClampedArray(
        decompressed.buffer,
        decompressed.byteOffset,
        decompressed.byteLength,
      )
      : Uint8ClampedArray.from(decompressed);
    const imageData = new ImageData(pixels, rect.w, rect.h);
    const cacheable = hash !== 0n;
    const redundant = false;
    if (cacheable) {
      cache.set(hash, imageData);
    }

    if (glRenderer) {
      if (cacheable) {
        glRenderer.drawTileImageData(rect.x, rect.y, rect.w, rect.h, imageData);
      } else {
        glRenderer.drawTileImageData(rect.x, rect.y, rect.w, rect.h, imageData, false);
      }
    } else {
      ctx!.putImageData(imageData, rect.x, rect.y);
    }

    return {
      kind: 'drawn',
      redundant,
      encodedBytes: data.byteLength,
    };
  }
}
