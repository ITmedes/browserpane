import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { TileInfo } from '../nal.js';
import { SessionVideoDecoderRuntime } from '../session-video-decoder-runtime.js';

class MockVideoDecoder {
  static instances: MockVideoDecoder[] = [];

  readonly outputCallback: (frame: VideoFrame) => void;
  readonly errorCallback: (error: DOMException) => void;
  configured = false;
  closed = false;
  decodeQueueSize = 0;
  decodedChunks: MockEncodedVideoChunk[] = [];

  constructor(init: VideoDecoderInit) {
    this.outputCallback = init.output;
    this.errorCallback = init.error;
    MockVideoDecoder.instances.push(this);
  }

  configure(): void {
    this.configured = true;
  }

  decode(chunk: EncodedVideoChunk): void {
    const typedChunk = chunk as unknown as MockEncodedVideoChunk;
    this.decodedChunks.push(typedChunk);
    this.outputCallback({
      close: vi.fn(),
      timestamp: typedChunk.timestamp,
    } as unknown as VideoFrame);
  }

  close(): void {
    this.closed = true;
  }
}

class MockEncodedVideoChunk {
  type: EncodedVideoChunkType;
  timestamp: number;
  data: Uint8Array;

  constructor(init: EncodedVideoChunkInit) {
    this.type = init.type;
    this.timestamp = init.timestamp;
    this.data = ArrayBuffer.isView(init.data)
      ? Uint8Array.from(
        new Uint8Array(init.data.buffer, init.data.byteOffset, init.data.byteLength),
      )
      : Uint8Array.from(new Uint8Array(init.data));
  }
}

function createTileInfo(): TileInfo {
  return {
    tileX: 10,
    tileY: 20,
    tileW: 30,
    tileH: 40,
    screenW: 320,
    screenH: 180,
  };
}

