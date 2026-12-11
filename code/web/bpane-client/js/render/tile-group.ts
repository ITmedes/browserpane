import { decompress } from 'fzstd';

/**
 * Compressed groups of tile draw commands (tag 0x0F).
 *
 * The host may send a run of a batch's draw commands (Fill, CacheHit, QOI,
 * Zstd) as one zstd frame. The gateway passes groups only to a viewer that
 * offered them (`tile_group=zstd` on the connect URL) and expands them for
 * every other viewer. A group stands for exactly its commands at its own
 * place: the viewer handles each as if it had arrived on its own.
 *
 * Layout: tag, codec (1 = zstd), command count (u16), decompressed length
 * (u32), compressed length (u32), compressed bytes. The decompressed bytes are
 * the commands, each a u32 length and the command payload, nothing else.
 */
export const TILE_GROUP = 0x0F;
export const TILE_GROUP_OFFER = 'tile_group=zstd';

const TILE_GROUP_ZSTD = 1;
const MAX_RAW_BYTES = 16 * 1024 * 1024;
const MAX_COMMANDS = 4096;
const HEADER_BYTES = 12;
const MEMBER_TAGS = new Set([0x02, 0x03, 0x04, 0x0C]);
const ZSTD_MAGIC = 0xFD2FB528;

/**
 * A QOI command for tile (0, 0) with no image. Drawing it fails, which takes
 * the viewer's existing recovery for an undecodable tile: the batch is not
 * acknowledged and a fresh snapshot is requested. A group that does not
 * expand stands for commands the viewer cannot apply, so it becomes this.
 */
export const UNDRAWABLE_TILE_COMMAND: Uint8Array = (() => {
  const command = new Uint8Array(17);
  command[0] = 0x04;
  return command;
})();

export function isTileGroup(payload: Uint8Array): boolean {
  return payload.length > 0 && payload[0] === TILE_GROUP;
}

/** Frame_Content_Size of a single zstd frame, or null when it is absent or unreadable. */
function zstdContentSize(data: Uint8Array): number | null {
  if (data.length < 6) return null;
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
  if (view.getUint32(0, true) !== ZSTD_MAGIC) return null;
  const descriptor = view.getUint8(4);
  const sizeFlag = descriptor >> 6;
  const singleSegment = (descriptor & 0x20) !== 0;
  const dictionaryBytes = [0, 1, 2, 4][descriptor & 0x03] ?? 0;
  const at = 5 + (singleSegment ? 0 : 1) + dictionaryBytes;
  const sizeBytes = [singleSegment ? 1 : 0, 2, 4, 8][sizeFlag] ?? 0;
  if (sizeBytes === 0 || at + sizeBytes > data.length) return null;
  switch (sizeBytes) {
    case 1: return view.getUint8(at);
    case 2: return view.getUint16(at, true) + 256;
    case 4: return view.getUint32(at, true);
    default: {
      const size = view.getBigUint64(at, true);
      return size <= BigInt(MAX_RAW_BYTES) ? Number(size) : null;
    }
  }
}

/**
 * The command payloads a group stands for, in order. A group that is
 * malformed, does not decompress to its declared length or holds anything
 * but draw commands yields `[UNDRAWABLE_TILE_COMMAND]`.
 */
export function expandTileGroup(
  payload: Uint8Array,
  decompressFn: (data: Uint8Array, out: Uint8Array) => Uint8Array = decompress,
): Uint8Array[] {
  if (payload.length < HEADER_BYTES || payload[0] !== TILE_GROUP) return [UNDRAWABLE_TILE_COMMAND];
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  const count = view.getUint16(2, true);
  const rawLength = view.getUint32(4, true);
  const dataLength = view.getUint32(8, true);
  if (payload[1] !== TILE_GROUP_ZSTD || count === 0 || count > MAX_COMMANDS
    || rawLength < 5 * count || rawLength > MAX_RAW_BYTES
    || dataLength === 0 || HEADER_BYTES + dataLength > payload.length) {
    return [UNDRAWABLE_TILE_COMMAND];
  }
  const data = payload.subarray(HEADER_BYTES, HEADER_BYTES + dataLength);
  // Allocate only what the header declares, and only if the frame agrees.
  if (zstdContentSize(data) !== rawLength) return [UNDRAWABLE_TILE_COMMAND];
  let raw: Uint8Array;
  try {
    raw = decompressFn(data, new Uint8Array(rawLength));
  } catch {
    return [UNDRAWABLE_TILE_COMMAND];
  }
  return splitMembers(raw, rawLength, count) ?? [UNDRAWABLE_TILE_COMMAND];
}

function splitMembers(raw: Uint8Array, rawLength: number, count: number): Uint8Array[] | null {
  if (raw.length !== rawLength) return null;
  const view = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
  const members: Uint8Array[] = [];
  let at = 0;
  while (at < raw.length) {
    if (members.length === count || at + 4 > raw.length) return null;
    const length = view.getUint32(at, true);
    at += 4;
    if (length === 0 || at + length > raw.length || !MEMBER_TAGS.has(view.getUint8(at))) return null;
    members.push(raw.subarray(at, at + length));
    at += length;
  }
  return members.length === count ? members : null;
}
