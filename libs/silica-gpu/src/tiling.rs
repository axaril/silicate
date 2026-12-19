use crate::error::SilicaError;
use silica::ns_archive::Size;

#[derive(Debug, Clone, Copy)]
pub struct AtlasTextureTiling {
    pub cols: u32,
    pub rows: u32,
    pub layers: u32,
}

impl AtlasTextureTiling {
    /// Choose an atlas layout that holds `chunk_count` tiles with as little
    /// unused space as possible.
    ///
    /// Tiles are spread evenly over the fewest array layers that fit, and
    /// each layer is kept close to square, so at most about one row of tiles
    /// per layer goes unused.
    pub fn compute_atlas_size(
        chunk_count: u32,
        tile_size: u32,
        limits: &wgpu::Limits,
    ) -> Result<Self, SilicaError> {
        check_tile_size(tile_size, limits)?;
        let chunk_count = chunk_count.max(1);
        let max_cols = limits.max_texture_dimension_2d / tile_size;
        let max_rows = limits.max_texture_dimension_2d / tile_size;

        // u64 so a tiny tile size on a large device limit can't overflow.
        let per_layer_max = u64::from(max_cols) * u64::from(max_rows);
        let layers = u64::from(chunk_count).div_ceil(per_layer_max);
        if layers > u64::from(limits.max_texture_array_layers) {
            return Err(SilicaError::AtlasCapacityExceeded {
                required_layers: u32::try_from(layers).unwrap_or(u32::MAX),
                max_layers: limits.max_texture_array_layers,
            });
        }
        // Fits: `layers <= max_texture_array_layers`.
        let layers = layers as u32;

        let per_layer = chunk_count.div_ceil(layers);
        let cols = per_layer.isqrt().max(1).min(max_cols);
        let cols = if u64::from(cols) * u64::from(cols) < u64::from(per_layer) {
            (cols + 1).min(max_cols)
        } else {
            cols
        };
        let rows = per_layer.div_ceil(cols);
        debug_assert!(rows <= max_rows);

        // `index` divides by `cols * rows` in u32.
        if u32::try_from(u64::from(cols) * u64::from(rows)).is_err() {
            return Err(SilicaError::CorruptedFormat);
        }

        Ok(AtlasTextureTiling { cols, rows, layers })
    }

    /// How many tiles the atlas holds, including the reserved slot 0.
    pub fn capacity(&self) -> u64 {
        u64::from(self.cols) * u64::from(self.rows) * u64::from(self.layers)
    }

