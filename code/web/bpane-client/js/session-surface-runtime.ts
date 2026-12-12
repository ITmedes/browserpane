import type { TileInfo } from './nal.js';
import type { CacheMissEvent } from './render/tile-draw-runtime.js';
import { SessionCanvasFactory } from './render/session-canvas-factory.js';
import type { SessionResizeAlignmentPreference, SessionCaptureSize } from './bpane-types.js';
import { SessionCursorRuntime } from './session-cursor-runtime.js';
import { SessionRecordingSurfaceRuntime } from './session-recording-surface-runtime.js';
import { SessionResizeRuntime, type SessionResizeSource } from './session-resize-runtime.js';
import { SessionVideoDisplayRuntime } from './session-video-display-runtime.js';
import {
  WebGLTileRenderer,
  type WebGLRendererCreationResult,
  type WebGLRendererDiagnostics,
} from './webgl-compositor.js';

export type SessionSurfaceRenderBackendPreference = 'auto' | 'canvas2d' | 'webgl2';

interface SessionSurfaceTileCompositor {
  setContext(ctx: CanvasRenderingContext2D): void;
  setWebGLRenderer(renderer: WebGLTileRenderer | null): void;
  setCacheMissHandler(handler: ((event: CacheMissEvent) => void) | null): void;
  setRenderErrorHandler?(handler: ((error: unknown) => void) | null): void;
  setVideoRegionChangeHandler?(handler: (() => void) | null): void;
  getGridConfig(): { tileSize: number; cols: number; rows: number; screenW: number; screenH: number } | null;
  getVideoRegion(): { x: number; y: number; w: number; h: number } | null;
}

export interface SessionSurfaceRuntimeInput {
  container: HTMLElement;
  tileCompositor: SessionSurfaceTileCompositor;
  hiDpi: boolean;
  captureScale?: number;
  captureSize?: SessionCaptureSize;
  renderBackend?: SessionSurfaceRenderBackendPreference;
  resizeSource?: SessionResizeSource;
  resizeAlignment?: SessionResizeAlignmentPreference;
  onTileCacheMiss: (event: CacheMissEvent) => void;
  onRenderError?: (error: unknown) => void;
  sendResizeRequest: (width: number, height: number) => void;
  setRemoteSize: (width: number, height: number) => void;
  onResolutionChange?: (width: number, height: number) => void;
  onDisplayStateChange?: () => void;
  createResizeObserver?: (callback: ResizeObserverCallback) => Pick<ResizeObserver, 'observe' | 'disconnect'>;
  createWebGLRenderer?: (canvas: HTMLCanvasElement) => WebGLRendererCreationResult;
}

export class SessionSurfaceRuntime {
  private readonly container: HTMLElement;
  private readonly tileCompositor: SessionSurfaceTileCompositor;
  private readonly canvas: HTMLCanvasElement;
  private readonly ctx: CanvasRenderingContext2D | null;
  private cursorEl: HTMLCanvasElement | null;
  private readonly cursorRuntime: SessionCursorRuntime;
  private readonly resizeRuntime: SessionResizeRuntime;
  private readonly recordingSurfaceRuntime: SessionRecordingSurfaceRuntime;
  private readonly videoDisplayRuntime: SessionVideoDisplayRuntime;
  private readonly previousContainerPosition: string;
  private readonly managesContainerPosition: boolean;
  private glRenderer: WebGLTileRenderer | null = null;
  private readonly onRenderError: ((error: unknown) => void) | undefined;
  private readonly onContextLost = (): void => {
    // Retained tiles and scroll copies depend on framebuffer history. A new
    // session creates a fresh context and requests the host's full snapshot.
    this.onRenderError?.(new Error('WebGL rendering context lost'));
  };
  private renderDiagnostics: WebGLRendererDiagnostics = {
    backend: 'canvas2d',
    renderer: null,
    vendor: null,
    software: false,
    reason: 'unsupported',
  };

