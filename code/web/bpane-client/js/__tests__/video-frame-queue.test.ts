import { describe, expect, it, vi } from 'vitest';
import { VideoFrameQueue } from '../render/video-frame-queue.js';

const frame = () => ({ close: vi.fn() }) as unknown as VideoFrame;

describe('VideoFrameQueue', () => {
  it('retains three brief-burst frames in order and closes overflow', () => {
    const q = new VideoFrameQueue(), frames = Array.from({ length: 5 }, frame);
    expect(frames.map(f => q.push(f, null, 100))).toEqual([0, 0, 0, 1, 1]);
    expect(q.size).toBe(3);
    for (const f of frames.slice(0, 2)) expect(f.close).toHaveBeenCalledOnce();
    for (const f of frames.slice(2)) {
      expect(q.take(110).pending?.frame).toBe(f);
      expect(f.close).not.toHaveBeenCalled(); // ownership handed to compositor
      f.close();
    }
    expect(q.size).toBe(0);
  });

  it('discards old buffered motion after a slow/background RAF', () => {
    const q = new VideoFrameQueue(), a = frame(), b = frame(), c = frame();
    q.push(a, null, 100); q.push(b, null, 110); q.push(c, null, 140);
    const result = q.take(170);
    expect(result.discarded).toBe(2);
    expect(result.pending?.frame).toBe(c);
    expect(a.close).toHaveBeenCalledOnce();
    expect(b.close).toHaveBeenCalledOnce();
    c.close();
  });

  it('clear closes all owned frames exactly once', () => {
    const q = new VideoFrameQueue(), frames = Array.from({ length: 3 }, frame);
    for (const f of frames) q.push(f, null, 100);
    expect(q.clear()).toBe(3); expect(q.clear()).toBe(0);
    for (const f of frames) expect(f.close).toHaveBeenCalledOnce();
    expect(q.take(100).pending).toBeNull();
  });
});
