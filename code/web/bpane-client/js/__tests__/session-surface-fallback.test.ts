import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SessionSurfaceRuntime } from '../session-surface-runtime.js';
import { installCanvasGetContextMock } from './canvas-test-helpers.js';

describe('SessionSurfaceRuntime drawable fallback', () => {
  let contextSpy: ReturnType<typeof installCanvasGetContextMock>;
  const observer = { observe: vi.fn(), disconnect: vi.fn() };

  beforeEach(() => {
    contextSpy = installCanvasGetContextMock();
    vi.stubGlobal('ResizeObserver', vi.fn(function () { return observer; }));
    observer.observe.mockClear();
  });
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

  function input() {
    const container = document.createElement('div');
    container.style.position = 'absolute';
    container.innerHTML = '<span>Existing content</span>';
    return { container, hiDpi: false, onTileCacheMiss: vi.fn(),
      sendResizeRequest: vi.fn(), setRemoteSize: vi.fn(),
      tileCompositor: { setContext: vi.fn(), setWebGLRenderer: vi.fn(),
        setCacheMissHandler: vi.fn(), setVideoRegionChangeHandler: vi.fn(),
        getGridConfig: vi.fn(() => null), getVideoRegion: vi.fn(() => null) } };
  }

  it.each(['rejected', 'throws'] as const)('replaces a context-committed WebGL canvas when selection %s', failure => {
    const args = input();
    const original = contextSpy.getMockImplementation()!;
    let rejected: HTMLCanvasElement;
    contextSpy.mockImplementation(function (this: HTMLCanvasElement, ...parameters: Parameters<typeof original>) {
      if (this === rejected) return null;
      return original.apply(this, parameters);
    });
    const runtime = new SessionSurfaceRuntime({ ...args, createWebGLRenderer: canvas => {
      rejected = canvas;
      if (failure === 'throws') throw new Error('Shader initialization failed');
      return { renderer: null, diagnostics: { backend: 'canvas2d', renderer: 'SwiftShader',
        vendor: 'test', software: true, reason: 'software-renderer' } };
    } });
    const finalCanvas = runtime.getCanvas();
    expect(finalCanvas).not.toBe(rejected!);
    expect(rejected!.isConnected).toBe(false);
    expect(args.container.querySelectorAll('canvas')).toHaveLength(2);
    expect(args.container.querySelector('canvas')).toBe(finalCanvas);
    expect(finalCanvas.tabIndex).toBe(0);
    expect(finalCanvas.style.cursor).toBe('none');
    expect(args.tileCompositor.setContext).toHaveBeenCalledOnce();
    expect(args.tileCompositor.setWebGLRenderer).not.toHaveBeenCalled();
    expect(runtime.getRenderDiagnostics().reason).toBe(failure === 'throws'
      ? 'initialization-failed' : 'software-renderer');
    runtime.destroy();
    expect(args.container.innerHTML).toBe('<span>Existing content</span>');
    expect(args.container.style.position).toBe('absolute');
  });

  it.each(['auto', 'canvas2d'] as const)('fails cleanly when %s has no drawable context', renderBackend => {
    const args = input();
    contextSpy.mockImplementation(() => null);
    expect(() => new SessionSurfaceRuntime({ ...args, renderBackend,
      createWebGLRenderer: () => ({ renderer: null, diagnostics: {
        backend: 'canvas2d', renderer: null, vendor: null, software: false, reason: 'unsupported',
      } }),
    })).toThrow('Canvas2D rendering context unavailable');
    expect(args.container.innerHTML).toBe('<span>Existing content</span>');
    expect(args.container.style.position).toBe('absolute');
    expect(observer.observe).not.toHaveBeenCalled();
    expect(args.tileCompositor.setContext).not.toHaveBeenCalled();
    expect(args.tileCompositor.setCacheMissHandler).not.toHaveBeenCalled();
  });
});
