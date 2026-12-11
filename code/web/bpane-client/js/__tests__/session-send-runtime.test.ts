import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  CH_AUDIO_IN,
  CH_CLIPBOARD,
  CH_CONTROL,
  CH_FILE_UP,
  CH_INPUT,
  CH_VIDEO_IN,
  CTRL_KEYBOARD_LAYOUT,
  encodeFrame,
  INPUT_KEY_EVENT_EX,
  INPUT_MOUSE_MOVE,
} from '../protocol.js';
import { SessionSendRuntime } from '../session-send-runtime.js';

class MockWriter {
  desiredSize: number | null = 1;
  writes: Uint8Array[] = [];

  async write(data: Uint8Array): Promise<void> {
    this.writes.push(new Uint8Array(data));
  }
}

function createRuntime(options: {
  viewerRestricted?: boolean;
} = {}) {
  let viewerRestricted = options.viewerRestricted ?? false;
  const recordTx = vi.fn();
  const onWriteError = vi.fn();
  const writer = new MockWriter();
  const runtime = new SessionSendRuntime({
    isViewerRestricted: () => viewerRestricted,
    recordTx,
    onWriteError,
    setTimeoutFn: window.setTimeout.bind(window),
    clearTimeoutFn: window.clearTimeout.bind(window),
  });

  return {
    runtime,
    writer,
    recordTx,
    onWriteError,
    setViewerRestricted: (value: boolean) => {
      viewerRestricted = value;
    },
  };
}

