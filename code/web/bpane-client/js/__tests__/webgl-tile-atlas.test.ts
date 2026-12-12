import { describe, expect, it } from 'vitest';
import { WebGLTileRenderer } from '../webgl-compositor.js';
import { WebGLTileAtlas } from '../render/webgl-tile-atlas.js';

type Call = [string, ...any[]];

/** A WebGL2 stand-in that records every call in order. */
function recordingGl(options: { maxTextureSize?: number; error?: number; missing?: string[]; failUploads?: number } = {}) {
  const calls: Call[] = [];
  const constants = new Map<string, number>();
  const constant = (name: string) => {
    if (name === 'NO_ERROR') return 0;
    if (!constants.has(name)) constants.set(name, 0x1000 + constants.size);
    return constants.get(name)!;
  };
  let nextId = 1;
  let failUploads = options.failUploads ?? 0;
  const handlers: Record<string, (...args: any[]) => unknown> = {
    getParameter: (param) => (param === constant('MAX_TEXTURE_SIZE') ? options.maxTextureSize ?? 16384 : null),
    getShaderParameter: () => true,
    getProgramParameter: () => true,
    getError: () => options.error ?? 0,
    getAttribLocation: (_program, name) => ['a_position', 'a_texCoord', 'a_unit', 'a_dst', 'a_src'].indexOf(name),
    getUniformLocation: (_program, name) => ({ name }),
    getExtension: () => null,
    checkFramebufferStatus: () => constant('FRAMEBUFFER_COMPLETE'),
    texSubImage2D: () => {
      if (failUploads > 0) { failUploads--; throw new Error('source detached'); }
    },
  };
  const canvas = document.createElement('canvas');
  const gl = new Proxy({}, {
    get(_target, prop) {
      if (prop === 'canvas') return canvas;
      if (typeof prop !== 'string') return undefined;
      if (/^[A-Z0-9_]+$/.test(prop)) return constant(prop);
      if (options.missing?.includes(prop)) return undefined;
      return (...args: unknown[]) => {
        calls.push([prop, ...args]);
        if (handlers[prop]) return handlers[prop](...args);
        return prop.startsWith('create') ? { id: nextId++ } : undefined;
      };
    },
  }) as WebGL2RenderingContext;
  const names = () => calls.map((call) => call[0]);
  /** Uploads and instanced draws in order: 'upload x,y' and 'draw <instances>'. */
  const sequence = () => calls
    .filter(([name]) => name === 'texSubImage2D' || name === 'drawArraysInstanced')
    .map((call) => (call[0] === 'texSubImage2D' ? `upload ${call[3]},${call[4]}` : `draw ${call[4]}`));
  return { gl, calls, names, sequence, constant };
}

function tile(width: number, height: number, seed: number): ImageData {
  return { width, height, data: new Uint8ClampedArray(width * height * 4).fill(seed) } as unknown as ImageData;
}

const frame = { displayWidth: 4, displayHeight: 4 } as unknown as VideoFrame;

