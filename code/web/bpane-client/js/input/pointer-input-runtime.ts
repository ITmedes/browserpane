import { createScrollState, normalizeScroll, type ScrollState } from '../input-map.js';

const INPUT_THROTTLE_MS = 16;

export interface PointerInputRuntimeInput {
  canvas: HTMLCanvasElement;
  drawCursor: (shape: null, x: number, y: number) => void;
  getRemoteDims: () => { width: number; height: number };
  sendMouseMove: (x: number, y: number) => void;
  sendMouseButton: (button: number, down: boolean, x: number, y: number) => void;
  sendScroll: (dx: number, dy: number) => void;
  now?: () => number;
}

export interface PointerInputBindingInput {
  signal: AbortSignal;
  focusKeyboardTarget: () => void;
}

export class PointerInputRuntime {
  private readonly canvas: HTMLCanvasElement;
  private readonly drawCursor: (shape: null, x: number, y: number) => void;
  private readonly getRemoteDims: () => { width: number; height: number };
  private readonly sendMouseMoveFn: (x: number, y: number) => void;
  private readonly sendMouseButtonFn: (button: number, down: boolean, x: number, y: number) => void;
  private readonly sendScrollFn: (dx: number, dy: number) => void;
  private readonly now: () => number;

  private lastMouseSendTime = 0;
  private scrollState: ScrollState = createScrollState();
  private drag: { id: number; button: number; x: number; y: number } | undefined;
  private pendingMove: { x: number; y: number } | undefined;
  private moveTimer: ReturnType<typeof setTimeout> | undefined;

  constructor(input: PointerInputRuntimeInput) {
    this.canvas = input.canvas;
    this.drawCursor = input.drawCursor;
    this.getRemoteDims = input.getRemoteDims;
    this.sendMouseMoveFn = input.sendMouseMove;
    this.sendMouseButtonFn = input.sendMouseButton;
    this.sendScrollFn = input.sendScroll;
    this.now = input.now ?? (() => performance.now());
  }

  bind(input: PointerInputBindingInput): void {
    if (input.signal.aborted) return;
    this.canvas.addEventListener('pointermove', (event: PointerEvent) => {
      this.movePointer(event);
    }, { signal: input.signal });

    this.canvas.addEventListener('pointerdown', (event: PointerEvent) => {
      event.preventDefault();
      if (this.drag) return; // One owned pointer; unrelated touches cannot retarget a drag.
      this.cancelPendingMove();
      const { x, y } = this.resolveCanvasPoint(event.clientX, event.clientY);
      this.drag = { id: event.pointerId, button: event.button, x, y };
      this.sendMouseButtonFn(event.button, true, x, y);
      try { this.canvas.setPointerCapture?.(event.pointerId); }
      catch (error) { if (!(error instanceof DOMException)) throw error; }
    }, { signal: input.signal });

    const pointerUp = (event: PointerEvent): void => {
      if (!this.drag || event.pointerId !== this.drag.id) return;
      event.preventDefault();
      this.releaseDrag(this.resolveCanvasPoint(event.clientX, event.clientY));
    };
    this.canvas.addEventListener('pointerup', pointerUp, { signal: input.signal });
    // Fallback for unavailable/lost native capture; observe only our active pointer.
    const document = this.canvas.ownerDocument;
    document.addEventListener('pointerup', pointerUp, { capture: true, signal: input.signal });
    document.addEventListener('pointermove', event => {
      if (this.drag && this.drag.id === event.pointerId && event.target !== this.canvas) this.movePointer(event);
    }, { capture: true, signal: input.signal });
    for (const type of ['pointercancel', 'lostpointercapture'] as const) {
      this.canvas.addEventListener(type, event => {
        if (this.drag?.id === event.pointerId) this.releaseDrag();
      }, { signal: input.signal });
    }
    document.defaultView?.addEventListener('blur', () => this.releaseDrag(), { signal: input.signal });
    input.signal.addEventListener('abort', () => this.releaseDrag(), { once: true });

    this.canvas.addEventListener('wheel', (event: WheelEvent) => {
      event.preventDefault();
      const { dx, dy } = normalizeScroll(
        event.deltaX,
        event.deltaY,
        event.deltaMode,
        this.scrollState,
      );
      if (dx || dy) {
        this.cancelPendingMove(); // Wheel position supersedes any older hover/drag motion.
        const { x, y } = this.resolveCanvasPoint(event.clientX, event.clientY);
        this.drawCursor(null, x, y);
        this.sendMouseMoveFn(x, y);
        this.sendScrollFn(dx, dy);
      }
    }, { passive: false, signal: input.signal });

    this.canvas.addEventListener('contextmenu', (event) => {
      event.preventDefault();
    }, { signal: input.signal });

    this.canvas.addEventListener('click', () => {
      input.focusKeyboardTarget();
    }, { signal: input.signal });
  }

  reset(): void {
    this.releaseDrag();
    this.lastMouseSendTime = 0;
    this.scrollState = createScrollState();
  }

  private resolveCanvasPoint(clientX: number, clientY: number): { x: number; y: number } {
    const rect = this.canvas.getBoundingClientRect();
    const { width: targetWidth, height: targetHeight } = this.getRemoteDims();
    const scaleX = targetWidth / rect.width;
    const scaleY = targetHeight / rect.height;
    return {
      x: Math.max(0, Math.min(targetWidth - 1, Math.round((clientX - rect.left) * scaleX))),
      y: Math.max(0, Math.min(targetHeight - 1, Math.round((clientY - rect.top) * scaleY))),
    };
  }

  private movePointer(event: PointerEvent): void {
    if (this.drag && this.drag.id !== event.pointerId) return;
    const { x, y } = this.resolveCanvasPoint(event.clientX, event.clientY);
    if (this.drag) { this.drag.x = x; this.drag.y = y; }
    this.pendingMove = { x, y };
    const now = this.now();
    const wait = INPUT_THROTTLE_MS - (now - this.lastMouseSendTime);
    if (wait <= 0) this.sendPendingMove(now);
    else if (this.moveTimer === undefined) {
      // At most one timer and one latest position. Never strand the final event.
      this.moveTimer = setTimeout(() => this.sendPendingMove(), wait);
    }
  }

  private sendPendingMove(now = this.now()): void {
    const point = this.pendingMove;
    this.cancelPendingMove();
    if (!point) return;
    this.lastMouseSendTime = now;
    this.drawCursor(null, point.x, point.y);
    this.sendMouseMoveFn(point.x, point.y);
  }

  private cancelPendingMove(): void {
    if (this.moveTimer !== undefined) clearTimeout(this.moveTimer);
    this.moveTimer = undefined;
    this.pendingMove = undefined;
  }

  private releaseDrag(point?: { x: number; y: number }): void {
    this.cancelPendingMove(); // Up/cancel already carries the latest owned position.
    const drag = this.drag;
    if (!drag) return;
    this.drag = undefined; // Clear before releasing capture; lostcapture may be synchronous.
    this.sendMouseButtonFn(drag.button, false, point?.x ?? drag.x, point?.y ?? drag.y);
    try { this.canvas.releasePointerCapture?.(drag.id); }
    catch (error) { if (!(error instanceof DOMException)) throw error; }
  }
}
