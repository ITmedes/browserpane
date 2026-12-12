import { describe, expect, it, vi } from 'vitest';
import type { TileInfo } from '../nal.js';
import { SessionVideoDisplayRuntime } from '../session-video-display-runtime.js';

function createTileInfo(): TileInfo {
  return {
    tileX: 10,
    tileY: 20,
    tileW: 30,
    tileH: 40,
    screenW: 320,
    screenH: 180,
  };
}

function flushAnimationFrame(callback: FrameRequestCallback | null): void {
  if (!callback) {
    throw new Error('missing animation frame callback');
  }
  (callback as FrameRequestCallback)(0);
}

describe('SessionVideoDisplayRuntime', () => {
  describe.each(['webgl2', 'canvas2d'] as const)('reliable video-region lifetime (%s)', (backend) => {
    function setup() {
      let callback: FrameRequestCallback | null = null;
      let region: { x: number; y: number; w: number; h: number } | null = { x: 10, y: 20, w: 30, h: 40 };
      const draw = vi.fn();
      const upload = vi.fn();
      const runtime = new SessionVideoDisplayRuntime({
        canvas: { width: 320, height: 180 } as HTMLCanvasElement,
        ctx: backend === 'canvas2d' ? { drawImage: draw } as unknown as CanvasRenderingContext2D : null,
        glRenderer: backend === 'webgl2' ? { uploadVideoFrame: upload, drawCachedVideo: draw, drawCachedVideoCropped: draw } : null,
        getGridConfig: () => ({ tileSize: 64, cols: 5, rows: 3, screenW: 320, screenH: 180 }),
        getVideoRegion: () => region,
        createCanvas: () => ({ width: 0, height: 0, getContext: () => ({ drawImage: upload }) }) as unknown as HTMLCanvasElement,
        requestAnimationFrameFn: (next) => { callback = next; return 1; },
        now: () => 100,
      });
      runtime.start();
      return {
        runtime, draw, upload,
        flush: () => flushAnimationFrame(callback),
        setRegion: (next: typeof region) => { region = next; },
        frame: () => ({ close: vi.fn(), displayWidth: 30, displayHeight: 40 }) as unknown as VideoFrame,
      };
    }

    it('renders a matching active tile region', () => {
      const test = setup();
      const frame = test.frame();
      test.runtime.handleDecodedFrame(frame, createTileInfo());
      test.flush();
      expect(test.upload).toHaveBeenCalledOnce();
      expect(test.draw).toHaveBeenCalledOnce();
      expect(frame.close).toHaveBeenCalledOnce();
    });

    it('counts decoded output, superseding, commits and retirement separately', () => {
      const test = setup();
      const first = test.frame();
      const second = test.frame();
      test.runtime.handleDecodedFrame(first, createTileInfo());
      test.runtime.handleDecodedFrame(second, createTileInfo());
      test.flush();
      expect(first.close).toHaveBeenCalledOnce();
      expect(second.close).not.toHaveBeenCalled();
      test.flush();
      expect(second.close).toHaveBeenCalledOnce();
      expect(test.runtime.getPresentationStats()).toMatchObject({
        decodedOutputs: 2, supersededFrames: 0, textureCommits: 2, rejectedFrames: 0,
      });
      test.setRegion(null);
      test.runtime.markDirty();
      test.flush();
      test.runtime.handleDecodedFrame(test.frame(), createTileInfo());
      expect(test.runtime.getPresentationStats()).toMatchObject({
        decodedOutputs: 3, textureCommits: 2, rejectedFrames: 1, overlayClears: 1,
      });
      const copy = test.runtime.getPresentationStats();
      copy.textureCommits = 999;
      expect(test.runtime.getPresentationStats().textureCommits).toBe(2);
    });

    it('rejects a pre-resize frame even when its crop rectangle is unchanged', () => {
      const test = setup();
      const frame = test.frame();
      test.runtime.handleDecodedFrame(frame, { ...createTileInfo(), screenW: 640 });
      test.flush();
      expect(frame.close).toHaveBeenCalledOnce();
      expect(test.upload).not.toHaveBeenCalled();
      expect(test.draw).not.toHaveBeenCalled();
    });

    it.each([null, createTileInfo()])('closes late decoded frames after a lossless exit without upload (%s)', (tileInfo) => {
      const test = setup();
      test.setRegion(null);
      const frame = test.frame();
      test.runtime.handleDecodedFrame(frame, tileInfo);
      test.flush();
      expect(frame.close).toHaveBeenCalledOnce();
      expect(test.upload).not.toHaveBeenCalled();
      expect(test.draw).not.toHaveBeenCalled();
    });

    it('closes a pending frame when the region exits before the next RAF', () => {
      const test = setup();
      const frame = test.frame();
      test.runtime.handleDecodedFrame(frame, createTileInfo());
      test.setRegion(null);
      test.flush();
      expect(frame.close).toHaveBeenCalledOnce();
      expect(test.upload).not.toHaveBeenCalled();
      expect(test.draw).not.toHaveBeenCalled();
    });

    it('does not resurrect a cached tile after exit, repair and same-region re-entry', () => {
      const test = setup();
      test.runtime.handleDecodedFrame(test.frame(), createTileInfo());
      test.flush();
      test.draw.mockClear();
      test.setRegion(null);
      test.runtime.markDirty();
      test.flush();
      test.setRegion({ x: 10, y: 20, w: 30, h: 40 });
      test.runtime.markDirty();
      test.flush();
      expect(test.draw).not.toHaveBeenCalled();
      test.runtime.handleDecodedFrame(test.frame(), createTileInfo());
      test.flush();
      expect(test.draw).toHaveBeenCalledOnce();
    });

    it('rejects obsolete tile geometry at receive and again before upload', () => {
      const test = setup();
      const pending = test.frame();
      test.runtime.handleDecodedFrame(pending, createTileInfo());
      test.setRegion({ x: 20, y: 20, w: 30, h: 40 });
      test.flush();
      const late = test.frame();
      test.runtime.handleDecodedFrame(late, createTileInfo());
      test.flush();
      expect(pending.close).toHaveBeenCalledOnce();
      expect(late.close).toHaveBeenCalledOnce();
      expect(test.upload).not.toHaveBeenCalled();
      expect(test.draw).not.toHaveBeenCalled();
    });

    it('does not redraw a cached tile over the repaired old geometry', () => {
      const test = setup();
      test.runtime.handleDecodedFrame(test.frame(), createTileInfo());
      test.flush();
      test.draw.mockClear();
      test.setRegion({ x: 20, y: 20, w: 30, h: 40 });
      test.runtime.markDirty();
      test.flush();
      expect(test.draw).not.toHaveBeenCalled();
    });
  });

  it('uploads decoded frames to WebGL and redraws the cached tile region', () => {
    let rafCallback: FrameRequestCallback | null = null;
    const requestAnimationFrameFn = vi.fn((callback: FrameRequestCallback) => {
      rafCallback = callback;
      return 1;
    });
    const glRenderer = {
      uploadVideoFrame: vi.fn(),
      drawCachedVideo: vi.fn(() => true),
      drawCachedVideoCropped: vi.fn(() => true),
    };
    const frame = {
      close: vi.fn(),
      displayWidth: 320,
      displayHeight: 180,
    } as unknown as VideoFrame;
    const runtime = new SessionVideoDisplayRuntime({
      canvas: { width: 800, height: 600 } as HTMLCanvasElement,
      ctx: null,
      glRenderer,
      getGridConfig: () => null,
      getVideoRegion: () => null,
      requestAnimationFrameFn,
      now: () => 100,
    });

    runtime.start();
    runtime.handleDecodedFrame(frame, createTileInfo());
    flushAnimationFrame(rafCallback);

    expect(glRenderer.uploadVideoFrame).toHaveBeenCalledWith(frame);
    expect(frame.close).toHaveBeenCalledOnce();
    expect(glRenderer.drawCachedVideo).toHaveBeenCalledWith(10, 20, 30, 40);
  });

  it('buffers decoded frames on Canvas2D and redraws them full-screen without grid config', () => {
    let rafCallback: FrameRequestCallback | null = null;
    const requestAnimationFrameFn = vi.fn((callback: FrameRequestCallback) => {
      rafCallback = callback;
      return 1;
    });
    const videoBufferCtx = {
      drawImage: vi.fn(),
    };
    const videoBuffer = {
      width: 0,
      height: 0,
      getContext: vi.fn(() => videoBufferCtx),
    } as unknown as HTMLCanvasElement;
    const ctx = {
      drawImage: vi.fn(),
    } as unknown as CanvasRenderingContext2D;
    const frame = {
      close: vi.fn(),
      displayWidth: 640,
      displayHeight: 360,
    } as unknown as VideoFrame;
    const runtime = new SessionVideoDisplayRuntime({
      canvas: { width: 800, height: 600 } as HTMLCanvasElement,
      ctx,
      glRenderer: null,
      getGridConfig: () => null,
      getVideoRegion: () => null,
      createCanvas: () => videoBuffer,
      requestAnimationFrameFn,
      now: () => 100,
    });

    runtime.start();
    runtime.handleDecodedFrame(frame, null);
    flushAnimationFrame(rafCallback);

    expect(videoBuffer.width).toBe(640);
    expect(videoBuffer.height).toBe(360);
    expect(videoBufferCtx.drawImage).toHaveBeenCalledWith(frame, 0, 0);
    expect(ctx.drawImage).toHaveBeenCalledWith(videoBuffer, 0, 0, 800, 600);
    expect(frame.close).toHaveBeenCalledOnce();
  });

  it('redraws the configured video region on Canvas2D when grid config is active', () => {
    let rafCallback: FrameRequestCallback | null = null;
    const requestAnimationFrameFn = vi.fn((callback: FrameRequestCallback) => {
      rafCallback = callback;
      return 1;
    });
    const videoBufferCtx = {
      drawImage: vi.fn(),
    };
    const videoBuffer = {
      width: 0,
      height: 0,
      getContext: vi.fn(() => videoBufferCtx),
    } as unknown as HTMLCanvasElement;
    const ctx = {
      drawImage: vi.fn(),
    } as unknown as CanvasRenderingContext2D;
    const frame = {
      close: vi.fn(),
      displayWidth: 640,
      displayHeight: 360,
    } as unknown as VideoFrame;
    const runtime = new SessionVideoDisplayRuntime({
      canvas: { width: 800, height: 600 } as HTMLCanvasElement,
      ctx,
      glRenderer: null,
      getGridConfig: () => ({ tileSize: 64, cols: 1, rows: 1, screenW: 800, screenH: 600 }),
      getVideoRegion: () => ({ x: 100, y: 110, w: 120, h: 130 }),
      createCanvas: () => videoBuffer,
      requestAnimationFrameFn,
      now: () => 100,
    });

    runtime.start();
    runtime.handleDecodedFrame(frame, null);
    flushAnimationFrame(rafCallback);

    expect(ctx.drawImage).toHaveBeenCalledWith(
      videoBuffer,
      100, 110, 120, 130,
      100, 110, 120, 130,
    );
  });

  it('skips overlay redraw after the cached frame becomes stale', () => {
    let now = 100;
    let rafCallback: FrameRequestCallback | null = null;
    const requestAnimationFrameFn = vi.fn((callback: FrameRequestCallback) => {
      rafCallback = callback;
      return 1;
    });
    const glRenderer = {
      uploadVideoFrame: vi.fn(),
      drawCachedVideo: vi.fn(() => true),
      drawCachedVideoCropped: vi.fn(() => true),
    };
    const frame = {
      close: vi.fn(),
      displayWidth: 320,
      displayHeight: 180,
    } as unknown as VideoFrame;
    const runtime = new SessionVideoDisplayRuntime({
      canvas: { width: 800, height: 600 } as HTMLCanvasElement,
      ctx: null,
      glRenderer,
      getGridConfig: () => null,
      getVideoRegion: () => null,
      requestAnimationFrameFn,
      now: () => now,
      staleMs: 100,
    });

    runtime.start();
    runtime.handleDecodedFrame(frame, createTileInfo());
    flushAnimationFrame(rafCallback);
    glRenderer.drawCachedVideo.mockClear();

    now = 250;
    runtime.markDirty();
    flushAnimationFrame(rafCallback);

    expect(glRenderer.drawCachedVideo).not.toHaveBeenCalled();
  });

  it('retains a brief burst and closes every pending frame on reset', () => {
    let rafCallback: FrameRequestCallback | null = null;
    const requestAnimationFrameFn = vi.fn((callback: FrameRequestCallback) => {
      rafCallback = callback;
      return 1;
    });
    const glRenderer = {
      uploadVideoFrame: vi.fn(),
      drawCachedVideo: vi.fn(() => true),
      drawCachedVideoCropped: vi.fn(() => true),
    };
    const first = {
      close: vi.fn(),
      displayWidth: 320,
      displayHeight: 180,
    } as unknown as VideoFrame;
    const second = {
      close: vi.fn(),
      displayWidth: 320,
      displayHeight: 180,
    } as unknown as VideoFrame;
    const runtime = new SessionVideoDisplayRuntime({
      canvas: { width: 800, height: 600 } as HTMLCanvasElement,
      ctx: null,
      glRenderer,
      getGridConfig: () => null,
      getVideoRegion: () => null,
      requestAnimationFrameFn,
      now: () => 100,
    });

    runtime.start();
    runtime.handleDecodedFrame(first, createTileInfo());
    runtime.handleDecodedFrame(second, createTileInfo());
    expect(first.close).not.toHaveBeenCalled();

    runtime.clearVideoOverlay();
    flushAnimationFrame(rafCallback);

    expect(second.close).toHaveBeenCalledOnce();
    expect(first.close).toHaveBeenCalledOnce();
    expect(glRenderer.uploadVideoFrame).not.toHaveBeenCalled();
    expect(glRenderer.drawCachedVideo).not.toHaveBeenCalled();
  });

  it('binds the default requestAnimationFrame receiver for browser globals', () => {
    const originalRequestAnimationFrame = window.requestAnimationFrame;
    let capturedCallback: FrameRequestCallback | null = null;
    window.requestAnimationFrame = function (callback: FrameRequestCallback): number {
      if (this !== window) {
        throw new TypeError('Illegal invocation');
      }
      capturedCallback = callback;
      return 1;
    };

    try {
      const runtime = new SessionVideoDisplayRuntime({
        canvas: { width: 800, height: 600 } as HTMLCanvasElement,
        ctx: null,
        glRenderer: {
          uploadVideoFrame: vi.fn(),
          drawCachedVideo: vi.fn(() => true),
          drawCachedVideoCropped: vi.fn(() => true),
        },
        getGridConfig: () => null,
        getVideoRegion: () => null,
      });

      expect(() => runtime.start()).not.toThrow();
      expect(capturedCallback).not.toBeNull();
    } finally {
      window.requestAnimationFrame = originalRequestAnimationFrame;
    }
  });
});
