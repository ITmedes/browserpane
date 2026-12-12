import { describe, expect, it } from 'vitest';
import { decodeQoi, decodeQoiBytewise } from '../qoi.js';

// Deterministic generator so a failure reproduces exactly.
function generator(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (Math.imul(state, 1103515245) + 12345) >>> 0;
    return state / 4294967296;
  };
}

/** Reference QOI encoder (qoiformat.org specification), for test inputs only. */
function encodeQoi(pixels: Uint8Array, width: number, height: number): Uint8Array {
  const out = new Uint8Array(14 + width * height * 5 + 8);
  const view = new DataView(out.buffer);
  out.set([0x71, 0x6f, 0x69, 0x66]);
  view.setUint32(4, width);
  view.setUint32(8, height);
  out[12] = 4;
  let p = 14;
  const index = new Uint8Array(256);
  let pr = 0, pg = 0, pb = 0, pa = 255, run = 0;
  const count = width * height;
  for (let i = 0; i < count; i++) {
    const r = pixels[i * 4], g = pixels[i * 4 + 1], b = pixels[i * 4 + 2], a = pixels[i * 4 + 3];
    if (r === pr && g === pg && b === pb && a === pa) {
      run++;
      if (run === 62 || i === count - 1) { out[p++] = 0xc0 | (run - 1); run = 0; }
      continue;
    }
    if (run > 0) { out[p++] = 0xc0 | (run - 1); run = 0; }
    const slot = ((r * 3 + g * 5 + b * 7 + a * 11) & 63) * 4;
    if (index[slot] === r && index[slot + 1] === g && index[slot + 2] === b && index[slot + 3] === a) {
      out[p++] = slot / 4;
    } else {
      index.set([r, g, b, a], slot);
      if (a === pa) {
        const vr = ((r - pr) << 24) >> 24, vg = ((g - pg) << 24) >> 24, vb = ((b - pb) << 24) >> 24;
        const vgr = vr - vg, vgb = vb - vg;
        if (vr > -3 && vr < 2 && vg > -3 && vg < 2 && vb > -3 && vb < 2) {
          out[p++] = 0x40 | ((vr + 2) << 4) | ((vg + 2) << 2) | (vb + 2);
        } else if (vgr > -9 && vgr < 8 && vg > -33 && vg < 32 && vgb > -9 && vgb < 8) {
          out[p++] = 0x80 | (vg + 32);
          out[p++] = ((vgr + 8) << 4) | (vgb + 8);
        } else {
          out.set([0xfe, r, g, b], p); p += 4;
        }
      } else {
        out.set([0xff, r, g, b, a], p); p += 5;
      }
    }
    pr = r; pg = g; pb = b; pa = a;
  }
  out.set([0, 0, 0, 0, 0, 0, 0, 1], p);
  return out.slice(0, p + 8);
}

function image(random: () => number, width: number, height: number, style: number): Uint8Array {
  const pixels = new Uint8Array(width * height * 4);
  const palette = Array.from({ length: 5 }, () => [255 * random(), 255 * random(), 255 * random(), 255].map(Math.floor));
  let current = palette[0];
  for (let i = 0; i < width * height; i++) {
    if (style === 0) current = [0, 1, 2, 3].map(() => Math.floor(256 * random()));
    else if (style === 1 && random() < 0.08) current = palette[Math.floor(random() * palette.length)];
    else if (style === 2) current = current.map((c, k) => (k === 3 ? (random() < 0.05 ? Math.floor(256 * random()) : c) : (c + Math.floor(random() * 9) - 4) & 255));
    else if (style === 3 && random() < 0.3) current = [0, 0, 0, random() < 0.5 ? 255 : 0];
    pixels.set(current, i * 4);
  }
  return pixels;
}

function header(width: number, height: number, body: number[], end = [0, 0, 0, 0, 0, 0, 0, 1]): Uint8Array {
  return new Uint8Array([0x71, 0x6f, 0x69, 0x66, 0, 0, 0, width, 0, 0, 0, height, 4, 0, ...body, ...end]);
}

function expectSame(data: Uint8Array): void {
  const fast = decodeQoi(data);
  const reference = decodeQoiBytewise(data);
  if (reference === null) {
    expect(fast).toBeNull();
    return;
  }
  expect(fast).not.toBeNull();
  expect(fast!.width).toBe(reference.width);
  expect(fast!.height).toBe(reference.height);
  expect(fast!.pixels.length === reference.pixels.length && fast!.pixels.every((value, index) => value === reference.pixels[index])).toBe(true);
}

describe('word-at-a-time QOI decoder', () => {
  it('matches the byte-wise reference on encoded images of every chunk mix', () => {
    const random = generator(7);
    for (let n = 0; n < 160; n++) {
      const width = 1 + Math.floor(random() * 70), height = 1 + Math.floor(random() * 70);
      const pixels = image(random, width, height, n % 4);
      const encoded = encodeQoi(pixels, width, height);
      const decoded = decodeQoi(encoded);
      expect(decoded).not.toBeNull();
      expect(decoded!.pixels.length === pixels.length && decoded!.pixels.every((value, index) => value === pixels[index])).toBe(true);
      expectSame(encoded);
    }
  });

  it('accepts and rejects exactly the same corrupted and truncated streams', () => {
    const random = generator(11);
    for (let n = 0; n < 400; n++) {
      const width = 1 + Math.floor(random() * 20), height = 1 + Math.floor(random() * 20);
      const encoded = encodeQoi(image(random, width, height, n % 4), width, height);
      const mutated = encoded.slice(0, n % 3 === 0 ? Math.floor(random() * encoded.length) : encoded.length);
      for (let k = 0; k < 1 + Math.floor(random() * 4); k++) {
        if (mutated.length > 14) mutated[14 + Math.floor(random() * (mutated.length - 14))] = Math.floor(random() * 256);
      }
      expectSame(mutated);
    }
    // Arbitrary chunk streams, including runs that overrun the image and missing markers.
    for (let n = 0; n < 400; n++) {
      const body = Array.from({ length: Math.floor(random() * 40) }, () => Math.floor(random() * 256));
      expectSame(header(1 + (n % 7), 1 + (n % 5), body, n % 5 === 0 ? [0, 0, 0, 1] : undefined));
    }
  });

  it('keeps the colour index of runs and of never-written slots', () => {
    // A leading run stores the initial opaque black in its slot (53); index 53 reads it back.
    expectSame(header(3, 1, [0xc0, 0x35, 0xfe, 9, 9, 9]));
    expect(Array.from(decodeQoi(header(3, 1, [0xc0, 0x35, 0xfe, 9, 9, 9]))!.pixels))
      .toEqual([0, 0, 0, 255, 0, 0, 0, 255, 9, 9, 9, 255]);
    // An index never written yields transparent black and then occupies slot 0.
    expectSame(header(3, 1, [0xfe, 1, 2, 3, 0x05, 0x00]));
    expect(Array.from(decodeQoi(header(3, 1, [0xff, 0, 0, 0, 0, 0x05, 0x00]))!.pixels))
      .toEqual([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    // A run longer than the remaining pixels stops at the image end.
    expectSame(header(2, 1, [0xfe, 4, 5, 6, 0xfd]));
  });
});
