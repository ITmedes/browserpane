import type { SessionResizeAlignmentPreference, SessionCaptureSize } from './bpane-types.js';
import { validateCaptureScale, validateCaptureSize } from './shared/display-options-validator.js';

const RESIZE_DEBOUNCE_MS = 150;
const CONTAINER_SIZING = ['flex', 'width', 'height', 'resize', 'maxWidth', 'maxHeight'] as const;

function physicalAlignment(value: number | undefined): number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value > 0 && value <= 64 ? value : 1;
}

export type SessionResizeSource = 'canvas' | 'container';

export interface SessionResizeRuntimeInput {
  container: HTMLElement;
  canvas: HTMLCanvasElement;
  cursorEl: HTMLCanvasElement | null;
  hiDpi: boolean;
  captureScale?: number;
  captureSize?: SessionCaptureSize;
  resizeSource?: SessionResizeSource;
  /** Container-driven capture dimensions, in physical pixels. */
  resizeAlignment?: SessionResizeAlignmentPreference;
  resizeObserver: Pick<ResizeObserver, 'observe' | 'disconnect'>;
  resizeRenderer: (width: number, height: number) => void;
  markDisplayDirty: () => void;
  sendResizeRequest: (width: number, height: number) => void;
  setRemoteSize: (width: number, height: number) => void;
  onResolutionChange?: (width: number, height: number) => void;
  onDisplayStateChange?: () => void;
  resizeDebounceMs?: number;
  setTimeoutFn?: Window['setTimeout'];
  clearTimeoutFn?: Window['clearTimeout'];
  getDevicePixelRatio?: () => number;
  matchMedia?: (query: string) => Pick<MediaQueryList, 'addEventListener' | 'removeEventListener'>;
}

export class SessionResizeRuntime {
  private readonly container: HTMLElement;
  private readonly canvas: HTMLCanvasElement;
  private readonly cursorEl: HTMLCanvasElement | null;
  private readonly hiDpi: boolean;
  private readonly resizeSource: SessionResizeSource;
  private readonly widthAlignment: number;
  private readonly heightAlignment: number;
  private readonly resizeObserver: Pick<ResizeObserver, 'observe' | 'disconnect'>;
  private readonly resizeRenderer: (width: number, height: number) => void;
  private readonly markDisplayDirty: () => void;
  private readonly sendResizeRequest: (width: number, height: number) => void;
  private readonly setRemoteSize: (width: number, height: number) => void;
  private readonly onResolutionChange?: (width: number, height: number) => void;
  private readonly onDisplayStateChange?: () => void;
  private readonly resizeDebounceMs: number;
  private readonly setTimeoutFn: Window['setTimeout'];
  private readonly clearTimeoutFn: Window['clearTimeout'];
  private readonly getDevicePixelRatio: () => number;
  private readonly matchMedia?: SessionResizeRuntimeInput['matchMedia'];
  private dprQuery: ReturnType<NonNullable<SessionResizeRuntimeInput['matchMedia']>> | null = null;
  private captureScale: number | undefined;
  private captureSize: SessionCaptureSize | undefined;
  private lastScale: number;
  private destroyed = false;
  private savedContainerSizing: Record<typeof CONTAINER_SIZING[number], string> | null = null;
  private appliedContainerSizing: Record<typeof CONTAINER_SIZING[number], string> | null = null;
  private readonly onDprChange = (): void => {
    if (this.destroyed) return;
    this.watchDevicePixelRatio();
    this.applyScaleChange();
  };

  private resizeTimeout: number | null = null;
  private resolutionLocked = false;
  private rendererSizeInitialized = false;

