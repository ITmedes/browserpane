import { resolveScrollCopyRect } from './scroll-copy-rect.js';

export type CanvasScrollCopyRequest = {
  ctx: CanvasRenderingContext2D;
  dx: number;
  dy: number;
  regionTop: number;
  regionBottom: number;
  regionRight: number;
  screenW: number;
  screenH: number;
};

type ScratchCanvasFactory = () => HTMLCanvasElement;

export class CanvasScrollCopyRenderer {
  private scratchCanvas: HTMLCanvasElement | null = null;
  private scratchContext: CanvasRenderingContext2D | null = null;
  private readonly scratchCanvasFactory: ScratchCanvasFactory;

  constructor(scratchCanvasFactory: ScratchCanvasFactory = () => document.createElement('canvas')) {
    this.scratchCanvasFactory = scratchCanvasFactory;
  }

  reset(): void {
    this.scratchCanvas = null;
    this.scratchContext = null;
  }

  apply(request: CanvasScrollCopyRequest): boolean {
    const {
      ctx,
      dx,
      dy,
      regionTop,
      regionBottom,
      regionRight,
      screenW,
      screenH,
    } = request;
    const canvas = ctx.canvas as HTMLCanvasElement;
    const rect = resolveScrollCopyRect({ canvasWidth: canvas.width, canvasHeight: canvas.height,
      dx, dy, regionTop, regionBottom, regionRight, screenW, screenH });
    if (!rect) return false;
    const { sourceX, sourceY, destinationX, destinationY, width, height } = rect;

    if (this.ensureScratchCanvas(canvas.width, canvas.height) && this.scratchCanvas && this.scratchContext) {
      // Only the surviving intersection is read or cleared. Exposed pixels
      // are supplied by the batch's repair tiles, never by a stale scratch area.
      this.scratchContext.clearRect(0, 0, width, height);
      this.scratchContext.drawImage(canvas, sourceX, sourceY, width, height, 0, 0, width, height);
      ctx.drawImage(this.scratchCanvas, 0, 0, width, height, destinationX, destinationY, width, height);
      return true;
    }

    // Canvas drawImage snapshots an overlapping same-canvas source. Preserve
    // regional scroll correctness even when a scratch context cannot be made.
    ctx.drawImage(canvas, sourceX, sourceY, width, height, destinationX, destinationY, width, height);
    return true;
  }

  private ensureScratchCanvas(width: number, height: number): boolean {
    if (!this.scratchCanvas || this.scratchCanvas.width !== width || this.scratchCanvas.height !== height) {
      const scratchCanvas = this.scratchCanvasFactory();
      scratchCanvas.width = width;
      scratchCanvas.height = height;
      const scratchContext = scratchCanvas.getContext('2d');

      if (!scratchContext) {
        this.scratchCanvas = null;
        this.scratchContext = null;
        return false;
      }

      this.scratchCanvas = scratchCanvas;
      this.scratchContext = scratchContext;
    }

    return this.scratchCanvas !== null && this.scratchContext !== null;
  }
}