describe('SessionVideoDecoderRuntime', () => {
  beforeEach(() => {
    MockVideoDecoder.instances = [];
  });

  it('caches SPS/PPS/SEI and prepends them to keyframes', () => {
    const onDecodedFrame = vi.fn();
    const incrementFrameCount = vi.fn();
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame,
      incrementFrameCount,
      incrementDroppedFrame: vi.fn(),
      onDecoderError: vi.fn(),
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
    });
    const sps = new Uint8Array([0x00, 0x00, 0x01, 0x67, 0x42]);
    const pps = new Uint8Array([0x00, 0x00, 0x01, 0x68, 0xce]);
    const sei = new Uint8Array([0x00, 0x00, 0x01, 0x06, 0x05]);
    const idr = new Uint8Array([0x00, 0x00, 0x01, 0x65, 0x88]);

    runtime.decodeNal(sps, null);
    runtime.decodeNal(pps, null);
    runtime.decodeNal(sei, null);
    runtime.decodeNal(idr, createTileInfo());

    expect(MockVideoDecoder.instances).toHaveLength(1);
    const decoder = MockVideoDecoder.instances[0];
    expect(decoder.configured).toBe(true);
    expect(decoder.decodedChunks).toHaveLength(1);
    expect(decoder.decodedChunks[0].type).toBe('key');
    expect(decoder.decodedChunks[0].timestamp).toBe(1);
    expect(decoder.decodedChunks[0].data).toEqual(new Uint8Array([
      ...sps,
      ...pps,
      ...sei,
      ...idr,
    ]));
    expect(incrementFrameCount).toHaveBeenCalledOnce();
    expect(onDecodedFrame).toHaveBeenCalledWith(expect.any(Object), createTileInfo());
  });

  it('copies retained parameter NALs before the caller buffer can be reused', () => {
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame: vi.fn(),
      incrementFrameCount: vi.fn(),
      incrementDroppedFrame: vi.fn(),
      onDecoderError: vi.fn(),
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
    });
    const sps = new Uint8Array([0x00, 0x00, 0x01, 0x67, 0x42]);
    const pps = new Uint8Array([0x00, 0x00, 0x01, 0x68, 0xce]);
    const sei = new Uint8Array([0x00, 0x00, 0x01, 0x06, 0x05]);
    const idr = new Uint8Array([0x00, 0x00, 0x01, 0x65, 0x88]);

    runtime.decodeNal(sps, null);
    runtime.decodeNal(pps, null);
    runtime.decodeNal(sei, null);
    sps.fill(0xff);
    pps.fill(0xff);
    sei.fill(0xff);
    runtime.decodeNal(idr, null);

    expect(MockVideoDecoder.instances[0].decodedChunks[0].data).toEqual(new Uint8Array([
      0x00, 0x00, 0x01, 0x67, 0x42,
      0x00, 0x00, 0x01, 0x68, 0xce,
      0x00, 0x00, 0x01, 0x06, 0x05,
      ...idr,
    ]));
  });

  it('ignores non-VCL NALs and does not create a decoder for SEI alone', () => {
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame: vi.fn(),
      incrementFrameCount: vi.fn(),
      incrementDroppedFrame: vi.fn(),
      onDecoderError: vi.fn(),
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
    });

    runtime.decodeNal(new Uint8Array([0x00, 0x00, 0x01, 0x06, 0x05]), null);

    expect(MockVideoDecoder.instances).toHaveLength(0);
  });

  it('retires backlogged decode work and immediately resumes at an incoming keyframe', () => {
    const incrementDroppedFrame = vi.fn();
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame: vi.fn(),
      incrementFrameCount: vi.fn(),
      incrementDroppedFrame,
      onDecoderError: vi.fn(),
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
    });
    const sps = new Uint8Array([0x00, 0x00, 0x01, 0x67, 0x42]);
    const pps = new Uint8Array([0x00, 0x00, 0x01, 0x68, 0xce]);
    const idr = new Uint8Array([0x00, 0x00, 0x01, 0x65, 0x88]);

    runtime.decodeNal(sps, null);
    runtime.decodeNal(pps, null);
    runtime.ensureDecoder();
    MockVideoDecoder.instances[0].decodeQueueSize = 8;
    runtime.decodeNal(idr, null);

    expect(MockVideoDecoder.instances[0].decodedChunks).toHaveLength(0);
    expect(MockVideoDecoder.instances[0].closed).toBe(true);
    expect(MockVideoDecoder.instances[1].decodedChunks).toHaveLength(1);
    expect(MockVideoDecoder.instances[1].decodedChunks[0].type).toBe('key');
    expect(incrementDroppedFrame).not.toHaveBeenCalled();
  });

  it('never submits dependent deltas after a backlog drop and rejects retired output', () => {
    const onDecodedFrame = vi.fn();
    const incrementDroppedFrame = vi.fn();
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame, incrementFrameCount: vi.fn(), incrementDroppedFrame,
      onDecoderError: vi.fn(),
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
    });
    const idr = new Uint8Array([0, 0, 1, 0x65, 0x88]);
    const delta = new Uint8Array([0, 0, 1, 0x41, 0x99]);
    runtime.decodeNal(idr, null);
    const retired = MockVideoDecoder.instances[0];
    retired.decodeQueueSize = 8;
    runtime.decodeNal(delta, null);
    runtime.decodeNal(delta, null);
    expect(retired.closed).toBe(true);
    expect(retired.decodedChunks).toHaveLength(1);
    expect(incrementDroppedFrame).toHaveBeenCalledTimes(2);
    const lateFrame = { close: vi.fn(), timestamp: 1 } as unknown as VideoFrame;
    retired.outputCallback(lateFrame);
    expect(lateFrame.close).toHaveBeenCalledOnce();
    expect(onDecodedFrame).toHaveBeenCalledOnce();
    runtime.decodeNal(idr, null);
    const resumed = MockVideoDecoder.instances.at(-1)!;
    expect(resumed.decodedChunks).toHaveLength(1);
    expect(resumed.decodedChunks[0].type).toBe('key');
    runtime.decodeNal(delta, null);
    expect(resumed.decodedChunks).toHaveLength(2);
  });

  it('tolerates a short burst and rejects an old delta overtaken by an IDR', () => {
    const incrementDroppedFrame = vi.fn();
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame: vi.fn(), incrementFrameCount: vi.fn(), incrementDroppedFrame,
      onDecoderError: vi.fn(),
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
    });
    const idr = new Uint8Array([0, 0, 1, 0x65, 0x88]);
    const delta = new Uint8Array([0, 0, 1, 0x41, 0x99]);
    runtime.decodeNal(idr, null, 2000);
    const decoder = MockVideoDecoder.instances[0];
    decoder.decodeQueueSize = 5;
    runtime.decodeNal(delta, null, 3000);
    expect(decoder.closed).toBe(false);
    expect(decoder.decodedChunks).toHaveLength(2);
    runtime.decodeNal(delta, null, 1000);
    expect(decoder.decodedChunks).toHaveLength(2);
    expect(incrementDroppedFrame).toHaveBeenCalledOnce();
    runtime.destroy();
    runtime.decodeNal(idr, null, 100); // a new source clock is valid after reset
    runtime.decodeNal(delta, null, 200);
    expect(MockVideoDecoder.instances.at(-1)!.decodedChunks).toHaveLength(2);
  });

  it('waits for a keyframe after a synchronous decode exception', () => {
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame: vi.fn(), incrementFrameCount: vi.fn(), incrementDroppedFrame: vi.fn(),
      onDecoderError: vi.fn(),
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
    });
    runtime.ensureDecoder();
    vi.spyOn(MockVideoDecoder.instances[0], 'decode').mockImplementationOnce(() => { throw new Error('decode failed'); });
    const log = vi.spyOn(console, 'error').mockImplementation(() => {});
    runtime.decodeNal(new Uint8Array([0, 0, 1, 0x65, 0x88]), null);
    runtime.decodeNal(new Uint8Array([0, 0, 1, 0x41, 0x99]), null);
    expect(MockVideoDecoder.instances[0].closed).toBe(true);
    expect(MockVideoDecoder.instances.at(-1)!.decodedChunks).toHaveLength(0);
    log.mockRestore();
  });

  it('waits for the next keyframe after a decoder error before resuming', () => {
    const onDecoderError = vi.fn();
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame: vi.fn(),
      incrementFrameCount: vi.fn(),
      incrementDroppedFrame: vi.fn(),
      onDecoderError,
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
    });
    const sps = new Uint8Array([0x00, 0x00, 0x01, 0x67, 0x42]);
    const pps = new Uint8Array([0x00, 0x00, 0x01, 0x68, 0xce]);
    const idr = new Uint8Array([0x00, 0x00, 0x01, 0x65, 0x88]);
    const delta = new Uint8Array([0x00, 0x00, 0x01, 0x41, 0x99]);
    const secondIdr = new Uint8Array([0x00, 0x00, 0x01, 0x65, 0xaa]);

    runtime.decodeNal(sps, null);
    runtime.decodeNal(pps, null);
    runtime.decodeNal(idr, null);

    MockVideoDecoder.instances[0].errorCallback(new DOMException('boom'));
    runtime.decodeNal(delta, null);
    runtime.decodeNal(secondIdr, null);

    expect(onDecoderError).toHaveBeenCalledOnce();
    expect(MockVideoDecoder.instances).toHaveLength(2);
    expect(MockVideoDecoder.instances[0].decodedChunks).toHaveLength(1);
    expect(MockVideoDecoder.instances[1].decodedChunks).toHaveLength(1);
  });

  it('routes decoded frame callbacks with the matching tile info timestamp', () => {
    const onDecodedFrame = vi.fn();
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame,
      incrementFrameCount: vi.fn(),
      incrementDroppedFrame: vi.fn(),
      onDecoderError: vi.fn(),
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
    });
    const sps = new Uint8Array([0x00, 0x00, 0x01, 0x67, 0x42]);
    const pps = new Uint8Array([0x00, 0x00, 0x01, 0x68, 0xce]);
    const idr = new Uint8Array([0x00, 0x00, 0x01, 0x65, 0x88]);
    const tileInfo = createTileInfo();

    runtime.decodeNal(sps, null);
    runtime.decodeNal(pps, null);
    runtime.decodeNal(idr, tileInfo);

    expect(onDecodedFrame).toHaveBeenCalledWith(expect.objectContaining({ timestamp: 1 }), tileInfo);
  });

  it('closes the active decoder and clears state on destroy', () => {
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame: vi.fn(),
      incrementFrameCount: vi.fn(),
      incrementDroppedFrame: vi.fn(),
      onDecoderError: vi.fn(),
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
    });
    const sps = new Uint8Array([0x00, 0x00, 0x01, 0x67, 0x42]);
    const pps = new Uint8Array([0x00, 0x00, 0x01, 0x68, 0xce]);
    const idr = new Uint8Array([0x00, 0x00, 0x01, 0x65, 0x88]);

    runtime.decodeNal(sps, null);
    runtime.decodeNal(pps, null);
    runtime.decodeNal(idr, null);
    runtime.destroy();

    expect(MockVideoDecoder.instances[0].closed).toBe(true);
    expect(() => runtime.decodeNal(idr, null)).not.toThrow();
  });
});

