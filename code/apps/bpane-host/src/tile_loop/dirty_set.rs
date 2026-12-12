//! Dirty tile set construction: build full emit coordinates and apply
//! XDamage bounding box filter.

use crate::tiles;

fn tile_intersects_damage(
    coord: tiles::TileCoord,
    grid: &tiles::TileGrid,
    offset_y: u16,
    damage: tiles::Rect,
) -> bool {
    let intersects = |offset| {
        let rect = crate::scroll::residual::offset_tile_rect_for_emit(coord, grid, offset);
        rect.w > 0 && rect.h > 0 && rect.overlaps(&damage)
    };
    intersects(0) || (offset_y != 0 && intersects(offset_y))
}

impl super::TileCaptureThread {
    pub(super) fn refresh_full_emit_coords(&mut self) {
        let emit_rows = if self.grid_offset_y > 0 {
            self.grid.rows + 1
        } else {
            self.grid.rows
        };
        let expected = emit_rows as usize * self.grid.cols as usize;
        if self.full_emit_coords.len() == expected {
            return;
        }
        self.full_emit_coords = (0..emit_rows)
            .flat_map(|r| (0..self.grid.cols).map(move |c| tiles::TileCoord::new(c, r)))
            .collect();
    }

    /// Build the full set of emit coordinates and narrow it via XDamage
    /// bounding box filtering.
    pub(crate) fn build_dirty_set(&mut self, force_refresh: bool) -> Vec<tiles::TileCoord> {
        self.refresh_full_emit_coords();
        // Narrow dirty set to tiles overlapping XDamage bounding box.
        let all_dirty: Vec<tiles::TileCoord> = if !force_refresh {
            if self.damage.is_some() {
                if let Some((dx, dy, dw, dh)) = self.frame_damage_bounds {
                    self.full_emit_coords
                        .iter()
                        .copied()
                        .filter(|coord| {
                            // Either draw grid may own this coordinate. In a
                            // shifted grid the damaged pixel can be in the
                            // next logical row, including the clipped bottom.
                            tile_intersects_damage(
                                *coord,
                                &self.grid,
                                self.grid_offset_y,
                                tiles::Rect::new(dx, dy, dw, dh),
                            )
                        })
                        .collect()
                } else {
                    self.full_emit_coords.clone()
                }
            } else {
                self.full_emit_coords.clone()
            }
        } else {
            self.full_emit_coords.clone()
        };
        all_dirty
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_filter_covers_shifted_rows_and_clipped_bottom_without_losing_static_pixels() {
        let grid = tiles::TileGrid::new(128, 128, 64);
        assert!(tile_intersects_damage(
            tiles::TileCoord::new(0, 1),
            &grid,
            17,
            tiles::Rect::new(0, 48, 1, 1)
        ));
        assert!(tile_intersects_damage(
            tiles::TileCoord::new(0, 0),
            &grid,
            17,
            tiles::Rect::new(0, 48, 1, 1)
        ));
        assert!(tile_intersects_damage(
            tiles::TileCoord::new(0, 2),
            &grid,
            17,
            tiles::Rect::new(0, 127, 1, 1)
        ));
        assert!(!tile_intersects_damage(
            tiles::TileCoord::new(1, 2),
            &grid,
            17,
            tiles::Rect::new(0, 127, 1, 1)
        ));
    }
}
