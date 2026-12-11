import { getNalType, type TileInfo } from './nal.js';

export interface SessionVideoDecoderRuntimeInput {
  onDecodedFrame: (frame: VideoFrame, tileInfo: TileInfo | null) => void;
  incrementFrameCount: () => void;
  incrementDroppedFrame: () => void;
  onDecoderError: (error: DOMException) => void;
  videoDecoderCtor?: typeof VideoDecoder;
  encodedVideoChunkCtor?: typeof EncodedVideoChunk;
  now?: () => number;
}

/**
 * Why the viewer dropped encoded video since the session started. Every reason but
 * `decodeErrors` is also in the session's `droppedFrames`.
 */
export type VideoDropReasons = {
  /** Deltas with no picture to continue: before the first keyframe or after a reset. */
  beforeKeyframe: number;
  /** Deltas older than the picture already decoded or than the last keyframe. */
  late: number;
  /** Deltas held behind a missing one that never arrived, or overtaken by a keyframe. */
  lost: number;
  /** Deltas dropped when a decoder with a full queue was retired. */
  backlog: number;
  /** Decode calls that threw and decoder errors; each waits for the next keyframe. */
  decodeErrors: number;
};

interface HeldNal {
  data: Uint8Array;
  tileInfo: TileInfo | null;
  ptsUs: number;
}

// Deltas that arrive ahead of a missing NAL wait this long, at most, for it. The
// count stays below the decode-queue cap so releasing them cannot retire the decoder.
const HOLD_LIMIT = 6;
const HOLD_MS = 100;
const MAX_RETAINED_SEI = 4;

export class SessionVideoDecoderRuntime {
  private readonly onDecodedFrame: (frame: VideoFrame, tileInfo: TileInfo | null) => void;
  private readonly incrementFrameCount: () => void;
  private readonly incrementDroppedFrame: () => void;
  private readonly onDecoderError: (error: DOMException) => void;
  private readonly videoDecoderCtor: typeof VideoDecoder;
  private readonly encodedVideoChunkCtor: typeof EncodedVideoChunk;
  private readonly now: () => number;

  // Id that continues the decoded reference chain; null until an IDR starts one.
  private expectedNalId: number | null = null;
  // NALs ahead of a gap. null marks an id that needed no ordering (parameter sets, SEI).
  private readonly held = new Map<number, HeldNal | null>();
  private heldSince = 0;

  private videoDecoder: VideoDecoder | null = null;
  private decoderConfigured = false;
  private waitingForKeyframe = true;
  private decoderGeneration = 0;
  private decoderTimestamp = 0;
  private keyframePtsUs = 0;
  private spsNal: Uint8Array | null = null;
  private ppsNal: Uint8Array | null = null;
  private seiNals: Uint8Array[] = [];
  private readonly tileInfoByTimestamp = new Map<number, TileInfo | null>();
  private readonly drops: VideoDropReasons = { beforeKeyframe: 0, late: 0, lost: 0, backlog: 0, decodeErrors: 0 };

  constructor(input: SessionVideoDecoderRuntimeInput) {
    this.onDecodedFrame = input.onDecodedFrame;
    this.incrementFrameCount = input.incrementFrameCount;
    this.incrementDroppedFrame = input.incrementDroppedFrame;
    this.onDecoderError = input.onDecoderError;
    this.videoDecoderCtor = input.videoDecoderCtor ?? VideoDecoder;
    this.encodedVideoChunkCtor = input.encodedVideoChunkCtor ?? EncodedVideoChunk;
    this.now = input.now ?? (() => performance.now());
  }

  destroy(): void {
    this.closeDecoder();
    this.decoderConfigured = false;
    this.waitingForKeyframe = true;
    this.decoderTimestamp = 0;
    this.keyframePtsUs = 0;
    this.spsNal = null;
    this.ppsNal = null;
    this.seiNals = [];
    this.tileInfoByTimestamp.clear();
    this.expectedNalId = null;
    this.held.clear();
  }

  getDropReasons(): VideoDropReasons {
    return { ...this.drops };
  }

  private dropped(reason: Exclude<keyof VideoDropReasons, 'decodeErrors'>): void {
    this.drops[reason] += 1;
    this.incrementDroppedFrame();
  }

