//! Opt-in batch compression (`BPANE_TILE_GROUP=zstd`): each run of
//! consecutive draw commands of a batch (Fill, CacheHit, Qoi, Zstd) becomes
//! one `TileMessage::Group`, a zstd frame of the commands at level 1.
//!
//! Every tile stays exactly what it was: a group stands for its commands at
//! its own place, and everything that changes how later commands apply
//! stays outside it. A run is kept as it is when it is small or does not
//! get smaller. The gateway expands groups for viewers that did not offer
//! them, so the setting is safe with any viewer.
//!
//! What it buys was measured offline (`scripts/tile-codec-lab` in the
//! bundle): full frames of QOI tiles of real pages lost a sixth
//! (photographs) to two thirds (code) of their bytes, the GPU worker's QOI
//! more because its runs stop every sixteen pixels and it has no colour
//! index. Over `BPANE_TILE_CODEC=zstd` tiles it gains almost nothing.
//!
//! Dense tiles, whose QOI image takes [`DENSE_BYTES_PER_PIXEL`] or more,
//! are photographs and similar: in the study they compressed to between
//! two thirds and nine tenths in a group, while no text or code tile was
//! that dense. A grouper made with [`TileGrouper::leaving_dense_tiles`]
//! sends them as they are, between the groups of the commands around
//! them, so neither the host nor the viewer spends compression time on
//! the bytes that gain least (the GPU tail, where the hardware showed that
//! time costing update rate on a photo gallery).

use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{
    pack_tile_group, tile_group_member, Frame, MAX_TILE_GROUP_COMMANDS, MAX_TILE_GROUP_RAW_BYTES,
    TILE_GROUP_ZSTD,
};
use bpane_protocol::TileMessage;

/// Runs below this many bytes stay as they are: a group header and a zstd
/// frame header cost about 20 bytes, and a few small commands gain nothing.
const MIN_GROUP_RAW_BYTES: usize = 512;
const LEVEL: i32 = 1;

/// Image bytes per pixel, as a fraction, from which a QOI tile is dense:
/// 3/2. QOI takes a fraction of a byte for a pixel in a run and four for an
/// RGB pixel (five with alpha); of the study's thousands of text and code
/// tiles none of code and two of text reached 1.5, while photographs, maps
/// and the render pilot's pictures mostly lay above.
pub const DENSE_BYTES_PER_PIXEL: (u64, u64) = (3, 2);

const QOI: u8 = 0x04;
/// Tag, column, row, cache key and image length before a QOI image.
const QOI_IMAGE_AT: usize = 17;

/// One zstd context, reused for every batch of a capture thread or worker.
pub struct TileGrouper {
    compressor: zstd::bulk::Compressor<'static>,
    /// Dense QOI tiles stay outside groups.
    leave_dense: bool,
    pub grouped_bytes: u64,
    pub group_bytes: u64,
}

impl TileGrouper {
    /// Every run of draw commands is grouped where that is smaller.
    pub fn new() -> Option<Self> {
        Some(Self {
            compressor: zstd::bulk::Compressor::new(LEVEL).ok()?,
            leave_dense: false,
            grouped_bytes: 0,
            group_bytes: 0,
        })
    }

    /// As [`TileGrouper::new`], but a dense QOI tile is sent as it is and
    /// ends the run before it.
    pub fn leaving_dense_tiles() -> Option<Self> {
        Some(Self {
            leave_dense: true,
            ..Self::new()?
        })
    }

    /// Whether this frame joins a run that may become a group. Every other
    /// frame ends the run before it and leaves as it is.
    pub fn holds(&self, frame: &Frame) -> bool {
        frame.channel == ChannelId::Tiles
            && tile_group_member(&frame.payload)
            && !(self.leave_dense && dense_qoi(&frame.payload))
    }

    /// The batch with each run of draw commands replaced by a group where
    /// that is smaller. Order and every other frame are unchanged.
    pub fn group(&mut self, frames: Vec<Frame>) -> Vec<Frame> {
        let mut out = Vec::with_capacity(frames.len());
        let mut run: Vec<Frame> = Vec::new();
        for frame in frames {
            if self.holds(&frame) {
                run.push(frame);
                if run.len() == usize::from(MAX_TILE_GROUP_COMMANDS) {
                    self.flush(&mut run, &mut out);
                }
                continue;
            }
            self.flush(&mut run, &mut out);
            out.push(frame);
        }
        self.flush(&mut run, &mut out);
        out
    }

    fn flush(&mut self, run: &mut Vec<Frame>, out: &mut Vec<Frame>) {
        let raw_bytes: usize = run.iter().map(|frame| 4 + frame.payload.len()).sum();
        if run.len() < 2
            || raw_bytes < MIN_GROUP_RAW_BYTES
            || raw_bytes > MAX_TILE_GROUP_RAW_BYTES as usize
        {
            out.append(run);
            return;
        }
        let raw = pack_tile_group(run.iter().map(|frame| &frame.payload[..]));
        let group = self
            .compressor
            .compress(&raw)
            .ok()
            .map(|data| TileMessage::Group {
                codec: TILE_GROUP_ZSTD,
                count: run.len() as u16,
                raw_len: raw.len() as u32,
                data,
            });
        // Five bytes of frame header for each command the group replaces.
        let replaced = raw_bytes + run.len();
        match group.map(|group| group.to_frame()) {
            Some(frame) if frame.payload.len() + 5 < replaced => {
                self.grouped_bytes += replaced as u64;
                self.group_bytes += frame.payload.len() as u64 + 5;
                run.clear();
                out.push(frame);
            }
            _ => out.append(run),
        }
    }
}

/// Whether a QOI tile command's image takes [`DENSE_BYTES_PER_PIXEL`] or
/// more. Its header gives the pixels (width and height, big-endian, after
/// the magic); anything that is not a readable QOI command is not dense.
/// Two multiplications, so deciding costs nothing next to compressing.
pub fn dense_qoi(payload: &[u8]) -> bool {
    if payload.first() != Some(&QOI) {
        return false;
    }
    let Some(image) = payload.get(QOI_IMAGE_AT..) else {
        return false;
    };
    let (Some(width), Some(height)) = (image.get(4..8), image.get(8..12)) else {
        return false;
    };
    let side =
        |bytes: &[u8]| u64::from(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let pixels = side(width) * side(height);
    let (numerator, denominator) = DENSE_BYTES_PER_PIXEL;
    pixels > 0 && image.len() as u64 * denominator >= pixels * numerator
}

#[cfg(test)]
#[path = "group_tests.rs"]
mod tests;
