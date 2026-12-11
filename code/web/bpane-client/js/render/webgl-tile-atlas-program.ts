import { compileShader, linkProgram } from './webgl-tile-program.js';

/** Integers per queued draw: x, y, w, h on the canvas, then the slot's x, y in the atlas. */
export const ATLAS_INTS_PER_DRAW = 6;

// Integer texel fetches at high precision: exact for any atlas size, unlike
// normalized coordinates interpolated at mediump.
const VERTEX_SHADER_SRC = `#version 300 es
precision highp float;
precision highp int;
in vec2 a_unit;
in ivec4 a_dst;  // x, y, w, h in canvas pixels, origin top-left
in ivec2 a_src;  // slot origin in the atlas
uniform vec2 u_resolution;
out vec2 v_local;
flat out ivec4 v_src; // first and last texel of the tile
void main() {
  vec2 size = vec2(a_dst.zw);
  vec2 pos = vec2(a_dst.xy) + a_unit * size;
  vec2 clip = (pos / u_resolution) * 2.0 - 1.0;
  clip.y = -clip.y;
  gl_Position = vec4(clip, 0.0, 1.0);
  v_local = a_unit * size;
  v_src = ivec4(a_src, a_src + a_dst.zw - 1);
}
`;

const FRAGMENT_SHADER_SRC = `#version 300 es
precision highp float;
precision highp int;
in vec2 v_local;
flat in ivec4 v_src;
uniform highp sampler2D u_atlas;
out vec4 fragColor;
void main() {
  fragColor = texelFetch(u_atlas, min(v_src.xy + ivec2(v_local), v_src.zw), 0);
}
`;

export type WebGLTileAtlasProgram = {
  program: WebGLProgram;
  vao: WebGLVertexArrayObject;
  unitBuffer: WebGLBuffer;
  instanceBuffer: WebGLBuffer;
  uResolution: WebGLUniformLocation | null;
};

/** Throws where the context cannot compile it or lacks integer/instanced attributes. */
export function createWebGLTileAtlasProgram(gl: WebGL2RenderingContext): WebGLTileAtlasProgram {
  const vertexShader = compileShader(gl, gl.VERTEX_SHADER, VERTEX_SHADER_SRC);
  let program: WebGLProgram;
  try {
    const fragmentShader = compileShader(gl, gl.FRAGMENT_SHADER, FRAGMENT_SHADER_SRC);
    try {
      program = linkProgram(gl, vertexShader, fragmentShader);
    } finally {
      gl.deleteShader(fragmentShader);
    }
  } finally {
    gl.deleteShader(vertexShader);
  }

  let vao: WebGLVertexArrayObject | null = null;
  let unitBuffer: WebGLBuffer | null = null;
  let instanceBuffer: WebGLBuffer | null = null;
  try {
    gl.useProgram(program);
    const uResolution = gl.getUniformLocation(program, 'u_resolution');
    gl.uniform1i(gl.getUniformLocation(program, 'u_atlas'), 0);
    vao = gl.createVertexArray();
    unitBuffer = gl.createBuffer();
    instanceBuffer = gl.createBuffer();
    if (!vao || !unitBuffer || !instanceBuffer) throw new Error('Tile atlas buffers unavailable');
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, unitBuffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([0, 0, 1, 0, 0, 1, 0, 1, 1, 0, 1, 1]), gl.STATIC_DRAW);
    const aUnit = gl.getAttribLocation(program, 'a_unit');
    gl.enableVertexAttribArray(aUnit);
    gl.vertexAttribPointer(aUnit, 2, gl.FLOAT, false, 0, 0);
    gl.bindBuffer(gl.ARRAY_BUFFER, instanceBuffer);
    const stride = ATLAS_INTS_PER_DRAW * 4;
    const aDst = gl.getAttribLocation(program, 'a_dst');
    gl.enableVertexAttribArray(aDst);
    gl.vertexAttribIPointer(aDst, 4, gl.INT, stride, 0);
    gl.vertexAttribDivisor(aDst, 1);
    const aSrc = gl.getAttribLocation(program, 'a_src');
    gl.enableVertexAttribArray(aSrc);
    gl.vertexAttribIPointer(aSrc, 2, gl.INT, stride, 16);
    gl.vertexAttribDivisor(aSrc, 1);
    gl.bindVertexArray(null);
    gl.bindBuffer(gl.ARRAY_BUFFER, null);
    return { program, vao, unitBuffer, instanceBuffer, uResolution };
  } catch (error) {
    if (instanceBuffer) gl.deleteBuffer(instanceBuffer);
    if (unitBuffer) gl.deleteBuffer(unitBuffer);
    if (vao) gl.deleteVertexArray(vao);
    gl.deleteProgram(program);
    throw error;
  }
}

export function deleteWebGLTileAtlasProgram(gl: WebGL2RenderingContext, atlasProgram: WebGLTileAtlasProgram): void {
  gl.deleteBuffer(atlasProgram.unitBuffer);
  gl.deleteBuffer(atlasProgram.instanceBuffer);
  gl.deleteVertexArray(atlasProgram.vao);
  gl.deleteProgram(atlasProgram.program);
}