  constructor(input: SessionResizeRuntimeInput) {
    validateCaptureScale(input.captureScale);
    validateCaptureSize(input.captureSize);
    this.container = input.container;
    this.canvas = input.canvas;
    this.cursorEl = input.cursorEl;
    this.hiDpi = input.hiDpi;
    this.captureScale = input.captureScale;
    this.captureSize = input.captureSize ? { ...input.captureSize } : undefined;
    this.resizeSource = input.resizeSource ?? 'canvas';
    // Embedded canvas-driven clients own their CSS sizing. Only opt-in
    // container-driven sessions may pin child dimensions without a feedback loop.
    const alignment = this.resizeSource === 'container' ? input.resizeAlignment : 1;
    this.widthAlignment = physicalAlignment(typeof alignment === 'number' ? alignment : alignment?.width);
    this.heightAlignment = physicalAlignment(typeof alignment === 'number' ? alignment : alignment?.height);
    this.resizeObserver = input.resizeObserver;
    this.resizeRenderer = input.resizeRenderer;
    this.markDisplayDirty = input.markDisplayDirty;
    this.sendResizeRequest = input.sendResizeRequest;
    this.setRemoteSize = input.setRemoteSize;
    this.onResolutionChange = input.onResolutionChange;
    this.onDisplayStateChange = input.onDisplayStateChange;
    this.resizeDebounceMs = input.resizeDebounceMs ?? RESIZE_DEBOUNCE_MS;
    this.setTimeoutFn = input.setTimeoutFn ?? window.setTimeout.bind(window);
    this.clearTimeoutFn = input.clearTimeoutFn ?? window.clearTimeout.bind(window);
    this.getDevicePixelRatio = input.getDevicePixelRatio ?? (() => window.devicePixelRatio || 1);
    this.matchMedia = input.matchMedia ?? (typeof window.matchMedia === 'function' ? window.matchMedia.bind(window) : undefined);
    this.lastScale = this.computeScale();
    this.watchDevicePixelRatio();
  }

  initializeCanvasSize(): { width: number; height: number } {
    const dims = this.getContainerResizeDims();
    this.applyCanvasSize(dims.width, dims.height);
    return dims;
  }

  getContainerResizeDims(fallback?: { width: number; height: number }): { width: number; height: number } {
    if (this.captureSize) return { ...this.captureSize };
    const rect = this.getResizeSource(fallback);
    return this.scaledDims(rect.width, rect.height);
  }

  handleResize(width: number, height: number): void {
    if (this.destroyed || this.resolutionLocked || this.captureSize) {
      return;
    }

    // Keep legacy observer rounding for unaligned clients. Aligned capture
    // must retain CSS fractions until after physical-pixel scale conversion.
    if (this.widthAlignment === 1 && this.heightAlignment === 1) {
      width = Math.floor(width);
      height = Math.floor(height);
    }

    this.queueResize({ width, height });
  }

  getCaptureScale(): number { return this.computeScale(); }

  setCaptureScale(scale: number | undefined): void {
    validateCaptureScale(scale);
    if (this.destroyed) return;
    this.captureScale = scale;
    this.watchDevicePixelRatio();
    this.applyScaleChange();
  }

  setCaptureSize(size: SessionCaptureSize | undefined): void {
    validateCaptureSize(size);
    if (this.destroyed || (size?.width === this.captureSize?.width && size?.height === this.captureSize?.height)) return;
    this.captureSize = size ? { ...size } : undefined;
    if (this.resolutionLocked) {
      this.applyCanvasCssSize(this.canvas.width, this.canvas.height);
      this.applyLockedContainerSize(this.canvas.width, this.canvas.height);
    } else {
      this.queueResize();
    }
    this.onDisplayStateChange?.();
  }

  private queueResize(fallback?: { width: number; height: number }): void {
    if (this.resizeTimeout !== null) {
      this.clearTimeoutFn(this.resizeTimeout);
    }

    this.resizeTimeout = this.setTimeoutFn(() => {
      this.resizeTimeout = null;
      if (this.destroyed || this.resolutionLocked) return;
      const dims = this.getContainerResizeDims(fallback);
      const sameSize = this.canvas.width === dims.width && this.canvas.height === dims.height;
      this.applyCanvasSize(dims.width, dims.height);
      this.markDisplayDirty();
      if (!this.captureSize || !sameSize) this.sendResizeRequest(dims.width, dims.height);
      this.lastScale = this.computeScale();
      this.onDisplayStateChange?.();
    }, this.resizeDebounceMs);
  }

