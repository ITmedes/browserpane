import type { CachedTile } from '../tile-cache.js';
import {
  ATLAS_INTS_PER_DRAW,
  createWebGLTileAtlasProgram,
  deleteWebGLTileAtlasProgram,
  type WebGLTileAtlasProgram,
} from './webgl-tile-atlas-program.js';
import { WebGLTileAtlasSlots } from './webgl-tile-atlas-slots.js';

/**
 * Decoded tiles of up to 64×64 pixels share one atlas texture and are drawn
 * with one instanced draw per flush, instead of one texture and one draw call
 * per tile: creating a texture per tile cost the GPU process more than decoding
 * a full-screen batch. Draws are issued in queue order: before any other draw,
 * copy, clear or resize of the renderer (it flushes), before a slot a queued
 * draw still samples is overwritten, otherwise in a microtask, so before the
 * page presents or reads the canvas. A GPU eviction costs only a re-upload.
 */
export const ATLAS_SLOT_SIZE = 64;
const DEFAULT_WIDTH = 2048;
const DEFAULT_HEIGHT = 4096; // 32 MiB, the per-tile texture cache's byte bound
const DEFAULT_TRANSIENT_SLOTS = 64;

export type WebGLTileAtlasOptions = { width?: number; height?: number; transientSlots?: number };

export class WebGLTileAtlas {
  private readonly glProgram: WebGLTileAtlasProgram;
  private readonly slots: WebGLTileAtlasSlots;
  private readonly width: number;
  private readonly height: number;
  private readonly columns: number;
  private texture: WebGLTexture | null = null;
  private usable = true;
  private destroyed = false;
  private instances = new Int32Array(ATLAS_INTS_PER_DRAW * 512);
  private queued = 0;
  private flushScheduled = false;
  private canvasWidth = 0;
  private canvasHeight = 0;
  readonly stats = { queued: 0, flushes: 0, uploads: 0 };

  /** Returns null where the GPU or context cannot run the atlas program. */
  static tryCreate(gl: WebGL2RenderingContext, options: WebGLTileAtlasOptions = {}): WebGLTileAtlas | null {
    try { return new WebGLTileAtlas(gl, options); } catch { return null; }
  }

  constructor(private readonly gl: WebGL2RenderingContext, options: WebGLTileAtlasOptions = {}) {
    const maxSize = Number(gl.getParameter(gl.MAX_TEXTURE_SIZE)) || 0;
    const fit = (wanted: number) => Math.floor(Math.min(wanted, maxSize) / ATLAS_SLOT_SIZE) * ATLAS_SLOT_SIZE;
    this.width = fit(options.width ?? DEFAULT_WIDTH);
    this.height = fit(options.height ?? DEFAULT_HEIGHT);
    this.columns = this.width / ATLAS_SLOT_SIZE;
    const capacity = this.columns * (this.height / ATLAS_SLOT_SIZE);
    const transientSlots = options.transientSlots ?? DEFAULT_TRANSIENT_SLOTS;
    if (transientSlots < 1 || capacity - transientSlots < transientSlots) {
      throw new Error('Tile atlas does not fit the maximum texture size');
    }
    this.glProgram = createWebGLTileAtlasProgram(gl);
    this.slots = new WebGLTileAtlasSlots(capacity - transientSlots, transientSlots, () => this.flush());
  }

  get pendingDraws(): number { return this.queued; }
  get retainedTiles(): number { return this.slots.retainedTiles; }
  get slotStats(): Readonly<{ hits: number; evictions: number }> { return this.slots.stats; }

  /**
   * Whether this tile can be drawn from the atlas at this rectangle. Tiles
   * drawn scaled or at fractional positions, tiles larger than a slot, and any
   * tile once the atlas texture could not be allocated take the per-tile path.
   */
  accepts(x: number, y: number, width: number, height: number, tile: CachedTile): boolean {
    if (!this.usable || this.destroyed) return false;
    if (width !== tile.width || height !== tile.height) return false;
    if (!Number.isInteger(x) || !Number.isInteger(y)) return false;
    if (width <= 0 || height <= 0 || width > ATLAS_SLOT_SIZE || height > ATLAS_SLOT_SIZE) return false;
    return this.texture !== null || this.allocateTexture();
  }

