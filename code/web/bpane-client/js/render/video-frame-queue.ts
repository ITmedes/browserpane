import type { TileInfo } from '../nal.js';

type PendingFrame = { frame: VideoFrame; tileInfo: TileInfo | null; receivedAt: number };

/** At most three GPU-backed frames; no copies, timers or prebuffering delay. */
export class VideoFrameQueue {
  private readonly frames: PendingFrame[] = [];
  get size(): number { return this.frames.length; }

  push(frame: VideoFrame, tileInfo: TileInfo | null, receivedAt: number): number {
    this.frames.push({ frame, tileInfo, receivedAt });
    if (this.frames.length <= 3) return 0;
    this.frames.shift()!.frame.close();
    return 1;
  }

  take(now: number): { pending: PendingFrame | null; discarded: number } {
    let discarded = 0;
    // A delayed/hidden viewer must catch up, not replay stale buffered motion.
    // Always retain the newest frame if no newer picture has arrived.
    while (this.frames.length > 1 && now - this.frames[0].receivedAt > 50) {
      this.frames.shift()!.frame.close();
      discarded++;
    }
    return { pending: this.frames.shift() ?? null, discarded };
  }

  clear(): number {
    const count = this.frames.length;
    for (const item of this.frames) item.frame.close();
    this.frames.length = 0;
    return count;
  }
}
