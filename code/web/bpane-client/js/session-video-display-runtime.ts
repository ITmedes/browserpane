import type { TileInfo } from './nal.js';
import type { TileGridConfig } from './tile-cache.js';
import type { WebGLTileRenderer } from './webgl-compositor.js';
import type { VideoPresentationStats } from './render/video-presentation-stats.js';
import { VideoFrameQueue } from './render/video-frame-queue.js';

interface VideoRegion {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface SessionVideoDisplayRuntimeInput {
  canvas: HTMLCanvasElement;
  ctx: CanvasRenderingContext2D | null;
  glRenderer: Pick<WebGLTileRenderer, 'uploadVideoFrame' | 'drawCachedVideo' | 'drawCachedVideoCropped'> | null;
  getGridConfig: () => TileGridConfig | null;
  getVideoRegion: () => VideoRegion | null;
  createCanvas?: () => HTMLCanvasElement;
  requestAnimationFrameFn?: typeof requestAnimationFrame;
  now?: () => number;
  staleMs?: number;
}

const DEFAULT_VIDEO_OVERLAY_STALE_MS = 450;

export class SessionVideoDisplayRuntime {
  private readonly canvas: HTMLCanvasElement;
  private readonly ctx: CanvasRenderingContext2D | null;
  private readonly glRenderer: SessionVideoDisplayRuntimeInput['glRenderer'];
  private readonly getGridConfig: () => TileGridConfig | null;
  private readonly getVideoRegion: () => VideoRegion | null;
  private readonly createCanvas: () => HTMLCanvasElement;
  private readonly requestAnimationFrameFn: typeof requestAnimationFrame;
  private readonly now: () => number;
  private readonly staleMs: number;

  private readonly pendingFrames = new VideoFrameQueue();
  private videoBuffer: HTMLCanvasElement | null = null;
  private videoBufferCtx: CanvasRenderingContext2D | null = null;
  private videoBufferTileInfo: TileInfo | null = null;
  private lastVideoFrameAtMs = 0;
  private displayLoopRunning = false;
  private displayDirty = false;
  private readonly presentation: VideoPresentationStats = {
    decodedOutputs: 0, supersededFrames: 0, rejectedFrames: 0,
    textureCommits: 0, overlayClears: 0, lastCommitAtMs: 0, maxCommitGapMs: 0,
  };

  getPresentationStats(): VideoPresentationStats { return { ...this.presentation }; }

  constructor(input: SessionVideoDisplayRuntimeInput) {
    this.canvas = input.canvas;
    this.ctx = input.ctx;
    this.glRenderer = input.glRenderer;
    this.getGridConfig = input.getGridConfig;
    this.getVideoRegion = input.getVideoRegion;
    this.createCanvas = input.createCanvas ?? (() => document.createElement('canvas'));
    this.requestAnimationFrameFn = input.requestAnimationFrameFn ?? window.requestAnimationFrame.bind(window);
    this.now = input.now ?? (() => performance.now());
    this.staleMs = input.staleMs ?? DEFAULT_VIDEO_OVERLAY_STALE_MS;
  }

  start(): void {
    if (this.displayLoopRunning) return;
    this.displayLoopRunning = true;
    this.requestAnimationFrameFn(this.loop);
  }

  destroy(): void {
    this.displayLoopRunning = false;
    this.clearVideoOverlay();
  }

  markDirty(): void {
    this.displayDirty = true;
  }

  handleDecodedFrame(frame: VideoFrame, tileInfo: TileInfo | null): void {
    this.presentation.decodedOutputs++;
    if ((!this.ctx && !this.glRenderer) || !this.canDisplayFrame(tileInfo)) {
      this.presentation.rejectedFrames++;
      frame.close();
      return;
    }
    this.presentation.supersededFrames += this.pendingFrames.push(frame, tileInfo, this.now());
    this.displayDirty = true;
  }

  clearVideoOverlay(): void {
    if (this.pendingFrames.size || this.lastVideoFrameAtMs) this.presentation.overlayClears++;
    this.presentation.rejectedFrames += this.pendingFrames.clear();
    this.videoBuffer = null;
    this.videoBufferCtx = null;
    this.videoBufferTileInfo = null;
    this.lastVideoFrameAtMs = 0;
  }

  private loop = (): void => {
    if (!this.displayDirty) {
      if (this.displayLoopRunning) {
        this.requestAnimationFrameFn(this.loop);
      }
      return;
    }

    this.displayDirty = false;
    this.commitPendingFrame();
    this.drawOverlay();

    if (this.displayLoopRunning) {
      this.requestAnimationFrameFn(this.loop);
    }
  };

