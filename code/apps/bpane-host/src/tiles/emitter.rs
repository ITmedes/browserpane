//! Tile command emitter.
//!
//! Converts tile classifications and pixel data into wire-protocol
//! TileMessage frames. Implements the multi-codec tile strategy:
//!
//! - Solid color tiles -> Fill (~9 bytes)
//! - Unchanged tiles -> CacheHit (~13 bytes)
//! - UI/text tiles -> QOI (lossless, ~1-10 KB)
//! - Video tiles -> deferred to H.264 on Video channel (VideoRegion message)
//!
//! Hash-based deduplication: each tile's pixel data is hashed (xxHash3).
//! If the hash matches the last-sent hash, a CacheHit is emitted instead
//! of re-encoding.

use bpane_protocol::frame::Frame;
use bpane_protocol::TileMessage;

use super::sent_hash_cache::SentHashCache;
use super::{fnv_hash, Rect, TileClass, TileCoord, TileGrid};

/// Which lossless codec to use for non-solid, non-video tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileCodec {
    /// QOI (Quite OK Image) - fast, lossless, good for UI content.
    Qoi,
    /// Zstd-compressed raw RGBA - better ratio at cost of slightly more CPU.
    Zstd,
}

impl TileCodec {
    /// Parse from a string (case-insensitive). Defaults to `Qoi` on unknown input.
    pub fn from_str_lossy(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "zstd" => Self::Zstd,
            _ => Self::Qoi,
        }
    }
}

/// Maximum number of content hashes to track in the "client knows" set.
/// Matches the client-side TileCache capacity (8192).
const MAX_SENT_HASHES: usize = 8192;

/// Minimum spacing between full snapshots requested over the wire (viewer
/// cache-miss reports and the gateway's reserved snapshot request). The first
/// request is served by the next capture; requests arriving inside the
/// interval share one snapshot when it ends, so none is lost.
pub const MIN_REQUESTED_SNAPSHOT_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(500);

/// Result of emitting tile commands for one frame.
pub struct EmitResult {
    /// Frames to send on the Tiles channel.
    pub tile_frames: Vec<Frame>,
    /// Active video region sideband, if any.
    /// The caller sends H.264 NALs on the Video channel for this region.
    pub video_region: Option<Rect>,
    /// Stats for this frame.
    pub stats: EmitStats,
}

#[derive(Debug, Default)]
pub struct EmitStats {
    pub fills: u32,
    pub cache_hits: u32,
    pub qoi_tiles: u32,
    pub video_tiles: u32,
    pub qoi_bytes: usize,
    /// Tiles skipped because unchanged at same position.
    pub skipped: u32,
}

/// Emits tile commands based on classification and pixel data.
///
/// Uses two-level deduplication:
/// 1. **Per-position**: `last_hashes[pos]` - if unchanged at same grid slot, skip
///    entirely (canvas already shows correct pixels).
/// 2. **Content-addressable**: `sent_hashes` - tracks QOI hashes the client has
///    cached. If the same content appears at a *different* position, emit CacheHit
///    instead of re-encoding. Works for scrolls, window moves, any content reuse.
pub struct TileEmitter {
    frame_seq: u32,
    /// Per-position hash: if tile at (col,row) still has this hash, skip entirely.
    /// Shifted by `shift_hashes()` during scroll to match content displacement.
    last_hashes: Vec<u64>,
    /// Per-position hash for static (non-scrolling) tiles (header, scrollbar).
    /// Never shifted; invalidated wherever ScrollCopy changes their pixels.
    static_last_hashes: Vec<u64>,
    cols: u16,
    /// Content hashes of QOI tiles the client has in its tile cache.
    /// Used for cross-position CacheHit (e.g. scroll reuse).
    /// Bounded O(1) LRU with stable slots: touches/evictions never shift the
    /// other cached entries, and invalidation preserves their relative order.
    sent_hashes: SentHashCache,
    sent_hash_evictions_total: u64,
    /// Explicit full-snapshot requests are coalesced until the next fresh capture.
    snapshot_requested: bool,
    /// The pending request has been granted to a forced full capture.
    snapshot_admitted: bool,
    /// When the last requested snapshot was admitted, for rate limiting.
    last_snapshot_admitted_at: Option<std::time::Instant>,
    /// Last video region sideband sent to the client.
    /// Used to send updates and a clearing VideoRegion(0,0,0,0) on exit.
    last_video_region: Option<Rect>,
    /// Current content-grid geometry, also used to invalidate overlapping
    /// content positions after a static-grid draw.
    current_offset_y: u16,
    /// Reused scratch buffer for tile pixel extraction to reduce per-tile allocations.
    tile_scratch: Vec<u8>,
    /// Which lossless codec to use for non-solid tiles.
    codec: TileCodec,
    /// One native context/output buffer per capture thread, never per tile.
    zstd_encoder: TileZstdEncoder,
}

