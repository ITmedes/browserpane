/**
 * Client-side tile compositor.
 *
 * Processes TileCommands from the server and composites them onto a canvas:
 * - Fill commands: draw solid-color rectangles
 * - Cache hits: draw previously cached decoded tiles
 * - QOI tiles: decode QOI data, cache decoded pixels, draw immediately
 * - Video region: tracked for the H.264 decoder to composite at the right position
 * - Batch end: signals that all tiles for a frame have been received
 */

import { TileCache, parseTileMessage, CH_TILES } from './tile-cache.js';
import type { TileCommand, TileGridConfig } from './tile-cache.js';
import { CacheHitTileRenderer } from './render/cache-hit-tile-renderer.js';
import { CanvasScrollCopyRenderer } from './render/canvas-scroll-copy-renderer.js';
import { FillTileRenderer } from './render/fill-tile-renderer.js';
import { QoiTileRenderer } from './render/qoi-tile-renderer.js';
import { TileBatchCommandApplier } from './render/tile-batch-command-applier.js';
import { TileBatchSequencer, type QueuedTileBatch } from './render/tile-batch-sequencer.js';
import {
  TileDrawRuntime,
  type CacheMissEvent,
  type TileCompositorRenderStats,
} from './render/tile-draw-runtime.js';
import { ZstdTileRenderer } from './render/zstd-tile-renderer.js';
import type { WebGLTileRenderer } from './webgl-compositor.js';
import { GpuFrameAck } from './render/gpu-frame-ack.js';
import { TilePredecoder, type TilePredecodeScheduler } from './render/tile-predecoder.js';
import type { DecodedQoi } from './qoi.js';

export interface TileCompositorOptions {
  /** Task scheduler for decoding tiles ahead of their batch; null decodes only while applying. */
  predecodeScheduler?: TilePredecodeScheduler | null;
}

const SNAPSHOT_RECOVERY_TIMEOUT_MS = 5000;

export interface CompositorStats extends TileCompositorRenderStats {
  batchesProcessed: number;
  batchesQueued: number;
  totalBatchCommands: number;
  maxBatchCommands: number;
  lastBatchCommands: number;
  currentPendingCommands: number;
  pendingCommandsHighWaterMark: number;
}

export class TileCompositor {
  private readonly gpuAck = new GpuFrameAck();
  public setGpuAckHandler(handler: ((payload: Uint8Array) => void) | null): void {
    this.gpuAck.setSender(handler);
  }
  private videoRegion: { x: number; y: number; w: number; h: number } | null = null;
  private pendingCommands: TileCommand[] = [];
  private readonly tileBatchCommandApplier: TileBatchCommandApplier;
  private onRenderError: ((error: unknown) => void) | null = null;
  private onVideoRegionChange: (() => void) | null = null;
  private onCacheMiss: ((event: CacheMissEvent) => void) | null = null;
  private awaitingSnapshot = false;
  private snapshotRecoveryTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly tileBatchSequencer = new TileBatchSequencer((error) => {
    this.cancelSnapshotRecoveryTimer();
    this.onRenderError?.(error);
  });
  private readonly tileDrawRuntime: TileDrawRuntime;
  private readonly predecoder: TilePredecoder | null;

  stats: CompositorStats = {
    fills: 0,
    cacheHits: 0,
    cacheMisses: 0,
    qoiDecodes: 0,
    qoiRedundant: 0,
    qoiRedundantBytes: 0,
    zstdDecodes: 0,
    zstdRedundant: 0,
    zstdRedundantBytes: 0,
    batchesProcessed: 0,
    scrollCopies: 0,
    batchesQueued: 0,
    totalBatchCommands: 0,
    maxBatchCommands: 0,
    lastBatchCommands: 0,
    currentPendingCommands: 0,
    pendingCommandsHighWaterMark: 0,
  };

