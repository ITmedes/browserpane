/**
 * Tests for BpaneSession class with mocked browser APIs.
 *
 * Mocks: WebTransport, VideoDecoder, AudioContext, AudioWorkletNode,
 *        ResizeObserver, navigator.clipboard, navigator.mediaDevices
 */
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import {
  encodeFrame,
  CH_CONTROL,
  CTRL_RESOLUTION_REQUEST,
  CH_CURSOR,
  CH_CLIPBOARD,
  CH_VIDEO,
  CH_VIDEO_IN,
  CH_AUDIO_OUT,
  CH_INPUT,
  INPUT_MOUSE_MOVE,
  INPUT_KEY_EVENT_EX,
  CTRL_VIEWER_VISIBILITY,
} from '../protocol.js';
import { AudioController } from '../audio-controller.js';
import { CameraController } from '../camera-controller.js';
import { installCanvasGetContextMock } from './canvas-test-helpers.js';

// ── Mock WebTransport ──────────────────────────────────────────────

class MockWritableStream {
  private writer = new MockWriter(this);
  chunks: Uint8Array[] = [];

  getWriter() { return this.writer; }
}

class MockWriter {
  private stream: MockWritableStream;
  desiredSize: number | null = 1;
  constructor(stream: MockWritableStream) { this.stream = stream; }
  async write(data: Uint8Array) { this.stream.chunks.push(new Uint8Array(data)); }
  releaseLock() {}
  close() {}
}

class MockReadableStream {
  private controller: any = null;
  private _reader: MockReader | null = null;

  constructor() {
    // We'll push values via pushValue
  }

  getReader(): MockReader {
    if (!this._reader) this._reader = new MockReader();
    return this._reader;
  }

  pushValue(value: any) {
    this._reader?.pushValue(value);
  }

  end() {
    this._reader?.end();
  }
}

class MockReader {
  private queue: Array<{ value: any; done: boolean }> = [];
  private resolvers: Array<(result: { value: any; done: boolean }) => void> = [];
  private ended = false;

  pushValue(value: any) {
    const item = { value, done: false };
    if (this.resolvers.length > 0) {
      this.resolvers.shift()!(item);
    } else {
      this.queue.push(item);
    }
  }

  end() {
    this.ended = true;
    const item = { value: undefined, done: true };
    if (this.resolvers.length > 0) {
      this.resolvers.shift()!(item);
    } else {
      this.queue.push(item);
    }
  }

  async read(): Promise<{ value: any; done: boolean }> {
    if (this.queue.length > 0) {
      return this.queue.shift()!;
    }
    if (this.ended) {
      return { value: undefined, done: true };
    }
    return new Promise((resolve) => {
      this.resolvers.push(resolve);
    });
  }

  cancel() {}
}

class MockBidiStream {
  writable = new MockWritableStream();
  readable = new MockReadableStream();
}

function createMockTransport() {
  const bidiStream = new MockBidiStream();
  const incomingBidi = new MockReadableStream();
  const incomingUni = new MockReadableStream();
  const datagramReadable = new MockReadableStream();
  let resolveClosed = () => {};
  let rejectClosed = (_error: unknown) => {};
  const closedPromise = new Promise<void>((resolve, reject) => {
    resolveClosed = resolve;
    rejectClosed = reject;
  });

  const transport = {
    ready: Promise.resolve(),
    closed: closedPromise,
    close: vi.fn(),
    incomingBidirectionalStreams: {
      getReader: () => incomingBidi.getReader(),
    },
    incomingUnidirectionalStreams: {
      getReader: () => incomingUni.getReader(),
    },
    datagrams: {
      readable: {
        getReader: () => datagramReadable.getReader(),
      },
    },
    _bidiStream: bidiStream,
    _incomingBidi: incomingBidi,
    _incomingUni: incomingUni,
    _datagramReadable: datagramReadable,
    _resolveClosed: resolveClosed,
    _rejectClosed: rejectClosed,
  };

  return transport;
}

// ── Mock VideoDecoder ──────────────────────────────────────────────

class MockVideoDecoder {
  static instances: MockVideoDecoder[] = [];
  outputCallback: ((frame: any) => void) | null = null;
  errorCallback: ((e: any) => void) | null = null;
  configured = false;
  decodedChunks: any[] = [];
  decodeQueueSize = 0;
  state = 'unconfigured';

  constructor(init: { output: (frame: any) => void; error: (e: any) => void }) {
    this.outputCallback = init.output;
    this.errorCallback = init.error;
    MockVideoDecoder.instances.push(this);
  }

  configure(config: any) {
    this.configured = true;
    this.state = 'configured';
  }

  decode(chunk: any) {
    this.decodedChunks.push(chunk);
    // Simulate outputting a frame
    if (this.outputCallback) {
      this.outputCallback({
        close: vi.fn(),
        timestamp: chunk.timestamp,
      });
    }
  }

  close() {
    this.state = 'closed';
  }
}

// ── Mock EncodedVideoChunk ─────────────────────────────────────────

class MockEncodedVideoChunk {
  type: string;
  timestamp: number;
  data: Uint8Array;

  constructor(init: { type: string; timestamp: number; data: Uint8Array }) {
    this.type = init.type;
    this.timestamp = init.timestamp;
    this.data = new Uint8Array(init.data);
  }
}

// ── Mock AudioContext ──────────────────────────────────────────────

class MockAudioWorkletNode {
  port = { postMessage: vi.fn(), onmessage: null as any };
  connect = vi.fn();
  disconnect = vi.fn();
}

class MockAudioContext {
  state = 'running';
  sampleRate = 48000;
  destination = {};
  audioWorklet = {
    addModule: vi.fn().mockResolvedValue(undefined),
  };
  createMediaStreamSource = vi.fn(() => ({ connect: vi.fn() }));
  createMediaStreamDestination = vi.fn(() => ({
    stream: new MockMediaStream([new MockMediaTrack('audio')]) as unknown as MediaStream,
  }));
  resume = vi.fn();
  close = vi.fn();
}

class MockMediaTrack {
  readonly kind: string;

  constructor(kind: string) {
    this.kind = kind;
  }
}

class MockMediaStream {
  private readonly tracks: any[];

  constructor(tracks: any[] = []) {
    this.tracks = [...tracks];
  }

  addTrack(track: any) {
    this.tracks.push(track);
  }

  getTracks() {
    return [...this.tracks];
  }
}

class MockBlobEvent extends Event {
  readonly data: Blob;

  constructor(type: string, data: Blob) {
    super(type);
    this.data = data;
  }
}

class MockMediaRecorder extends EventTarget {
  static instances: MockMediaRecorder[] = [];

  readonly stream: MockMediaStream;
  readonly options?: MediaRecorderOptions;
  readonly start = vi.fn();
  readonly stop = vi.fn();
  readonly requestData = vi.fn();
  state: RecordingState = 'inactive';
  ondataavailable: ((event: BlobEvent) => void) | null = null;
  onstop: ((event: Event) => void) | null = null;

  constructor(stream: MockMediaStream, options?: MediaRecorderOptions) {
    super();
    this.stream = stream;
    this.options = options;
    MockMediaRecorder.instances.push(this);
  }

  emitData(bytes: number[]) {
    const event = new MockBlobEvent(
      'dataavailable',
      new Blob([new Uint8Array(bytes)], { type: this.options?.mimeType ?? 'video/webm' }),
    ) as unknown as BlobEvent;
    this.ondataavailable?.(event);
  }

  emitStop() {
    this.state = 'inactive';
    const event = new Event('stop');
    this.onstop?.(event);
  }
}

class MockEncodedVideoIngressChunk {
  type: EncodedVideoChunkType;
  timestamp: number;
  byteLength: number;
  private readonly data: Uint8Array;

  constructor(type: EncodedVideoChunkType, timestamp: number, data: Uint8Array) {
    this.type = type;
    this.timestamp = timestamp;
    this.data = data;
    this.byteLength = data.byteLength;
  }