describe('SessionVideoDecoderRuntime sequence gating', () => {
  const sps = new Uint8Array([0, 0, 1, 0x67, 0x42]);
  const pps = new Uint8Array([0, 0, 1, 0x68, 0xce]);
  const sei = new Uint8Array([0, 0, 1, 0x06, 0x05]);
  const idr = new Uint8Array([0, 0, 1, 0x65, 0x88]);
  const delta = (tag: number): Uint8Array => new Uint8Array([0, 0, 1, 0x41, tag]);

  function create() {
    MockVideoDecoder.instances = [];
    let clock = 0;
    const incrementDroppedFrame = vi.fn();
    const runtime = new SessionVideoDecoderRuntime({
      onDecodedFrame: vi.fn(), incrementFrameCount: vi.fn(), incrementDroppedFrame,
      onDecoderError: vi.fn(),
      videoDecoderCtor: MockVideoDecoder as unknown as typeof VideoDecoder,
      encodedVideoChunkCtor: MockEncodedVideoChunk as unknown as typeof EncodedVideoChunk,
      now: () => clock,
    });
    const tags = (): number[] => (MockVideoDecoder.instances.at(-1)?.decodedChunks ?? [])
      .map(chunk => chunk.data[chunk.data.length - 1]);
    return { runtime, incrementDroppedFrame, tags, advance: (ms: number) => { clock += ms; } };
  }

  it('decodes consecutive NALs at once and counts parameter sets as part of the sequence', () => {
    const { runtime, tags, incrementDroppedFrame } = create();
    runtime.decodeNal(sps, null, 0, 1);
    runtime.decodeNal(pps, null, 0, 2);
    runtime.decodeNal(idr, null, 0, 3);
    runtime.decodeNal(delta(4), null, 0, 4);
    runtime.decodeNal(sei, null, 0, 5);
    runtime.decodeNal(delta(6), null, 0, 6);
    expect(tags()).toEqual([0x88, 4, 6]);
    expect(incrementDroppedFrame).not.toHaveBeenCalled();
  });

  it('puts a briefly reordered delta back in order', () => {
    const { runtime, tags, incrementDroppedFrame } = create();
    runtime.decodeNal(idr, null, 0, 10);
    runtime.decodeNal(delta(12), null, 0, 12);
    runtime.decodeNal(delta(13), null, 0, 13);
    expect(tags()).toEqual([0x88]);
    runtime.decodeNal(delta(11), null, 0, 11);
    expect(tags()).toEqual([0x88, 11, 12, 13]);
    expect(incrementDroppedFrame).not.toHaveBeenCalled();
  });

  it('holds the last good picture after a lost delta and resumes at the next keyframe', () => {
    const { runtime, tags, incrementDroppedFrame, advance } = create();
    runtime.decodeNal(idr, null, 0, 1);
    runtime.decodeNal(delta(3), null, 0, 3); // 2 never arrives
    advance(101);
    runtime.decodeNal(delta(4), null, 0, 4);
    expect(tags()).toEqual([0x88]);
    expect(incrementDroppedFrame).toHaveBeenCalledTimes(2);
    runtime.decodeNal(delta(5), null, 0, 5);
    runtime.decodeNal(delta(2), null, 0, 2); // far too late to repair the chain
    expect(tags()).toEqual([0x88]);
    expect(incrementDroppedFrame).toHaveBeenCalledTimes(4);

    runtime.decodeNal(idr, null, 0, 6);
    runtime.decodeNal(delta(7), null, 0, 7);
    expect(tags()).toEqual([0x88, 0x88, 7]);
  });

  it('gives up on a gap once more deltas wait than the decoder may take at once', () => {
    const { runtime, tags, incrementDroppedFrame } = create();
    runtime.decodeNal(idr, null, 0, 1);
    for (let id = 3; id <= 8; id += 1) runtime.decodeNal(delta(id), null, 0, id);
    expect(incrementDroppedFrame).not.toHaveBeenCalled();
    runtime.decodeNal(delta(9), null, 0, 9);
    expect(incrementDroppedFrame).toHaveBeenCalledTimes(7);
    runtime.decodeNal(delta(2), null, 0, 2);
    expect(tags()).toEqual([0x88]);
  });

  it('never decodes deltas that arrive before the keyframe they depend on', () => {
    const { runtime, tags } = create();
    runtime.decodeNal(idr, null, 0, 1);
    runtime.decodeNal(delta(2), null, 0, 2);
    // Next group: the keyframe is on the reliable stream and arrives after its first deltas.
    runtime.decodeNal(delta(5), null, 0, 5);
    runtime.decodeNal(delta(6), null, 0, 6);
    expect(tags()).toEqual([0x88, 2]);
    runtime.decodeNal(sps, null, 0, 3);
    runtime.decodeNal(idr, null, 0, 4);
    expect(tags()).toEqual([0x88, 2, 0x88, 5, 6]);
  });

  it('uses parameter sets immediately even when they arrive ahead of a gap', () => {
    const { runtime } = create();
    runtime.decodeNal(idr, null, 0, 1);
    runtime.decodeNal(sps, null, 0, 5); // 2..4 lost
    runtime.decodeNal(pps, null, 0, 6);
    runtime.decodeNal(idr, null, 0, 7);
    const chunks = MockVideoDecoder.instances.at(-1)!.decodedChunks;
    expect(chunks[1].data).toEqual(new Uint8Array([...sps, ...pps, ...idr]));
    runtime.decodeNal(delta(8), null, 0, 8);
    expect(chunks).toHaveLength(3);
  });

  it('drops a delta older than the keyframe already decoded and follows a wrapped sequence', () => {
    const { runtime, tags, incrementDroppedFrame } = create();
    runtime.decodeNal(idr, null, 0, 0xffff_fffe);
    runtime.decodeNal(delta(1), null, 0, 0xffff_fffd);
    expect(incrementDroppedFrame).toHaveBeenCalledOnce();
    runtime.decodeNal(delta(2), null, 0, 0xffff_ffff);
    runtime.decodeNal(delta(3), null, 0, 0);
    runtime.decodeNal(delta(4), null, 0, 1);
    expect(tags()).toEqual([0x88, 2, 3, 4]);
  });

  it('starts a fresh sequence after destroy and bounds retained SEI', () => {
    const { runtime, tags } = create();
    runtime.decodeNal(idr, null, 0, 500);
    runtime.destroy();
    runtime.decodeNal(delta(2), null, 0, 2);
    for (let id = 3; id < 40; id += 1) runtime.decodeNal(new Uint8Array([0, 0, 1, 0x06, id]), null, 0, id);
    runtime.decodeNal(sps, null, 0, 40);
    runtime.decodeNal(pps, null, 0, 41);
    runtime.decodeNal(idr, null, 0, 42);
    const key = MockVideoDecoder.instances.at(-1)!.decodedChunks[0];
    expect(key.data.length).toBe(sps.length + pps.length + 4 * 5 + idr.length);
    runtime.decodeNal(delta(43), null, 0, 43);
    expect(tags()).toEqual([0x88, 43]);
  });

  it('names why each dropped delta was dropped', () => {
    const { runtime, incrementDroppedFrame, advance } = create();
    runtime.decodeNal(delta(1), null, 0, 1); // no keyframe yet: nothing to continue
    runtime.decodeNal(idr, null, 2000, 2);
    runtime.decodeNal(delta(4), null, 3000, 4); // 3 is missing
    advance(101);
    runtime.decodeNal(delta(5), null, 3100, 5); // 3 never came: 4 and 5 are lost
    runtime.decodeNal(idr, null, 4000, 6);
    runtime.decodeNal(delta(1), null, 1000, 7); // older than the keyframe
    runtime.decodeNal(delta(5), null, 4100, 5); // older than the decoded picture
    MockVideoDecoder.instances.at(-1)!.decodeQueueSize = 8;
    runtime.decodeNal(delta(8), null, 4200, 8); // the backlogged decoder is retired
    expect(runtime.getDropReasons()).toEqual({ beforeKeyframe: 1, late: 2, lost: 2, backlog: 1, decodeErrors: 0 });
    expect(incrementDroppedFrame).toHaveBeenCalledTimes(6);
  });

  it('counts decode errors apart from dropped frames', () => {
    const { runtime, incrementDroppedFrame } = create();
    runtime.ensureDecoder();
    vi.spyOn(MockVideoDecoder.instances[0], 'decode').mockImplementationOnce(() => { throw new Error('decode failed'); });
    const log = vi.spyOn(console, 'error').mockImplementation(() => {});
    runtime.decodeNal(idr, null, 0, 1);
    runtime.ensureDecoder();
    MockVideoDecoder.instances.at(-1)!.errorCallback(new DOMException('failed'));
    expect(runtime.getDropReasons().decodeErrors).toBe(2);
    expect(incrementDroppedFrame).not.toHaveBeenCalled();
    log.mockRestore();
  });
});
