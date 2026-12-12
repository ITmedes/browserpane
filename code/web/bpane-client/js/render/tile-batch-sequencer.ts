import type { TileCommand } from '../tile-cache.js';

export interface QueuedTileBatch {
  frameSeq: number;
  commands: TileCommand[];
  epoch: number;
}

export class TileBatchSequencer {
  private flushChain: Promise<void> = Promise.resolve();
  private lastAppliedFrameSeq: number | null = null;
  private epoch = 0;
  private failed = false;

  constructor(private readonly onError?: (error: unknown, batch: QueuedTileBatch) => void) {}

  invalidate(): void {
    this.epoch++;
    this.lastAppliedFrameSeq = null;
    this.failed = false;
  }

  reset(): void {
    this.invalidate();
    this.flushChain = Promise.resolve();
  }

  isCurrentEpoch(epoch: number): boolean {
    return epoch === this.epoch;
  }

  enqueueBatch(
    frameSeq: number,
    commands: TileCommand[],
    applyBatch: (batch: QueuedTileBatch) => Promise<boolean> | boolean,
  ): void {
    this.enqueueQueuedBatch({
      frameSeq,
      commands: [...commands],
      epoch: this.epoch,
    }, applyBatch);
  }

  enqueueOwnedBatch(
    frameSeq: number,
    commands: TileCommand[],
    applyBatch: (batch: QueuedTileBatch) => Promise<boolean> | boolean,
  ): void {
    this.enqueueQueuedBatch({
      frameSeq,
      commands,
      epoch: this.epoch,
    }, applyBatch);
  }

  private enqueueQueuedBatch(
    queuedBatch: QueuedTileBatch,
    applyBatch: (batch: QueuedTileBatch) => Promise<boolean> | boolean,
  ): void {
    const batch: QueuedTileBatch = {
      frameSeq: queuedBatch.frameSeq,
      commands: queuedBatch.commands,
      epoch: queuedBatch.epoch,
    };

    this.flushChain = this.flushChain.then(async () => {
      if (!this.canStartBatch(batch.frameSeq, batch.epoch)) {
        return;
      }

      let completed: boolean;
      try {
        completed = await applyBatch(batch);
      } catch (error) {
        if (batch.epoch === this.epoch) {
          // A partially drawn delta cannot be rolled back. Do not apply later
          // scroll copies against it; request a fresh session/grid instead.
          this.failed = true;
          try {
            this.onError?.(error, batch);
          } catch {
            // An observer must not poison the serialization promise forever.
          }
        }
        return;
      }
      if (!completed) {
        return;
      }

      if (batch.epoch === this.epoch) {
        this.lastAppliedFrameSeq = batch.frameSeq;
      }
    });
  }

  flush(): Promise<void> {
    return this.flushChain;
  }

  private canStartBatch(frameSeq: number, epoch: number): boolean {
    return !this.failed && epoch === this.epoch && this.isNewerFrameSeq(frameSeq);
  }

  private isNewerFrameSeq(seq: number): boolean {
    if (this.lastAppliedFrameSeq === null) {
      return true;
    }
    const diff = (seq - this.lastAppliedFrameSeq) >>> 0;
    return diff !== 0 && diff < 0x80000000;
  }
}