impl TileEmitter {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self::with_codec(cols, rows, TileCodec::Qoi)
    }

    pub fn with_codec(cols: u16, rows: u16, codec: TileCodec) -> Self {
        // +1 row to accommodate the extra bottom row when grid offset is active
        let count = cols as usize * (rows as usize + 1);
        Self {
            frame_seq: 0,
            last_hashes: vec![0; count],
            static_last_hashes: vec![0; count],
            cols,
            sent_hashes: SentHashCache::new(MAX_SENT_HASHES),
            sent_hash_evictions_total: 0,
            snapshot_requested: false,
            snapshot_admitted: false,
            last_snapshot_admitted_at: None,
            last_video_region: None,
            current_offset_y: 0,
            tile_scratch: Vec::new(),
            codec,
            zstd_encoder: TileZstdEncoder::default(),
        }
    }

    /// Resize the hash grid. Clears all cached hashes.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let count = cols as usize * (rows as usize + 1);
        self.last_hashes = vec![0; count];
        self.static_last_hashes = vec![0; count];
        self.cols = cols;
        self.sent_hashes.clear();
        self.sent_hash_evictions_total = 0;
        self.last_video_region = None;
        self.current_offset_y = 0;
        self.tile_scratch.clear();
    }

    pub fn current_video_region(&self) -> Option<Rect> {
        self.last_video_region
    }

    /// Repaint pixels relinquished by the lossy video layer even when their
    /// underlying content is identical to the last pre-video lossless frame.
    /// Invalidate position assumptions only: client content-cache entries are
    /// still exact and safe to reuse. Include both shifted and static grids.
    pub fn invalidate_video_region(
        &mut self,
        grid: &TileGrid,
        offset_y: u16,
        region: Rect,
    ) -> Vec<TileCoord> {
        let mut repair = Vec::new();
        self.invalidate_region_positions(grid, offset_y, region, |coord| repair.push(coord));
        repair
    }

    fn invalidate_region_positions(
        &mut self,
        grid: &TileGrid,
        offset_y: u16,
        region: Rect,
        mut invalidated: impl FnMut(TileCoord),
    ) {
        for row in 0..grid.rows + u16::from(offset_y > 0) {
            for col in 0..grid.cols {
                let coord = TileCoord::new(col, row);
                if region.overlaps(&Self::offset_tile_rect(coord, grid, offset_y))
                    || region.overlaps(&Self::offset_tile_rect(coord, grid, 0))
                {
                    self.invalidate_position(col, row);
                    invalidated(coord);
                }
            }
        }
    }

    /// Mirror the client's pixel move without pretending a fractional row is
    /// a tile move. Exact residual analysis supplies the repair set; clearing
    /// moved L1 entries leaves valid L2 bitmaps available for cheap reuse.
    pub fn apply_scroll_copy_to_hashes(
        &mut self,
        grid: &TileGrid,
        dy: i16,
        offset_y: u16,
        region: Rect,
    ) {
        if dy == 0 || grid.tile_size == 0 {
            return;
        }
        if i32::from(dy) % i32::from(grid.tile_size) == 0 {
            self.shift_hashes(i32::from(dy) / i32::from(grid.tile_size), grid.rows);
            // "Static" is a grid partition, not proof the copied pixels stay
            // fixed. In particular the clipped final row is static even when
            // it lies inside the viewport. An upward copy overwrites a fixed
            // footer there without exposing that bottom strip. Its unchanged
            // capture hash must not suppress the exact residual/static repair.
            self.invalidate_static_region_positions(grid, region);
        } else {
            self.invalidate_region_positions(grid, offset_y, region, |_| {});
            return; // exposed positions are already included, outside chrome is not
        }
        self.zero_exposed_strip(
            dy,
            region.y,
            region.y.saturating_add(region.h),
            grid.tile_size,
            offset_y,
        );
    }

    fn invalidate_static_region_positions(&mut self, grid: &TileGrid, region: Rect) {
        for row in 0..grid.rows {
            for col in 0..grid.cols {
                let coord = TileCoord::new(col, row);
                if region.overlaps(&Self::offset_tile_rect(coord, grid, 0)) {
                    let index = usize::from(row) * usize::from(self.cols) + usize::from(col);
                    if let Some(hash) = self.static_last_hashes.get_mut(index) {
                        *hash = 0;
                    }
                }
            }
        }
    }

    /// Shift per-position hashes by `row_shift` rows after a scroll.
    ///
    /// When scrolling causes the content at each grid position to shift by
    /// whole tile rows, this updates `last_hashes` so Level 1 skip still works.
    /// Positive `row_shift` means content moved up (scroll down).
    pub fn shift_hashes(&mut self, row_shift: i32, rows: u16) {
        if row_shift == 0 {
            return;
        }
        let total_rows = rows as usize + 1; // +1 for extra bottom row
        let cols = self.cols as usize;
        let total = cols * total_rows;
        let mut new_hashes = vec![0u64; total];
        for r in 0..total_rows {
            let src_r = r as i32 + row_shift;
            if src_r >= 0 && (src_r as usize) < total_rows {
                let dst_start = r * cols;
                let src_start = src_r as usize * cols;
                if dst_start + cols <= total && src_start + cols <= self.last_hashes.len() {
                    new_hashes[dst_start..dst_start + cols]
                        .copy_from_slice(&self.last_hashes[src_start..src_start + cols]);
                }
            }
        }
        self.last_hashes = new_hashes;
    }

    /// Zero content hash entries for tile rows in the client-side exposed strip.
    ///
    /// After `shift_hashes`, the grid-level shift correctly handles rows that
    /// shift beyond the grid boundary. But when the scroll region starts at
    /// `region_top > 0`, some tile rows map to client canvas positions that are
    /// off-screen (past screen_h) after the ScrollCopy shift - even though the
    /// grid considers them valid. The client clears those pixels, so their
    /// hashes must be zeroed to force L1 miss and re-emission.
    pub fn zero_exposed_strip(
        &mut self,
        dy: i16,
        region_top: u16,
        region_bottom: u16,
        tile_size: u16,
        offset_y: u16,
    ) {
        if dy == 0 || tile_size == 0 {
            return;
        }
        let cols = self.cols as usize;
        let ts = tile_size as i32;
        let oy = offset_y as i32;
        let rb = region_bottom as i32;
        let rt = region_top as i32;

        // Compute the pixel range of the exposed (cleared) strip on the client.
        // The client clears the entire region [regionTop, regionBottom] then
        // redraws only the shifted overlap - so the exposed strip is the part
        // of the region NOT covered by the shifted content.
        let (exposed_start, exposed_end) = if dy > 0 {
            // Scroll down: exposed at bottom of scroll region.
            let start = (rb - dy as i32).max(rt);
            (start, rb)
        } else {
            // Scroll up: exposed at top of scroll region.
            let end = (rt + (-dy) as i32).min(rb);
            (rt, end)
        };

        // Zero hashes for any tile row whose pixel range overlaps the exposed strip.
        // Content tiles use offset_y for their screen position.
        let total = self.last_hashes.len();
        for r in 0..(total / cols.max(1)) {
            let tile_pixel_top = r as i32 * ts - oy;
            let tile_pixel_bot = tile_pixel_top + ts;
            if tile_pixel_bot > exposed_start && tile_pixel_top < exposed_end {
                let start = r * cols;
                let end = (start + cols).min(total);
                for h in &mut self.last_hashes[start..end] {
                    *h = 0;
                }
            }
        }

        // Static positions are invalidated over the entire copy region by
        // apply_scroll_copy_to_hashes, including its exposed strip. Keeping
        // that separate also preserves static columns outside a narrow copy.
    }

    /// Mark a known hash as recently used in the sender-side LRU index.
    fn touch_sent_hash(&mut self, hash: u64) {
        self.sent_hashes.touch(hash);
    }

    /// Record a QOI hash as "client has this cached".
    fn track_sent_hash(&mut self, hash: u64) {
        if hash == 0 {
            return;
        }
        if self.sent_hashes.insert(hash) {
            self.sent_hash_evictions_total = self.sent_hash_evictions_total.saturating_add(1);
        }
    }

    pub fn sent_hash_entries(&self) -> usize {
        self.sent_hashes.len()
    }

    pub fn sent_hash_evictions_total(&self) -> u64 {
        self.sent_hash_evictions_total
    }

    /// Update `last_hashes` for tiles verified correct by scroll residual analysis.
    ///
    /// During scroll, tiles that match the shifted previous frame are skipped
    /// (not emitted). But their `last_hashes` entries are stale (pre-scroll).
    /// This method updates them to the current hash so Level 1 skip works
    /// correctly on subsequent frames.
    pub fn update_hashes_for_skipped(
        &mut self,
        frame_pixels: &[u8],
        stride: usize,
        skipped_coords: &[TileCoord],
        grid: &TileGrid,
        offset_y: u16,
    ) {
        for &coord in skipped_coords {
            let rect = Self::offset_tile_rect(coord, grid, offset_y);
            if rect.w == 0 || rect.h == 0 {
                continue;
            }
            extract_tile_pixels_into(frame_pixels, stride, &rect, &mut self.tile_scratch);
            let (hash, _) = tile_content_hash(&self.tile_scratch, rect.w, rect.h);
            let idx = coord.row as usize * self.cols as usize + coord.col as usize;
            if idx < self.last_hashes.len() {
                self.last_hashes[idx] = hash;
            }
        }
    }

    /// Handle a client-reported cache miss by invalidating sender assumptions.
    ///
    /// - Drop the hash from the "client has this" set so future emits use QOI/Fill.
    /// - Clear the per-position hash so the next frame does not Level-1 skip.
    pub fn handle_cache_miss(&mut self, col: u16, row: u16, hash: u64) {
        // Reserved impossible coordinate: gateway requests a self-contained
        // snapshot, not an individual cache repair. The wire format is unchanged.
        if col == u16::MAX && row == u16::MAX && hash == 0 {
            self.snapshot_requested = true;
            return;
        }
        if col >= self.cols
            || row as usize >= self.last_hashes.len() / usize::from(self.cols.max(1))
        {
            return;
        }
        // A failed tile may already have moved under later ScrollCopy frames.
        // Repainting its old coordinate cannot restore the current canvas.
        // Coalesce reported desyncs into one fresh, independent snapshot.
        self.snapshot_requested = true;
        if hash != 0 {
            self.sent_hashes.remove(hash);
        }
        self.invalidate_position(col, row);
    }

    fn invalidate_position(&mut self, col: u16, row: u16) {
        let idx = row as usize * self.cols as usize + col as usize;
        if idx < self.last_hashes.len() {
            self.last_hashes[idx] = 0;
        }
        if idx < self.static_last_hashes.len() {
            self.static_last_hashes[idx] = 0;
        }
    }

    /// Only successful draws update position hashes. The other grid can have
    /// different row boundaries, so invalidate every overlapping position,
    /// not just the same logical coordinate.
    fn record_draw(
        &mut self,
        coord: TileCoord,
        hash: u64,
        rect: Rect,
        grid: &TileGrid,
        is_static: bool,
    ) {
        let index = usize::from(coord.row) * usize::from(self.cols) + usize::from(coord.col);
        let (own, other, other_offset) = if is_static {
            (
                &mut self.static_last_hashes,
                &mut self.last_hashes,
                self.current_offset_y,
            )
        } else {
            (&mut self.last_hashes, &mut self.static_last_hashes, 0)
        };
        if let Some(position) = own.get_mut(index) {
            *position = hash;
        }
        if grid.tile_size == 0 || rect.w == 0 || rect.h == 0 {
            return;
        }
        let first = (u32::from(rect.y) + u32::from(other_offset)) / u32::from(grid.tile_size);
        let last = (u32::from(rect.y) + u32::from(rect.h) - 1 + u32::from(other_offset))
            / u32::from(grid.tile_size);
        for row in first..=last {
            let index = row as usize * usize::from(self.cols) + usize::from(coord.col);
            if let Some(position) = other.get_mut(index) {
                *position = 0;
            }
        }
    }

    /// Decide whether the pending snapshot request may use the capture that
    /// is about to start. Requests are never dropped: one arriving within
    /// `MIN_REQUESTED_SNAPSHOT_INTERVAL` of the previous admission stays
    /// pending and is admitted, together with any later ones, once the
    /// interval has elapsed. An admission stands until its snapshot is begun,
    /// so the caller can force the full capture that the snapshot needs.
    pub fn admit_requested_snapshot(&mut self, now: std::time::Instant) -> bool {
        if !self.snapshot_requested {
            return false;
        }
        if !self.snapshot_admitted {
            if self.last_snapshot_admitted_at.is_some_and(|last| {
                now.saturating_duration_since(last) < MIN_REQUESTED_SNAPSHOT_INTERVAL
            }) {
                return false;
            }
            self.snapshot_admitted = true;
            self.last_snapshot_admitted_at = Some(now);
        }
        true
    }

    /// Begin the snapshot granted by `admit_requested_snapshot`, if any.
    pub fn begin_admitted_snapshot(
        &mut self,
        grid: &TileGrid,
        offset_y: u16,
    ) -> Option<Vec<Frame>> {
        if !self.snapshot_admitted {
            return None;
        }
        self.begin_requested_snapshot(grid, offset_y)
    }

    /// Begin a fresh capture snapshot after scroll analysis has finished.
    /// GridConfig is the client epoch barrier: it discards pending ScrollCopy
    /// commands/async work and clears caches before this independent repaint.
    pub fn begin_requested_snapshot(
        &mut self,
        grid: &TileGrid,
        offset_y: u16,
    ) -> Option<Vec<Frame>> {
        self.snapshot_admitted = false;
        if !std::mem::take(&mut self.snapshot_requested) {
            return None;
        }
        self.last_hashes.fill(0);
        self.static_last_hashes.fill(0);
        self.sent_hashes.clear();
        self.last_video_region = None;
        Some(vec![
            self.emit_grid_config(grid),
            TileMessage::GridOffset {
                offset_x: 0,
                offset_y: offset_y as i16,
            }
            .to_frame(),
            TileMessage::TileDrawMode { apply_offset: true }.to_frame(),
        ])
    }

    /// Emit a GridConfig message.
    pub fn emit_grid_config(&self, grid: &TileGrid) -> Frame {
        let msg = TileMessage::GridConfig {
            tile_size: grid.tile_size,
            cols: grid.cols,
            rows: grid.rows,
            screen_w: grid.screen_w,
            screen_h: grid.screen_h,
        };
        msg.to_frame()
    }

    /// Compute the tile extraction rect, accounting for grid offset.
    ///
    /// With `offset_y > 0`, tiles are extracted from shifted framebuffer positions:
    /// tile row R covers FB rows `[R*tile_size - offset_y, R*tile_size - offset_y + tile_size)`,
    /// clamped to `[0, screen_h)`.
    fn offset_tile_rect(coord: TileCoord, grid: &TileGrid, offset_y: u16) -> Rect {
        let ts = grid.tile_size;
        let x = coord.col as u16 * ts;
        let raw_y = coord.row as i32 * ts as i32 - offset_y as i32;
        let fb_y = raw_y.max(0) as u16;
        let fb_end_y = ((raw_y + ts as i32).min(grid.screen_h as i32)).max(0) as u16;
        let h = fb_end_y.saturating_sub(fb_y);
        let w = ts.min(grid.screen_w.saturating_sub(x));
        if w == 0 || h == 0 {
            return Rect::new(0, 0, 0, 0);
        }
        Rect::new(x, fb_y, w, h)
    }

    /// Emit tile commands for all dirty tiles in a frame.
    ///
    /// Two-level deduplication:
    /// 1. Same position, same hash -> skip (canvas already correct)
    /// 2. Different position, hash in `sent_hashes` -> CacheHit (client reuses cached bitmap)
    /// 3. New content -> Fill (solid) or QOI (complex), track hash
    ///
    /// `frame_pixels`: the full BGRA frame buffer (width * height * 4 bytes).
    /// `stride`: bytes per row (typically width * 4).
    /// `dirty_coords`: tiles that changed this frame.
    /// `grid`: the tile grid with classification info.
    /// `offset_y`: grid offset in pixels (from scroll displacement tracking).
    pub fn emit_frame(
        &mut self,
        frame_pixels: &[u8],
        stride: usize,
        dirty_coords: &[TileCoord],
        grid: &TileGrid,
        offset_y: u16,
        force_qoi_bounds: Option<(u16, u16, u16, u16)>,
        active_video_region: Option<Rect>,
    ) -> EmitResult {
        if self.current_offset_y != offset_y {
            // In particular, an unchanged solid hash does not prove that the
            // enlarged/clipped tile extent was painted at the new geometry.
            self.last_hashes.fill(0);
            self.static_last_hashes.fill(0);
            self.current_offset_y = offset_y;
        }
        self.frame_seq = self.frame_seq.wrapping_add(1);
        let mut frames = Vec::new();
        let mut stats = EmitStats::default();
        let mut video_tiles: Vec<TileCoord> = Vec::new();

        for &coord in dirty_coords {
            let force_qoi = coord_in_tile_bounds(coord, force_qoi_bounds);
            // For the extra row (beyond grid.rows), skip classification lookup
            let tile_state = if coord.row < grid.rows {
                match grid.get(coord) {
                    Some(s) => s,
                    None => continue,
                }
            } else {
                // Extra bottom row when offset is active - treat as static
                &super::TileState::default()
            };
            let rect = Self::offset_tile_rect(coord, grid, offset_y);
            if rect.w == 0 || rect.h == 0 {
                continue;
            }

            let video_owned = matches!(tile_state.classification, TileClass::VideoMotion)
                || active_video_region.is_some_and(|region| region.overlaps(&rect));
            if video_owned {
                video_tiles.push(coord);
                stats.video_tiles += 1;
                continue;
            }

            // Extract tile pixel data and compute content hash.
            // For solid-color tiles, `tile_content_hash` returns a canonical hash
            // based on just the RGBA value - invariant across tile dimensions.
            // This ensures L1 skip works even when edge tiles change height during scroll.
            extract_tile_pixels_into(frame_pixels, stride, &rect, &mut self.tile_scratch);
            let (hash, solid_rgba) = tile_content_hash(&self.tile_scratch, rect.w, rect.h);

            // Level 1: same position, same hash -> skip entirely.
            // The canvas already shows the correct pixels from the previous draw.
            let idx = coord.row as usize * self.cols as usize + coord.col as usize;
            if !force_qoi
                && idx < self.last_hashes.len()
                && self.last_hashes[idx] == hash
                && hash != 0
            {
                stats.skipped += 1;
                continue;
            }

            // Level 2: content-addressable - if the client already has this hash
            // cached (from a QOI tile at a different position), emit CacheHit.
            // Skip for fills: Fill (9 bytes) < CacheHit (13 bytes).
            if !force_qoi && solid_rgba.is_none() && hash != 0 && self.sent_hashes.contains(&hash) {
                self.touch_sent_hash(hash);
                frames.push(
                    TileMessage::CacheHit {
                        col: coord.col,
                        row: coord.row,
                        hash,
                    }
                    .to_frame(),
                );
                stats.cache_hits += 1;
                self.record_draw(coord, hash, rect, grid, false);
                continue;
            }

            // Level 3: new content - encode.
            if let Some(rgba) = solid_rgba {
                frames.push(
                    TileMessage::Fill {
                        col: coord.col,
                        row: coord.row,
                        rgba,
                    }
                    .to_frame(),
                );
                stats.fills += 1;
                self.record_draw(coord, hash, rect, grid, false);
            } else {
                // Convert BGRA tile pixels to RGBA for encoding.
                // Only changed, non-solid tiles reach here - a small
                // subset of total pixels, so this is much cheaper than
                // the former full-frame swap.
                bgra_to_rgba_inplace(&mut self.tile_scratch);
                let codec = if force_qoi {
                    TileCodec::Qoi
                } else {
                    self.codec
                };
                if let Some(msg) = encode_tile(
                    &mut self.zstd_encoder,
                    codec,
                    &self.tile_scratch,
                    rect.w as u32,
                    rect.h as u32,
                    coord.col,
                    coord.row,
                    hash,
                ) {
                    let frame = msg.to_frame();
                    stats.qoi_bytes += frame.payload.len();
                    frames.push(frame);
                    stats.qoi_tiles += 1;
                    self.track_sent_hash(hash);
                    self.record_draw(coord, hash, rect, grid, false);
                }
            }
        }

        let next_video_region =
            active_video_region.or_else(|| grid.tiles_bounding_rect(&video_tiles));
        if next_video_region != self.last_video_region {
            let region = next_video_region.unwrap_or(Rect::new(0, 0, 0, 0));
            frames.push(
                TileMessage::VideoRegion {
                    x: region.x,
                    y: region.y,
                    w: region.w,
                    h: region.h,
                }
                .to_frame(),
            );
            self.last_video_region = next_video_region;
        }

        // BatchEnd
        frames.push(
            TileMessage::BatchEnd {
                frame_seq: self.frame_seq,
            }
            .to_frame(),
        );

        EmitResult {
            tile_frames: frames,
            video_region: next_video_region,
            stats,
        }
    }

    /// Emit static tiles for non-scrolling areas (browser header, scrollbar).
    ///
    /// These tiles are extracted at RAW framebuffer positions (no scroll offset)
    /// and use a separate hash array that is never shifted during scroll.
    /// The caller should wrap the result with `TileDrawMode { apply_offset: false }`
    /// so the client draws them at fixed screen positions.
    /// Emit static (chrome/scrollbar) tiles with no grid offset.
    ///
    /// `boundary_col` - optional column index that straddles the content/scrollbar
    /// edge. QOI hashes for that column are NOT tracked in `sent_hashes` because
    /// the mixed content+scrollbar pixels produce a unique hash per scroll position,
    /// polluting the LRU cache with never-reused entries.
    ///
    /// Boundary tiles also emit a zero hash to tell the client not to cache them.
    /// That keeps low-value chrome/content blend tiles out of the client tile cache,
    /// matching the sender-side decision to never reuse them via CacheHit.
    pub fn emit_static_tiles(
        &mut self,
        frame_pixels: &[u8],
        stride: usize,
        coords: &[TileCoord],
        grid: &TileGrid,
        boundary_col: Option<u16>,
        boundary_top_row: Option<u16>,
        boundary_bottom_row: Option<u16>,
        force_qoi_bounds: Option<(u16, u16, u16, u16)>,
        active_video_region: Option<Rect>,
    ) -> Vec<Frame> {
        let mut frames = Vec::new();
        for &coord in coords {
            let force_qoi = coord_in_tile_bounds(coord, force_qoi_bounds);
            let rect = Self::offset_tile_rect(coord, grid, 0); // no offset
            if rect.w == 0 || rect.h == 0 {
                continue;
            }
            if active_video_region.is_some_and(|region| region.overlaps(&rect)) {
                continue;
            }

            extract_tile_pixels_into(frame_pixels, stride, &rect, &mut self.tile_scratch);
            let (hash, solid_rgba) = tile_content_hash(&self.tile_scratch, rect.w, rect.h);

            let is_boundary = boundary_col.is_some_and(|bc| coord.col == bc)
                || boundary_top_row.is_some_and(|br| coord.row == br)
                || boundary_bottom_row.is_some_and(|br| coord.row == br);

            // Level 1: per-position dedup using static hash array (never shifted).
            let idx = coord.row as usize * self.cols as usize + coord.col as usize;
            if !force_qoi
                && !is_boundary
                && idx < self.static_last_hashes.len()
                && self.static_last_hashes[idx] == hash
                && hash != 0
            {
                continue; // unchanged since last static emit
            }
            // Level 2: content-addressable cache (shared with content tiles).
            // Skip for fills: Fill (9 bytes) < CacheHit (13 bytes).
            // Skip L1/L2 for boundary tiles - they mix chrome with viewport
            // content, so if the client ever gets one wrong we want a fresh
            // repair emit rather than an indefinite skip/cache replay.
            if !force_qoi
                && !is_boundary
                && solid_rgba.is_none()
                && hash != 0
                && self.sent_hashes.contains(&hash)
            {
                self.touch_sent_hash(hash);
                frames.push(
                    TileMessage::CacheHit {
                        col: coord.col,
                        row: coord.row,
                        hash,
                    }
                    .to_frame(),
                );
                self.record_draw(coord, hash, rect, grid, true);
                continue;
            }

            // Level 3: encode as fill or QOI.
            if let Some(rgba) = solid_rgba {
                frames.push(
                    TileMessage::Fill {
                        col: coord.col,
                        row: coord.row,
                        rgba,
                    }
                    .to_frame(),
                );
                self.record_draw(coord, hash, rect, grid, true);
            } else {
                // Convert BGRA tile pixels to RGBA for encoding.
                bgra_to_rgba_inplace(&mut self.tile_scratch);
                let codec = if force_qoi {
                    TileCodec::Qoi
                } else {
                    self.codec
                };
                let cache_hash = if is_boundary { 0 } else { hash };
                if let Some(msg) = encode_tile(
                    &mut self.zstd_encoder,
                    codec,
                    &self.tile_scratch,
                    rect.w as u32,
                    rect.h as u32,
                    coord.col,
                    coord.row,
                    cache_hash,
                ) {
                    frames.push(msg.to_frame());
                    // Don't track boundary column hashes - they change every
                    // scroll position and would evict useful entries from the LRU.
                    if !is_boundary {
                        self.track_sent_hash(hash);
                    }
                    self.record_draw(coord, hash, rect, grid, true);
                }
            }
        }
        frames
    }
}