describe('WebGLTileRenderer with a tile atlas', () => {
  it('uploads tiles into atlas slots and draws them with one instanced draw before the task ends', async () => {
    const { gl, calls, names, constant } = recordingGl();
    const renderer = new WebGLTileRenderer(gl);
    renderer.resize(128, 64);
    calls.length = 0;
    const a = tile(64, 64, 1), b = tile(64, 64, 2);
    renderer.drawTileImageData(0, 0, 64, 64, a);
    renderer.drawTileImageData(64, 0, 64, 64, b);
    renderer.drawTileImageData(64, 0, 64, 64, a);
    expect(names()).not.toContain('drawArraysInstanced');
    expect(names()).not.toContain('texImage2D');
    expect(names()).not.toContain('drawArrays');
    expect(calls.filter(([name]) => name === 'texSubImage2D').map((call) => call.slice(3, 5))).toEqual([[0, 0], [64, 0]]);

    await Promise.resolve();
    expect(calls.filter(([name]) => name === 'drawArraysInstanced')).toEqual([
      ['drawArraysInstanced', constant('TRIANGLES'), 0, 6, 3],
    ]);
    const instances = calls.find(([name, , data]) => name === 'bufferData' && data instanceof Int32Array)![2];
    expect(Array.from(instances)).toEqual([0, 0, 64, 64, 0, 0, 64, 0, 64, 64, 64, 0, 64, 0, 64, 64, 0, 0]);
    expect(calls.filter(([name]) => name === 'uniform2f').at(-1)!.slice(2)).toEqual([128, 64]);
    renderer.destroy();
  });

  const operations: [string, (renderer: WebGLTileRenderer) => void, string | null][] = [
    ['a fill', (r) => r.drawFill(0, 0, 1, 1, 0, 0, 0, 1), 'drawArrays'],
    ['a tile larger than a slot', (r) => r.drawTileImageData(0, 0, 65, 64, tile(65, 64, 3)), 'texImage2D'],
    ['a scaled tile', (r) => r.drawTileImageData(0, 0, 32, 32, tile(64, 64, 3)), 'texImage2D'],
    ['a tile at a fractional position', (r) => r.drawTileImageData(0.5, 0, 64, 64, tile(64, 64, 3)), 'texImage2D'],
    ['a video frame', (r) => r.drawVideoFrame(0, 0, 4, 4, frame), 'texImage2D'],
    ['the cached video', (r) => { r.uploadVideoFrame(frame); r.drawCachedVideo(0, 0, 4, 4); }, 'drawArrays'],
    ['a cropped cached video', (r) => { r.uploadVideoFrame(frame); r.drawCachedVideoCropped(0, 0, 2, 2, 0, 0, 4, 4); }, 'drawArrays'],
    ['a canvas source', (r) => r.drawTexImageSource(0, 0, 1, 1, document.createElement('canvas')), 'texImage2D'],
    ['a cropped source', (r) => r.drawTexImageSourceCropped(document.createElement('canvas'), 0, 0, 1, 1, 0, 0, 1, 1, 1, 1), 'texImage2D'],
    ['a scroll copy', (r) => r.scrollCopy(0, -32, 0, 64, 128, 128, 64), 'blitFramebuffer'],
    ['a clear', (r) => r.clear(), 'clear'],
    ['a resize', (r) => r.resize(256, 64), 'viewport'],
    ['a tile cache reset', (r) => r.clearTileCache(), null],
    ['destroy', (r) => r.destroy(), 'deleteProgram'],
    ['an explicit flush', (r) => r.flush(), null],
  ];

  it.each(operations)('issues queued tile draws before %s', (_label, operation, marker) => {
    const { gl, calls, names } = recordingGl();
    const renderer = new WebGLTileRenderer(gl);
    renderer.resize(128, 64);
    renderer.drawTileImageData(0, 0, 64, 64, tile(64, 64, 1));
    const before = calls.length;
    operation(renderer);
    const after = names().slice(before);
    const drawn = after.indexOf('drawArraysInstanced');
    expect(drawn).toBeGreaterThanOrEqual(0);
    if (marker) expect(after.indexOf(marker)).toBeGreaterThan(drawn);
    // Queued draws use the size they were queued for.
    expect(calls.slice(before).filter(([name]) => name === 'uniform2f')[0].slice(2)).toEqual([128, 64]);
  });

  it('flushes nothing after destroy, even from an already scheduled microtask', async () => {
    const { gl, calls, names } = recordingGl();
    const renderer = new WebGLTileRenderer(gl);
    renderer.resize(64, 64);
    renderer.drawTileImageData(0, 0, 64, 64, tile(64, 64, 1));
    renderer.destroy();
    const destroyed = calls.length;
    await Promise.resolve();
    expect(calls.length).toBe(destroyed);
    expect(names().filter((name) => name === 'drawArraysInstanced')).toHaveLength(1);
  });

  it.each([
    ['without integer instanced attributes', { missing: ['vertexAttribIPointer'] }],
    ['when the atlas texture cannot be allocated', { error: 0x0505 }],
    ['when the maximum texture size is too small', { maxTextureSize: 64 }],
  ])('keeps the per-tile texture path %s', (_label, options) => {
    const { gl, names } = recordingGl(options);
    const renderer = new WebGLTileRenderer(gl);
    renderer.resize(64, 64);
    renderer.drawTileImageData(0, 0, 64, 64, tile(64, 64, 1));
    expect(names()).toContain('texImage2D');
    expect(names()).toContain('drawArrays');
    expect(names()).not.toContain('drawArraysInstanced');
  });

  it('fetches whole texels at high precision instead of interpolating mediump coordinates', () => {
    const { gl, calls } = recordingGl();
    new WebGLTileAtlas(gl);
    const fragment = calls.filter(([name]) => name === 'shaderSource').map((call) => call[2] as string).find((s) => s.includes('u_atlas'))!;
    expect(fragment).toContain('precision highp float');
    expect(fragment).toContain('texelFetch');
  });
});

