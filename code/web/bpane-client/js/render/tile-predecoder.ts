/**
 * Decodes QOI/Zstd tile payloads while the rest of their batch is still
 * arriving, so that applying a batch after its BatchEnd costs only the draws.
 *
 * Decoding is a pure function of the payload bytes, so doing it early cannot
 * change pixels. Everything with an order or state contract stays where it was:
 * cache lookups and insertions, size checks, misses and drawing happen when the
 * batch is applied, in command order. A payload not decoded in time (or whose
 * decoder threw) is decoded there exactly as before, so nothing waits for this.
 *
 * Work runs in its own task, never in the microtask that parsed the payload:
 * a batch whose BatchEnd was parsed is applied (and its GPU lease acknowledged)
 * in that microtask checkpoint, before any tile of a later batch is decoded.
 * Each task stops after a small time budget so input and stream reads interleave.
 */

export type TilePredecodeKind = 'qoi' | 'zstd';

type Entry = { kind: TilePredecodeKind; data: Uint8Array; state: 'queued' | 'decoded' | 'consumed'; result: unknown };

export type TilePredecodeScheduler = (run: () => void) => void;

const SLICE_MS = 4;

/** Posts a task: a message has no nested-timer clamp, unlike setTimeout. */
export function createTaskScheduler(): TilePredecodeScheduler {
  if (typeof MessageChannel !== 'function') return (run) => { setTimeout(run, 0); };
  const channel = new MessageChannel();
  const queue: (() => void)[] = [];
  channel.port1.onmessage = () => { queue.shift()?.(); };
  // Node test environments: an idle port must not keep the process alive.
  (channel.port1 as { unref?: () => void }).unref?.();
  (channel.port2 as { unref?: () => void }).unref?.();
  return (run) => {
    queue.push(run);
    channel.port2.postMessage(null);
  };
}

export class TilePredecoder {
  private queue: Entry[] = [];
  private head = 0;
  // Weak: a batch the sequencer skips never takes its entries; they go with its commands.
  private byData = new WeakMap<Uint8Array, Entry>();
  private scheduled = false;
  private generation = 0;
  readonly stats = { predecoded: 0, used: 0, decodedLate: 0 };

  constructor(
    private readonly decoders: Partial<Record<TilePredecodeKind, (data: Uint8Array) => unknown>>,
    private readonly schedule: TilePredecodeScheduler = createTaskScheduler(),
    private readonly now: () => number = () => performance.now(),
  ) {}

  /** Queue a payload. Its bytes belong to one command and are never mutated. */
  add(kind: TilePredecodeKind, data: Uint8Array): void {
    if (!this.decoders[kind] || this.byData.has(data)) return;
    const entry: Entry = { kind, data, state: 'queued', result: undefined };
    this.queue.push(entry);
    this.byData.set(data, entry);
    if (this.scheduled) return;
    this.scheduled = true;
    const generation = this.generation;
    this.schedule(() => this.run(generation));
  }

  /**
   * The decoded result for this payload, or undefined when it has not been
   * decoded (the caller decodes it itself). Either way the entry is consumed.
   */
  take(data: Uint8Array): unknown {
    const entry = this.byData.get(data);
    if (!entry) return undefined;
    this.byData.delete(data);
    const result = entry.state === 'decoded' ? entry.result : undefined;
    if (entry.state === 'decoded') this.stats.used++;
    else this.stats.decodedLate++;
    entry.state = 'consumed';
    entry.result = undefined;
    return result;
  }

  /** Forget everything queued: the batches it belonged to will not be applied. */
  clear(): void {
    this.generation++;
    this.queue = [];
    this.head = 0;
    this.byData = new WeakMap();
    this.scheduled = false;
  }

  private run(generation: number): void {
    if (generation !== this.generation) return;
    const deadline = this.now() + SLICE_MS;
    while (this.head < this.queue.length) {
      const entry = this.queue[this.head];
      this.queue[this.head++] = undefined as unknown as Entry;
      if (entry.state !== 'queued') continue;
      try {
        entry.result = this.decoders[entry.kind]!(entry.data);
        entry.state = 'decoded';
        this.stats.predecoded++;
      } catch {
        // Leave it queued-but-undecoded: applying it reports the failure in order.
      }
      if (this.now() >= deadline) break;
    }
    if (this.head < this.queue.length) {
      this.schedule(() => this.run(generation));
      return;
    }
    this.queue = [];
    this.head = 0;
    this.scheduled = false;
  }
}