  copyTo(destination: AllowSharedBufferSource) {
    if (destination instanceof Uint8Array) {
      destination.set(this.data);
      return;
    }
    new Uint8Array(destination as ArrayBufferLike).set(this.data);
  }
}

class MockCameraVideoEncoder {
  static isConfigSupported = vi.fn().mockResolvedValue({ supported: true });
  encodeQueueSize = 0;
  private readonly output: (chunk: EncodedVideoChunk) => void;

  constructor(init: VideoEncoderInit) {
    this.output = init.output;
  }

  configure() {}
  close() {}
  flush() { return Promise.resolve(); }
  encode(_frame: VideoFrame, options?: VideoEncoderEncodeOptions) {
    this.output(new MockEncodedVideoIngressChunk(
      options?.keyFrame ? 'key' : 'delta',
      0,
      new Uint8Array([0, 0, 0, 1, options?.keyFrame ? 0x65 : 0x41]),
    ) as unknown as EncodedVideoChunk);
  }
}

class MockCameraVideoFrame {
  close() {}
}

// ── Setup/teardown ─────────────────────────────────────────────────

let mockTransport: ReturnType<typeof createMockTransport>;
let microphoneSupportSpy: ReturnType<typeof vi.spyOn>;
let cameraSupportSpy: ReturnType<typeof vi.spyOn>;
let canvasGetContextSpy: ReturnType<typeof installCanvasGetContextMock>;