  applyClientAccessState(flags: number, width: number, height: number): void {
    if (this.destroyed) return;
    const resizeLocked = (flags & 0x02) !== 0;

    if (resizeLocked) {
      if (width > 0 && height > 0) {
        this.setResolutionLock(width, height);
      } else {
        this.resolutionLocked = true;
        if (this.resizeTimeout !== null) this.clearTimeoutFn(this.resizeTimeout);
        this.resizeTimeout = null;
      }
      this.onDisplayStateChange?.();
      return;
    }

    this.unlockResolution();
    this.onDisplayStateChange?.();
  }

  isResolutionLocked(): boolean {
    return this.resolutionLocked;
  }

  destroy(): void {
    this.destroyed = true;
    this.stopWatchingDevicePixelRatio();
    if (this.resizeTimeout !== null) {
      this.clearTimeoutFn(this.resizeTimeout);
      this.resizeTimeout = null;
    }
    this.resolutionLocked = false;
    this.resizeObserver.disconnect();
    this.clearContainerSizing();
  }

  private setResolutionLock(width: number, height: number): void {
    this.resolutionLocked = true;
    this.setRemoteSize(width, height);
    this.resizeObserver.disconnect();

    if (this.resizeTimeout !== null) {
      this.clearTimeoutFn(this.resizeTimeout);
      this.resizeTimeout = null;
    }

    this.applyCanvasSize(width, height);
    this.applyLockedContainerSize(width, height);
    this.onResolutionChange?.(width, height);
  }

  private applyLockedContainerSize(width: number, height: number): void {
    this.clearContainerSizing();
    // Explicit physical resolution is fitted/centered by the caller. Never
    // overwrite that container policy with shared-session lock bookkeeping.
    if (this.captureSize) return;

    const scale = this.computeScale();
    const cssW = Math.ceil(width / scale);
    const cssH = Math.ceil(height / scale);
    const rect = this.container.getBoundingClientRect();

    if (rect.width >= cssW && rect.height >= cssH) {
      this.savedContainerSizing = Object.fromEntries(CONTAINER_SIZING.map(key => [key, this.container.style[key]])) as Record<typeof CONTAINER_SIZING[number], string>;
      this.container.style.flex = 'none';
      this.container.style.width = `${cssW}px`;
      this.container.style.height = `${cssH}px`;
      this.container.style.resize = 'none';
      this.container.style.maxWidth = `${cssW}px`;
      this.container.style.maxHeight = `${cssH}px`;
      this.appliedContainerSizing = Object.fromEntries(CONTAINER_SIZING.map(key => [key, this.container.style[key]])) as Record<typeof CONTAINER_SIZING[number], string>;
      console.log(`[bpane] resolution locked to ${width}x${height} (container fixed to ${cssW}x${cssH}px)`);
    } else {
      console.log(`[bpane] resolution locked to ${width}x${height} (scaled to local container)`);
    }
  }

  private unlockResolution(): void {
    if (!this.resolutionLocked) {
      return;
    }

    this.resolutionLocked = false;
    this.clearContainerSizing();
    this.resizeObserver.observe(this.container);

    const dims = this.getContainerResizeDims();
    this.applyCanvasSize(dims.width, dims.height);
    this.markDisplayDirty();
    this.sendResizeRequest(dims.width, dims.height);
  }

  private applyCanvasSize(width: number, height: number): void {
    this.applyCanvasCssSize(width, height);
    // A CSS-only fit/density change must not erase a valid lossless bitmap.
    if (this.canvas.width !== width || this.canvas.height !== height) {
      this.canvas.width = width;
      this.canvas.height = height;
      this.rendererSizeInitialized = false;
    }
    if (!this.rendererSizeInitialized) {
      this.resizeRenderer(width, height);
      this.rendererSizeInitialized = true;
    }
    if (this.cursorEl && (this.cursorEl.width !== width || this.cursorEl.height !== height)) {
      this.cursorEl.width = width;
      this.cursorEl.height = height;
    }
  }

