/**
 * GPU leases in arrival order. ACK means complete ordered drawing, not scanout.
 * A sender may write a second delta while the first is still being drawn, so
 * each batch is acknowledged by its own completion; a snapshot retires the
 * batches before it. Leases that can no longer complete are not remembered.
 */
const MAX_PENDING = 4;

export class GpuFrameAck {
  private pending: { epoch: bigint; frameSeq: number }[] = [];
  private send: ((payload: Uint8Array) => void) | null = null;

  public setSender(send: ((payload: Uint8Array) => void) | null): void { this.send = send; }

  public begin(epoch: bigint, frameSeq: number): void {
    if (epoch <= 0n || epoch > 0xffffffffffffffffn || !Number.isInteger(frameSeq)
      || frameSeq <= 0 || frameSeq > 0xffffffff) throw new Error('Invalid GPU lease');
    if (!this.send) throw new Error('GPU lease acknowledgement unavailable');
    // Another stream, or a sequence that does not advance, ends what came before.
    this.pending = this.pending.filter((lease) => lease.epoch === epoch && lease.frameSeq < frameSeq);
    this.pending.push({ epoch, frameSeq });
    if (this.pending.length > MAX_PENDING) this.pending.shift();
  }

  /** A snapshot replaces every batch before the one that carries it. */
  public supersede(): void { this.pending.splice(0, Math.max(0, this.pending.length - 1)); }

  public reset(): void { this.pending = []; }

  public isPending(frameSeq: number): boolean { return this.pending.some((lease) => lease.frameSeq === frameSeq); }

  public finish(frameSeq: number, rejected = false): void {
    const at = this.pending.findIndex((lease) => lease.frameSeq === frameSeq);
    if (at < 0) return;
    const payload = new Uint8Array(15), view = new DataView(payload.buffer);
    payload[0] = 0x0E; payload[1] = 1;
    view.setBigUint64(2, this.pending[at].epoch, true);
    view.setUint32(10, frameSeq, true); payload[14] = Number(rejected);
    if (!this.send) throw new Error('GPU lease acknowledgement disconnected');
    this.send(payload);
    // Batches complete in arrival order: an older lease was skipped for good.
    this.pending.splice(0, at + 1);
  }
}