describe('WebGLTileAtlas slots', () => {
  // 2×2 slots: three retained (0,0) (64,0) (0,64) and one one-shot slot (64,64).
  function smallAtlas(options: Parameters<typeof recordingGl>[0] = {}) {
    const recording = recordingGl(options);
    const atlas = new WebGLTileAtlas(recording.gl, { width: 128, height: 128, transientSlots: 1 });
    atlas.resize(256, 256);
    const draw = (x: number, t: ImageData, retain = true) => {
      expect(atlas.accepts(x, 0, t.width, t.height, t)).toBe(true);
      atlas.draw(x, 0, t, retain);
    };
    return { ...recording, atlas, draw };
  }

  it('overwrites a slot only after the draws that sample it were issued', () => {
    const { atlas, draw, sequence } = smallAtlas();
    const tiles = [1, 2, 3, 4].map((seed) => tile(64, 64, seed));
    tiles.forEach((t, i) => draw(i * 64, t));
    expect(sequence()).toEqual(['upload 0,0', 'upload 64,0', 'upload 0,64', 'draw 3', 'upload 0,0']);
    expect(atlas.slotStats.evictions).toBe(1);
    expect(atlas.pendingDraws).toBe(1);
  });

  it('evicts the least recently drawn tile, not the least recently uploaded one', () => {
    const { atlas, draw, sequence } = smallAtlas();
    const [a, b, c, d] = [1, 2, 3, 4].map((seed) => tile(64, 64, seed));
    draw(0, a); draw(64, b); draw(128, c);
    atlas.flush();
    draw(0, a); // hit: no upload
    draw(64, d); // evicts b, the least recently drawn
    draw(128, b); // b uploads again and evicts c
    expect(sequence()).toEqual(['upload 0,0', 'upload 64,0', 'upload 0,64', 'draw 3', 'upload 64,0', 'upload 0,64']);
    expect({ ...atlas.slotStats, uploads: atlas.stats.uploads }).toEqual({ hits: 1, evictions: 2, uploads: 5 });
  });

  it('cycles one-shot tiles through their own slots without evicting or retaining', () => {
    const { atlas, draw, sequence } = smallAtlas();
    const [a, b, c] = [1, 2, 3].map((seed) => tile(64, 64, seed));
    draw(0, a); draw(64, b); draw(128, c);
    atlas.flush();
    const repair = tile(64, 64, 9);
    draw(0, repair, false); draw(64, repair, false); draw(128, repair, false);
    expect(sequence().slice(4)).toEqual(['upload 64,64', 'draw 1', 'upload 64,64', 'draw 1', 'upload 64,64']);
    expect(atlas.retainedTiles).toBe(3);
    expect(atlas.slotStats.evictions).toBe(0);
    draw(0, a); // still retained
    expect(atlas.slotStats.hits).toBe(1);
  });

  it('gives the slot of a tile whose upload failed to the next tile and retains nothing for it', () => {
    const { atlas, draw, sequence } = smallAtlas({ failUploads: 1 });
    const [broken, next] = [1, 2].map((seed) => tile(64, 64, seed));
    expect(atlas.accepts(0, 0, 64, 64, broken)).toBe(true);
    expect(() => atlas.draw(0, 0, broken, true)).toThrow('source detached');
    draw(0, next);
    expect(sequence()).toEqual(['upload 0,0', 'upload 0,0']);
    expect(atlas.retainedTiles).toBe(1);
    expect(atlas.pendingDraws).toBe(1);
  });

  it('forgets retained tiles on clear after issuing the draws that still sample them', () => {
    const { atlas, draw, sequence } = smallAtlas();
    const a = tile(64, 64, 1);
    draw(0, a);
    atlas.clear();
    draw(0, a);
    expect(sequence()).toEqual(['upload 0,0', 'draw 1', 'upload 0,0']);
  });
});
