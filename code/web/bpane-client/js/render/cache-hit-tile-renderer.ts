import type { CachedTile, TileCache } from '../tile-cache.js';
import type { WebGLTileRenderer } from '../webgl-compositor.js';

export type CacheHitTileDrawResult =
  | { kind: 'drawn' }
  | { kind: 'miss'; reason: 'missing' | 'size-mismatch' }
  | { kind: 'skipped'; reason: 'offscreen' | 'no-output' };

/** Decoded cache entries are immutable; the hash identifies pixels, not geometry. */
export function drawCachedTile(
  tile: CachedTile,
  rect: { x: number; y: number; w: number; h: number },
  ctx: CanvasRenderingContext2D | null,
  glRenderer: WebGLTileRenderer | null,
): void {
  if ('close' in tile && typeof tile.close === 'function') {
    if (glRenderer) {
      glRenderer.drawTileImageBitmap(rect.x, rect.y, rect.w, rect.h, tile as ImageBitmap);
    } else {
      ctx!.drawImage(tile as ImageBitmap, rect.x, rect.y, rect.w, rect.h);
    }
  } else if (glRenderer) {
    glRenderer.drawTileImageData(rect.x, rect.y, rect.w, rect.h, tile as ImageData);
  } else {
    ctx!.putImageData(tile as ImageData, rect.x, rect.y);
  }
}

export class CacheHitTileRenderer {
  draw(args: {
    cache: TileCache;
    hash: bigint;
    rect: { x: number; y: number; w: number; h: number } | null;
    ctx: CanvasRenderingContext2D | null;
    glRenderer: WebGLTileRenderer | null;
  }): CacheHitTileDrawResult {
    const { cache, hash, rect, ctx, glRenderer } = args;
    if (!ctx && !glRenderer) {
      return { kind: 'skipped', reason: 'no-output' };
    }
    if (!rect) {
      return { kind: 'skipped', reason: 'offscreen' };
    }

    const tile = cache.get(hash);
    if (!tile) {
      return { kind: 'miss', reason: 'missing' };
    }

    if (tile.width !== rect.w || tile.height !== rect.h) {
      return { kind: 'miss', reason: 'size-mismatch' };
    }
    drawCachedTile(tile, rect, ctx, glRenderer);
    return { kind: 'drawn' };
  }
}