  private applyCanvasCssSize(width: number, height: number): void {
    if (this.captureSize || this.widthAlignment > 1 || this.heightAlignment > 1) {
      // Never stretch a rounded capture across the extra CSS pixel: that would
      // blur text and misalign its cursor/input surface. Leave the parent flex
      // layout untouched, so ResizeObserver keeps measuring available space.
      // Locked viewers must retain the existing fit-to-container behavior.
      const scale = this.computeScale();
      const callerFitsCanvas = this.captureSize || this.resolutionLocked;
      const cssWidth = callerFitsCanvas ? '100%' : `${width / scale}px`;
      const cssHeight = callerFitsCanvas ? '100%' : `${height / scale}px`;
      this.canvas.style.width = cssWidth;
      this.canvas.style.height = cssHeight;
      if (this.cursorEl) {
        this.cursorEl.style.width = cssWidth;
        this.cursorEl.style.height = cssHeight;
      }
    }
  }

  private clearContainerSizing(): void {
    if (!this.savedContainerSizing) return;
    // Restore only styles still owned by this lock. A caller may already have
    // installed a new fitted layout before switching to explicit captureSize.
    for (const key of CONTAINER_SIZING) {
      if (this.container.style[key] === this.appliedContainerSizing?.[key]) {
        this.container.style[key] = this.savedContainerSizing[key];
      }
    }
    this.savedContainerSizing = null;
    this.appliedContainerSizing = null;
  }

  private computeScale(): number {
    if (this.captureScale !== undefined) return this.captureScale;
    if (!this.hiDpi) {
      return 1;
    }
    const ratio = this.getDevicePixelRatio();
    return Number.isFinite(ratio) && ratio > 0 ? Math.max(1, Math.min(3, ratio)) : 1;
  }

  private applyScaleChange(): void {
    const scale = this.computeScale();
    if (scale === this.lastScale) return;
    this.lastScale = scale;
    if (this.resolutionLocked) {
      this.applyCanvasCssSize(this.canvas.width, this.canvas.height);
      this.applyLockedContainerSize(this.canvas.width, this.canvas.height);
    } else if (this.captureSize) {
      this.applyCanvasCssSize(this.canvas.width, this.canvas.height);
    } else {
      this.queueResize();
    }
    this.onDisplayStateChange?.();
  }

  private stopWatchingDevicePixelRatio(): void {
    this.dprQuery?.removeEventListener('change', this.onDprChange);
    this.dprQuery = null;
  }

  private watchDevicePixelRatio(): void {
    this.stopWatchingDevicePixelRatio();
    if (this.destroyed || !this.hiDpi || this.captureScale !== undefined || !this.matchMedia) return;
    const ratio = this.getDevicePixelRatio();
    this.dprQuery = this.matchMedia(`(resolution: ${Number.isFinite(ratio) && ratio > 0 ? ratio : 1}dppx)`);
    this.dprQuery.addEventListener('change', this.onDprChange);
  }

  private getResizeSource(fallback?: { width: number; height: number }): { width: number; height: number } {
    if (this.resizeSource === 'container') {
      if (fallback && fallback.width > 0 && fallback.height > 0) return fallback;
      const containerRect = this.container.getBoundingClientRect();
      if (containerRect.width > 0 && containerRect.height > 0) return containerRect;
      return this.canvas.getBoundingClientRect();
    }

    const canvasRect = this.canvas.getBoundingClientRect();
    if (canvasRect.width > 0 && canvasRect.height > 0) return canvasRect;
    if (fallback && fallback.width > 0 && fallback.height > 0) return fallback;
    return this.container.getBoundingClientRect();
  }

  private scaledDims(width: number, height: number): { width: number; height: number } {
    const scale = this.computeScale();
    return {
      width: Math.floor(width * scale / this.widthAlignment) * this.widthAlignment,
      height: Math.floor(height * scale / this.heightAlignment) * this.heightAlignment,
    };
  }
}
