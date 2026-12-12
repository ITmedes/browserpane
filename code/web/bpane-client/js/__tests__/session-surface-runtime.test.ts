import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from 'vitest';
import { SessionSurfaceRuntime } from '../session-surface-runtime.js';
import { installCanvasGetContextMock } from './canvas-test-helpers.js';

function createContainer(): HTMLDivElement {
  const container = document.createElement('div');
  Object.defineProperty(container, 'clientWidth', { value: 800 });
  Object.defineProperty(container, 'clientHeight', { value: 600 });
  container.getBoundingClientRect = () => ({
    width: 800,
    height: 600,
    top: 0,
    left: 0,
    right: 800,
    bottom: 600,
    x: 0,
    y: 0,
    toJSON: () => {},
  });
  return container;
}

function createTileCompositor() {
  return {
    setContext: vi.fn(),
    setWebGLRenderer: vi.fn(),
    setCacheMissHandler: vi.fn(),
    setVideoRegionChangeHandler: vi.fn(),
    getGridConfig: vi.fn(() => null),
    getVideoRegion: vi.fn(() => null),
  };
}

describe('SessionSurfaceRuntime', () => {
  let observe: Mock<ResizeObserver['observe']>;
  let disconnect: Mock<ResizeObserver['disconnect']>;
  let canvasGetContextSpy: ReturnType<typeof installCanvasGetContextMock>;

  beforeEach(() => {
    observe = vi.fn();
    disconnect = vi.fn();
    canvasGetContextSpy = installCanvasGetContextMock();
    (globalThis as any).ResizeObserver = vi.fn(function () { return {
      observe,
      disconnect,
    }; });
    (globalThis as any).requestAnimationFrame = vi.fn(() => 1);
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('mounts the canvas surface, cursor overlay, and forced Canvas2D renderer state', () => {
    const container = createContainer();
    const tileCompositor = createTileCompositor();

    const runtime = new SessionSurfaceRuntime({
      container,
      tileCompositor,
      hiDpi: false,
      renderBackend: 'canvas2d',
      onTileCacheMiss: vi.fn(),
      sendResizeRequest: vi.fn(),
      setRemoteSize: vi.fn(),
    });

    runtime.start();

    const canvases = container.querySelectorAll('canvas');
    expect(canvases).toHaveLength(2);
    expect(runtime.getCanvas()).toBe(canvases[0]);
    expect(canvases[0].style.width).toBe('100%');
    expect(canvases[0].style.height).toBe('100%');
    expect(canvases[0].style.cursor).toBe('none');
    expect(canvases[1].style.position).toBe('absolute');
    expect(container.style.position).toBe('relative');
    expect(runtime.getCanvas().width).toBe(800);
    expect(runtime.getCanvas().height).toBe(600);
    expect(tileCompositor.setContext).toHaveBeenCalledOnce();
    expect(tileCompositor.setCacheMissHandler).toHaveBeenCalledWith(expect.any(Function));
    expect(observe).toHaveBeenCalledWith(container);
    expect(runtime.getRenderDiagnostics()).toEqual({
      backend: 'canvas2d',
      renderer: null,
      vendor: null,
      software: false,
      reason: 'forced-canvas2d',
    });
    expect(canvasGetContextSpy.mock.calls.some(([contextId]) => contextId === 'webgl2')).toBe(false);
  });

  it('tears down observers, compositor hooks, and mounted canvases on destroy', () => {
    const container = createContainer();
    container.style.position = 'absolute';
    const tileCompositor = createTileCompositor();
    const runtime = new SessionSurfaceRuntime({
      container,
      tileCompositor,
      hiDpi: false,
      renderBackend: 'canvas2d',
      onTileCacheMiss: vi.fn(),
      sendResizeRequest: vi.fn(),
      setRemoteSize: vi.fn(),
    });

    runtime.destroy();

    expect(disconnect).toHaveBeenCalledOnce();
    expect(container.querySelectorAll('canvas')).toHaveLength(0);
    expect(container.style.position).toBe('absolute');
    expect(tileCompositor.setCacheMissHandler).toHaveBeenLastCalledWith(null);
    expect(tileCompositor.setVideoRegionChangeHandler).toHaveBeenLastCalledWith(null);
    expect(tileCompositor.setWebGLRenderer).toHaveBeenCalledWith(null);
  });

  it('preserves a positioned host container while mounting the cursor overlay', () => {
    const container = createContainer();
    container.style.position = 'absolute';
    const tileCompositor = createTileCompositor();

    const runtime = new SessionSurfaceRuntime({
      container,
      tileCompositor,
      hiDpi: false,
      renderBackend: 'canvas2d',
      onTileCacheMiss: vi.fn(),
      sendResizeRequest: vi.fn(),
      setRemoteSize: vi.fn(),
    });

    expect(container.style.position).toBe('absolute');
    expect(container.querySelectorAll('canvas')).toHaveLength(2);

    runtime.destroy();
    expect(container.style.position).toBe('absolute');
  });

  it('retires pending video immediately on applied region transitions, even between RAFs', () => {
    const tileCompositor = createTileCompositor();
    const runtime = new SessionSurfaceRuntime({
      container: createContainer(), tileCompositor, hiDpi: false,
      renderBackend: 'canvas2d', onTileCacheMiss: vi.fn(),
      sendResizeRequest: vi.fn(), setRemoteSize: vi.fn(),
    });
    const frame = { close: vi.fn(), displayWidth: 320, displayHeight: 180 } as unknown as VideoFrame;
    runtime.handleDecodedFrame(frame, null);
    const onRegionChange = tileCompositor.setVideoRegionChangeHandler.mock.calls[0][0];
    onRegionChange();
    onRegionChange();
    expect(frame.close).toHaveBeenCalledOnce();
    runtime.destroy();
    expect(frame.close).toHaveBeenCalledOnce();
  });

  it('reports WebGL context loss for fresh-snapshot reconnect and removes the listener on destroy', () => {
    const onRenderError = vi.fn();
    const renderer = { resize: vi.fn(), destroy: vi.fn() };
    const runtime = new SessionSurfaceRuntime({
      container: createContainer(), tileCompositor: createTileCompositor(), hiDpi: false,
      onTileCacheMiss: vi.fn(), sendResizeRequest: vi.fn(), setRemoteSize: vi.fn(), onRenderError,
      createWebGLRenderer: () => ({
        renderer: renderer as any,
        diagnostics: { backend: 'webgl2', renderer: 'hardware', vendor: 'test', software: false, reason: 'hardware-accelerated' },
      }),
    });
    const canvas = runtime.getCanvas();
    canvas.dispatchEvent(new Event('webglcontextlost'));
    expect(onRenderError).toHaveBeenCalledWith(expect.objectContaining({ message: 'WebGL rendering context lost' }));
    runtime.destroy();
    canvas.dispatchEvent(new Event('webglcontextlost'));
    expect(onRenderError).toHaveBeenCalledOnce();
    expect(renderer.destroy).toHaveBeenCalledOnce();
  });

  it('preserves fractional observed CSS dimensions until physical capture alignment', async () => {
    vi.useFakeTimers();
    vi.stubGlobal('devicePixelRatio', 1.5);
    const container = createContainer();
    const originalRect = container.getBoundingClientRect();
    container.getBoundingClientRect = () => ({ ...originalRect, width: 1365.5, height: 769.5 });
    let observerCallback: ResizeObserverCallback;
    const sendResizeRequest = vi.fn();
    const runtime = new SessionSurfaceRuntime({
      container, tileCompositor: createTileCompositor(), hiDpi: true,
      resizeSource: 'container', resizeAlignment: { width: 8, height: 2 },
      renderBackend: 'canvas2d', onTileCacheMiss: vi.fn(), sendResizeRequest,
      setRemoteSize: vi.fn(), createResizeObserver: callback => {
        observerCallback = callback;
        return { observe, disconnect };
      },
    });
    try {
      expect([runtime.getCanvas().width, runtime.getCanvas().height]).toEqual([2048, 1154]);
      observerCallback!([{ contentRect: container.getBoundingClientRect() } as ResizeObserverEntry], {} as ResizeObserver);
      await vi.advanceTimersByTimeAsync(150);
      expect(sendResizeRequest.mock.calls).toEqual([[2048, 1154]]);
      expect([runtime.getCanvas().width, runtime.getCanvas().height]).toEqual([2048, 1154]);
    } finally {
      runtime.destroy();
      vi.useRealTimers();
      vi.unstubAllGlobals();
    }
  });
});
