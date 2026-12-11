import { decodeQoi, type DecodedQoi } from '../qoi.js';
import type { TileCache } from '../tile-cache.js';
import type { WebGLTileRenderer } from '../webgl-compositor.js';
import { drawCachedTile } from './cache-hit-tile-renderer.js';

export type QoiTileDrawResult =
  | { kind: 'drawn'; redundant: boolean; decodedBytes: number }
  | { kind: 'cached'; redundant: boolean; decodedBytes: number }
  | { kind: 'miss'; reason: 'decode-failed' | 'size-mismatch' }
  | { kind: 'skipped'; reason: 'offscreen' | 'no-output' | 'stale' };

export class QoiTileRenderer {
  /** Pure decode of one payload; null when malformed. Safe to run ahead of drawing. */
  decode(data: Uint8Array): DecodedQoi | null {
    return decodeQoi(data);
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
    predecoded?: DecodedQoi | null;
  }): QoiTileDrawResult {
    const { cache, hash, data, rect, ctx, glRenderer, shouldDraw, predecoded } = args;
    if (!ctx && !glRenderer) {
      return { kind: 'skipped', reason: 'no-output' };
    }
    if (!rect) {
      return { kind: 'skipped', reason: 'offscreen' };
    }
    if (shouldDraw && !shouldDraw()) return { kind: 'skipped', reason: 'stale' };

    // Nonzero hashes are immutable content IDs in the same trusted-host
    // contract as CacheHit. Dimensions must also match: hashes omit geometry.
    const cached = hash !== 0n && cache.has(hash) ? cache.get(hash) : null;
    if (cached && cached.width === rect.w && cached.height === rect.h) {
      drawCachedTile(cached, rect, ctx, glRenderer);
      return { kind: 'drawn', redundant: true, decodedBytes: data.byteLength };
    }

    const decoded = predecoded !== undefined ? predecoded : this.decode(data);
    if (shouldDraw && !shouldDraw()) return { kind: 'skipped', reason: 'stale' };
    if (!decoded) {
      return { kind: 'miss', reason: 'decode-failed' };
    }
    if (decoded.width !== rect.w || decoded.height !== rect.h) {
      return { kind: 'miss', reason: 'size-mismatch' };
    }
    const imageData = new ImageData(decoded.pixels, decoded.width, decoded.height);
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
      decodedBytes: data.byteLength,
    };
  }
}