  constructor(
    cache?: TileCache,
    fillTileRenderer: FillTileRenderer = new FillTileRenderer(),
    cacheHitTileRenderer: CacheHitTileRenderer = new CacheHitTileRenderer(),
    qoiTileRenderer: QoiTileRenderer = new QoiTileRenderer(),
    zstdTileRenderer: ZstdTileRenderer = new ZstdTileRenderer(),
    canvasScrollCopyRenderer: CanvasScrollCopyRenderer = new CanvasScrollCopyRenderer(),
    options: TileCompositorOptions = {},
  ) {
    this.tileDrawRuntime = new TileDrawRuntime({
      cache,
      stats: this.stats,
      fillTileRenderer,
      cacheHitTileRenderer,
      qoiTileRenderer,
      zstdTileRenderer,
      canvasScrollCopyRenderer,
    });
    this.predecoder = options.predecodeScheduler === null
      ? null
      : new TilePredecoder(this.tileDrawRuntime.getPayloadDecoders(), options.predecodeScheduler);
    this.tileDrawRuntime.setCacheMissHandler((event) => this.requestSnapshotRecovery(event));
    this.tileBatchCommandApplier = new TileBatchCommandApplier({
      applyScrollCopy: (dx, dy, regionTop, regionBottom, regionRight) => {
        this.tileDrawRuntime.applyScrollCopy(dx, dy, regionTop, regionBottom, regionRight);
      },
      setGridOffset: (offsetX, offsetY) => {
        this.tileDrawRuntime.setGridOffset(offsetX, offsetY);
      },
      setApplyOffsetMode: (applyOffset) => {
        this.tileDrawRuntime.setApplyOffsetMode(applyOffset);
      },
      setVideoRegion: (region) => {
        this.setVideoRegion(region);
      },
      drawFill: (col, row, rgba) => {
        this.tileDrawRuntime.drawFill(col, row, rgba);
      },
      drawCacheHit: (col, row, hash, frameSeq) => {
        this.tileDrawRuntime.drawCacheHit(col, row, hash, frameSeq);
      },
      drawQoi: (col, row, hash, data, epoch, frameSeq) => {
        this.tileDrawRuntime.drawQoi(col, row, hash, data, () => this.tileBatchSequencer.isCurrentEpoch(epoch), frameSeq,
          this.predecoder?.take(data) as DecodedQoi | null | undefined);
      },
      drawZstd: (col, row, hash, data, epoch, frameSeq) => {
        this.tileDrawRuntime.drawZstd(col, row, hash, data, () => this.tileBatchSequencer.isCurrentEpoch(epoch), frameSeq,
          this.predecoder?.take(data) as Uint8Array | null | undefined);
      },
    });
  }

  /** Bind to a canvas rendering context for drawing (Canvas2D fallback). */
  setContext(ctx: CanvasRenderingContext2D): void {
    this.tileDrawRuntime.setContext(ctx);
  }

  /** Bind a WebGL2 renderer for GPU-accelerated drawing. When set, draw calls
   *  are routed to WebGL instead of Canvas2D. Pass null to revert to Canvas2D. */
  setWebGLRenderer(renderer: WebGLTileRenderer | null): void {
    this.tileDrawRuntime.setWebGLRenderer(renderer);
  }

  /** Whether a WebGL renderer is currently active. */
  hasWebGL(): boolean {
    return this.tileDrawRuntime.hasWebGL();
  }

  /** Current tile grid configuration, or null if not yet received. */
  getGridConfig(): TileGridConfig | null {
    return this.tileDrawRuntime.getGridConfig();
  }

  /** Current video region bounding box, or null. */
  getVideoRegion(): { x: number; y: number; w: number; h: number } | null {
    return this.videoRegion;
  }

  /** Notify overlay invalidation when a reliable region transition is applied. */
  setVideoRegionChangeHandler(handler: (() => void) | null): void {
    this.onVideoRegionChange = handler;
  }

  private setVideoRegion(region: { x: number; y: number; w: number; h: number } | null): void {
    const previous = this.videoRegion;
    const changed = previous?.x !== region?.x || previous?.y !== region?.y
      || previous?.w !== region?.w || previous?.h !== region?.h;
    this.videoRegion = region;
    if (changed) this.onVideoRegionChange?.();
  }

  /** Access the underlying tile cache. */
  getCache(): TileCache {
    return this.tileDrawRuntime.getCache();
  }

  /** Register a callback for cache-miss telemetry back to the host. */
  setCacheMissHandler(handler: ((event: CacheMissEvent) => void) | null): void {
    this.onCacheMiss = handler;
    if (!handler) this.cancelSnapshotRecoveryTimer();
  }

  private requestSnapshotRecovery(event: CacheMissEvent): void {
    if (this.awaitingSnapshot) return;
    // Missing pixels are framebuffer history: copying them into another row
    // makes a later coordinate-only repair insufficient. The paired host
    // upgrades this report to a complete, fresh GridConfig snapshot.
    this.awaitingSnapshot = true;
    this.gpuAck.finish(event.frameSeq, true);
    if (this.snapshotRecoveryTimer === null) {
      this.snapshotRecoveryTimer = setTimeout(() => {
        this.snapshotRecoveryTimer = null;
        this.awaitingSnapshot = true;
        this.onRenderError?.(new Error('Tile snapshot recovery timed out'));
      }, SNAPSHOT_RECOVERY_TIMEOUT_MS);
    }
    if (!this.onCacheMiss) throw new Error('Missing tile recovery handler');
    // If sending fails, the batch sequencer invokes the existing fatal render
    // callback, which reconnects instead of leaving a permanently frozen page.
    this.onCacheMiss(event);
  }

