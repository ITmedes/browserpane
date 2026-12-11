import type { CachedTile } from '../tile-cache.js';

/**
 * Slot bookkeeping of the tile atlas, without GL. Retained slots mirror the
 * CPU cache the way the per-tile textures did: keyed by the decoded object's
 * identity and least recently drawn evicted first. One-shot (zero-hash) tiles
 * cycle through a small pool of their own and never evict retained tiles.
 *
 * A slot that a queued draw still samples is never handed out without calling
 * `flush` first; `flushed` marks every queued draw as issued.
 */
export class WebGLTileAtlasSlots {
  private readonly retained = new Map<CachedTile, number>(); // least recently drawn first
  private readonly freeSlots: number[] = [];
  private nextFreshSlot = 0;
  private nextTransient = 0;
  // Flush generation in which each slot was last queued; equal to `generation` means a
  // queued draw still samples the slot.
  private readonly queuedIn: Uint32Array;
  private generation = 1;
  readonly stats = { hits: 0, evictions: 0 };

  constructor(
    private readonly retainedSlots: number,
    private readonly transientSlots: number,
    private readonly flush: () => void,
  ) {
    this.queuedIn = new Uint32Array(retainedSlots + transientSlots);
  }

  get retainedTiles(): number { return this.retained.size; }

  /** The tile's slot if it is retained, now the most recently drawn. */
  lookup(tile: CachedTile): number | undefined {
    const slot = this.retained.get(tile);
    if (slot === undefined) return undefined;
    this.retained.delete(tile);
    this.retained.set(tile, slot);
    this.stats.hits++;
    return slot;
  }

  /** A slot for a tile to retain; register it with `retain` once its upload succeeded. */
  takeRetained(): number {
    const free = this.freeSlots.pop();
    if (free !== undefined) {
      if (this.isQueued(free)) this.flush();
      return free;
    }
    if (this.nextFreshSlot < this.retainedSlots) return this.nextFreshSlot++;
    const [tile, slot] = this.retained.entries().next().value!;
    // Least recently drawn is still queued only when one batch drew every retained slot.
    if (this.isQueued(slot)) this.flush();
    this.retained.delete(tile);
    this.stats.evictions++;
    return slot;
  }

  retain(tile: CachedTile, slot: number): void {
    this.retained.set(tile, slot);
  }

  /** Return a slot whose upload failed. */
  release(slot: number): void {
    this.freeSlots.push(slot);
  }

  takeTransient(): number {
    const slot = this.retainedSlots + this.nextTransient;
    this.nextTransient = (this.nextTransient + 1) % this.transientSlots;
    if (this.isQueued(slot)) this.flush();
    return slot;
  }

  markQueued(slot: number): void {
    this.queuedIn[slot] = this.generation;
  }

  /** Every draw queued so far was issued. */
  flushed(): void {
    this.generation++;
  }

  /** Forget retained tiles. Call only when no queued draw remains. */
  clear(): void {
    this.retained.clear();
    this.freeSlots.length = 0;
    this.nextFreshSlot = 0;
  }

  private isQueued(slot: number): boolean {
    return this.queuedIn[slot] === this.generation;
  }
}
