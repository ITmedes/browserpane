import { resolveScrollCopyRect, type ScrollCopyRectInput } from './scroll-copy-rect.js';

export type WebGLScrollCopyArgs = ScrollCopyRectInput;

export class WebGLScrollCopyRenderer {
  private scrollFramebuffer: WebGLFramebuffer | null = null;
  private scrollTexture: WebGLTexture | null = null;
  private textureWidth = 0;
  private textureHeight = 0;

  constructor(private readonly gl: WebGL2RenderingContext) {}

  scrollCopy(args: WebGLScrollCopyArgs): void {
    const rect = resolveScrollCopyRect(args);
    if (!rect) return;
    this.ensureResources(args.canvasWidth, args.canvasHeight);

    const gl = this.gl;
    const { sourceX, sourceY, destinationX, destinationY, width, height } = rect;
    const sourceBottom = args.canvasHeight - (sourceY + height);
    const sourceTop = args.canvasHeight - sourceY;
    const destinationBottom = args.canvasHeight - (destinationY + height);
    const destinationTop = args.canvasHeight - destinationY;

    try {
      gl.bindFramebuffer(gl.READ_FRAMEBUFFER, null);
      gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, this.scrollFramebuffer);
      // Retain only pixels that survive the scroll, not the exposed region
      // that the following lossless tile commands will overwrite.
      gl.blitFramebuffer(
        sourceX, sourceBottom, sourceX + width, sourceTop,
        sourceX, sourceBottom, sourceX + width, sourceTop,
        gl.COLOR_BUFFER_BIT, gl.NEAREST,
      );
      gl.bindFramebuffer(gl.READ_FRAMEBUFFER, this.scrollFramebuffer);
      gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, null);
      gl.blitFramebuffer(
        sourceX, sourceBottom, sourceX + width, sourceTop,
        destinationX, destinationBottom, destinationX + width, destinationTop,
        gl.COLOR_BUFFER_BIT, gl.NEAREST,
      );
    } finally {
      gl.bindFramebuffer(gl.READ_FRAMEBUFFER, null);
      gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, null);
    }
  }

  destroy(): void {
    if (this.scrollFramebuffer) this.gl.deleteFramebuffer(this.scrollFramebuffer);
    if (this.scrollTexture) this.gl.deleteTexture(this.scrollTexture);
    this.scrollFramebuffer = null;
    this.scrollTexture = null;
    this.textureWidth = 0;
    this.textureHeight = 0;
  }

  private ensureResources(width: number, height: number): void {
    if (this.scrollTexture && this.scrollFramebuffer
      && this.textureWidth === width && this.textureHeight === height) return;

    const gl = this.gl;
    this.destroy();
    try {
      this.scrollTexture = gl.createTexture();
      if (!this.scrollTexture) throw new Error('Cannot allocate scroll-copy texture');
      gl.bindTexture(gl.TEXTURE_2D, this.scrollTexture);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);

      this.scrollFramebuffer = gl.createFramebuffer();
      if (!this.scrollFramebuffer) throw new Error('Cannot allocate scroll-copy framebuffer');
      gl.bindFramebuffer(gl.FRAMEBUFFER, this.scrollFramebuffer);
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this.scrollTexture, 0);
      // Allocation/attachment failures normally set a GL error, not a JS
      // exception. Validate once per allocation, never poll GL per tile.
      if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) {
        throw new Error('Incomplete scroll-copy framebuffer');
      }
      this.textureWidth = width;
      this.textureHeight = height;
    } catch (error) {
      this.destroy();
      throw error; // Existing fatal-render recovery requests a clean snapshot.
    } finally {
      gl.bindTexture(gl.TEXTURE_2D, null);
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    }
  }
}