/// Extract pixels for a tile from the full frame buffer (preserves pixel format).
fn extract_tile_pixels(frame: &[u8], stride: usize, rect: &Rect) -> Vec<u8> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let mut out = Vec::with_capacity(w * h * 4);
    extract_tile_pixels_into(frame, stride, rect, &mut out);
    out
}

/// Extract pixels for a tile into a reusable output buffer (preserves pixel format).
fn extract_tile_pixels_into(frame: &[u8], stride: usize, rect: &Rect, out: &mut Vec<u8>) {
    let w = rect.w as usize;
    let h = rect.h as usize;
    out.clear();
    let needed = w * h * 4;
    if out.capacity() < needed {
        out.reserve(needed - out.capacity());
    }
    for row in 0..h {
        let y = rect.y as usize + row;
        let start = y * stride + rect.x as usize * 4;
        let end = start + w * 4;
        if end <= frame.len() {
            out.extend_from_slice(&frame[start..end]);
        }
    }
}

/// Compute a content hash for tile pixel data.
///
/// For solid-color tiles, returns a **canonical hash** based solely on the RGBA
/// value - independent of tile dimensions. This is critical for scroll performance:
/// edge tiles change height as `offset_y` shifts, but a white tile is still white
/// regardless of whether it's 64x64 or 27x64. The canonical hash ensures L1 skip
/// works across dimension changes, sending zero bytes for unchanged solid-color tiles.
fn tile_content_hash(tile_data: &[u8], width: u16, height: u16) -> (u64, Option<u32>) {
    if let Some(rgba) = detect_solid_color(tile_data) {
        // Canonical: hash just the 4-byte color, not the full pixel buffer.
        (fnv_hash(&rgba.to_le_bytes()), Some(rgba))
    } else {
        // Cached decoded bitmaps have dimensions. Equal pixel byte sequences
        // at differently shaped edge tiles must not share a cache key.
        let dimensions = (u64::from(width) << 32) | u64::from(height);
        (
            xxhash_rust::xxh3::xxh3_64_with_seed(tile_data, dimensions),
            None,
        )
    }
}