    pub fn index(&self, atlas_index: u32) -> (u32, u32, u32) {
        (
            atlas_index % self.cols,
            atlas_index / self.cols % self.rows,
            atlas_index / (self.cols * self.rows),
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CanvasTiling {
    pub cols: u32,
    pub rows: u32,
    pub diff: Size<u32>,
    pub size: u32,
    pub atlas: AtlasTextureTiling,
}

impl CanvasTiling {
    /// Lay out a canvas of `size` in square tiles of `tile_size`, with an
    /// atlas that holds `chunk_count` tiles.
    ///
    /// Fails if the canvas or tile size is zero or larger than the device
    /// can hold in one texture, or the atlas needs too many array layers.
    pub fn new(
        size: Size<u32>,
        tile_size: u32,
        chunk_count: u32,
        limits: &wgpu::Limits,
    ) -> Result<Self, SilicaError> {
        let max_dimension = limits.max_texture_dimension_2d;
        if size.width == 0
            || size.height == 0
            || size.width > max_dimension
            || size.height > max_dimension
        {
            return Err(SilicaError::InvalidCanvasSize {
                width: size.width,
                height: size.height,
                max_dimension,
            });
        }
        check_tile_size(tile_size, limits)?;

        let (cols, rows) = (
            size.width.div_ceil(tile_size),
            size.height.div_ceil(tile_size),
        );
        Ok(CanvasTiling {
            cols,
            rows,
            // `cols * tile_size` is less than `width + tile_size`, and both
            // are at most `max_dimension`, so this can't overflow.
            diff: Size {
                width: cols * tile_size - size.width,
                height: rows * tile_size - size.height,
            },
            size: tile_size,
            atlas: AtlasTextureTiling::compute_atlas_size(chunk_count, tile_size, limits)?,
        })
    }

    /// Fail unless `(col, row)` names a tile inside the canvas.
    pub fn check_tile(&self, col: u32, row: u32) -> Result<(), SilicaError> {
        if col >= self.cols || row >= self.rows {
            return Err(SilicaError::ChunkCoordinateOutOfBounds {
                col,
                row,
                cols: self.cols,
                rows: self.rows,
            });
        }
        Ok(())
    }

    pub fn tile_extent(&self, col: u32, row: u32) -> wgpu::Extent3d {
        wgpu::Extent3d {
            width: if col != self.cols - 1 {
                self.size
            } else {
                self.size - self.diff.width
            },
            height: if row != self.rows - 1 {
                self.size
            } else {
                self.size - self.diff.height
            },
            depth_or_array_layers: 1,
        }
    }

    pub fn atlas_origin(&self, index: u32) -> wgpu::Origin3d {
        let (x, y, z) = self.atlas.index(index);
        wgpu::Origin3d {
            x: x * self.size,
            y: y * self.size,
            z,
        }
    }
}

fn check_tile_size(tile_size: u32, limits: &wgpu::Limits) -> Result<(), SilicaError> {
    if tile_size == 0 || tile_size > limits.max_texture_dimension_2d {
        return Err(SilicaError::InvalidTileSize {
            tile_size,
            max_dimension: limits.max_texture_dimension_2d,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(width: u32, height: u32) -> Size<u32> {
        Size { width, height }
    }

    #[test]
    fn rejects_zero_tile_size() {
        let limits = wgpu::Limits::default();
        assert!(matches!(
            CanvasTiling::new(size(100, 100), 0, 10, &limits),
            Err(SilicaError::InvalidTileSize { tile_size: 0, .. })
        ));
        assert!(matches!(
            AtlasTextureTiling::compute_atlas_size(10, 0, &limits),
            Err(SilicaError::InvalidTileSize { tile_size: 0, .. })
        ));
    }

    #[test]
    fn rejects_tile_larger_than_texture() {
        let limits = wgpu::Limits::default();
        let tile_size = limits.max_texture_dimension_2d + 1;
        assert!(matches!(
            CanvasTiling::new(size(100, 100), tile_size, 10, &limits),
            Err(SilicaError::InvalidTileSize { .. })
        ));
    }

    #[test]
    fn rejects_bad_canvas_size() {
        let limits = wgpu::Limits::default();
        let too_big = limits.max_texture_dimension_2d + 1;
        for (w, h) in [(0, 100), (100, 0), (too_big, 100), (100, too_big)] {
            assert!(
                matches!(
                    CanvasTiling::new(size(w, h), 256, 10, &limits),
                    Err(SilicaError::InvalidCanvasSize { .. })
                ),
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn rejects_too_many_atlas_layers() {
        let limits = wgpu::Limits::default();
        let per_layer = (limits.max_texture_dimension_2d / 256).pow(2);
        let chunks = per_layer * limits.max_texture_array_layers + 1;
        assert!(matches!(
            AtlasTextureTiling::compute_atlas_size(chunks, 256, &limits),
            Err(SilicaError::AtlasCapacityExceeded { .. })
        ));
        assert!(AtlasTextureTiling::compute_atlas_size(chunks - 1, 256, &limits).is_ok());
    }

    #[test]
    fn tiny_tiles_do_not_overflow() {
        let limits = wgpu::Limits {
            max_texture_dimension_2d: 1 << 17,
            ..wgpu::Limits::default()
        };
        // Must return, not panic, whichever way it goes.
        if let Ok(atlas) = AtlasTextureTiling::compute_atlas_size(u32::MAX, 1, &limits) {
            assert!(atlas.capacity() >= u64::from(u32::MAX));
        }
    }

    #[test]
    fn atlas_holds_every_chunk() {
        let limits = wgpu::Limits::default();
        for chunks in [1, 2, 7, 100, 5000] {
            let atlas = AtlasTextureTiling::compute_atlas_size(chunks, 256, &limits).unwrap();
            assert!(atlas.capacity() >= u64::from(chunks), "{chunks}");
        }
    }

    #[test]
    fn tile_coordinates_are_checked() {
        let tiling = CanvasTiling::new(size(300, 200), 256, 4, &wgpu::Limits::default()).unwrap();
        assert_eq!((tiling.cols, tiling.rows), (2, 1));
        assert!(tiling.check_tile(1, 0).is_ok());
        assert!(tiling.check_tile(2, 0).is_err());
        assert!(tiling.check_tile(0, 1).is_err());
    }
}
