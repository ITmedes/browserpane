//! The commands inside a [`TileMessage::Group`].
//!
//! A group's `data` decompresses to `raw_len` bytes: `count` tile command
//! payloads, each as a little-endian `u32` length and the payload, nothing
//! before, between or after them. Only draw commands travel in a group
//! (Fill, CacheHit, Qoi, Zstd), so everything that changes how later
//! commands apply (grid, offsets, draw mode, scroll copies, video regions,
//! batch boundaries) stays outside, in its place. A receiver applies the
//! commands in order exactly as if they had arrived one by one where the
//! group arrived. Compression is the caller's: this crate is `no_std`.

use alloc::vec::Vec;

use super::FrameError;
use crate::TileMessage;

/// Codec of a group whose `data` is one zstd frame.
pub const TILE_GROUP_ZSTD: u8 = 1;
/// Most bytes a group may decompress to: the protocol's payload bound.
pub const MAX_TILE_GROUP_RAW_BYTES: u32 = 16 * 1024 * 1024;
/// Most commands in a group: eight times the largest batch the GPU tail
/// writes (510 tiles at 1920x1080) and room for the CPU host's static grid.
pub const MAX_TILE_GROUP_COMMANDS: u16 = 4096;

const CACHE_HIT: u8 = 0x02;
const FILL: u8 = 0x03;
const QOI: u8 = 0x04;
const ZSTD: u8 = 0x0C;

/// Whether a tile command payload may travel inside a group.
pub fn tile_group_member(payload: &[u8]) -> bool {
    matches!(payload.first(), Some(&(CACHE_HIT | FILL | QOI | ZSTD)))
}

/// The bytes a group's data decompresses to, for these payloads in order.
/// The caller passes only [`tile_group_member`] payloads.
pub fn pack_tile_group<'a>(payloads: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut raw = Vec::new();
    for payload in payloads {
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(payload);
    }
    raw
}

/// The command payloads of a group's decompressed bytes, in order. Rejects
/// a count other than `count`, bytes left over, an empty or truncated
/// command, a command that may not be grouped (a group inside a group among
/// them) and a member that does not decode.
pub fn unpack_tile_group(raw: &[u8], count: u16) -> Result<Vec<&[u8]>, FrameError> {
    let mut payloads = Vec::with_capacity(usize::from(count));
    let mut rest = raw;
    while !rest.is_empty() {
        if payloads.len() == usize::from(count) {
            return Err(FrameError::TrailingData(rest.len()));
        }
        let (length, tail) = rest
            .split_first_chunk::<4>()
            .ok_or(FrameError::BufferTooShort {
                expected: 4,
                available: rest.len(),
            })?;
        let length = u32::from_le_bytes(*length) as usize;
        if tail.len() < length {
            return Err(FrameError::BufferTooShort {
                expected: length,
                available: tail.len(),
            });
        }
        let (payload, tail) = tail.split_at(length);
        if !tile_group_member(payload) {
            return Err(FrameError::InvalidFieldValue {
                field: "tile_group_member",
                value: payload.first().copied().map_or(u64::MAX, u64::from),
            });
        }
        TileMessage::decode(payload)?;
        payloads.push(payload);
        rest = tail;
    }
    if payloads.len() != usize::from(count) {
        return Err(FrameError::InvalidFieldValue {
            field: "tile_group_count",
            value: payloads.len() as u64,
        });
    }
    Ok(payloads)
}