/// Detect if all pixels in a tile are the same color.
/// Input is BGRA pixel data. Returns an RGBA u32 (wire format) if solid, None otherwise.
fn detect_solid_color(tile_data: &[u8]) -> Option<u32> {
    if tile_data.len() < 4 {
        return None;
    }
    let b0 = tile_data[0]; // B in BGRA
    let b1 = tile_data[1]; // G
    let b2 = tile_data[2]; // R in BGRA
    let b3 = tile_data[3]; // A

    for pixel in tile_data.chunks_exact(4) {
        if pixel[0] != b0 || pixel[1] != b1 || pixel[2] != b2 || pixel[3] != b3 {
            return None;
        }
    }

    // Return as RGBA u32 (swap B and R for wire format)
    Some(b2 as u32 | (b1 as u32) << 8 | (b0 as u32) << 16 | (b3 as u32) << 24)
}

/// Convert BGRA pixels to RGBA in-place.
fn bgra_to_rgba_inplace(data: &mut [u8]) {
    for pixel in data.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
}

/// Encode RGBA pixels as QOI. Returns None on failure.
fn encode_qoi(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    qoi::encode_to_vec(rgba, width, height).ok()
}

/// Independent zstd frames at the existing level 1, without allocating a native
/// streaming context or copying through Read buffers for every small tile.
#[derive(Default)]
struct TileZstdEncoder {
    compressor: Option<zstd::bulk::Compressor<'static>>,
    output: Vec<u8>,
}

impl TileZstdEncoder {
    fn encode(&mut self, rgba: &[u8]) -> Option<Vec<u8>> {
        // Matches the largest tile permitted by tile_size_from_env(). No
        // dictionaries, workers or cross-tile compression history are used.
        if rgba.len() > 256 * 256 * 4 {
            return None;
        }
        if self.compressor.is_none() {
            self.compressor = Some(zstd::bulk::Compressor::new(1).ok()?);
        }
        self.output.clear();
        let bound = zstd::zstd_safe::compress_bound(rgba.len());
        if self.output.capacity() < bound {
            self.output.reserve_exact(bound);
        }
        self.compressor
            .as_mut()?
            .compress_to_buffer(rgba, &mut self.output)
            .ok()?;
        // Wire frames own their bytes until asynchronous delivery completes.
        // Copy only the compressed result, retaining the bounded work buffer.
        Some(self.output.clone())
    }
}

fn coord_in_tile_bounds(coord: TileCoord, bounds: Option<(u16, u16, u16, u16)>) -> bool {
    bounds
        .map(|(min_col, min_row, max_col, max_row)| {
            coord.col >= min_col
                && coord.col <= max_col
                && coord.row >= min_row
                && coord.row <= max_row
        })
        .unwrap_or(false)
}

