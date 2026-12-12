use crate::{channel::ChannelId, types::TileMessage};

use super::{
    BATCH_END, CACHE_HIT, CACHE_MISS, FILL, GPU_ACK, GPU_BEGIN, GRID_CONFIG, GRID_OFFSET, GROUP,
    QOI, SCROLL_COPY, SCROLL_STATS, TILE_DRAW_MODE, VIDEO_REGION, ZSTD,
};
use crate::frame::{
    io::Reader, FrameError, MAX_TILE_GROUP_COMMANDS, MAX_TILE_GROUP_RAW_BYTES, TILE_GROUP_ZSTD,
};

/// A group's header fields within their bounds. The commands inside are
/// checked when it is unpacked.
fn decode_group(r: &mut Reader<'_>) -> Result<TileMessage, FrameError> {
    let codec = r.read_u8()?;
    let count = r.read_u16()?;
    let raw_len = r.read_u32()?;
    let data = r.read_vec_u32()?;
    let invalid = |field, value| Err(FrameError::InvalidFieldValue { field, value });
    if codec != TILE_GROUP_ZSTD {
        return invalid("tile_group_codec", u64::from(codec));
    }
    if count == 0 || count > MAX_TILE_GROUP_COMMANDS {
        return invalid("tile_group_count", u64::from(count));
    }
    // Every command takes its four-byte length and at least a tag.
    if raw_len < 5 * u32::from(count) || raw_len > MAX_TILE_GROUP_RAW_BYTES || data.is_empty() {
        return invalid("tile_group_raw_len", u64::from(raw_len));
    }
    Ok(TileMessage::Group {
        codec,
        count,
        raw_len,
        data,
    })
}

pub(super) fn decode(buf: &[u8]) -> Result<TileMessage, FrameError> {
    let mut r = Reader::new(buf);
    let tag = r.read_u8()?;
    match tag {
        GPU_BEGIN | GPU_ACK => {
            let expected = if tag == GPU_BEGIN { 14 } else { 15 };
            if buf.len() != expected {
                return Err(FrameError::InvalidFieldValue {
                    field: "gpu_message_length",
                    value: buf.len() as u64,
                });
            }
            let version = r.read_u8()?;
            let epoch = r.read_u64()?;
            let frame_seq = r.read_u32()?;
            if version != 1 || epoch == 0 || frame_seq == 0 || (tag == GPU_ACK && buf[14] > 1) {
                return Err(FrameError::InvalidFieldValue {
                    field: "gpu_message",
                    value: version as u64,
                });
            }
            if tag == GPU_BEGIN {
                Ok(TileMessage::GpuBegin { epoch, frame_seq })
            } else {
                Ok(TileMessage::GpuAck {
                    epoch,
                    frame_seq,
                    rejected: r.read_bool()?,
                })
            }
        }
        GRID_CONFIG => Ok(TileMessage::GridConfig {
            tile_size: r.read_u16()?,
            cols: r.read_u16()?,
            rows: r.read_u16()?,
            screen_w: r.read_u16()?,
            screen_h: r.read_u16()?,
        }),
        CACHE_HIT => Ok(TileMessage::CacheHit {
            col: r.read_u16()?,
            row: r.read_u16()?,
            hash: r.read_u64()?,
        }),
        CACHE_MISS => Ok(TileMessage::CacheMiss {
            frame_seq: r.read_u32()?,
            col: r.read_u16()?,
            row: r.read_u16()?,
            hash: r.read_u64()?,
        }),
        FILL => Ok(TileMessage::Fill {
            col: r.read_u16()?,
            row: r.read_u16()?,
            rgba: r.read_u32()?,
        }),
        QOI => Ok(TileMessage::Qoi {
            col: r.read_u16()?,
            row: r.read_u16()?,
            hash: r.read_u64()?,
            data: r.read_vec_u32()?,
        }),
        ZSTD => Ok(TileMessage::Zstd {
            col: r.read_u16()?,
            row: r.read_u16()?,
            hash: r.read_u64()?,
            data: r.read_vec_u32()?,
        }),
        GROUP => decode_group(&mut r),
        VIDEO_REGION => Ok(TileMessage::VideoRegion {
            x: r.read_u16()?,
            y: r.read_u16()?,
            w: r.read_u16()?,
            h: r.read_u16()?,
        }),
        BATCH_END => Ok(TileMessage::BatchEnd {
            frame_seq: r.read_u32()?,
        }),
        SCROLL_COPY => Ok(TileMessage::ScrollCopy {
            dx: r.read_i16()?,
            dy: r.read_i16()?,
            region_top: r.read_u16()?,
            region_bottom: r.read_u16()?,
            region_right: r.read_u16()?,
        }),
        GRID_OFFSET => Ok(TileMessage::GridOffset {
            offset_x: r.read_i16()?,
            offset_y: r.read_i16()?,
        }),
        TILE_DRAW_MODE => Ok(TileMessage::TileDrawMode {
            apply_offset: r.read_bool()?,
        }),
        SCROLL_STATS => Ok(TileMessage::ScrollStats {
            scroll_batches_total: r.read_u32()?,
            scroll_full_fallbacks_total: r.read_u32()?,
            scroll_potential_tiles_total: r.read_u32()?,
            scroll_saved_tiles_total: r.read_u32()?,
            scroll_non_quantized_fallbacks_total: r.read_u32()?,
            scroll_residual_full_repaints_total: r.read_u32()?,
            scroll_residual_interior_limit_fallbacks_total: r.read_u32()?,
            scroll_residual_low_saved_ratio_fallbacks_total: r.read_u32()?,
            scroll_residual_large_row_shift_fallbacks_total: r.read_u32()?,
            scroll_residual_other_fallbacks_total: r.read_u32()?,
            scroll_zero_saved_batches_total: r.read_u32()?,
            scroll_split_region_batches_total: r.read_u32()?,
            scroll_sticky_band_batches_total: r.read_u32()?,
            scroll_chrome_tiles_total: r.read_u32()?,
            scroll_exposed_strip_tiles_total: r.read_u32()?,
            scroll_interior_residual_tiles_total: r.read_u32()?,
            scroll_edge_strip_residual_tiles_total: r.read_u32()?,
            scroll_small_edge_strip_residual_tiles_total: r.read_u32()?,
            scroll_small_edge_strip_residual_rows_total: r.read_u32()?,
            scroll_small_edge_strip_residual_area_px_total: r.read_u32()?,
            host_sent_hash_entries: r.read_u32()?,
            host_sent_hash_evictions_total: r.read_u32()?,
            host_cache_miss_reports_total: r.read_u32()?,
        }),
        _ => Err(FrameError::UnknownMessageType {
            channel: ChannelId::Tiles.as_u8(),
            tag,
        }),
    }
}
