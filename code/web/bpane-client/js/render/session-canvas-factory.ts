import type {
  WebGLRendererCreationResult,
  WebGLRendererDiagnostics,
  WebGLTileRenderer,
} from '../webgl-compositor.js';

type DrawableSessionCanvas = {
  canvas: HTMLCanvasElement;
  ctx: CanvasRenderingContext2D | null;
  renderer: WebGLTileRenderer | null;
  diagnostics: WebGLRendererDiagnostics;
};

/** Select a drawable canvas before any mounted surface holds a reference to it. */
export class SessionCanvasFactory {
  static create(input: {
    document: Document;
    renderBackend: 'auto' | 'canvas2d' | 'webgl2';
    createWebGLRenderer: (canvas: HTMLCanvasElement) => WebGLRendererCreationResult;
  }): DrawableSessionCanvas {
    let canvas = input.document.createElement('canvas');
    let renderer: WebGLTileRenderer | null = null;
    let diagnostics: WebGLRendererDiagnostics = {
      backend: 'canvas2d', renderer: null, vendor: null, software: false,
      reason: 'forced-canvas2d',
    };
    if (input.renderBackend !== 'canvas2d') {
      try {
        const selected = input.createWebGLRenderer(canvas);
        renderer = selected.renderer;
        diagnostics = selected.diagnostics;
      } catch {
        diagnostics = { ...diagnostics, reason: 'initialization-failed' };
      }
      if (!renderer) {
        // Creating WebGL permanently commits a canvas's context type, even
        // after loseContext(). Never reuse a rejected/partially initialized
        // WebGL canvas for the Canvas2D fallback.
        SessionCanvasFactory.releaseContext(canvas);
        canvas = input.document.createElement('canvas');
      }
    }
    if (renderer) return { canvas, ctx: null, renderer, diagnostics };
    const ctx = canvas.getContext('2d', { alpha: false, desynchronized: true });
    // Nothing has been mounted or wired yet. Fail explicitly, without orphan
    // canvases/listeners or a connected session that silently drops all tiles.
    if (!ctx) throw new Error('Canvas2D rendering context unavailable');
    return { canvas, ctx, renderer: null, diagnostics };
  }

  private static releaseContext(canvas: HTMLCanvasElement): void {
    try {
      canvas.getContext('webgl2')?.getExtension('WEBGL_lose_context')?.loseContext();
    } catch {
      // A failed driver must not prevent fallback on an independent canvas.
    }
  }
}