/// Encode tile pixels and return the appropriate TileMessage.
fn encode_tile(
    zstd_encoder: &mut TileZstdEncoder,
    codec: TileCodec,
    rgba: &[u8],
    width: u32,
    height: u32,
    col: u16,
    row: u16,
    hash: u64,
) -> Option<TileMessage> {
    match codec {
        TileCodec::Qoi => encode_qoi(rgba, width, height).map(|data| TileMessage::Qoi {
            col,
            row,
            hash,
            data,
        }),
        TileCodec::Zstd => zstd_encoder
            .encode(rgba)
            .map(|data| TileMessage::Zstd {
                col,
                row,
                hash,
                data,
            })
            .or_else(|| {
                // A codec error must not silently leave the previous tile on the
                // client while its sender-side L1 hash already claims success.
                encode_qoi(rgba, width, height).map(|data| TileMessage::Qoi {
                    col,
                    row,
                    hash,
                    data,
                })
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bpane_protocol::channel::ChannelId;

    fn zstd_test_pixels(width: usize, height: usize, seed: u64) -> Vec<u8> {
        let mut state = seed;
        (0..width * height * 4)
            .map(|index| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                if seed == 0 {
                    (index % 61) as u8
                } else {
                    (state >> 32) as u8
                }
            })
            .collect()
    }

    #[test]
    fn reused_zstd_context_emits_independent_frames_and_bounded_scratch() {
        let mut encoder = TileZstdEncoder::default();
        let mut frames = Vec::new();
        for (width, height, seed) in [
            (64, 64, 0),
            (32, 17, 1),
            (64, 64, 2),
            (256, 256, 3),
            (32, 32, 0),
        ] {
            let pixels = zstd_test_pixels(width, height, seed);
            let compressed = encoder.encode(&pixels).unwrap();
            assert_eq!(zstd::decode_all(compressed.as_slice()).unwrap(), pixels);
            frames.push((compressed, pixels));
        }
        // Decoding in reverse order with fresh decoders proves there is no
        // preceding-tile dictionary/history dependency on the wire.
        for (compressed, pixels) in frames.into_iter().rev() {
            assert_eq!(zstd::decode_all(compressed.as_slice()).unwrap(), pixels);
        }
        let pointer = encoder.output.as_ptr();
        let capacity = encoder.output.capacity();
        for _ in 0..10 {
            encoder.encode(&zstd_test_pixels(64, 64, 0)).unwrap();
        }
        assert_eq!(encoder.output.as_ptr(), pointer);
        assert_eq!(encoder.output.capacity(), capacity);
        assert!(capacity <= zstd::zstd_safe::compress_bound(256 * 256 * 4));
        assert!(encoder.encode(&vec![0; 256 * 256 * 4 + 1]).is_none());
    }

    #[test]
    fn zstd_failure_falls_back_to_lossless_qoi() {
        let pixels = zstd_test_pixels(257, 256, 0);
        let mut encoder = TileZstdEncoder::default();
        let message =
            encode_tile(&mut encoder, TileCodec::Zstd, &pixels, 257, 256, 0, 0, 1).unwrap();
        match message {
            TileMessage::Qoi { data, .. } => {
                assert_eq!(qoi::decode_to_vec(&data).unwrap().1, pixels);
            }
            _ => panic!("oversized bounded zstd job must use lossless fallback"),
        }
    }

    /// Requires the reduced application's npm dependencies (fzstd). No files
    /// are created; transfer real compressed frames to Node over stdin.
    #[test]
    #[ignore]
    fn zstd_bulk_frames_decode_with_frontend_fzstd() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut encoder = TileZstdEncoder::default();
        let vectors = [(64, 64, 0), (32, 17, 1), (64, 64, 2), (256, 256, 0)]
            .into_iter()
            .map(|(w, h, seed)| {
                let pixels = zstd_test_pixels(w, h, seed);
                let compressed = encoder.encode(&pixels).unwrap();
                serde_json::json!({"compressed": compressed, "pixels": pixels})
            })
            .collect::<Vec<_>>();
        let mut child = Command::new("node")
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../.."))
            .args(["--input-type=module", "-e", "import{decompress}from'fzstd';import assert from'node:assert/strict';let input='';for await(const chunk of process.stdin)input+=chunk;const vectors=JSON.parse(input);for(const v of vectors.reverse())assert.deepEqual([...decompress(Uint8Array.from(v.compressed))],v.pixels);console.log('fzstd independent frame round trips:',vectors.length);"])
            .stdin(Stdio::piped()).spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(&vectors).unwrap())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[test]
    #[ignore]
    fn benchmark_reused_zstd_context_against_encode_all() {
        use std::hint::black_box;
        use std::time::Instant;
        const OPERATIONS: usize = 10_000;
        for (workload, seed) in [("ui_pattern", 0), ("noisy_pixels", 1)] {
            let pixels = zstd_test_pixels(64, 64, seed);
            for round in 0..3 {
                let started = Instant::now();
                let mut original_bytes = 0;
                for _ in 0..OPERATIONS {
                    original_bytes +=
                        black_box(zstd::encode_all(pixels.as_slice(), 1).unwrap()).len();
                }
                let original_us = started.elapsed().as_micros();
                let mut encoder = TileZstdEncoder::default();
                let started = Instant::now();
                let mut improved_bytes = 0;
                for _ in 0..OPERATIONS {
                    improved_bytes += black_box(encoder.encode(&pixels).unwrap()).len();
                }
                let improved_us = started.elapsed().as_micros();
                println!("{{\"workload\":\"{workload}\",\"round\":{round},\"operations\":{OPERATIONS},\"original_us\":{original_us},\"improved_us\":{improved_us},\"original_bytes\":{original_bytes},\"improved_bytes\":{improved_bytes}}}");
            }
        }
    }

    #[test]
    fn detect_solid_color_uniform() {
        // Input is BGRA: B=0x00, G=0x00, R=0xFF, A=0xFF (red pixel in BGRA)
        let data = vec![0x00, 0x00, 0xFF, 0xFF].repeat(64 * 64);
        let rgba = detect_solid_color(&data);
        assert!(rgba.is_some());
        // Output is RGBA u32 LE: R=0xFF, G=0x00, B=0x00, A=0xFF -> 0xFF0000FF
        assert_eq!(rgba.unwrap(), 0xFF0000FF);
    }

    #[test]
    fn content_and_static_writes_invalidate_each_others_position_assumptions() {
        let grid = TileGrid::new(64, 64, 64);
        let a = [1, 2, 3, 255].repeat(64 * 64);
        let b = [4, 5, 6, 255].repeat(64 * 64);
        let coords = [TileCoord::new(0, 0)];
        let mut emitter = TileEmitter::new(1, 1);
        emitter.emit_frame(&a, 256, &coords, &grid, 0, None, None);
        assert_eq!(
            emitter
                .emit_static_tiles(&b, 256, &coords, &grid, None, None, None, None, None)
                .len(),
            1
        );
        let restored = emitter.emit_frame(&a, 256, &coords, &grid, 0, None, None);
        assert_eq!(
            restored.stats.fills, 1,
            "content must repaint over newer static pixels"
        );
        let restored_static =
            emitter.emit_static_tiles(&b, 256, &coords, &grid, None, None, None, None, None);
        assert_eq!(
            restored_static.len(),
            1,
            "static must repaint over newer content pixels"
        );
    }

    #[test]
    fn static_write_invalidates_both_overlapping_offset_rows() {
        let grid = TileGrid::new(64, 128, 64);
        let pixels = [1, 2, 3, 255].repeat(64 * 128);
        let mut emitter = TileEmitter::new(1, 2);
        let coords = [
            TileCoord::new(0, 0),
            TileCoord::new(0, 1),
            TileCoord::new(0, 2),
        ];
        emitter.emit_frame(&pixels, 256, &coords, &grid, 17, None, None);
        emitter.emit_static_tiles(
            &pixels,
            256,
            &coords[1..2],
            &grid,
            None,
            None,
            None,
            None,
            None,
        );
        assert_ne!(emitter.last_hashes[0], 0);
        assert_eq!(emitter.last_hashes[1], 0);
        assert_eq!(emitter.last_hashes[2], 0);
        let restored = emitter.emit_frame(&pixels, 256, &coords, &grid, 17, None, None);
        assert_eq!(restored.stats.fills, 2);
        assert_eq!(restored.stats.skipped, 1);
    }

    #[test]
    fn fractional_scroll_invalidates_only_moved_positions_and_preserves_content_cache() {
        let grid = TileGrid::new(192, 256, 64);
        for dy in [-32, 32, 96, -96] {
            let mut emitter = TileEmitter::new(grid.cols, grid.rows);
            emitter.last_hashes.fill(42);
            emitter.static_last_hashes.fill(43);
            emitter.track_sent_hash(42);
            emitter.apply_scroll_copy_to_hashes(&grid, dy, 0, Rect::new(0, 64, 128, 128));
            for row in 0..grid.rows {
                for col in 0..grid.cols {
                    let index = usize::from(row * grid.cols + col);
                    let moved = col < 2 && (1..3).contains(&row);
                    assert_eq!(emitter.last_hashes[index], if moved { 0 } else { 42 });
                    assert_eq!(
                        emitter.static_last_hashes[index],
                        if moved { 0 } else { 43 }
                    );
                }
            }
            assert!(emitter.sent_hashes.contains(&42));
            assert!(
                !emitter.snapshot_requested,
                "ordinary exact scrolling is not desync recovery"
            );
        }
    }

    #[test]
    fn whole_row_scroll_invalidates_moved_static_positions_but_keeps_outside_and_l2() {
        let grid = TileGrid::new(192, 272, 64);
        let region = Rect::new(0, 64, 128, 208);
        for dy in [-64, 64, -128, 128] {
            for offset in [0, 17, 63] {
                let mut emitter = TileEmitter::new(grid.cols, grid.rows);
                emitter.last_hashes.fill(42);
                emitter.static_last_hashes.fill(43);
                emitter.track_sent_hash(42);
                emitter.apply_scroll_copy_to_hashes(&grid, dy, offset, region);
                for row in 0..grid.rows {
                    for col in 0..grid.cols {
                        let moved = col < 2 && row > 0;
                        let index = usize::from(row * grid.cols + col);
                        assert_eq!(
                            emitter.static_last_hashes[index],
                            if moved { 0 } else { 43 },
                            "static position: dy={dy}, offset={offset}, col={col}, row={row}"
                        );
                    }
                }
                // The copy's interior still benefits from whole-row dynamic
                // hash reuse; repairing static positions must not clear L2.
                assert!(emitter.last_hashes.contains(&42));
                assert!(emitter.sent_hashes.contains(&42));
                assert_eq!(emitter.sent_hash_evictions_total(), 0);
                assert!(!emitter.snapshot_requested);
            }
        }
    }

    #[test]
    fn sender_cache_evicts_true_lru_after_cache_miss() {
        let mut emitter = TileEmitter::new(1, 1);
        for hash in 1..=MAX_SENT_HASHES as u64 {
            emitter.track_sent_hash(hash);
        }
        emitter.touch_sent_hash(1);
        emitter.handle_cache_miss(0, 0, 2);
        emitter.track_sent_hash(MAX_SENT_HASHES as u64 + 1);
        assert_eq!(emitter.sent_hash_evictions_total(), 0);
        emitter.track_sent_hash(MAX_SENT_HASHES as u64 + 2);
        assert_eq!(emitter.sent_hash_entries(), MAX_SENT_HASHES);
        assert_eq!(emitter.sent_hash_evictions_total(), 1);
        assert!(emitter.sent_hashes.contains(&1));
        assert!(!emitter.sent_hashes.contains(&3));
        assert!(emitter.sent_hashes.contains(&(MAX_SENT_HASHES as u64)));
    }

    #[test]
    fn sender_cache_zero_hash_and_resize_do_not_leave_stale_entries() {
        let mut emitter = TileEmitter::new(1, 1);
        emitter.track_sent_hash(0);
        assert_eq!(emitter.sent_hash_entries(), 0);
        emitter.track_sent_hash(1);
        emitter.last_hashes[0] = 1;
        emitter.static_last_hashes[0] = 1;
        emitter.handle_cache_miss(0, 0, 1);
        assert_eq!(emitter.sent_hash_entries(), 0);
        assert_eq!(emitter.last_hashes[0], 0);
        assert_eq!(emitter.static_last_hashes[0], 0);
        emitter.track_sent_hash(2);
        emitter.resize(1, 1);
        assert_eq!(emitter.sent_hash_entries(), 0);
        assert_eq!(emitter.sent_hash_evictions_total(), 0);
        emitter.track_sent_hash(3);
        assert!(emitter.sent_hashes.contains(&3));
    }

    #[test]
    fn full_snapshot_clears_all_assumptions_and_restores_offset_before_tiles() {
        let grid = TileGrid::new(128, 128, 64);
        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        emitter.last_hashes.fill(42);
        emitter.static_last_hashes.fill(42);
        emitter.track_sent_hash(42);
        emitter.last_video_region = Some(Rect::new(0, 0, 64, 64));
        emitter.handle_cache_miss(u16::MAX, u16::MAX, 0);
        emitter.handle_cache_miss(u16::MAX, u16::MAX, 0); // coalesce
        let prefix = emitter.begin_requested_snapshot(&grid, 17).unwrap();
        assert_eq!(prefix.len(), 3);
        assert!(matches!(
            TileMessage::decode(&prefix[0].payload).unwrap(),
            TileMessage::GridConfig { .. }
        ));
        assert!(matches!(
            TileMessage::decode(&prefix[1].payload).unwrap(),
            TileMessage::GridOffset {
                offset_x: 0,
                offset_y: 17
            }
        ));
        assert!(matches!(
            TileMessage::decode(&prefix[2].payload).unwrap(),
            TileMessage::TileDrawMode { apply_offset: true }
        ));
        assert!(emitter.last_hashes.iter().all(|&hash| hash == 0));
        assert!(emitter.static_last_hashes.iter().all(|&hash| hash == 0));
        assert_eq!(emitter.sent_hash_entries(), 0);
        assert_eq!(emitter.current_video_region(), None);
        assert!(emitter.begin_requested_snapshot(&grid, 17).is_none());

        let pixels = vec![0xFF; 128 * 128 * 4];
        let coords = (0..3)
            .flat_map(|row| (0..2).map(move |col| TileCoord::new(col, row)))
            .collect::<Vec<_>>();
        let result = emitter.emit_frame(&pixels, 128 * 4, &coords, &grid, 17, None, None);
        assert_eq!(result.stats.fills, 6);
        assert_eq!(result.stats.skipped, 0);
        assert_eq!(result.stats.cache_hits, 0);
        assert!(matches!(
            TileMessage::decode(&result.tile_frames.last().unwrap().payload).unwrap(),
            TileMessage::BatchEnd { .. }
        ));
    }

    #[test]
    fn ordinary_repairs_request_fresh_snapshot_but_internal_invalidation_does_not() {
        let grid = TileGrid::new(64, 64, 64);
        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        emitter.handle_cache_miss(0, 0, 0);
        assert!(emitter.begin_requested_snapshot(&grid, 0).is_some());
        emitter.handle_cache_miss(0, 0, 123);
        assert!(emitter.begin_requested_snapshot(&grid, 0).is_some());
        emitter.handle_cache_miss(u16::MAX, u16::MAX, 123);
        assert!(emitter.begin_requested_snapshot(&grid, 0).is_none());
        emitter.invalidate_video_region(&grid, 0, Rect::new(0, 0, 64, 64));
        assert!(emitter.begin_requested_snapshot(&grid, 0).is_none());
    }

    /// One pass of the capture loop: admit, then begin what was admitted.
    fn requested_snapshot_pass(
        emitter: &mut TileEmitter,
        grid: &TileGrid,
        now: std::time::Instant,
    ) -> bool {
        let admitted = emitter.admit_requested_snapshot(now);
        assert_eq!(emitter.begin_admitted_snapshot(grid, 0).is_some(), admitted);
        admitted
    }

    #[test]
    fn miss_burst_yields_one_immediate_and_one_deferred_snapshot() {
        let grid = TileGrid::new(128, 128, 64);
        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let start = std::time::Instant::now();
        let frame = std::time::Duration::from_millis(16);
        let mut snapshot_frames = Vec::new();
        // A viewer reports a miss on every capture for 20 captures (320 ms).
        for n in 0..20u32 {
            emitter.handle_cache_miss(0, 0, u64::from(n) + 1);
            if requested_snapshot_pass(&mut emitter, &grid, start + frame * n) {
                snapshot_frames.push(n);
            }
        }
        assert_eq!(snapshot_frames, [0], "the first miss is repaired at once");
        // The burst is over. The 19 misses after that snapshot are served by
        // exactly one more, as soon as the interval allows and no later.
        for n in 20..200u32 {
            if requested_snapshot_pass(&mut emitter, &grid, start + frame * n) {
                snapshot_frames.push(n);
            }
        }
        assert_eq!(snapshot_frames.len(), 2);
        let deferred = frame * snapshot_frames[1];
        assert!(deferred >= MIN_REQUESTED_SNAPSHOT_INTERVAL);
        assert!(deferred < MIN_REQUESTED_SNAPSHOT_INTERVAL + frame);
    }

    #[test]
    fn single_late_miss_is_deferred_but_never_lost() {
        let grid = TileGrid::new(128, 128, 64);
        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let start = std::time::Instant::now();
        let step = std::time::Duration::from_millis(50);
        emitter.handle_cache_miss(0, 0, 1);
        assert!(requested_snapshot_pass(&mut emitter, &grid, start));

        // One miss just inside the interval: not served yet, and ordinary
        // delta captures in between must not consume the pending request.
        emitter.handle_cache_miss(1, 1, 2);
        let pixels = vec![0xFF; 128 * 128 * 4];
        let coords = [TileCoord::new(0, 0)];
        let mut served_after = None;
        for n in 1..=20u32 {
            if requested_snapshot_pass(&mut emitter, &grid, start + step * n) {
                served_after = Some(step * n);
                break;
            }
            emitter.emit_frame(&pixels, 128 * 4, &coords, &grid, 0, None, None);
        }
        assert_eq!(served_after, Some(MIN_REQUESTED_SNAPSHOT_INTERVAL));
        assert!(!requested_snapshot_pass(
            &mut emitter,
            &grid,
            start + step * 40
        ));

        // A miss long after the last snapshot is repaired immediately again.
        let much_later = start + std::time::Duration::from_secs(60);
        emitter.handle_cache_miss(0, 0, 3);
        assert!(requested_snapshot_pass(&mut emitter, &grid, much_later));
    }

    #[test]
    fn gateway_snapshot_request_shares_the_limit_and_admission_survives_a_failed_capture() {
        let grid = TileGrid::new(128, 128, 64);
        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let start = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        emitter.handle_cache_miss(0, 0, 1);
        assert!(requested_snapshot_pass(&mut emitter, &grid, start));

        // The reserved coordinate can also be sent by any viewer.
        emitter.handle_cache_miss(u16::MAX, u16::MAX, 0);
        assert!(!emitter.admit_requested_snapshot(start + ms(100)));
        assert!(emitter.begin_admitted_snapshot(&grid, 0).is_none());

        // Once admitted, a capture that fails before emitting keeps the
        // admission, so the retry is still a forced full snapshot.
        assert!(emitter.admit_requested_snapshot(start + ms(500)));
        assert!(emitter.admit_requested_snapshot(start + ms(501)));
        let prefix = emitter.begin_admitted_snapshot(&grid, 0).unwrap();
        assert!(matches!(
            TileMessage::decode(&prefix[0].payload).unwrap(),
            TileMessage::GridConfig { .. }
        ));
        assert!(!emitter.admit_requested_snapshot(start + ms(2000)));
    }

    #[test]
    fn detect_solid_color_not_uniform() {
        // BGRA input
        let mut data = vec![0x00, 0x00, 0xFF, 0xFF].repeat(64 * 64);
        data[4] = 0x01; // change one pixel
        assert!(detect_solid_color(&data).is_none());
    }

    #[test]
    fn detect_solid_color_empty() {
        assert!(detect_solid_color(&[]).is_none());
    }

    #[test]
    fn non_solid_cache_identity_includes_bitmap_dimensions() {
        let pixels = [0, 0, 0, 255, 255, 255, 255, 255].repeat(32 * 32);
        let wide = tile_content_hash(&pixels, 64, 32);
        let tall = tile_content_hash(&pixels, 32, 64);
        assert_eq!(wide.1, None);
        assert_eq!(tall.1, None);
        assert_ne!(wide.0, tall.0);
        assert_eq!(wide, tile_content_hash(&pixels, 64, 32));
    }

    #[test]
    fn solid_color_identity_remains_dimension_independent() {
        let pixel = [0, 0, 255, 255];
        assert_eq!(
            tile_content_hash(&pixel.repeat(64 * 32), 64, 32),
            tile_content_hash(&pixel.repeat(32 * 64), 32, 64)
        );
    }

    #[test]
    fn extract_tile_pixels_basic() {
        // 4x4 frame, tile at (1,1) size 2x2
        let stride = 4 * 4; // 4 pixels * 4 bytes
        let mut frame = vec![0u8; stride * 4];
        // Set pixel at (2, 2) to red
        let offset = 2 * stride + 2 * 4;
        frame[offset] = 0xFF;
        frame[offset + 3] = 0xFF;

        let rect = Rect::new(2, 2, 2, 2);
        let tile = extract_tile_pixels(&frame, stride, &rect);
        assert_eq!(tile.len(), 2 * 2 * 4);
        assert_eq!(tile[0], 0xFF); // first byte of first pixel in tile
    }

    #[test]
    fn encode_qoi_works() {
        let data = vec![0xFF; 64 * 64 * 4]; // white 64x64
        let qoi = encode_qoi(&data, 64, 64);
        assert!(qoi.is_some());
        let bytes = qoi.unwrap();
        // QOI magic bytes: "qoif"
        assert_eq!(&bytes[0..4], b"qoif");
    }

    #[test]
    fn emitter_force_qoi_bounds_override_global_zstd_codec() {
        let mut grid = TileGrid::new(64, 64, 64);
        if let Some(tile) = grid.get_mut(TileCoord::new(0, 0)) {
            tile.classification = TileClass::Static;
        }
        let stride = 64 * 4;
        let mut frame_data = vec![0u8; stride * 64];
        for y in 0..64 {
            for x in 0..64 {
                let offset = y * stride + x * 4;
                frame_data[offset] = (x * 3) as u8;
                frame_data[offset + 1] = (y * 5) as u8;
                frame_data[offset + 2] = (x ^ y) as u8;
                frame_data[offset + 3] = 0xFF;
            }
        }
        let mut emitter = TileEmitter::with_codec(grid.cols, grid.rows, TileCodec::Zstd);
        let result = emitter.emit_frame(
            &frame_data,
            stride,
            &[TileCoord::new(0, 0)],
            &grid,
            0,
            Some((0, 0, 0, 0)),
            None,
        );
        let tile_msg = result
            .tile_frames
            .iter()
            .find_map(|frame| TileMessage::decode(&frame.payload).ok())
            .expect("tile frame");
        assert!(matches!(tile_msg, TileMessage::Qoi { .. }));
    }

    #[test]
    fn static_tiles_force_qoi_bounds_override_global_zstd_codec() {
        let grid = TileGrid::new(64, 64, 64);
        let stride = 64 * 4;
        let mut frame_data = vec![0u8; stride * 64];
        for y in 0..64 {
            for x in 0..64 {
                let offset = y * stride + x * 4;
                frame_data[offset] = (x * 7) as u8;
                frame_data[offset + 1] = (y * 3) as u8;
                frame_data[offset + 2] = x.wrapping_add(y as usize) as u8;
                frame_data[offset + 3] = 0xFF;
            }
        }
        let mut emitter = TileEmitter::with_codec(grid.cols, grid.rows, TileCodec::Zstd);
        let frames = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &[TileCoord::new(0, 0)],
            &grid,
            None,
            None,
            None,
            Some((0, 0, 0, 0)),
            None,
        );
        let tile_msg = frames
            .iter()
            .find_map(|frame| TileMessage::decode(&frame.payload).ok())
            .expect("tile frame");
        assert!(matches!(tile_msg, TileMessage::Qoi { .. }));
    }

    #[test]
    fn emitter_force_qoi_bounds_bypass_skip_and_cache_hit() {
        let mut grid = TileGrid::new(128, 64, 64);
        for col in 0..2 {
            if let Some(tile) = grid.get_mut(TileCoord::new(col, 0)) {
                tile.classification = TileClass::Static;
            }
        }

        let stride = 128 * 4;
        let mut frame_data = vec![0u8; stride * 64];
        for y in 0..64 {
            for x in 0..64 {
                let offset = y * stride + x * 4;
                frame_data[offset] = (x * 3) as u8;
                frame_data[offset + 1] = (y * 5) as u8;
                frame_data[offset + 2] = (x ^ y) as u8;
                frame_data[offset + 3] = 0xFF;
            }
        }

        let mut emitter = TileEmitter::with_codec(grid.cols, grid.rows, TileCodec::Zstd);

        let first = emitter.emit_frame(
            &frame_data,
            stride,
            &[TileCoord::new(0, 0)],
            &grid,
            0,
            Some((0, 0, 0, 0)),
            None,
        );
        assert_eq!(first.stats.qoi_tiles, 1);

        let second = emitter.emit_frame(
            &frame_data,
            stride,
            &[TileCoord::new(0, 0)],
            &grid,
            0,
            Some((0, 0, 0, 0)),
            None,
        );
        assert_eq!(second.stats.skipped, 0);
        assert_eq!(second.stats.cache_hits, 0);
        assert_eq!(second.stats.qoi_tiles, 1);

        for y in 0..64 {
            for x in 0..64 {
                let src = y * stride + x * 4;
                let dst = y * stride + (64 + x) * 4;
                frame_data[dst] = frame_data[src];
                frame_data[dst + 1] = frame_data[src + 1];
                frame_data[dst + 2] = frame_data[src + 2];
                frame_data[dst + 3] = frame_data[src + 3];
            }
        }

        let third = emitter.emit_frame(
            &frame_data,
            stride,
            &[TileCoord::new(1, 0)],
            &grid,
            0,
            Some((1, 0, 1, 0)),
            None,
        );
        assert_eq!(third.stats.cache_hits, 0);
        assert_eq!(third.stats.qoi_tiles, 1);
        let tile_msg = third
            .tile_frames
            .iter()
            .find_map(|frame| TileMessage::decode(&frame.payload).ok())
            .expect("tile frame");
        assert!(matches!(tile_msg, TileMessage::Qoi { .. }));
    }

    #[test]
    fn static_force_qoi_bounds_bypass_skip_and_cache_hit() {
        let grid = TileGrid::new(128, 64, 64);
        let stride = 128 * 4;
        let mut frame_data = vec![0u8; stride * 64];
        for y in 0..64 {
            for x in 0..64 {
                let offset = y * stride + x * 4;
                frame_data[offset] = (x * 7) as u8;
                frame_data[offset + 1] = (y * 3) as u8;
                frame_data[offset + 2] = x.wrapping_add(y as usize) as u8;
                frame_data[offset + 3] = 0xFF;
            }
        }

        let mut emitter = TileEmitter::with_codec(grid.cols, grid.rows, TileCodec::Zstd);
        let coords = [TileCoord::new(0, 0)];

        let first = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &coords,
            &grid,
            None,
            None,
            None,
            Some((0, 0, 0, 0)),
            None,
        );
        assert!(!first.is_empty());

        let second = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &coords,
            &grid,
            None,
            None,
            None,
            Some((0, 0, 0, 0)),
            None,
        );
        assert!(!second.is_empty());
        assert!(second.iter().all(|frame| {
            matches!(
                TileMessage::decode(&frame.payload).ok(),
                Some(TileMessage::Fill { .. }) | Some(TileMessage::Qoi { .. })
            )
        }));

        for y in 0..64 {
            for x in 0..64 {
                let src = y * stride + x * 4;
                let dst = y * stride + (64 + x) * 4;
                frame_data[dst] = frame_data[src];
                frame_data[dst + 1] = frame_data[src + 1];
                frame_data[dst + 2] = frame_data[src + 2];
                frame_data[dst + 3] = frame_data[src + 3];
            }
        }

        let third = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &[TileCoord::new(1, 0)],
            &grid,
            None,
            None,
            None,
            Some((1, 0, 1, 0)),
            None,
        );
        assert!(!third.is_empty());
        assert!(third.iter().all(|frame| {
            matches!(
                TileMessage::decode(&frame.payload).ok(),
                Some(TileMessage::Fill { .. }) | Some(TileMessage::Qoi { .. })
            )
        }));
    }

    #[test]
    fn emitter_same_position_skip() {
        let mut grid = TileGrid::new(128, 128, 64);
        grid.mark_damaged(&Rect::new(0, 0, 64, 64));
        if let Some(tile) = grid.get_mut(TileCoord::new(0, 0)) {
            tile.classification = TileClass::Static;
        }

        let frame_data = vec![0xFF; 128 * 128 * 4]; // solid white
        let stride = 128 * 4;
        let dirty = vec![TileCoord::new(0, 0)];

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);

        // First emit: should produce a Fill (solid color)
        let result1 = emitter.emit_frame(&frame_data, stride, &dirty, &grid, 0, None, None);
        assert_eq!(result1.stats.fills, 1);
        assert_eq!(result1.stats.skipped, 0);

        // Second emit with same data: should skip entirely (not even CacheHit)
        let result2 = emitter.emit_frame(&frame_data, stride, &dirty, &grid, 0, None, None);
        assert_eq!(result2.stats.skipped, 1);
        assert_eq!(result2.stats.fills, 0);
        assert_eq!(result2.stats.cache_hits, 0);
    }

    #[test]
    fn emitter_cross_position_cache_hit() {
        // 3-column grid, tiles at col 0 and col 1 have varied (non-solid) content.
        let mut grid = TileGrid::new(192, 64, 64);
        for col in 0..3 {
            if let Some(tile) = grid.get_mut(TileCoord::new(col, 0)) {
                tile.classification = TileClass::Static;
            }
        }

        let stride = 192 * 4;
        let mut frame_data = vec![0u8; stride * 64];
        // Paint tile 0 with a non-solid pattern
        for y in 0..64 {
            for x in 0..64 {
                let offset = y * stride + x * 4;
                frame_data[offset] = (x * 4) as u8; // R varies
                frame_data[offset + 1] = (y * 4) as u8; // G varies
                frame_data[offset + 2] = 0;
                frame_data[offset + 3] = 0xFF;
            }
        }

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);

        // First frame: emit tile 0 -> QOI (non-solid content)
        let result1 = emitter.emit_frame(
            &frame_data,
            stride,
            &[TileCoord::new(0, 0)],
            &grid,
            0,
            None,
            None,
        );
        assert_eq!(result1.stats.qoi_tiles, 1);

        // Now copy tile 0's content to tile 1's position in the frame buffer
        for y in 0..64 {
            for x in 0..64 {
                let src = y * stride + x * 4;
                let dst = y * stride + (64 + x) * 4;
                frame_data[dst] = frame_data[src];
                frame_data[dst + 1] = frame_data[src + 1];
                frame_data[dst + 2] = frame_data[src + 2];
                frame_data[dst + 3] = frame_data[src + 3];
            }
        }

        // Second frame: emit tile 1 - should be CacheHit (same content, different position)
        let result2 = emitter.emit_frame(
            &frame_data,
            stride,
            &[TileCoord::new(1, 0)],
            &grid,
            0,
            None,
            None,
        );
        assert_eq!(result2.stats.cache_hits, 1);
        assert_eq!(result2.stats.qoi_tiles, 0);
    }

    #[test]
    fn emitter_cache_miss_invalidates_hash_and_position() {
        let mut grid = TileGrid::new(192, 64, 64);
        for col in 0..3 {
            if let Some(tile) = grid.get_mut(TileCoord::new(col, 0)) {
                tile.classification = TileClass::Static;
            }
        }

        let stride = 192 * 4;
        let mut frame_data = vec![0u8; stride * 64];
        // Non-solid pattern in tile 0
        for y in 0..64 {
            for x in 0..64 {
                let offset = y * stride + x * 4;
                frame_data[offset] = (x * 3) as u8;
                frame_data[offset + 1] = (y * 5) as u8;
                frame_data[offset + 2] = (x ^ y) as u8;
                frame_data[offset + 3] = 0xFF;
            }
        }

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);

        // Seed sender-side known hash map with QOI tile from tile 0.
        let _ = emitter.emit_frame(
            &frame_data,
            stride,
            &[TileCoord::new(0, 0)],
            &grid,
            0,
            None,
            None,
        );

        // Copy tile 0's content to tile 1 so second emit uses CacheHit.
        for y in 0..64 {
            for x in 0..64 {
                let src = y * stride + x * 4;
                let dst = y * stride + (64 + x) * 4;
                frame_data[dst] = frame_data[src];
                frame_data[dst + 1] = frame_data[src + 1];
                frame_data[dst + 2] = frame_data[src + 2];
                frame_data[dst + 3] = frame_data[src + 3];
            }
        }
        let second = emitter.emit_frame(
            &frame_data,
            stride,
            &[TileCoord::new(1, 0)],
            &grid,
            0,
            None,
            None,
        );
        assert_eq!(second.stats.cache_hits, 1);
        let miss_hash = second
            .tile_frames
            .iter()
            .find_map(|f| match TileMessage::decode(&f.payload).ok() {
                Some(TileMessage::CacheHit { hash, .. }) => Some(hash),
                _ => None,
            })
            .expect("expected cache-hit hash");

        // Client reports cache miss for tile (1,0).
        emitter.handle_cache_miss(1, 0, miss_hash);

        // Next emit for same tile must re-encode (QOI), not skip/cache-hit.
        let third = emitter.emit_frame(
            &frame_data,
            stride,
            &[TileCoord::new(1, 0)],
            &grid,
            0,
            None,
            None,
        );
        assert_eq!(third.stats.cache_hits, 0);
        assert_eq!(third.stats.skipped, 0);
        assert_eq!(third.stats.qoi_tiles, 1);
    }

    #[test]
    fn static_tile_cache_miss_invalidates_static_position() {
        let grid = TileGrid::new(128, 64, 64);
        let stride = 128 * 4;
        let mut frame_data = vec![0u8; stride * 64];
        for y in 0..64 {
            for x in 0..64 {
                let offset = y * stride + x * 4;
                frame_data[offset] = (x * 3) as u8;
                frame_data[offset + 1] = (y * 5) as u8;
                frame_data[offset + 2] = (x ^ y) as u8;
                frame_data[offset + 3] = 0xFF;
            }
        }

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let coords = [TileCoord::new(0, 0)];

        let first = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &coords,
            &grid,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(!first.is_empty());

        let second = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &coords,
            &grid,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(second.is_empty());

        let miss_hash = first
            .iter()
            .find_map(|f| match TileMessage::decode(&f.payload).ok() {
                Some(TileMessage::Qoi { hash, .. }) => Some(hash),
                Some(TileMessage::CacheHit { hash, .. }) => Some(hash),
                _ => None,
            })
            .expect("expected hash-bearing static tile frame");

        emitter.handle_cache_miss(0, 0, miss_hash);

        let third = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &coords,
            &grid,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(!third.is_empty());
    }

    #[test]
    fn static_boundary_row_reemits_even_when_unchanged() {
        let grid = TileGrid::new(128, 128, 64);
        let stride = 128 * 4;
        let frame_data = vec![0xFF; stride * 128];
        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let coords = [TileCoord::new(0, 1)];

        let first = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &coords,
            &grid,
            None,
            Some(1),
            None,
            None,
            None,
        );
        assert!(!first.is_empty());

        let second = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &coords,
            &grid,
            None,
            Some(1),
            None,
            None,
            None,
        );
        assert!(!second.is_empty());
        assert!(second.iter().all(|f| {
            matches!(
                TileMessage::decode(&f.payload).ok(),
                Some(TileMessage::Fill { .. }) | Some(TileMessage::Qoi { .. })
            )
        }));
    }

    #[test]
    fn static_boundary_tiles_emit_zero_hash_to_disable_client_caching() {
        let grid = TileGrid::new(128, 64, 64);
        let stride = 128 * 4;
        let mut frame_data = vec![0u8; stride * 64];
        for y in 0..64 {
            for x in 0..128 {
                let offset = y * stride + x * 4;
                frame_data[offset] = (x * 5) as u8;
                frame_data[offset + 1] = (y * 7) as u8;
                frame_data[offset + 2] = x.wrapping_add(y as usize) as u8;
                frame_data[offset + 3] = 0xFF;
            }
        }

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let frames = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &[TileCoord::new(1, 0)],
            &grid,
            Some(1),
            None,
            None,
            None,
            None,
        );

        let qoi_hash = frames
            .iter()
            .find_map(|f| match TileMessage::decode(&f.payload).ok() {
                Some(TileMessage::Qoi { hash, .. }) => Some(hash),
                Some(TileMessage::Zstd { hash, .. }) => Some(hash),
                _ => None,
            })
            .expect("expected hash-bearing static tile frame");
        assert_eq!(qoi_hash, 0);
    }

    #[test]
    fn emitter_video_region() {
        let mut grid = TileGrid::new(128, 128, 64);
        grid.mark_damaged(&Rect::new(0, 0, 128, 128));
        // Mark all tiles as VideoMotion
        for row in 0..grid.rows {
            for col in 0..grid.cols {
                if let Some(tile) = grid.get_mut(TileCoord::new(col, row)) {
                    tile.classification = TileClass::VideoMotion;
                }
            }
        }

        let frame_data = vec![0xFF; 128 * 128 * 4];
        let stride = 128 * 4;
        let dirty = vec![
            TileCoord::new(0, 0),
            TileCoord::new(1, 0),
            TileCoord::new(0, 1),
            TileCoord::new(1, 1),
        ];

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let result = emitter.emit_frame(&frame_data, stride, &dirty, &grid, 0, None, None);
        assert_eq!(result.stats.video_tiles, 4);
        assert!(result.video_region.is_some());
        let region = result.video_region.unwrap();
        assert_eq!(region.x, 0);
        assert_eq!(region.y, 0);
        assert_eq!(region.w, 128);
        assert_eq!(region.h, 128);
    }

    #[test]
    fn emitter_active_video_region_suppresses_static_tiles() {
        let mut grid = TileGrid::new(128, 64, 64);
        if let Some(tile) = grid.get_mut(TileCoord::new(0, 0)) {
            tile.classification = TileClass::Static;
        }

        let frame_data = vec![0xFF; 128 * 64 * 4];
        let stride = 128 * 4;
        let dirty = vec![TileCoord::new(0, 0)];
        let active_video_region = Some(Rect::new(0, 0, 64, 64));

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let result = emitter.emit_frame(
            &frame_data,
            stride,
            &dirty,
            &grid,
            0,
            None,
            active_video_region,
        );

        assert_eq!(result.stats.video_tiles, 1);
        assert_eq!(result.stats.fills, 0);
        assert_eq!(result.stats.qoi_tiles, 0);
        assert_eq!(result.video_region, active_video_region);
        assert_eq!(result.tile_frames.len(), 2);

        let first = TileMessage::decode(&result.tile_frames[0].payload).unwrap();
        assert!(matches!(
            first,
            TileMessage::VideoRegion {
                x: 0,
                y: 0,
                w: 64,
                h: 64
            }
        ));
    }

    #[test]
    fn emitter_video_owned_tiles_do_not_update_skip_hashes() {
        let mut grid = TileGrid::new(64, 64, 64);
        if let Some(tile) = grid.get_mut(TileCoord::new(0, 0)) {
            tile.classification = TileClass::Static;
        }

        let frame_data = vec![0xFF; 64 * 64 * 4];
        let stride = 64 * 4;
        let dirty = vec![TileCoord::new(0, 0)];

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let suppressed = emitter.emit_frame(
            &frame_data,
            stride,
            &dirty,
            &grid,
            0,
            None,
            Some(Rect::new(0, 0, 64, 64)),
        );
        assert_eq!(suppressed.stats.video_tiles, 1);

        let repaired = emitter.emit_frame(&frame_data, stride, &dirty, &grid, 0, None, None);
        assert_eq!(repaired.stats.skipped, 0);
        assert_eq!(repaired.stats.fills, 1);
        assert!(repaired.tile_frames.iter().any(|frame| {
            matches!(
                TileMessage::decode(&frame.payload).ok(),
                Some(TileMessage::VideoRegion {
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 0
                })
            )
        }));
    }

    #[test]
    fn video_exit_repaints_identical_pre_video_pixels_and_clears_region() {
        let grid = TileGrid::new(128, 64, 64);
        let pixels: Vec<u8> = (0..64)
            .flat_map(|y| (0..128).flat_map(move |x| [x as u8, y as u8, (x + y) as u8, 255]))
            .collect();
        let stride = 128 * 4;
        let coords = [TileCoord::new(0, 0), TileCoord::new(1, 0)];
        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let before = emitter.emit_frame(&pixels, stride, &coords, &grid, 0, None, None);
        assert_eq!(before.stats.qoi_tiles, 2);
        let repeated = emitter.emit_frame(&pixels, stride, &coords, &grid, 0, None, None);
        assert_eq!(repeated.stats.skipped, 2);
        let region = Rect::new(0, 0, 64, 64);
        emitter.emit_frame(&pixels, stride, &[], &grid, 0, None, Some(region));

        // No framebuffer damage and exactly the same underlying image. The
        // client canvas is nevertheless lossy inside the former video area.
        let repair = emitter.invalidate_video_region(&grid, 0, region);
        assert_eq!(repair, vec![TileCoord::new(0, 0)]);
        let after = emitter.emit_frame(&pixels, stride, &repair, &grid, 0, None, None);
        assert_eq!(after.stats.skipped, 0);
        assert_eq!(
            after.stats.cache_hits, 1,
            "the exact cached tile is reusable"
        );
        assert!(after.tile_frames.iter().any(|frame| matches!(
            TileMessage::decode(&frame.payload).unwrap(),
            TileMessage::VideoRegion {
                x: 0,
                y: 0,
                w: 0,
                h: 0
            }
        )));
        assert_eq!(emitter.current_video_region(), None);
        let outside = emitter.emit_frame(&pixels, stride, &[coords[1]], &grid, 0, None, None);
        assert_eq!(
            outside.stats.skipped, 1,
            "unaffected pixels retain their L1 hit"
        );
    }

    #[test]
    fn video_exit_invalidates_static_and_offset_grids_including_bottom_row() {
        let grid = TileGrid::new(128, 128, 64);
        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        emitter.last_hashes.fill(123);
        emitter.static_last_hashes.fill(456);
        let repair = emitter.invalidate_video_region(&grid, 17, Rect::new(64, 111, 64, 17));
        assert_eq!(repair, vec![TileCoord::new(1, 1), TileCoord::new(1, 2)]);
        for coord in repair {
            let index = coord.row as usize * grid.cols as usize + coord.col as usize;
            assert_eq!(emitter.last_hashes[index], 0);
            assert_eq!(emitter.static_last_hashes[index], 0);
        }
        assert_eq!(emitter.last_hashes[0], 123);
        assert_eq!(emitter.static_last_hashes[0], 456);
    }

    #[test]
    fn emitter_static_tiles_respect_active_video_region() {
        let grid = TileGrid::new(128, 64, 64);
        let frame_data = vec![0xFF; 128 * 64 * 4];
        let stride = 128 * 4;
        let coords = [TileCoord::new(0, 0)];

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let frames = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &coords,
            &grid,
            None,
            None,
            None,
            None,
            Some(Rect::new(0, 0, 64, 64)),
        );

        assert!(frames.is_empty());
    }

    #[test]
    fn emitter_static_video_owned_tiles_do_not_update_skip_hashes() {
        let grid = TileGrid::new(64, 64, 64);
        let frame_data = vec![0xFF; 64 * 64 * 4];
        let stride = 64 * 4;
        let coords = [TileCoord::new(0, 0)];

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let suppressed = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &coords,
            &grid,
            None,
            None,
            None,
            None,
            Some(Rect::new(0, 0, 64, 64)),
        );
        assert!(suppressed.is_empty());

        let repaired = emitter.emit_static_tiles(
            &frame_data,
            stride,
            &coords,
            &grid,
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(repaired.len(), 1);
        assert!(matches!(
            TileMessage::decode(&repaired[0].payload).ok(),
            Some(TileMessage::Fill { .. }) | Some(TileMessage::Qoi { .. })
        ));
    }

    #[test]
    fn emitter_grid_config() {
        let grid = TileGrid::new(1280, 768, 64);
        let emitter = TileEmitter::new(grid.cols, grid.rows);
        let frame = emitter.emit_grid_config(&grid);
        assert_eq!(frame.channel, ChannelId::Tiles);

        // Decode and verify
        let msg = TileMessage::decode(&frame.payload).unwrap();
        match msg {
            TileMessage::GridConfig {
                tile_size,
                cols,
                rows,
                screen_w,
                screen_h,
            } => {
                assert_eq!(tile_size, 64);
                assert_eq!(cols, 20);
                assert_eq!(rows, 12);
                assert_eq!(screen_w, 1280);
                assert_eq!(screen_h, 768);
            }
            _ => panic!("expected GridConfig"),
        }
    }

    #[test]
    fn emitter_batch_end_always_present() {
        let grid = TileGrid::new(128, 128, 64);
        let frame_data = vec![0xFF; 128 * 128 * 4];
        let stride = 128 * 4;

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let result = emitter.emit_frame(&frame_data, stride, &[], &grid, 0, None, None);

        // Even with no dirty tiles, BatchEnd should be emitted
        assert!(!result.tile_frames.is_empty());
        let last = result.tile_frames.last().unwrap();
        let msg = TileMessage::decode(&last.payload).unwrap();
        assert!(matches!(msg, TileMessage::BatchEnd { .. }));
    }

    #[test]
    fn emitter_resize_clears_hashes() {
        let mut grid = TileGrid::new(128, 128, 64);
        if let Some(tile) = grid.get_mut(TileCoord::new(0, 0)) {
            tile.classification = TileClass::Static;
        }

        let frame_data = vec![0xFF; 128 * 128 * 4];
        let stride = 128 * 4;
        let dirty = vec![TileCoord::new(0, 0)];

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);

        // First emit
        emitter.emit_frame(&frame_data, stride, &dirty, &grid, 0, None, None);

        // Resize
        emitter.resize(grid.cols, grid.rows);

        // After resize, same data should NOT be a cache hit
        let result = emitter.emit_frame(&frame_data, stride, &dirty, &grid, 0, None, None);
        assert_eq!(result.stats.cache_hits, 0);
        assert_eq!(result.stats.fills, 1);
    }

    #[test]
    fn emitter_mixed_tile_types() {
        let mut grid = TileGrid::new(192, 64, 64);
        // Tile (0,0) = Static (solid), (1,0) = TextScroll (QOI), (2,0) = VideoMotion
        for (col, class) in [
            (0, TileClass::Static),
            (1, TileClass::TextScroll),
            (2, TileClass::VideoMotion),
        ] {
            if let Some(tile) = grid.get_mut(TileCoord::new(col, 0)) {
                tile.classification = class;
            }
        }

        // Solid white for tile 0, varied for tile 1, anything for tile 2
        let stride = 192 * 4;
        let mut frame_data = vec![0xFF; stride * 64]; // all white initially
                                                      // Make tile 1 (pixels 64..128) non-uniform
        for x in 64..128 {
            for y in 0..64 {
                let offset = y * stride + x * 4;
                frame_data[offset] = (x & 0xFF) as u8; // varying R
            }
        }

        let dirty = vec![
            TileCoord::new(0, 0),
            TileCoord::new(1, 0),
            TileCoord::new(2, 0),
        ];

        let mut emitter = TileEmitter::new(grid.cols, grid.rows);
        let result = emitter.emit_frame(&frame_data, stride, &dirty, &grid, 0, None, None);

        assert_eq!(result.stats.fills, 1); // tile 0
        assert_eq!(result.stats.qoi_tiles, 1); // tile 1
        assert_eq!(result.stats.video_tiles, 1); // tile 2
        assert!(result.video_region.is_some());
    }
}