  private cancelSnapshotRecoveryTimer(): void {
    if (this.snapshotRecoveryTimer !== null) clearTimeout(this.snapshotRecoveryTimer);
    this.snapshotRecoveryTimer = null;
  }

  /** Fatal batch errors need a fresh snapshot, not dependent-delta replay. */
  setRenderErrorHandler(handler: ((error: unknown) => void) | null): void {
    this.onRenderError = handler;
  }

  /** Diagnostic switch to disable retained scroll-copy reuse. */
  setScrollCopyEnabled(enabled: boolean): void {
    this.tileDrawRuntime.setScrollCopyEnabled(enabled);
  }

  /**
   * Process a raw Tiles channel payload.
   * Returns the parsed command, or null if malformed.
   */
  handlePayload(payload: Uint8Array): TileCommand | null {
    const cmd = parseTileMessage(payload);
    if (!cmd) return null;
    this.processCommand(cmd);
    return cmd;
  }

  /** Process a parsed tile command. */
  processCommand(cmd: TileCommand): void {
    switch (cmd.type) {
      case 'gpu-begin':
        this.gpuAck.begin(cmd.epoch, cmd.frameSeq);
        break;
      case 'grid-config':
        // Invalidate any in-flight async decode work and reset drawing state.
        this.tileBatchSequencer.invalidate();
        this.predecoder?.clear();
        // The batches it cancels are never drawn, so they are never acknowledged.
        this.gpuAck.supersede();
        // GridConfig permits the fresh epoch to render, but is only a header.
        // Keep the watchdog until its complete batch has actually been applied.
        this.awaitingSnapshot = false;
        this.pendingCommands = [];
        this.stats.currentPendingCommands = 0;
        this.setVideoRegion(null);
        this.tileDrawRuntime.applyGridConfig(cmd.config);
        break;

      case 'batch-end':
        // Frame-sequenced, serialized batch processing.
        this.stats.batchesQueued += 1;
        this.stats.lastBatchCommands = this.pendingCommands.length;
        this.stats.totalBatchCommands += this.pendingCommands.length;
        this.stats.maxBatchCommands = Math.max(this.stats.maxBatchCommands, this.pendingCommands.length);
        this.tileBatchSequencer.enqueueOwnedBatch(
          cmd.frameSeq >>> 0,
          this.pendingCommands,
          (batch) => this.applyBatch(batch),
        );
        this.pendingCommands = [];
        this.stats.currentPendingCommands = 0;
        this.stats.batchesProcessed++;
        break;

      case 'scroll-stats':
        // Telemetry-only sideband command (handled by session stats layer).
        break;

      default:
        // Payloads of a batch that cannot be applied (awaiting a snapshot) are not decoded early.
        if ((cmd.type === 'qoi' || cmd.type === 'zstd') && !this.awaitingSnapshot) {
          this.predecoder?.add(cmd.type, cmd.data);
        }
        this.pendingCommands.push(cmd);
        this.stats.currentPendingCommands = this.pendingCommands.length;
        this.stats.pendingCommandsHighWaterMark = Math.max(
          this.stats.pendingCommandsHighWaterMark,
          this.pendingCommands.length,
        );
        break;
    }
  }

  /** Reset state (e.g., on disconnect or resize). */
  reset(): void {
    this.predecoder?.clear();
    this.gpuAck.reset();
    this.cancelSnapshotRecoveryTimer();
    this.awaitingSnapshot = false;
    this.tileBatchSequencer.reset();
    this.tileDrawRuntime.reset();
    this.setVideoRegion(null);
    this.pendingCommands = [];
    this.stats.currentPendingCommands = 0;
  }

  /** Apply one batch atomically in protocol frame sequence order. */
  private applyBatch(batch: QueuedTileBatch): boolean {
    const { frameSeq, commands, epoch } = batch;
    if (!this.tileBatchSequencer.isCurrentEpoch(epoch) || this.awaitingSnapshot) {
      return false;
    }
    if (this.gpuAck.isPending(frameSeq) && !this.tileDrawRuntime.hasOutput()) {
      this.gpuAck.finish(frameSeq, true);
      return false;
    }
    const completed = this.tileBatchCommandApplier.applyCommands({
      commands,
      frameSeq,
      epoch,
      shouldContinue: () => this.tileBatchSequencer.isCurrentEpoch(epoch) && !this.awaitingSnapshot,
    });
    if (!completed || this.awaitingSnapshot) {
      return false;
    }
    if (this.tileBatchSequencer.isCurrentEpoch(epoch)) {
      // Safety: ensure offset mode is restored even if TileDrawMode(true) was missed.
      this.tileDrawRuntime.restoreDefaultDrawMode();
      this.cancelSnapshotRecoveryTimer();
      this.gpuAck.finish(frameSeq);
      return true;
    }
    return false;
  }
}

export { CH_TILES };
