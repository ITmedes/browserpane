import { describe, expect, it, vi } from 'vitest';
import fixtures from '../../../../shared/bpane-protocol/tests/fixtures/hermes-browser.json';
import { CTRL_VIEWER_VISIBILITY } from '../protocol.js';
import { GpuFrameAck } from '../render/gpu-frame-ack.js';
import { parseTileMessage } from '../render/tile-message-parser.js';

const bytes = (hex: string): Uint8Array => Uint8Array.from(
  hex.match(/../g)!.map(value => Number.parseInt(value, 16)),
);

describe('shared Hermes wire additions', () => {
  it('pins the visibility message sent by the client against the Rust codec', () => {
    expect(new Uint8Array([CTRL_VIEWER_VISIBILITY, 0])).toEqual(bytes(fixtures.visibilityShown));
    expect(new Uint8Array([CTRL_VIEWER_VISIBILITY, 1])).toEqual(bytes(fixtures.visibilityHidden));
  });

  it('decodes the Rust GPU lease and returns exact accepted/rejected acknowledgements', () => {
    const begin = parseTileMessage(bytes(fixtures.gpuBegin));
    expect(begin).toEqual({ type: 'gpu-begin', epoch: 0x0102030405060708n, frameSeq: 0x11223344 });
    for (const [rejected, fixture] of [[false, fixtures.gpuAck], [true, fixtures.gpuReject]] as const) {
      const send = vi.fn();
      const ack = new GpuFrameAck();
      ack.setSender(send);
      ack.begin(0x0102030405060708n, 0x11223344);
      ack.finish(0x11223344, rejected);
      expect(send).toHaveBeenCalledExactlyOnceWith(bytes(fixture));
    }
  });
});