  /** Queue a tile draw at (x, y). Call only after `accepts` returned true. */
  draw(x: number, y: number, tile: CachedTile, retain: boolean): void {
    let slot = retain ? this.slots.lookup(tile) : undefined;
    if (slot === undefined && retain) {
      slot = this.slots.takeRetained();
      try {
        this.upload(slot, tile);
      } catch (error) {
        this.slots.release(slot);
        throw error;
      }
      this.slots.retain(tile, slot);
    } else if (slot === undefined) {
      slot = this.slots.takeTransient();
      this.upload(slot, tile);
    }
    this.queue(x, y, tile.width, tile.height, slot);
  }

  /** Issue every queued draw now, in queue order. */
  flush(): void {
    if (this.queued === 0 || this.destroyed) return;
    const gl = this.gl;
    const { program, vao, instanceBuffer, uResolution } = this.glProgram;
    gl.useProgram(program);
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, instanceBuffer);
    gl.bufferData(gl.ARRAY_BUFFER, this.instances.subarray(0, this.queued * ATLAS_INTS_PER_DRAW), gl.STREAM_DRAW);
    gl.bindBuffer(gl.ARRAY_BUFFER, null);
    gl.uniform2f(uResolution, this.canvasWidth, this.canvasHeight);
    gl.bindTexture(gl.TEXTURE_2D, this.texture);
    gl.drawArraysInstanced(gl.TRIANGLES, 0, 6, this.queued);
    gl.bindTexture(gl.TEXTURE_2D, null);
    gl.bindVertexArray(null);
    this.queued = 0;
    this.slots.flushed();
    this.stats.flushes++;
  }

  /** Canvas size for the queued draws' coordinates. Flush before changing it. */
  resize(width: number, height: number): void {
    this.canvasWidth = width;
    this.canvasHeight = height;
  }

  /** Forget retained tiles (grid/session reset) after issuing queued draws. */
  clear(): void {
    this.flush();
    this.slots.clear();
  }

  destroy(): void {
    if (this.destroyed) return;
    this.flush();
    this.destroyed = true;
    this.slots.clear();
    if (this.texture) this.gl.deleteTexture(this.texture);
    deleteWebGLTileAtlasProgram(this.gl, this.glProgram);
  }

  private allocateTexture(): boolean {
    const gl = this.gl;
    const texture = gl.createTexture();
    if (texture) {
      gl.bindTexture(gl.TEXTURE_2D, texture);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, this.width, this.height);
      gl.bindTexture(gl.TEXTURE_2D, null);
    }
    // One synchronous check, once: an atlas the GPU could not allocate would draw black.
    if (!texture || gl.getError() !== gl.NO_ERROR) {
      if (texture) gl.deleteTexture(texture);
      this.usable = false;
      return false;
    }
    this.texture = texture;
    return true;
  }

  private upload(slot: number, tile: CachedTile): void {
    const gl = this.gl;
    gl.bindTexture(gl.TEXTURE_2D, this.texture);
    try {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, this.slotX(slot), this.slotY(slot), gl.RGBA, gl.UNSIGNED_BYTE, tile);
    } finally {
      gl.bindTexture(gl.TEXTURE_2D, null);
    }
    this.stats.uploads++;
  }

  private slotX(slot: number): number { return (slot % this.columns) * ATLAS_SLOT_SIZE; }
  private slotY(slot: number): number { return Math.floor(slot / this.columns) * ATLAS_SLOT_SIZE; }

  private queue(x: number, y: number, width: number, height: number, slot: number): void {
    if ((this.queued + 1) * ATLAS_INTS_PER_DRAW > this.instances.length) {
      const grown = new Int32Array(this.instances.length * 2);
      grown.set(this.instances);
      this.instances = grown;
    }
    const at = this.queued * ATLAS_INTS_PER_DRAW, instances = this.instances;
    instances[at] = x;
    instances[at + 1] = y;
    instances[at + 2] = width;
    instances[at + 3] = height;
    instances[at + 4] = this.slotX(slot);
    instances[at + 5] = this.slotY(slot);
    this.queued++;
    this.slots.markQueued(slot);
    this.stats.queued++;
    if (this.flushScheduled) return;
    this.flushScheduled = true;
    queueMicrotask(() => {
      this.flushScheduled = false;
      this.flush();
    });
  }
}