beforeEach(() => {
  mockTransport = createMockTransport();
  microphoneSupportSpy = vi.spyOn(AudioController, 'isMicrophoneSupported').mockResolvedValue(true);
  cameraSupportSpy = vi.spyOn(CameraController, 'isSupported').mockResolvedValue(true);
  canvasGetContextSpy = installCanvasGetContextMock();

  // Install mocks on global
  (globalThis as any).WebTransport = vi.fn(function () { return mockTransport; });
  (globalThis as any).VideoDecoder = MockVideoDecoder;
  (globalThis as any).EncodedVideoChunk = MockEncodedVideoChunk;
  (globalThis as any).AudioContext = MockAudioContext;
  (globalThis as any).AudioWorkletNode = MockAudioWorkletNode;
  (globalThis as any).MediaStream = MockMediaStream;
  (globalThis as any).MediaRecorder = MockMediaRecorder;
  (globalThis as any).VideoEncoder = MockCameraVideoEncoder;
  (globalThis as any).VideoFrame = MockCameraVideoFrame;
  (globalThis as any).ImageData = class MockImageData {
    data: Uint8ClampedArray;
    width: number;
    height: number;

    constructor(data: Uint8ClampedArray, width: number, height: number) {
      this.data = data;
      this.width = width;
      this.height = height;
    }
  };

  // ResizeObserver mock
  (globalThis as any).ResizeObserver = vi.fn(function () { return {
    observe: vi.fn(),
    disconnect: vi.fn(),
    unobserve: vi.fn(),
  }; });

  // Clipboard mock
  Object.defineProperty(navigator, 'clipboard', {
    value: {
      writeText: vi.fn().mockResolvedValue(undefined),
      readText: vi.fn().mockResolvedValue(''),
    },
    configurable: true,
  });
  (globalThis.navigator as any).mediaDevices = {
    getUserMedia: vi.fn().mockResolvedValue({
      getTracks: () => [{ stop: vi.fn() }],
    } as unknown as MediaStream),
  };

  // URL mock
  (globalThis as any).URL.createObjectURL = vi.fn(() => 'blob:mock');
  (globalThis as any).URL.revokeObjectURL = vi.fn();

  // requestAnimationFrame mock
  (globalThis as any).requestAnimationFrame = vi.fn((cb: () => void) => {
    // Don't call cb to avoid infinite loop in tests
    return 1;
  });
  (globalThis as any).cancelAnimationFrame = vi.fn();
  Object.defineProperty(HTMLCanvasElement.prototype, 'captureStream', {
    configurable: true,
    writable: true,
    value: vi.fn(() => new MockMediaStream([new MockMediaTrack('video')]) as unknown as MediaStream),
  });

  MockVideoDecoder.instances = [];
  MockMediaRecorder.instances = [];
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

// ── Helper to create a connected session ───────────────────────────

function createContainer(): HTMLDivElement {
  const container = document.createElement('div');
  Object.defineProperty(container, 'clientWidth', { value: 800 });
  Object.defineProperty(container, 'clientHeight', { value: 600 });
  container.getBoundingClientRect = () => ({
    width: 800, height: 600, top: 0, left: 0, right: 800, bottom: 600,
    x: 0, y: 0, toJSON: () => {},
  });
  return container;
}

async function createSession(overrides: Record<string, any> = {}) {
  const container = createContainer();
  const { BpaneSession } = await import('../bpane.js');

  const session = await BpaneSession.connect({
    container,
    gatewayUrl: 'https://localhost:4433',
    token: 'test-token',
    hiDpi: false,
    clipboard: true,
    ...overrides,
  });

  return { session, container };
}

async function flushMicrotasks(count = 3): Promise<void> {
  for (let i = 0; i < count; i++) {
    await Promise.resolve();
  }
}

function getResolutionRequestFrames(): Uint8Array[] {
  return mockTransport._bidiStream.writable.chunks.filter((chunk) => (
    chunk[0] === CH_CONTROL
      && chunk.length >= 10
      && chunk[5] === CTRL_RESOLUTION_REQUEST
  ));
}

// ── Tests ──────────────────────────────────────────────────────────

describe('BpaneSession', () => {
  describe('connection lifecycle', () => {
    it('creates canvas and cursor overlay on connect', async () => {
      const { container } = await createSession();
      const canvases = container.querySelectorAll('canvas');
      expect(canvases.length).toBe(2); // main canvas + cursor overlay
    });

    it('sets canvas to 100% width/height', async () => {
      const { container } = await createSession();
      const canvas = container.querySelector('canvas')!;
      expect(canvas.style.width).toBe('100%');
      expect(canvas.style.height).toBe('100%');
    });

    it('hides native cursor on canvas', async () => {
      const { container } = await createSession();
      const canvas = container.querySelector('canvas')!;
      expect(canvas.style.cursor).toBe('none');
    });

    it('calls onConnect callback', async () => {
      const onConnect = vi.fn();
      await createSession({ onConnect });
      expect(onConnect).toHaveBeenCalledOnce();
    });

    it('reports render diagnostics for embedding clients', async () => {
      const { session } = await createSession();
      const diagnostics = session.getRenderDiagnostics();
      expect(diagnostics.backend).toBe('canvas2d');
      expect(diagnostics.reason).not.toBe('hardware-accelerated');
    });

    it('skips WebGL probing when canvas2d is forced', async () => {
      const { session } = await createSession({ renderBackend: 'canvas2d' });

      expect(session.getRenderDiagnostics()).toEqual({
        backend: 'canvas2d',
        renderer: null,
        vendor: null,
        software: false,
        reason: 'forced-canvas2d',
      });
      expect(canvasGetContextSpy.mock.calls.some(([contextId]) => contextId === 'webgl2')).toBe(false);
    });

    it('constructs WebTransport with correct URL', async () => {
      await createSession();
      expect(globalThis.WebTransport).toHaveBeenCalledOnce();
      const [url, opts] = (globalThis.WebTransport as ReturnType<typeof vi.fn>).mock.calls[0];
      // URL includes token and a unique nonce to prevent QUIC connection pooling
      expect(url).toMatch(/^https:\/\/localhost:4433\?access_token=test-token&urgent_stream=1&tile_group=zstd&_=\d+\.\w+$/);
      expect(opts).toEqual({});
    });

    it('constructs WebTransport with recorder client role when requested', async () => {
      await createSession({ clientRole: 'recorder' });
      expect(globalThis.WebTransport).toHaveBeenCalledOnce();
      const [url] = (globalThis.WebTransport as ReturnType<typeof vi.fn>).mock.calls[0];
      expect(url).toMatch(
        /^https:\/\/localhost:4433\?access_token=test-token&client_role=recorder&urgent_stream=1&tile_group=zstd&_=\d+\.\w+$/,
      );
    });

    it('removes canvas and cursor overlay on disconnect', async () => {
      const { session, container } = await createSession();
      session.disconnect();
      const canvases = container.querySelectorAll('canvas');
      expect(canvases.length).toBe(0);
    });

    it('calls onDisconnect on disconnect', async () => {
      const onDisconnect = vi.fn();
      const { session } = await createSession({ onDisconnect });
      session.disconnect();
      expect(onDisconnect).toHaveBeenCalledWith('user disconnected');
    });

    it('closes transport on disconnect', async () => {
      const { session } = await createSession();
      session.disconnect();
      expect(mockTransport.close).toHaveBeenCalled();
    });

    it('tears down mounted browser state when the transport closes first', async () => {
      const onDisconnect = vi.fn();
      const { session, container } = await createSession({ onDisconnect });

      expect(container.querySelectorAll('canvas')).toHaveLength(2);

      mockTransport._resolveClosed();
      await new Promise(resolve => setTimeout(resolve, 0));

      expect(container.querySelectorAll('canvas')).toHaveLength(0);
      expect(onDisconnect).toHaveBeenCalledWith('transport closed');

      session.disconnect();
      expect(onDisconnect).toHaveBeenCalledTimes(1);
      expect(container.querySelectorAll('canvas')).toHaveLength(0);
    });

    it('starts and stops programmatic recording from the composed session output', async () => {
      const { session } = await createSession();

      await session.startRecording({ frameRate: 24, mimeType: 'video/webm;codecs=vp9,opus' });

      expect(session.isRecording()).toBe(true);
      expect(MockMediaRecorder.instances).toHaveLength(1);
      expect(MockMediaRecorder.instances[0].start).toHaveBeenCalledOnce();
      expect((HTMLCanvasElement.prototype as any).captureStream).toHaveBeenCalledWith(24);

      MockMediaRecorder.instances[0].emitData(Array.from({ length: 2048 }, (_, index) => index % 256));
      vi.useFakeTimers();
      const stopPromise = session.stopRecording();
      await vi.advanceTimersByTimeAsync(1200);
      expect(MockMediaRecorder.instances[0].requestData).toHaveBeenCalledOnce();
      expect(MockMediaRecorder.instances[0].stop).toHaveBeenCalledOnce();
      MockMediaRecorder.instances[0].emitStop();

      const blob = await stopPromise;
      expect(blob.size).toBe(2048);
      expect(session.isRecording()).toBe(false);
    });
  });

  describe('page visibility', () => {
    let visibility: DocumentVisibilityState = 'visible';

    beforeEach(() => {
      visibility = 'visible';
      Object.defineProperty(document, 'visibilityState', {
        configurable: true,
        get: () => visibility,
      });
    });

    afterEach(() => {
      delete (document as { visibilityState?: unknown }).visibilityState;
    });

    function setVisibility(next: DocumentVisibilityState): void {
      visibility = next;
      document.dispatchEvent(new Event('visibilitychange'));
    }

    /** Payloads of the visibility messages written so far. */
    function visibilityFrames(): number[][] {
      return mockTransport._bidiStream.writable.chunks
        .filter((chunk) => chunk[0] === CH_CONTROL && chunk[5] === CTRL_VIEWER_VISIBILITY)
        .map((chunk) => Array.from(chunk.subarray(5)));
    }

    async function attachStream(): Promise<void> {
      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));
    }

    function connectUrl(): string {
      return (globalThis.WebTransport as ReturnType<typeof vi.fn>).mock.calls[0][0];
    }

    it('says when the page is hidden and shown, from the event itself', async () => {
      await createSession();
      await attachStream();
      expect(connectUrl()).not.toContain('hidden=');
      expect(visibilityFrames()).toEqual([]);

      setVisibility('hidden');
      setVisibility('hidden');
      setVisibility('visible');
      await flushMicrotasks();
      expect(visibilityFrames()).toEqual([[CTRL_VIEWER_VISIBILITY, 1], [CTRL_VIEWER_VISIBILITY, 0]]);
    });

    it('connects as hidden when the page is hidden, and says so only on a change', async () => {
      visibility = 'hidden';
      await createSession();
      expect(connectUrl()).toMatch(/&hidden=1&tile_group=zstd&_=/);
      await attachStream();
      expect(visibilityFrames()).toEqual([]);

      setVisibility('visible');
      await flushMicrotasks();
      expect(visibilityFrames()).toEqual([[CTRL_VIEWER_VISIBILITY, 0]]);
    });

    it('reports a change between connecting and the stream once the stream is there', async () => {
      await createSession();
      setVisibility('hidden');
      expect(visibilityFrames()).toEqual([]);
      await attachStream();
      expect(visibilityFrames()).toEqual([[CTRL_VIEWER_VISIBILITY, 1]]);
    });

    it('never makes the visibility message its first frame', async () => {
      // A locked resolution sends no resize request when the stream opens.
      const { BpaneSession } = await import('../bpane.js');
      const session = await BpaneSession.connect({
        container: createContainer(), gatewayUrl: 'https://localhost:4433', token: 'test-token',
      });
      vi.spyOn((session as any).surfaceRuntime, 'isResolutionLocked').mockReturnValue(true);
      await attachStream();
      expect(mockTransport._bidiStream.writable.chunks).toEqual([]);

      setVisibility('hidden');
      await flushMicrotasks();
      const chunks = mockTransport._bidiStream.writable.chunks;
      expect(chunks.map((chunk) => chunk[5])).toEqual([0x04, CTRL_VIEWER_VISIBILITY]);
    });

    it('stops listening when the session ends', async () => {
      const { session } = await createSession();
      await attachStream();
      session.disconnect();
      const written = mockTransport._bidiStream.writable.chunks.length;
      setVisibility('hidden');
      await flushMicrotasks();
      expect(mockTransport._bidiStream.writable.chunks).toHaveLength(written);
    });

    it('says nothing, and connects as before, with announceVisibility off', async () => {
      visibility = 'hidden';
      await createSession({ announceVisibility: false });
      expect(connectUrl()).not.toContain('hidden=');
      await attachStream();
      setVisibility('visible');
      setVisibility('hidden');
      await flushMicrotasks();
      expect(visibilityFrames()).toEqual([]);
    });
  });

  describe('stream handling', () => {
    it('reconnects instead of staying connected when the main stream cannot be read', async () => {
      vi.spyOn(console, 'error').mockImplementation(() => {});
      const onDisconnect = vi.fn();
      await createSession({ onDisconnect });
      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      // A length no gateway sends: nothing after it can be parsed.
      mockTransport._bidiStream.readable.pushValue(new Uint8Array([CH_CONTROL, 0xff, 0xff, 0xff, 0xff]));

      await vi.waitFor(() => expect(onDisconnect).toHaveBeenCalledWith('stream read failed'));
      expect(mockTransport.close).toHaveBeenCalled();
    });

    it('reads an urgent stream that arrives before the transport is ready', async () => {
      // A stream queued before the ready promise settles (Chromium delivered
      // it after, even with delay and loss) is read once the session is up.
      let ready = () => {};
      mockTransport.ready = new Promise<void>((resolve) => { ready = resolve; });
      const urgent = new MockReadableStream();
      const read = vi.spyOn(urgent.getReader(), 'read');
      mockTransport._incomingUni.getReader();
      mockTransport._incomingUni.pushValue(urgent);
      const connecting = createSession();
      await new Promise(r => setTimeout(r, 10));
      expect(read).not.toHaveBeenCalled();

      ready();
      await connecting;

      // The reader reads only while the session counts as connected.
      await vi.waitFor(() => expect(read).toHaveBeenCalled());
    });

    it('keeps the session and cancels the urgent stream when that stream cannot be read', async () => {
      vi.spyOn(console, 'error').mockImplementation(() => {});
      const onDisconnect = vi.fn();
      await createSession({ onDisconnect });
      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      const urgent = new MockReadableStream();
      const cancel = vi.spyOn(urgent.getReader(), 'cancel');
      mockTransport._incomingUni.pushValue(urgent);
      await new Promise(r => setTimeout(r, 10));

      urgent.pushValue(new Uint8Array([CH_CURSOR, 0xff, 0xff, 0xff, 0xff]));

      // Cancelled, the gateway moves cursor and audio frames to the main stream.
      await vi.waitFor(() => expect(cancel).toHaveBeenCalled());
      expect(onDisconnect).not.toHaveBeenCalled();
      expect(mockTransport.close).not.toHaveBeenCalled();
    });

    it('sets up send writer on first bidi stream', async () => {
      await createSession();
      // Push a bidi stream
      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);

      // Wait a tick for async handling
      await new Promise(r => setTimeout(r, 10));

      // Session should have written initial resize request to the stream
      const chunks = mockTransport._bidiStream.writable.chunks;
      expect(chunks.length).toBeGreaterThan(0);

      // First chunk should be a CONTROL frame (ResolutionRequest)
      const first = chunks[0];
      expect(first[0]).toBe(CH_CONTROL);
    });

    it('retries the initial resize after the bidi stream attaches', async () => {
      vi.useFakeTimers();
      await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await flushMicrotasks();

      expect(getResolutionRequestFrames()).toHaveLength(1);

      await vi.advanceTimersByTimeAsync(299);
      expect(getResolutionRequestFrames()).toHaveLength(1);

      await vi.advanceTimersByTimeAsync(1);
      expect(getResolutionRequestFrames()).toHaveLength(2);

      await vi.advanceTimersByTimeAsync(600);
      expect(getResolutionRequestFrames()).toHaveLength(3);

      await vi.advanceTimersByTimeAsync(900);
      const frames = getResolutionRequestFrames();
      expect(frames).toHaveLength(4);
      for (const frame of frames) {
        expect(Array.from(frame.subarray(5, 10))).toEqual([
          CTRL_RESOLUTION_REQUEST,
          0x20, 0x03, // 800
          0x58, 0x02, // 600
        ]);
      }
    });

    it('cancels pending initial resize retries on disconnect', async () => {
      vi.useFakeTimers();
      const { session } = await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await flushMicrotasks();

      const initialFrameCount = getResolutionRequestFrames().length;
      session.disconnect();

      await vi.advanceTimersByTimeAsync(2000);

      expect(getResolutionRequestFrames()).toHaveLength(initialFrameCount);
    });

    it('does not retry the initial resize after the session becomes resize locked', async () => {
      vi.useFakeTimers();
      await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await flushMicrotasks();

      const accessPayload = new Uint8Array(6);
      accessPayload[0] = 0x09; // ClientAccessState
      accessPayload[1] = 0x02; // resize locked only
      accessPayload[2] = 0x00; accessPayload[3] = 0x05; // 1280
      accessPayload[4] = 0xD0; accessPayload[5] = 0x02; // 720
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, accessPayload));
      await flushMicrotasks();

      const initialFrameCount = getResolutionRequestFrames().length;
      await vi.advanceTimersByTimeAsync(2000);

      expect(getResolutionRequestFrames()).toHaveLength(initialFrameCount);
    });

    it('processes incoming control frames', async () => {
      const onResolutionChange = vi.fn();
      await createSession({ onResolutionChange });

      // Push a bidi stream
      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      // Send a ResolutionAck via the readable side
      const ackPayload = new Uint8Array(5);
      ackPayload[0] = 0x02; // ResolutionAck
      ackPayload[1] = 0x00; ackPayload[2] = 0x05; // 1280
      ackPayload[3] = 0x00; ackPayload[4] = 0x03; // 768
      const frame = encodeFrame(CH_CONTROL, ackPayload);
      mockTransport._bidiStream.readable.pushValue(frame);

      await new Promise(r => setTimeout(r, 10));
      expect(onResolutionChange).toHaveBeenCalledWith(1280, 768);
    });

    it('handles SessionReady with flags', async () => {
      await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      // Send SessionReady with KEYBOARD_LAYOUT flag
      const readyPayload = new Uint8Array(3);
      readyPayload[0] = 0x03; // SessionReady
      readyPayload[1] = 1;    // version
      readyPayload[2] = 0x20; // flags: keyboard layout
      const frame = encodeFrame(CH_CONTROL, readyPayload);
      mockTransport._bidiStream.readable.pushValue(frame);

      await new Promise(r => setTimeout(r, 10));
      // Should send layout hint (keyboard layout frame on CONTROL channel)
      const chunks = mockTransport._bidiStream.writable.chunks;
      // Look for the CTRL_KEYBOARD_LAYOUT_INFO message (tag 0x06)
      const layoutFrame = chunks.find(c => c[0] === CH_CONTROL && c.length > 5 && c[5] === 0x06);
      expect(layoutFrame).toBeDefined();
    });

    it('reports session capabilities from SessionReady', async () => {
      const onCapabilitiesChange = vi.fn();
      await createSession({ onCapabilitiesChange });

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const readyPayload = new Uint8Array(3);
      readyPayload[0] = 0x03; // SessionReady
      readyPayload[1] = 1;    // version
      readyPayload[2] = 0x1d; // flags: audio + file transfer + microphone + camera
      const frame = encodeFrame(CH_CONTROL, readyPayload);
      mockTransport._bidiStream.readable.pushValue(frame);

      await new Promise(r => setTimeout(r, 10));
      expect(onCapabilitiesChange).toHaveBeenCalledWith({
        audio: true,
        microphone: true,
        camera: true,
        fileTransfer: true,
        keyboardLayout: false,
      });
    });

    it('suppresses camera capability when the browser lacks H.264 encoder support', async () => {
      const onCapabilitiesChange = vi.fn();
      cameraSupportSpy.mockResolvedValue(false);
      await createSession({ onCapabilitiesChange });

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const readyPayload = new Uint8Array(3);
      readyPayload[0] = 0x03; // SessionReady
      readyPayload[1] = 1;
      readyPayload[2] = 0x11; // audio + camera
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, readyPayload));

      await new Promise(r => setTimeout(r, 10));
      expect(onCapabilitiesChange).toHaveBeenCalledWith({
        audio: true,
        microphone: false,
        camera: false,
        fileTransfer: false,
        keyboardLayout: false,
      });
    });

    it('suppresses microphone capability when the browser lacks Opus encoder support', async () => {
      const onCapabilitiesChange = vi.fn();
      microphoneSupportSpy.mockResolvedValue(false);
      await createSession({ onCapabilitiesChange });

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const readyPayload = new Uint8Array(3);
      readyPayload[0] = 0x03; // SessionReady
      readyPayload[1] = 1;
      readyPayload[2] = 0x09; // audio + microphone
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, readyPayload));

      await new Promise(r => setTimeout(r, 10));
      expect(onCapabilitiesChange).toHaveBeenCalledWith({
        audio: true,
        microphone: false,
        camera: false,
        fileTransfer: false,
        keyboardLayout: false,
      });
    });

    it('drops viewer-only capabilities after ResolutionLocked', async () => {
      const onCapabilitiesChange = vi.fn();
      await createSession({ onCapabilitiesChange });

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const readyPayload = new Uint8Array(3);
      readyPayload[0] = 0x03; // SessionReady
      readyPayload[1] = 1;
      readyPayload[2] = 0x1d; // audio + file transfer + microphone + camera
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, readyPayload));
      await new Promise(r => setTimeout(r, 10));

      const lockedPayload = new Uint8Array(5);
      lockedPayload[0] = 0x08; // ResolutionLocked
      lockedPayload[1] = 0x00; lockedPayload[2] = 0x05; // 1280
      lockedPayload[3] = 0xD0; lockedPayload[4] = 0x02; // 720
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, lockedPayload));

      await new Promise(r => setTimeout(r, 10));
      expect(onCapabilitiesChange).toHaveBeenLastCalledWith({
        audio: true,
        microphone: false,
        camera: false,
        fileTransfer: false,
        keyboardLayout: false,
      });
    });

    it('keeps collaborative capabilities after resize-only client access state', async () => {
      const onCapabilitiesChange = vi.fn();
      await createSession({ onCapabilitiesChange });

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const readyPayload = new Uint8Array(3);
      readyPayload[0] = 0x03; // SessionReady
      readyPayload[1] = 1;
      readyPayload[2] = 0x3d; // audio + file transfer + microphone + camera + keyboard layout
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, readyPayload));
      await new Promise(r => setTimeout(r, 10));

      const accessPayload = new Uint8Array(6);
      accessPayload[0] = 0x09; // ClientAccessState
      accessPayload[1] = 0x02; // resize locked only
      accessPayload[2] = 0x00; accessPayload[3] = 0x05; // 1280
      accessPayload[4] = 0xD0; accessPayload[5] = 0x02; // 720
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, accessPayload));

      await new Promise(r => setTimeout(r, 10));
      expect(onCapabilitiesChange).toHaveBeenLastCalledWith({
        audio: true,
        microphone: true,
        camera: true,
        fileTransfer: true,
        keyboardLayout: true,
      });
    });

    it('keeps clipboard updates enabled for resize-locked collaborative clients', async () => {
      await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const accessPayload = new Uint8Array(6);
      accessPayload[0] = 0x09; // ClientAccessState
      accessPayload[1] = 0x02; // resize locked only
      accessPayload[2] = 0x00; accessPayload[3] = 0x05; // 1280
      accessPayload[4] = 0xD0; accessPayload[5] = 0x02; // 720
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, accessPayload));
      await new Promise(r => setTimeout(r, 10));

      const writeText = vi.mocked(navigator.clipboard.writeText);
      writeText.mockClear();

      const text = new TextEncoder().encode('collaborative clipboard');
      const clipPayload = new Uint8Array(5 + text.length);
      clipPayload[0] = 0x01;
      clipPayload[1] = text.length & 0xFF;
      clipPayload[2] = (text.length >> 8) & 0xFF;
      clipPayload[3] = (text.length >> 16) & 0xFF;
      clipPayload[4] = (text.length >> 24) & 0xFF;
      clipPayload.set(text, 5);
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CLIPBOARD, clipPayload));

      await new Promise(r => setTimeout(r, 10));
      expect(writeText).toHaveBeenCalledWith('collaborative clipboard');
    });

    it('keeps the local container size for resize-locked collaborative clients', async () => {
      const { container } = await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const accessPayload = new Uint8Array(6);
      accessPayload[0] = 0x09; // ClientAccessState
      accessPayload[1] = 0x02; // resize locked only
      accessPayload[2] = 0x00; accessPayload[3] = 0x05; // 1280
      accessPayload[4] = 0xD0; accessPayload[5] = 0x02; // 720
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, accessPayload));

      await new Promise(r => setTimeout(r, 10));

      const canvas = container.querySelector('canvas')!;
      expect(container.style.width).toBe('');
      expect(container.style.height).toBe('');
      expect(canvas.width).toBe(1280);
      expect(canvas.height).toBe(720);
      expect(canvas.style.width).toBe('100%');
      expect(canvas.style.height).toBe('100%');
    });

    it('restores promoted viewer capabilities after full SessionReady replay and unlock', async () => {
      const onCapabilitiesChange = vi.fn();
      await createSession({ onCapabilitiesChange });

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const readyPayload = new Uint8Array(3);
      readyPayload[0] = 0x03; // SessionReady
      readyPayload[1] = 1;
      readyPayload[2] = 0x01; // viewer-adapted SessionReady keeps audio only
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, readyPayload));
      await new Promise(r => setTimeout(r, 10));

      const viewerPayload = new Uint8Array(6);
      viewerPayload[0] = 0x09; // ClientAccessState
      viewerPayload[1] = 0x03; // view only + resize locked
      viewerPayload[2] = 0x00; viewerPayload[3] = 0x05; // 1280
      viewerPayload[4] = 0xD0; viewerPayload[5] = 0x02; // 720
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, viewerPayload));
      await new Promise(r => setTimeout(r, 10));

      const restoredReadyPayload = new Uint8Array(3);
      restoredReadyPayload[0] = 0x03; // SessionReady
      restoredReadyPayload[1] = 1;
      restoredReadyPayload[2] = 0x3d; // audio + file transfer + microphone + camera + keyboard layout
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, restoredReadyPayload));
      await new Promise(r => setTimeout(r, 10));

      const unlockedPayload = new Uint8Array(6);
      unlockedPayload[0] = 0x09; // ClientAccessState
      unlockedPayload[1] = 0x00;
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, unlockedPayload));

      await new Promise(r => setTimeout(r, 10));
      expect(onCapabilitiesChange).toHaveBeenLastCalledWith({
        audio: true,
        microphone: true,
        camera: true,
        fileTransfer: true,
        keyboardLayout: true,
      });
    });

    it('ignores clipboard updates for viewer sessions', async () => {
      await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const lockedPayload = new Uint8Array(5);
      lockedPayload[0] = 0x08; // ResolutionLocked
      lockedPayload[1] = 0x00; lockedPayload[2] = 0x05; // 1280
      lockedPayload[3] = 0xD0; lockedPayload[4] = 0x02; // 720
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, lockedPayload));
      await new Promise(r => setTimeout(r, 10));

      const writeText = vi.mocked(navigator.clipboard.writeText);
      writeText.mockClear();

      const text = new TextEncoder().encode('viewer clipboard');
      const clipPayload = new Uint8Array(5 + text.length);
      clipPayload[0] = 0x01;
      clipPayload[1] = text.length & 0xFF;
      clipPayload[2] = (text.length >> 8) & 0xFF;
      clipPayload[3] = (text.length >> 16) & 0xFF;
      clipPayload[4] = (text.length >> 24) & 0xFF;
      clipPayload.set(text, 5);
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CLIPBOARD, clipPayload));

      await new Promise(r => setTimeout(r, 10));
      expect(writeText).not.toHaveBeenCalled();
    });

    it('responds to Ping with Pong', async () => {
      await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      // Send a Ping
      const pingPayload = new Uint8Array(13);
      pingPayload[0] = 0x04; // Ping
      const pingView = new DataView(pingPayload.buffer);
      pingView.setUint32(1, 99, true); // seq=99
      pingView.setUint32(5, 12345, true); // timestamp low
      pingView.setUint32(9, 0, true); // timestamp high
      const frame = encodeFrame(CH_CONTROL, pingPayload);
      mockTransport._bidiStream.readable.pushValue(frame);

      await new Promise(r => setTimeout(r, 10));

      // Look for Pong response
      const chunks = mockTransport._bidiStream.writable.chunks;
      const pongFrame = chunks.find(c => {
        if (c[0] !== CH_CONTROL) return false;
        // Parse inner payload
        const len = c[1] | (c[2] << 8) | (c[3] << 16) | (c[4] << 24);
        if (len < 13) return false;
        return c[5] === 0x05; // Pong tag
      });
      expect(pongFrame).toBeDefined();
      // Verify seq was echoed
      if (pongFrame) {
        const pongView = new DataView(pongFrame.buffer, pongFrame.byteOffset + 6, 4);
        expect(pongView.getUint32(0, true)).toBe(99);
      }
    });

    it('keeps keyboard input frames under backpressure', async () => {
      const { session } = await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const writer = mockTransport._bidiStream.writable.getWriter();
      writer.desiredSize = 0;

      const payload = new Uint8Array(11);
      payload[0] = INPUT_KEY_EVENT_EX;
      payload[1] = 18; // KeyE
      payload[5] = 0; // key up
      payload[7] = 0xE9; // 'é'

      const chunks = mockTransport._bidiStream.writable.chunks;
      const initialCount = chunks.length;
      (session as any).sendFrame(CH_INPUT, payload);

      expect(chunks).toHaveLength(initialCount + 1);
      expect(chunks.at(-1)).toEqual(encodeFrame(CH_INPUT, payload));
    });

    it('drops mouse-move input frames under backpressure', async () => {
      const { session } = await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const writer = mockTransport._bidiStream.writable.getWriter();
      writer.desiredSize = 0;

      const payload = new Uint8Array(5);
      payload[0] = INPUT_MOUSE_MOVE;
      payload[1] = 0x10;
      payload[3] = 0x20;

      const chunks = mockTransport._bidiStream.writable.chunks;
      const initialCount = chunks.length;
      (session as any).sendFrame(CH_INPUT, payload);

      expect(chunks).toHaveLength(initialCount);
    });

    it('keeps only the latest pending camera frame under backpressure', async () => {
      vi.useFakeTimers();
      const { session } = await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await vi.advanceTimersByTimeAsync(10);

      const writer = mockTransport._bidiStream.writable.getWriter();
      writer.desiredSize = 0;

      expect((session as any).sendCameraFrame(new Uint8Array([0x01]))).toBe('queued');
      expect((session as any).sendCameraFrame(new Uint8Array([0x02]))).toBe('replaced');
      expect(mockTransport._bidiStream.writable.chunks.at(-1)).not.toEqual(encodeFrame(CH_VIDEO_IN, new Uint8Array([0x01])));

      writer.desiredSize = 1;
      await vi.advanceTimersByTimeAsync(60);

      expect(mockTransport._bidiStream.writable.chunks.at(-1)).toEqual(encodeFrame(CH_VIDEO_IN, new Uint8Array([0x02])));
      vi.useRealTimers();
    });
  });

  describe('clipboard', () => {
    it('writes received clipboard text to navigator.clipboard', async () => {
      await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const text = 'hello clipboard';
      const encoded = new TextEncoder().encode(text);
      const clipPayload = new Uint8Array(5 + encoded.length);
      clipPayload[0] = 0x01; // CLIP_TEXT
      clipPayload[1] = encoded.length & 0xFF;
      clipPayload[2] = (encoded.length >> 8) & 0xFF;
      clipPayload[3] = 0;
      clipPayload[4] = 0;
      clipPayload.set(encoded, 5);
      const frame = encodeFrame(CH_CLIPBOARD, clipPayload);
      mockTransport._bidiStream.readable.pushValue(frame);

      await new Promise(r => setTimeout(r, 10));
      expect(navigator.clipboard.writeText).toHaveBeenCalledWith('hello clipboard');
    });

    it('does not write clipboard when clipboard option is false', async () => {
      await createSession({ clipboard: false });

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const text = 'test';
      const encoded = new TextEncoder().encode(text);
      const clipPayload = new Uint8Array(5 + encoded.length);
      clipPayload[0] = 0x01;
      clipPayload[1] = encoded.length;
      clipPayload.set(encoded, 5);
      const frame = encodeFrame(CH_CLIPBOARD, clipPayload);
      mockTransport._bidiStream.readable.pushValue(frame);

      await new Promise(r => setTimeout(r, 10));
      expect(navigator.clipboard.writeText).not.toHaveBeenCalled();
    });
  });

  describe('cursor', () => {
    it('processes CursorMove messages', async () => {
      await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const cursorPayload = new Uint8Array(5);
      const view = new DataView(cursorPayload.buffer);
      view.setUint8(0, 0x01); // CursorMove
      view.setUint16(1, 100, true);
      view.setUint16(3, 200, true);
      const frame = encodeFrame(CH_CURSOR, cursorPayload);
      mockTransport._bidiStream.readable.pushValue(frame);

      // Should not throw
      await new Promise(r => setTimeout(r, 10));
    });

    it('keeps the last cursor position when CursorShape arrives without a move', async () => {
      const { container } = await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const cursorCanvas = container.querySelectorAll('canvas')[1] as HTMLCanvasElement;
      const cursorCtx = cursorCanvas.getContext('2d') as unknown as {
        drawImage: ReturnType<typeof vi.fn>;
      };

      const movePayload = new Uint8Array(5);
      const moveView = new DataView(movePayload.buffer);
      moveView.setUint8(0, 0x01); // CursorMove
      moveView.setUint16(1, 100, true);
      moveView.setUint16(3, 200, true);
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CURSOR, movePayload));
      await new Promise(r => setTimeout(r, 10));

      cursorCtx.drawImage.mockClear();

      const width = 16;
      const height = 16;
      const dataLen = width * height * 4;
      const shapePayload = new Uint8Array(11 + dataLen);
      const shapeView = new DataView(shapePayload.buffer);
      shapeView.setUint8(0, 0x02); // CursorShape
      shapeView.setUint16(1, width, true);
      shapeView.setUint16(3, height, true);
      shapeView.setUint8(5, 8); // hotspot_x
      shapeView.setUint8(6, 8); // hotspot_y
      shapeView.setUint32(7, dataLen, true);
      for (let i = 0; i < dataLen; i += 4) {
        shapePayload[11 + i] = 255;
        shapePayload[11 + i + 1] = 255;
        shapePayload[11 + i + 2] = 255;
        shapePayload[11 + i + 3] = 255;
      }
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CURSOR, shapePayload));

      await new Promise(r => setTimeout(r, 10));
      expect(cursorCtx.drawImage).toHaveBeenCalledTimes(1);
      expect(cursorCtx.drawImage.mock.calls[0]?.[1]).toBe(92);
      expect(cursorCtx.drawImage.mock.calls[0]?.[2]).toBe(192);
    });

    it('processes CursorShape messages', async () => {
      await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const width = 16;
      const height = 16;
      const dataLen = width * height * 4;
      const cursorPayload = new Uint8Array(11 + dataLen);
      const view = new DataView(cursorPayload.buffer);
      view.setUint8(0, 0x02); // CursorShape
      view.setUint16(1, width, true);
      view.setUint16(3, height, true);
      view.setUint8(5, 8);  // hotspot_x
      view.setUint8(6, 8);  // hotspot_y
      view.setUint32(7, dataLen, true);
      // Fill with white pixels
      for (let i = 0; i < dataLen; i += 4) {
        cursorPayload[11 + i] = 255; // R
        cursorPayload[11 + i + 1] = 255; // G
        cursorPayload[11 + i + 2] = 255; // B
        cursorPayload[11 + i + 3] = 255; // A
      }
      const frame = encodeFrame(CH_CURSOR, cursorPayload);
      mockTransport._bidiStream.readable.pushValue(frame);

      // Should not throw
      await new Promise(r => setTimeout(r, 10));
    });
  });

  describe('video decode', () => {
    function buildDatagram(opts: {
      nalId: number; fragSeq: number; fragTotal: number;
      isKeyframe: boolean; data: Uint8Array;
    }): Uint8Array {
      const buf = new Uint8Array(21 + opts.data.length);
      const view = new DataView(buf.buffer);
      view.setUint32(0, opts.nalId, true);
      view.setUint16(4, opts.fragSeq, true);
      view.setUint16(6, opts.fragTotal, true);
      view.setUint8(8, opts.isKeyframe ? 1 : 0);
      view.setUint32(9, 0, true); // pts_us low
      view.setUint32(13, 0, true); // pts_us high
      view.setUint32(17, opts.data.length, true);
      buf.set(opts.data, 21);
      return buf;
    }

    it('creates VideoDecoder on first video frame', async () => {
      await createSession();

      // SPS NAL
      const sps = buildDatagram({
        nalId: 1, fragSeq: 0, fragTotal: 1, isKeyframe: true,
        data: new Uint8Array([0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1f]),
      });
      // PPS NAL
      const pps = buildDatagram({
        nalId: 2, fragSeq: 0, fragTotal: 1, isKeyframe: true,
        data: new Uint8Array([0x00, 0x00, 0x01, 0x68, 0xce, 0x38, 0x80]),
      });
      // IDR NAL (type 5)
      const idr = buildDatagram({
        nalId: 3, fragSeq: 0, fragTotal: 1, isKeyframe: true,
        data: new Uint8Array([0x00, 0x00, 0x01, 0x65, 0x88, 0x84]),
      });

      // Send via stream (reliable path)
      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      // Send video frames via reliable stream
      const spsFrame = encodeFrame(CH_VIDEO, sps);
      const ppsFrame = encodeFrame(CH_VIDEO, pps);
      const idrFrame = encodeFrame(CH_VIDEO, idr);
      mockTransport._bidiStream.readable.pushValue(spsFrame);
      await new Promise(r => setTimeout(r, 10));
      mockTransport._bidiStream.readable.pushValue(ppsFrame);
      await new Promise(r => setTimeout(r, 10));
      mockTransport._bidiStream.readable.pushValue(idrFrame);
      await new Promise(r => setTimeout(r, 10));

      // VideoDecoder should have been created and configured
      expect(MockVideoDecoder.instances.length).toBeGreaterThan(0);
      const decoder = MockVideoDecoder.instances[0];
      expect(decoder.configured).toBe(true);
      expect(decoder.decodedChunks.length).toBe(1); // Only IDR is decoded (SPS/PPS are cached)
    });

    it('processes video datagrams', async () => {
      await createSession();

      // Send SPS, PPS, IDR via datagram
      const sps = buildDatagram({
        nalId: 1, fragSeq: 0, fragTotal: 1, isKeyframe: true,
        data: new Uint8Array([0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1f]),
      });
      const pps = buildDatagram({
        nalId: 2, fragSeq: 0, fragTotal: 1, isKeyframe: true,
        data: new Uint8Array([0x00, 0x00, 0x01, 0x68, 0xce, 0x38, 0x80]),
      });
      const idr = buildDatagram({
        nalId: 3, fragSeq: 0, fragTotal: 1, isKeyframe: true,
        data: new Uint8Array([0x00, 0x00, 0x01, 0x65, 0x88, 0x84]),
      });

      mockTransport._datagramReadable.pushValue(sps);
      mockTransport._datagramReadable.pushValue(pps);
      mockTransport._datagramReadable.pushValue(idr);

      await new Promise(r => setTimeout(r, 50));

      expect(MockVideoDecoder.instances.length).toBeGreaterThan(0);
    });

    it('filters SEI NALs (type 6)', async () => {
      await createSession();

      const sei = buildDatagram({
        nalId: 1, fragSeq: 0, fragTotal: 1, isKeyframe: false,
        data: new Uint8Array([0x00, 0x00, 0x01, 0x06, 0x05, 0x00]),
      });

      mockTransport._datagramReadable.pushValue(sei);
      await new Promise(r => setTimeout(r, 10));

      // No decoder should have been created for SEI alone
      // (SEI is accumulated, not decoded directly)
      if (MockVideoDecoder.instances.length > 0) {
        expect(MockVideoDecoder.instances[0].decodedChunks.length).toBe(0);
      }
    });
  });

  describe('cert hash', () => {
    it('passes cert hash to WebTransport options', async () => {
      // Mock fetch for cert hash
      const originalFetch = globalThis.fetch;
      const b64Hash = btoa(String.fromCharCode(...new Uint8Array(32).fill(0xAB)));
      globalThis.fetch = vi.fn().mockResolvedValue({
        ok: true,
        text: () => Promise.resolve(b64Hash),
      }) as any;

      try {
        await createSession({ certHashUrl: '/cert-hash' });
        // WebTransport should have been called with serverCertificateHashes
        expect(globalThis.WebTransport).toHaveBeenCalledWith(
          expect.any(String),
          expect.objectContaining({
            serverCertificateHashes: expect.arrayContaining([
              expect.objectContaining({ algorithm: 'sha-256' }),
            ]),
          }),
        );
      } finally {
        globalThis.fetch = originalFetch;
      }
    });

    it('continues without cert hash when fetch fails', async () => {
      const originalFetch = globalThis.fetch;
      globalThis.fetch = vi.fn().mockRejectedValue(new Error('network error')) as any;

      try {
        await createSession({ certHashUrl: '/cert-hash' });
        // Should still connect, just without cert hash
        expect(globalThis.WebTransport).toHaveBeenCalledWith(
          expect.any(String),
          {},
        );
      } finally {
        globalThis.fetch = originalFetch;
      }
    });
  });

  describe('hiDpi scaling', () => {
    it('cleans mounted surfaces if the initial display-state callback throws', async () => {
      const container = createContainer();
      await expect(createSession({ container,
        onDisplayStateChange: () => { throw new Error('caller display failure'); } }))
        .rejects.toThrow('caller display failure');
      expect(container.querySelectorAll('canvas')).toHaveLength(0);
    });

    it('exposes live physical display controls without replacing the session or transport', async () => {
      vi.useFakeTimers();
      const onDisplayStateChange = vi.fn();
      const { session, container } = await createSession({ captureScale: 1.5,
        captureSize: { width: 1280, height: 720 }, onDisplayStateChange });
      expect(session.getDisplayState()).toEqual({ captureScale: 1.5, resolutionLocked: false,
        width: 1280, height: 720 });
      expect(onDisplayStateChange).toHaveBeenCalledWith(session.getDisplayState());
      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await flushMicrotasks();
      const initialCount = getResolutionRequestFrames().length;
      const transports = vi.mocked(globalThis.WebTransport).mock.calls.length;
      const canvas = container.querySelector('canvas')!;
      session.setCaptureScale(2);
      session.setCaptureSize({ width: 1920, height: 1080 });
      await vi.advanceTimersByTimeAsync(150);
      expect(getResolutionRequestFrames()).toHaveLength(initialCount + 1);
      const latest = getResolutionRequestFrames().at(-1)!;
      expect(Array.from(latest.slice(5))).toEqual([0x01, 0x80, 0x07, 0x38, 0x04]);
      expect(container.querySelector('canvas')).toBe(canvas);
      expect([canvas.width, canvas.height]).toEqual([1920, 1080]);
      expect(vi.mocked(globalThis.WebTransport).mock.calls).toHaveLength(transports);
      expect(mockTransport.close).not.toHaveBeenCalled();
      session.disconnect();
    });

    it('reports acknowledged dimensions and resize-lock changes while protecting secondary viewers', async () => {
      vi.useFakeTimers();
      const onDisplayStateChange = vi.fn();
      const { session, container } = await createSession({ captureScale: 1,
        captureSize: { width: 1280, height: 720 }, onDisplayStateChange });
      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await flushMicrotasks();
      const injectControl = async (payload: number[]) => {
        mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, new Uint8Array(payload)));
        await flushMicrotasks(8);
      };
      await injectControl([0x02, 0x50, 0x05, 0x00, 0x03]); // ACK1360×768
      expect(session.getDisplayState()).toMatchObject({ width: 1360, height: 768 });
      await injectControl([0x09, 0x02, 0xFF, 0x04, 0xFF, 0x02]); // locked1279×767
      expect(onDisplayStateChange).toHaveBeenLastCalledWith({ captureScale: 1, resolutionLocked: true,
        width: 1279, height: 767 });
      const requests = getResolutionRequestFrames().length;
      const style = container.style.cssText;
      session.setCaptureScale(1.5);
      session.setCaptureSize({ width: 1920, height: 1080 });
      await vi.advanceTimersByTimeAsync(250);
      expect(getResolutionRequestFrames()).toHaveLength(requests);
      expect(session.getDisplayState()).toEqual({ captureScale: 1.5, resolutionLocked: true,
        width: 1279, height: 767 });
      expect(container.style.cssText).toBe(style);
      expect([container.querySelector('canvas')!.width, container.querySelector('canvas')!.height]).toEqual([1279, 767]);
      await injectControl([0x09, 0x00, 0, 0, 0, 0]);
      expect(onDisplayStateChange).toHaveBeenLastCalledWith(expect.objectContaining({ resolutionLocked: false }));
      expect(getResolutionRequestFrames()).toHaveLength(requests + 1);
      await injectControl([0x02, 0x80, 0x07, 0x38, 0x04]);
      expect(session.getDisplayState()).toEqual({ captureScale: 1.5, resolutionLocked: false,
        width: 1920, height: 1080 });
      const callbacks = onDisplayStateChange.mock.calls.length;
      session.disconnect();
      session.setCaptureScale(2);
      session.setCaptureSize({ width: 800, height: 600 });
      await vi.advanceTimersByTimeAsync(200);
      expect(onDisplayStateChange).toHaveBeenCalledTimes(callbacks);
    });

    it('applies devicePixelRatio when hiDpi is true', async () => {
      Object.defineProperty(window, 'devicePixelRatio', { value: 2, configurable: true });
      const { container } = await createSession({ hiDpi: true });
      const canvas = container.querySelector('canvas')!;
      // 800 * 2 = 1600, 600 * 2 = 1200
      expect(canvas.width).toBe(1600);
      expect(canvas.height).toBe(1200);
    });

    it('uses 1x scale when hiDpi is false', async () => {
      Object.defineProperty(window, 'devicePixelRatio', { value: 2, configurable: true });
      const { container } = await createSession({ hiDpi: false });
      const canvas = container.querySelector('canvas')!;
      expect(canvas.width).toBe(800);
      expect(canvas.height).toBe(600);
    });

    it('clamps scale to max 3', async () => {
      Object.defineProperty(window, 'devicePixelRatio', { value: 5, configurable: true });
      const { container } = await createSession({ hiDpi: true });
      const canvas = container.querySelector('canvas')!;
      // 800 * 3 = 2400
      expect(canvas.width).toBe(2400);
    });
  });

  describe('ping timer', () => {
    it('sends periodic pings', async () => {
      vi.useFakeTimers();
      await createSession();

      // Set up bidi stream so sendFrame works
      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await vi.advanceTimersByTimeAsync(10);

      // Advance past ping interval (5000ms)
      await vi.advanceTimersByTimeAsync(5100);

      const chunks = mockTransport._bidiStream.writable.chunks;
      // Should have at least the initial resize + 1 ping
      const pingFrames = chunks.filter(c => {
        if (c[0] !== CH_CONTROL) return false;
        const len = c[1] | (c[2] << 8) | (c[3] << 16) | (c[4] << 24);
        return len >= 13 && c[5] === 0x04; // Ping tag
      });
      expect(pingFrames.length).toBeGreaterThanOrEqual(1);

      vi.useRealTimers();
    });

    it('stops pings after disconnect', async () => {
      vi.useFakeTimers();
      const { session } = await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await vi.advanceTimersByTimeAsync(10);

      session.disconnect();

      const chunksBefore = mockTransport._bidiStream.writable.chunks.length;
      await vi.advanceTimersByTimeAsync(10000);
      // No more chunks should be written after disconnect
      expect(mockTransport._bidiStream.writable.chunks.length).toBe(chunksBefore);

      vi.useRealTimers();
    });
  });

  describe('error handling', () => {
    it('rejects connect when container is not an HTMLElement', async () => {
      const { BpaneSession } = await import('../bpane.js');
      const { ValidationError } = await import('../shared/errors.js');

      const error = await BpaneSession.connect({
        container: null as unknown as HTMLElement,
        gatewayUrl: 'https://localhost:4433',
        token: 'test',
      }).catch((caught) => caught);

      expect(error).toBeInstanceOf(ValidationError);
      expect(error).toMatchObject({
        code: 'bpane.connect.invalid_container',
        message: 'BpaneSession.connect requires a valid container HTMLElement',
      });
    });

    it('rejects connect when gatewayUrl is empty', async () => {
      const { BpaneSession } = await import('../bpane.js');
      const { ValidationError } = await import('../shared/errors.js');

      const error = await BpaneSession.connect({
        container: createContainer(),
        gatewayUrl: '   ',
        token: 'test',
      }).catch((caught) => caught);

      expect(error).toBeInstanceOf(ValidationError);
      expect(error).toMatchObject({
        code: 'bpane.connect.invalid_gateway_url',
        message: 'BpaneSession.connect requires a non-empty gatewayUrl',
      });
    });

    it('rejects connect when token is empty', async () => {
      const { BpaneSession } = await import('../bpane.js');
      const { ValidationError } = await import('../shared/errors.js');

      const error = await BpaneSession.connect({
        container: createContainer(),
        gatewayUrl: 'https://localhost:4433',
        token: '   ',
      }).catch((caught) => caught);

      expect(error).toBeInstanceOf(ValidationError);
      expect(error).toMatchObject({
        code: 'bpane.connect.invalid_access_token',
        message: 'BpaneSession.connect requires a non-empty connectTicket, accessToken, or token',
      });
    });

    it('rejects connect when WebTransport is unavailable', async () => {
      const onError = vi.fn();
      (globalThis as any).WebTransport = undefined;
      const { BpaneSession } = await import('../bpane.js');
      const { UnsupportedFeatureError } = await import('../shared/errors.js');
      const container = createContainer();

      const error = await BpaneSession.connect({
        container,
        gatewayUrl: 'https://localhost:4433',
        token: 'test',
        onError,
      }).catch((caught) => caught);

      expect(error).toBeInstanceOf(UnsupportedFeatureError);
      expect(error).toMatchObject({
        code: 'bpane.transport.webtransport_unavailable',
        message: 'WebTransport is unavailable in this browser',
      });
      expect(onError).toHaveBeenCalledWith(error);
      expect(container.querySelectorAll('canvas')).toHaveLength(0);
    });

    it('rejects microphone start when disabled in session options', async () => {
      const { session } = await createSession({ microphone: false });
      await expect(session.startMicrophone()).rejects.toThrow('microphone input is disabled in session options');
    });

    it('rejects microphone start when browser Opus encoding is unavailable', async () => {
      microphoneSupportSpy.mockResolvedValue(false);
      const { session } = await createSession();
      await expect(session.startMicrophone()).rejects.toThrow('browser Opus microphone encoding is unavailable');
    });

    it('rejects microphone start for viewer sessions', async () => {
      const { session } = await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const lockedPayload = new Uint8Array(5);
      lockedPayload[0] = 0x08; // ResolutionLocked
      lockedPayload[1] = 0x00; lockedPayload[2] = 0x05; // 1280
      lockedPayload[3] = 0xD0; lockedPayload[4] = 0x02; // 720
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, lockedPayload));

      await new Promise(r => setTimeout(r, 10));
      await expect(session.startMicrophone()).rejects.toThrow('microphone input is disabled for viewer sessions');
    });

    it('rejects camera start when browser H.264 encoding is unavailable', async () => {
      cameraSupportSpy.mockResolvedValue(false);
      const { session } = await createSession();
      await expect(session.startCamera()).rejects.toThrow('camera video encoding is not supported in this browser');
    });

    it('rejects file upload for viewer sessions', async () => {
      const { session } = await createSession();

      mockTransport._incomingBidi.pushValue(mockTransport._bidiStream);
      await new Promise(r => setTimeout(r, 10));

      const lockedPayload = new Uint8Array(5);
      lockedPayload[0] = 0x08; // ResolutionLocked
      lockedPayload[1] = 0x00; lockedPayload[2] = 0x05; // 1280
      lockedPayload[3] = 0xD0; lockedPayload[4] = 0x02; // 720
      mockTransport._bidiStream.readable.pushValue(encodeFrame(CH_CONTROL, lockedPayload));

      await new Promise(r => setTimeout(r, 10));
      const file = new File(['viewer'], 'viewer.txt', { type: 'text/plain' });
      await expect(session.uploadFiles([file])).rejects.toThrow('file upload is disabled for viewer sessions');
    });

    it('calls onError when WebTransport fails', async () => {
      const onError = vi.fn();
      const container = createContainer();
      (globalThis as any).WebTransport = vi.fn(() => ({
        ready: Promise.reject(new Error('connection failed')),
        closed: new Promise(() => {}),
        close: vi.fn(),
        incomingBidirectionalStreams: { getReader: () => new MockReader() },
        datagrams: { readable: { getReader: () => new MockReader() } },
      }));

      const { BpaneSession } = await import('../bpane.js');

      await expect(BpaneSession.connect({
        container,
        gatewayUrl: 'https://localhost:4433',
        token: 'test',
        onError,
      })).rejects.toThrow('connection failed');

      expect(onError).toHaveBeenCalled();
      expect(container.querySelectorAll('canvas')).toHaveLength(0);
    });
  });
});