  private commitPendingFrame(): void {
    const { pending, discarded } = this.pendingFrames.take(this.now());
    this.presentation.supersededFrames += discarded;
    if (!pending) return;
    this.displayDirty = this.pendingFrames.size > 0;
    // Reliable tile batches can retire or move a region after decoder output
    // but before the next animation frame. Never upload that obsolete frame.
    if (!this.canDisplayFrame(pending.tileInfo)) {
      pending.frame.close();
      this.presentation.rejectedFrames++;
      this.clearVideoOverlay();
      return;
    }

    if (this.glRenderer) {
      this.glRenderer.uploadVideoFrame(pending.frame);
    } else {
      const frameWidth = pending.frame.displayWidth;
      const frameHeight = pending.frame.displayHeight;
      if (!this.videoBuffer || this.videoBuffer.width !== frameWidth || this.videoBuffer.height !== frameHeight) {
        this.videoBuffer = this.createCanvas();
        this.videoBuffer.width = frameWidth;
        this.videoBuffer.height = frameHeight;
        this.videoBufferCtx = this.videoBuffer.getContext('2d');
      }
      if (this.videoBufferCtx) {
        this.videoBufferCtx.drawImage(pending.frame, 0, 0);
      }
    }

    pending.frame.close();
    this.videoBufferTileInfo = pending.tileInfo;
    this.lastVideoFrameAtMs = this.now();
    if (this.presentation.lastCommitAtMs > 0) {
      this.presentation.maxCommitGapMs = Math.max(this.presentation.maxCommitGapMs,
        this.lastVideoFrameAtMs - this.presentation.lastCommitAtMs);
    }
    this.presentation.textureCommits++;
    this.presentation.lastCommitAtMs = this.lastVideoFrameAtMs;
  }

  private drawOverlay(): void {
    // Datagrams and decoder callbacks are independent of the reliable tile
    // stream. In tile mode only that stream authorizes an overlay. In
    // particular, a cached tile frame must not repaint a lossless exit repair.
    if (!this.canDisplayFrame(this.videoBufferTileInfo)) {
      this.clearVideoOverlay();
      return;
    }
    const isFresh = this.lastVideoFrameAtMs > 0
      && (this.now() - this.lastVideoFrameAtMs) <= this.staleMs;
    if (!isFresh) {
      return;
    }

    if (this.glRenderer) {
      const tile = this.videoBufferTileInfo;
      if (tile && tile.tileW > 0 && tile.tileH > 0) {
        this.glRenderer.drawCachedVideo(tile.tileX, tile.tileY, tile.tileW, tile.tileH);
        return;
      }
      if (!this.getGridConfig()) {
        this.glRenderer.drawCachedVideo(0, 0, this.canvas.width, this.canvas.height);
        return;
      }
      const region = this.getVideoRegion();
      if (region && region.w > 0 && region.h > 0) {
        this.glRenderer.drawCachedVideoCropped(
          region.x, region.y, region.w, region.h,
          region.x, region.y, region.w, region.h,
        );
      }
      return;
    }

    if (!this.ctx || !this.videoBuffer || !this.videoBufferCtx) {
      return;
    }

    const tile = this.videoBufferTileInfo;
    if (tile && tile.tileW > 0 && tile.tileH > 0) {
      this.ctx.drawImage(
        this.videoBuffer,
        0, 0, this.videoBuffer.width, this.videoBuffer.height,
        tile.tileX, tile.tileY, tile.tileW, tile.tileH,
      );
      return;
    }
    if (!this.getGridConfig()) {
      this.ctx.drawImage(this.videoBuffer, 0, 0, this.canvas.width, this.canvas.height);
      return;
    }
    const region = this.getVideoRegion();
    if (region && region.w > 0 && region.h > 0) {
      this.ctx.drawImage(
        this.videoBuffer,
        region.x, region.y, region.w, region.h,
        region.x, region.y, region.w, region.h,
      );
    }
  }

  private canDisplayFrame(tile: TileInfo | null): boolean {
    const grid = this.getGridConfig();
    if (!grid) return true;
    const region = this.getVideoRegion();
    if (!region || region.w <= 0 || region.h <= 0) return false;
    // Legacy full-screen video is cropped to the authorized region below.
    // Region-coded video must match the committed capture rectangle exactly;
    // an old geometry may otherwise cover freshly repaired lossless pixels.
    return !tile || (tile.tileX === region.x && tile.tileY === region.y
      && tile.tileW === region.w && tile.tileH === region.h
      && tile.screenW === grid.screenW && tile.screenH === grid.screenH);
  }
}