  ensureDecoder(): void {
    if (!this.videoDecoder) {
      this.initDecoder();
    }
  }

  /**
   * Deltas travel as unreliable datagrams. A delta decoded after a lost one, or ahead
   * of a keyframe still in flight on the stream, references pictures the decoder does
   * not hold and paints corruption until the next IDR. With the host's sequence number
   * a short reordering is put back in order and a real loss holds the last good picture.
   */
  decodeNal(nalData: Uint8Array, tileInfo: TileInfo | null, ptsUs = 0, nalId?: number): void {
    if (nalId === undefined) {
      this.submitNal(nalData, tileInfo, ptsUs);
      return;
    }
    const nalType = getNalType(nalData);
    const following = (nalId + 1) >>> 0;
    if (nalType === 5) {
      // An IDR starts a new chain wherever it falls; nothing older can follow it.
      this.submitNal(nalData, tileInfo, ptsUs);
      this.expectedNalId = following;
      for (const [id, nal] of this.held) {
        if (((id - following) | 0) >= 0) continue;
        this.held.delete(id);
        if (nal) this.dropped('lost');
      }
      this.releaseHeld();
      return;
    }
    const ordered = nalType === 1;
    if (!ordered) this.submitNal(nalData, tileInfo, ptsUs); // Parameter sets and SEI do not depend on order.
    if (this.expectedNalId === null) {
      if (ordered) this.submitNal(nalData, tileInfo, ptsUs); // Counted and dropped: no chain to continue.
      return;
    }
    const ahead = (nalId - this.expectedNalId) | 0;
    if (ahead < 0) {
      if (ordered) this.dropped('late'); // Older than the picture already decoded.
      return;
    }
    if (ahead === 0) {
      if (ordered) this.submitNal(nalData, tileInfo, ptsUs);
      this.expectedNalId = following;
      this.releaseHeld();
      return;
    }
    if (this.held.size === 0) this.heldSince = this.now();
    this.held.set(nalId, ordered ? { data: Uint8Array.from(nalData), tileInfo, ptsUs } : null);
    if (this.held.size > HOLD_LIMIT || this.now() - this.heldSince > HOLD_MS) this.abandonChain();
  }

  private releaseHeld(): void {
    while (this.expectedNalId !== null && this.held.has(this.expectedNalId)) {
      const nal = this.held.get(this.expectedNalId);
      this.held.delete(this.expectedNalId);
      this.expectedNalId = (this.expectedNalId + 1) >>> 0;
      if (nal) this.submitNal(nal.data, nal.tileInfo, nal.ptsUs);
    }
    if (this.held.size > 0) this.heldSince = this.now();
  }

  /** The missing NAL is lost: keep the last good picture and resume at the next IDR. */
  private abandonChain(): void {
    for (const nal of this.held.values()) if (nal) this.dropped('lost');
    this.held.clear();
    this.expectedNalId = null;
    this.waitingForKeyframe = true;
  }