  constructor(input: SessionSurfaceRuntimeInput) {
    this.container = input.container;
    this.tileCompositor = input.tileCompositor;
    this.onRenderError = input.onRenderError;
    this.previousContainerPosition = this.container.style.position;
    const computedContainerPosition = window.getComputedStyle(this.container).position;
    this.managesContainerPosition = computedContainerPosition === '' || computedContainerPosition === 'static';

    const drawable = SessionCanvasFactory.create({
      document: this.container.ownerDocument,
      renderBackend: input.renderBackend ?? 'auto',
      createWebGLRenderer: input.createWebGLRenderer ?? WebGLTileRenderer.tryCreate,
    });
    this.canvas = drawable.canvas;
    this.glRenderer = drawable.renderer;
    this.renderDiagnostics = drawable.diagnostics;
    this.ctx = drawable.ctx;
    this.canvas.style.width = '100%';
    this.canvas.style.height = '100%';
    this.canvas.style.display = 'block';
    this.canvas.style.cursor = 'none';
    this.canvas.tabIndex = 0;
    this.container.appendChild(this.canvas);

    this.cursorEl = document.createElement('canvas');
    this.cursorEl.style.position = 'absolute';
    this.cursorEl.style.pointerEvents = 'none';
    this.cursorEl.style.top = '0';
    this.cursorEl.style.left = '0';
    this.cursorEl.style.width = '100%';
    this.cursorEl.style.height = '100%';
    this.cursorEl.width = Math.max(64, Math.floor(this.container.clientWidth));
    this.cursorEl.height = Math.max(64, Math.floor(this.container.clientHeight));
    this.cursorEl.style.zIndex = '2';
    const cursorCtx = this.cursorEl.getContext('2d');
    if (this.managesContainerPosition) {
      this.container.style.position = 'relative';
    }
    this.container.appendChild(this.cursorEl);
    this.cursorRuntime = new SessionCursorRuntime({
      canvas: this.canvas,
      cursorEl: this.cursorEl,
      cursorCtx,
    });
    this.recordingSurfaceRuntime = new SessionRecordingSurfaceRuntime({
      sourceCanvas: this.canvas,
      cursorCanvas: this.cursorEl,
    });

    const ctx = this.ctx;
    if (this.glRenderer) {
      this.canvas.addEventListener('webglcontextlost', this.onContextLost);
      this.tileCompositor.setWebGLRenderer(this.glRenderer);
    } else {
      if (ctx) {
        this.tileCompositor.setContext(ctx);
      }
    }

    this.tileCompositor.setCacheMissHandler(input.onTileCacheMiss);

    this.videoDisplayRuntime = new SessionVideoDisplayRuntime({
      canvas: this.canvas,
      ctx,
      glRenderer: this.glRenderer,
      getGridConfig: () => this.tileCompositor.getGridConfig(),
      getVideoRegion: () => this.tileCompositor.getVideoRegion(),
    });
    this.tileCompositor.setVideoRegionChangeHandler?.(() => {
      this.videoDisplayRuntime.clearVideoOverlay();
    });

    const resizeObserverFactory = input.createResizeObserver
      ?? ((callback: ResizeObserverCallback) => new ResizeObserver(callback));
    const resizeObserver = resizeObserverFactory((entries) => {
      for (const entry of entries) {
        const { width, height } = entry.contentRect;
        this.resizeRuntime.handleResize(width, height);
      }
    });

    this.resizeRuntime = new SessionResizeRuntime({
      container: this.container,
      canvas: this.canvas,
      cursorEl: this.cursorEl,
      hiDpi: input.hiDpi,
      captureScale: input.captureScale,
      captureSize: input.captureSize,
      resizeSource: input.resizeSource,
      resizeAlignment: input.resizeAlignment,
      resizeObserver,
      resizeRenderer: (width, height) => {
        if (this.glRenderer) {
          this.glRenderer.resize(width, height);
        }
      },
      markDisplayDirty: () => {
        this.videoDisplayRuntime.markDirty();
      },
      sendResizeRequest: input.sendResizeRequest,
      setRemoteSize: input.setRemoteSize,
      onResolutionChange: input.onResolutionChange,
      onDisplayStateChange: input.onDisplayStateChange,
    });

    this.resizeRuntime.initializeCanvasSize();
    resizeObserver.observe(this.container);
  }

  start(): void {
    this.videoDisplayRuntime.start();
  }

  getCanvas(): HTMLCanvasElement {
    return this.canvas;
  }

  createRecordingStream(frameRate = 30): MediaStream {
    return this.recordingSurfaceRuntime.start(frameRate);
  }

  stopRecordingStream(): void {
    this.recordingSurfaceRuntime.stop();
  }

  getVideoPresentationStats(): import('./render/video-presentation-stats.js').VideoPresentationStats {
    return this.videoDisplayRuntime.getPresentationStats();
  }

  getRenderDiagnostics(): WebGLRendererDiagnostics {
    return { ...this.renderDiagnostics };
  }

  getContainerResizeDims(): { width: number; height: number } {
    return this.resizeRuntime.getContainerResizeDims();
  }

  isResolutionLocked(): boolean {
    return this.resizeRuntime.isResolutionLocked();
  }

  getCaptureScale(): number { return this.resizeRuntime.getCaptureScale(); }
  setCaptureScale(scale: number | undefined): void { this.resizeRuntime.setCaptureScale(scale); }
  setCaptureSize(size: SessionCaptureSize | undefined): void { this.resizeRuntime.setCaptureSize(size); }

  applyClientAccessState(flags: number, width: number, height: number): void {
    this.resizeRuntime.applyClientAccessState(flags, width, height);
  }

  handleDecodedFrame(frame: VideoFrame, tileInfo: TileInfo | null): void {
    if (!this.glRenderer && !this.ctx) {
      frame.close();
      return;
    }
    this.videoDisplayRuntime.handleDecodedFrame(frame, tileInfo);
  }

  handleCursorPayload(payload: Uint8Array): void {
    if (this.cursorRuntime.handlePayload(payload)) {
      this.videoDisplayRuntime.markDirty();
    }
  }

  drawCursorMove(x: number, y: number): void {
    this.cursorRuntime.drawLocalMove(x, y);
  }

  markDisplayDirty(): void {
    this.videoDisplayRuntime.markDirty();
  }

  clearVideoOverlay(): void {
    this.videoDisplayRuntime.clearVideoOverlay();
  }

  destroy(): void {
    this.recordingSurfaceRuntime.stop();
    this.resizeRuntime.destroy();
    this.videoDisplayRuntime.destroy();
    this.cursorRuntime.reset();
    this.tileCompositor.setCacheMissHandler(null);
    this.tileCompositor.setRenderErrorHandler?.(null);
    this.tileCompositor.setVideoRegionChangeHandler?.(null);
    this.canvas.removeEventListener('webglcontextlost', this.onContextLost);
    this.tileCompositor.setWebGLRenderer(null);

    if (this.glRenderer) {
      this.glRenderer.destroy();
      this.glRenderer = null;
    }

    if (this.canvas.parentNode) {
      this.canvas.parentNode.removeChild(this.canvas);
    }
    if (this.cursorEl && this.cursorEl.parentNode) {
      this.cursorEl.parentNode.removeChild(this.cursorEl);
      this.cursorEl = null;
    }
    if (this.managesContainerPosition) {
      this.container.style.position = this.previousContainerPosition;
    }
  }
}