describe('SessionSendRuntime', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('queues frames before a writer is attached and flushes them in order', () => {
    const {
      runtime,
      writer,
      recordTx,
    } = createRuntime();
    const onAttached = vi.fn();
    const pingPayload = new Uint8Array([0x04]);
    const tilePayload = new Uint8Array([0x09, 0x01]);

    runtime.sendFrame(CH_CONTROL, pingPayload);
    runtime.sendFrame(CH_FILE_UP, tilePayload);
    runtime.attachWriter(writer as unknown as WritableStreamDefaultWriter<Uint8Array>, onAttached);

    expect(writer.writes).toEqual([
      encodeFrame(CH_CONTROL, pingPayload),
      encodeFrame(CH_FILE_UP, tilePayload),
    ]);
    expect(recordTx).toHaveBeenNthCalledWith(1, CH_CONTROL, encodeFrame(CH_CONTROL, pingPayload).length);
    expect(recordTx).toHaveBeenNthCalledWith(2, CH_FILE_UP, encodeFrame(CH_FILE_UP, tilePayload).length);
    expect(onAttached).toHaveBeenCalledOnce();
  });

  it('blocks viewer-only channels but still allows non-layout control messages', () => {
    const {
      runtime,
      writer,
      setViewerRestricted,
    } = createRuntime();
    runtime.attachWriter(writer as unknown as WritableStreamDefaultWriter<Uint8Array>);
    setViewerRestricted(true);

    runtime.sendFrame(CH_INPUT, new Uint8Array([INPUT_MOUSE_MOVE, 0, 0, 0, 0]));
    runtime.sendFrame(CH_CLIPBOARD, new Uint8Array([0x01]));
    runtime.sendFrame(CH_AUDIO_IN, new Uint8Array([0x01]));
    runtime.sendFrame(CH_VIDEO_IN, new Uint8Array([0x01]));
    runtime.sendFrame(CH_FILE_UP, new Uint8Array([0x01]));
    runtime.sendFrame(CH_CONTROL, new Uint8Array([CTRL_KEYBOARD_LAYOUT]));
    runtime.sendFrame(CH_CONTROL, new Uint8Array([0x04]));

    expect(writer.writes).toEqual([
      encodeFrame(CH_CONTROL, new Uint8Array([0x04])),
    ]);
  });

  it('withholds mouse moves under backpressure and delivers the latest before other input', () => {
    const {
      runtime,
      writer,
      recordTx,
    } = createRuntime();
    runtime.attachWriter(writer as unknown as WritableStreamDefaultWriter<Uint8Array>);
    writer.desiredSize = 0;

    const mousePayload = new Uint8Array([INPUT_MOUSE_MOVE, 0x10, 0x00, 0x20, 0x00]);
    const keyPayload = new Uint8Array(11);
    keyPayload[0] = INPUT_KEY_EVENT_EX;
    keyPayload[1] = 18;
    keyPayload[5] = 0;
    keyPayload[7] = 0xe9;

    const stalePayload = new Uint8Array([INPUT_MOUSE_MOVE, 0x01, 0x00, 0x02, 0x00]);
    runtime.sendFrame(CH_INPUT, stalePayload);
    runtime.sendFrame(CH_INPUT, mousePayload);
    expect(writer.writes).toEqual([]);
    runtime.sendFrame(CH_INPUT, keyPayload);

    // The key acts at the newest pointer position; the superseded one is never sent.
    expect(writer.writes).toEqual([
      encodeFrame(CH_INPUT, mousePayload),
      encodeFrame(CH_INPUT, keyPayload),
    ]);
    expect(recordTx).toHaveBeenCalledTimes(2);
  });

  it('delivers the final withheld pointer position once the stream drains', async () => {
    const { runtime, writer } = createRuntime();
    let drained!: () => void;
    const stalled = Object.assign(writer, { ready: new Promise<void>((resolve) => { drained = resolve; }) });
    runtime.attachWriter(stalled as unknown as WritableStreamDefaultWriter<Uint8Array>);
    writer.desiredSize = 0;

    runtime.sendFrame(CH_INPUT, new Uint8Array([INPUT_MOUSE_MOVE, 0x01, 0x00, 0x02, 0x00]));
    const last = new Uint8Array([INPUT_MOUSE_MOVE, 0x30, 0x00, 0x40, 0x00]);
    runtime.sendFrame(CH_INPUT, last);
    await Promise.resolve();
    expect(writer.writes).toEqual([]);

    writer.desiredSize = 1;
    drained();
    await Promise.resolve(); await Promise.resolve();
    expect(writer.writes).toEqual([encodeFrame(CH_INPUT, last)]);
  });

  it('forgets a withheld position when a newer move goes out directly', async () => {
    const { runtime, writer } = createRuntime();
    let drained!: () => void;
    const stalled = Object.assign(writer, { ready: new Promise<void>((resolve) => { drained = resolve; }) });
    runtime.attachWriter(stalled as unknown as WritableStreamDefaultWriter<Uint8Array>);
    writer.desiredSize = 0;
    runtime.sendFrame(CH_INPUT, new Uint8Array([INPUT_MOUSE_MOVE, 0x01, 0x00, 0x02, 0x00]));

    writer.desiredSize = 1;
    const newer = new Uint8Array([INPUT_MOUSE_MOVE, 0x05, 0x00, 0x06, 0x00]);
    runtime.sendFrame(CH_INPUT, newer);
    drained();
    await Promise.resolve(); await Promise.resolve();
    expect(writer.writes).toEqual([encodeFrame(CH_INPUT, newer)]);
  });

  it('reports writable at once when uncongested and waits for the drain otherwise', async () => {
    const { runtime, writer } = createRuntime();
    await runtime.whenWritable(); // No writer yet: frames queue, nothing to wait for.
    let drained!: () => void;
    const stalled = Object.assign(writer, { ready: new Promise<void>((resolve) => { drained = resolve; }) });
    runtime.attachWriter(stalled as unknown as WritableStreamDefaultWriter<Uint8Array>);
    await runtime.whenWritable();

    writer.desiredSize = 0;
    let resumed = false;
    const waiting = runtime.whenWritable().then(() => { resumed = true; });
    await Promise.resolve(); await Promise.resolve();
    expect(resumed).toBe(false);
    drained();
    await waiting;
    expect(resumed).toBe(true);
  });

  it('keeps only the latest pending camera frame under backpressure and flushes it later', async () => {
    vi.useFakeTimers();
    const {
      runtime,
      writer,
      recordTx,
    } = createRuntime();
    runtime.attachWriter(writer as unknown as WritableStreamDefaultWriter<Uint8Array>);
    writer.desiredSize = 0;

    expect(runtime.sendCameraFrame(new Uint8Array([0x01]))).toBe('queued');
    expect(runtime.sendCameraFrame(new Uint8Array([0x02]))).toBe('replaced');
    expect(writer.writes).toHaveLength(0);

    writer.desiredSize = 1;
    await vi.advanceTimersByTimeAsync(60);

    expect(writer.writes).toEqual([
      encodeFrame(CH_VIDEO_IN, new Uint8Array([0x02])),
    ]);
    expect(recordTx).toHaveBeenCalledWith(CH_VIDEO_IN, encodeFrame(CH_VIDEO_IN, new Uint8Array([0x02])).length);
  });

  it('sends zero-length camera stop frames immediately and clears queued camera state', () => {
    const {
      runtime,
      writer,
      recordTx,
    } = createRuntime();
    runtime.attachWriter(writer as unknown as WritableStreamDefaultWriter<Uint8Array>);
    writer.desiredSize = 0;

    expect(runtime.sendCameraFrame(new Uint8Array([0x01]))).toBe('queued');
    expect(runtime.sendCameraFrame(new Uint8Array())).toBe('sent');

    expect(writer.writes).toEqual([
      encodeFrame(CH_VIDEO_IN, new Uint8Array()),
    ]);
    expect(recordTx).toHaveBeenCalledWith(CH_VIDEO_IN, encodeFrame(CH_VIDEO_IN, new Uint8Array()).length);
  });
});