  private submitNal(nalData: Uint8Array, tileInfo: TileInfo | null, ptsUs: number): void {
    const nalType = getNalType(nalData);

    if (nalType === 7) {
      this.spsNal = Uint8Array.from(nalData);
      return;
    }
    if (nalType === 8) {
      this.ppsNal = Uint8Array.from(nalData);
      return;
    }
    if (nalType === 6) {
      // Only an IDR consumes these; a stream that carries SEI with deltas must not grow it.
      if (this.seiNals.length >= MAX_RETAINED_SEI) this.seiNals.shift();
      this.seiNals.push(Uint8Array.from(nalData));
      return;
    }
    if (nalType !== 1 && nalType !== 5) {
      return;
    }
    // A reliable IDR can overtake an older UDP delta. That old reference chain
    // must never be submitted after the new recovery point.
    const validPts = Number.isSafeInteger(ptsUs) && ptsUs > 0;
    if (nalType === 1 && validPts && ptsUs < this.keyframePtsUs) {
      this.dropped('late');
      return;
    }

    if (!this.videoDecoder) {
      this.initDecoder();
    }
    if ((!this.decoderConfigured || this.waitingForKeyframe) && nalType !== 5) {
      this.dropped('beforeKeyframe');
      return;
    }
    if (!this.decoderConfigured) {
      this.initDecoder();
    }

    let decoder = this.videoDecoder!;
    // A short network burst is not proof of decoder saturation. Still bound
    // queued work, and retire the reference chain if it truly exceeds the cap.
    if (decoder.decodeQueueSize >= 8) {
      // Arbitrarily skipping a delta breaks H.264 reference history. Bound
      // latency by retiring the entire decoder, then resume only at an IDR.
      this.closeDecoder();
      this.decoderConfigured = false;
      this.waitingForKeyframe = true;
      this.tileInfoByTimestamp.clear();
      if (nalType !== 5) {
        this.dropped('backlog');
        return;
      }
      // An incoming IDR is already a safe recovery point; never discard it
      // simply because work in the retired decoder was backlogged.
      this.initDecoder();
      decoder = this.videoDecoder!;
    }

    const chunkData = this.buildChunk(nalData, nalType);
    const timestamp = this.decoderTimestamp + 1;
    this.incrementFrameCount();
    this.tileInfoByTimestamp.set(timestamp, tileInfo);

    try {
      decoder.decode(new this.encodedVideoChunkCtor({
        type: nalType === 5 ? 'key' : 'delta',
        timestamp,
        data: chunkData,
      }));
      this.decoderTimestamp = timestamp;
      if (nalType === 5) this.keyframePtsUs = validPts ? ptsUs : 0;
      this.waitingForKeyframe = false;
    } catch (error) {
      this.drops.decodeErrors += 1;
      this.tileInfoByTimestamp.delete(timestamp);
      this.closeDecoder();
      this.decoderConfigured = false;
      this.waitingForKeyframe = true;
      this.tileInfoByTimestamp.clear();
      console.error('[bpane] decode error:', error);
    }
  }

  private initDecoder(): void {
    this.closeDecoder();
    this.tileInfoByTimestamp.clear();
    this.waitingForKeyframe = true;
    const generation = this.decoderGeneration;
    this.videoDecoder = new this.videoDecoderCtor({
      output: (frame: VideoFrame) => {
        if (generation !== this.decoderGeneration) {
          frame.close();
          return;
        }
        const timestamp = typeof frame.timestamp === 'number' ? frame.timestamp : null;
        const tileInfo = timestamp !== null && this.tileInfoByTimestamp.has(timestamp)
          ? this.tileInfoByTimestamp.get(timestamp) ?? null
          : null;
        if (timestamp !== null) {
          this.tileInfoByTimestamp.delete(timestamp);
        }
        this.onDecodedFrame(frame, tileInfo);
      },
      error: (error: DOMException) => {
        if (generation !== this.decoderGeneration) return;
        this.drops.decodeErrors += 1;
        this.closeDecoder();
        this.decoderConfigured = false;
        this.waitingForKeyframe = true;
        this.tileInfoByTimestamp.clear();
        this.onDecoderError(error);
      },
    });
    this.videoDecoder.configure({
      codec: 'avc1.42002a',
      optimizeForLatency: true,
    });
    this.decoderConfigured = true;
    this.decoderTimestamp = 0;
  }

  private closeDecoder(): void {
    this.decoderGeneration++;
    if (!this.videoDecoder) {
      return;
    }
    try {
      this.videoDecoder.close();
    } catch (_) {
      // Ignore decoder close failures during teardown.
    }
    this.videoDecoder = null;
  }

  private buildChunk(nalData: Uint8Array, nalType: number): Uint8Array {
    if (nalType !== 5 || !this.spsNal || !this.ppsNal) {
      return nalData;
    }

    let totalLength = this.spsNal.length + this.ppsNal.length + nalData.length;
    for (const sei of this.seiNals) {
      totalLength += sei.length;
    }
    const chunk = new Uint8Array(totalLength);
    let offset = 0;
    chunk.set(this.spsNal, offset);
    offset += this.spsNal.length;
    chunk.set(this.ppsNal, offset);
    offset += this.ppsNal.length;
    for (const sei of this.seiNals) {
      chunk.set(sei, offset);
      offset += sei.length;
    }
    chunk.set(nalData, offset);
    this.seiNals = [];
    return chunk;
  }
}
