//! Compressed groups of tile draw commands (`TileMessage::Group`).
//!
//! The host may send a batch's draw commands as one zstd frame. A viewer
//! receives the group as it is only when it offered `tile_group=zstd` on its
//! connect URL and uses the pre-negotiation (legacy) profile, which applies
//! no per-command capability filter. Every other viewer gets the commands
//! expanded, in order and at the group's place, and each of them passes the
//! usual delivery checks of its protocol. A group that does not expand fails
//! the viewer closed, as any other malformed dependent tile command does.

use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{unpack_tile_group, Frame, FrameError};
use bpane_protocol::TileMessage;

const TILE_GROUP: u8 = 0x0F;

/// Whether the connect request's query offers zstd tile groups.
pub(super) fn offers_tile_groups(path: &str) -> bool {
    path.split('?')
        .nth(1)
        .is_some_and(|query| query.split('&').any(|param| param == "tile_group=zstd"))
}

pub(super) fn is_tile_group(frame: &Frame) -> bool {
    frame.channel == ChannelId::Tiles && frame.payload.first() == Some(&TILE_GROUP)
}

/// The commands of a group as the frames they stand for.
pub(super) fn expand_tile_group(frame: &Frame) -> Result<Vec<Frame>, FrameError> {
    let TileMessage::Group {
        count,
        raw_len,
        data,
        ..
    } = TileMessage::decode(&frame.payload)?
    else {
        return Err(FrameError::InvalidFieldValue {
            field: "tile_group",
            value: 0,
        });
    };
    // The header bounds raw_len (16 MiB at most); decompression stops there.
    let raw = zstd::bulk::decompress(&data, raw_len as usize).map_err(|_| {
        FrameError::InvalidFieldValue {
            field: "tile_group_data",
            value: u64::from(raw_len),
        }
    })?;
    if raw.len() != raw_len as usize {
        return Err(FrameError::InvalidFieldValue {
            field: "tile_group_raw_len",
            value: raw.len() as u64,
        });
    }
    Ok(unpack_tile_group(&raw, count)?
        .into_iter()
        .map(|payload| Frame::new(ChannelId::Tiles, payload.to_vec()))
        .collect())
}

#[cfg(test)]
#[path = "tile_group_tests.rs"]
mod tests;
