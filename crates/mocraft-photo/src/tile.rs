//! Tile limits, raw bounding boxes, and the bounded-memory tile plan.

use crate::error::PhotoError;
use crate::raw::{RawMetadata, validate_metadata};
use crate::recipe::Recipe;

pub const DEFAULT_TILE_SIZE: u32 = 256;
pub const MIN_TILE_SIZE: u32 = 64;
pub const MAX_TILE_SIZE: u32 = 256;
pub const DEFAULT_MEMORY_BUDGET_BYTES: usize = 32 * 1024 * 1024;
pub const DEMOSAIC_HALO_BAYER: u32 = 2;
pub const DEMOSAIC_HALO_XTRANS: u32 = 3;
pub const SAMPLE_HALO: u32 = 2;
pub const BBOX_GRID: u32 = 5;
pub const MAX_OUTPUT_PIXELS: u64 = 100_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TilePlan {
    pub tile_size: u32,
    pub tile_count: u32,
    pub window_rows_max: u32,
    pub window_bytes: usize,
    pub scratch_bytes: usize,
    pub total_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawNeed {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

/// Raw rows/columns needed for an output tile (identity map in slice 16a).
pub(crate) fn raw_need_bounds(meta: &RawMetadata, ox: u32, oy: u32, tw: u32, th: u32) -> RawNeed {
    let halo = i64::from(meta.cfa.halo()) + i64::from(SAMPLE_HALO);
    let x_min = i64::from(meta.active.x) + i64::from(ox);
    let y_min = i64::from(meta.active.y) + i64::from(oy);
    let x_max = x_min + i64::from(tw) - 1;
    let y_max = y_min + i64::from(th) - 1;
    let x0 = (x_min - halo).max(0);
    let y0 = (y_min - halo).max(0);
    let x1 = (x_max + halo + 1).min(i64::from(meta.width));
    let y1 = (y_max + halo + 1).min(i64::from(meta.height));
    RawNeed {
        x0: x0 as u32,
        y0: y0 as u32,
        x1: x1 as u32,
        y1: y1 as u32,
    }
}

fn tile_stats(meta: &RawMetadata, output: (u32, u32), tile: u32) -> (u32, u64) {
    let mut max_rows = 0u32;
    let mut max_pixels = 0u64;
    let mut oy = 0u32;
    while oy < output.1 {
        let th = tile.min(output.1 - oy);
        let mut ox = 0u32;
        while ox < output.0 {
            let tw = tile.min(output.0 - ox);
            let need = raw_need_bounds(meta, ox, oy, tw, th);
            let need_w = u64::from(need.x1 - need.x0);
            let need_h = u64::from(need.y1 - need.y0);
            max_rows = max_rows.max(need_h as u32);
            max_pixels = max_pixels.max(need_w * need_h);
            ox += tw;
        }
        oy += th;
    }
    (max_rows, max_pixels)
}

/// Pick the largest tile size whose bounded buffers fit `budget_bytes`.
pub fn plan_tiles(
    meta: &RawMetadata,
    _recipe: &Recipe,
    output: (u32, u32),
    budget_bytes: usize,
) -> Result<TilePlan, PhotoError> {
    validate_metadata(meta)?;
    let (width, height) = output;
    let pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > crate::raw::MAX_RAW_SIDE
        || height > crate::raw::MAX_RAW_SIDE
        || pixels > MAX_OUTPUT_PIXELS
    {
        return Err(PhotoError::OutputTooLarge {
            width,
            height,
            limit: MAX_OUTPUT_PIXELS,
        });
    }
    let raw_width = meta.width as usize;
    let mut tile = MAX_TILE_SIZE;
    let mut last_total = 0usize;
    loop {
        let (window_rows_max, max_demosaic_pixels) = tile_stats(meta, output, tile);
        let window_bytes = window_rows_max as usize * raw_width * 4;
        let tile_usize = tile as usize;
        let scratch_bytes =
            max_demosaic_pixels as usize * 12 + tile_usize * tile_usize * 4 + raw_width * 2;
        let total = window_bytes.saturating_add(scratch_bytes);
        let nx = output.0.div_ceil(tile);
        let ny = output.1.div_ceil(tile);
        let plan = TilePlan {
            tile_size: tile,
            tile_count: nx.saturating_mul(ny),
            window_rows_max,
            window_bytes,
            scratch_bytes,
            total_bytes: total,
        };
        if total <= budget_bytes {
            return Ok(plan);
        }
        last_total = total;
        if tile == MIN_TILE_SIZE {
            break;
        }
        tile /= 2;
    }
    Err(PhotoError::MemoryBudget {
        required: last_total,
        budget: budget_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{BayerPattern, ColorFilter};
    use mocraft_core::Rect;

    fn raw_meta(width: u32, height: u32) -> RawMetadata {
        RawMetadata {
            width,
            height,
            bit_depth: 16,
            cfa: ColorFilter::Bayer(BayerPattern::Rggb),
            black_level: [0.0; 3],
            white_level: 4000.0,
            active: Rect::new(0, 0, width, height),
            xyz_to_camera_1: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            xyz_to_camera_2: None,
            illuminant_1: 21,
            illuminant_2: None,
            as_shot_neutral: Some([1.0, 1.0, 1.0]),
            as_shot_white_xy: None,
            orientation: 1,
        }
    }

    #[test]
    fn plan_tiles_prefers_256_then_shrinks_and_reports_budget() {
        let meta = raw_meta(4000, 3000);
        let recipe = Recipe::default();
        let output = (4000, 3000);
        let plan = plan_tiles(&meta, &recipe, output, DEFAULT_MEMORY_BUDGET_BYTES).expect("plan");
        assert_eq!(plan.tile_size, 256);
        assert_eq!(plan.tile_count, 16 * 12);
        assert_eq!(plan.window_rows_max, 264);
        assert_eq!(plan.window_bytes, 264 * 4000 * 4);
        assert_eq!(
            plan.scratch_bytes,
            264 * 264 * 12 + 256 * 256 * 4 + 4000 * 2
        );
        assert_eq!(
            plan.total_bytes,
            264 * 4000 * 4 + 264 * 264 * 12 + 256 * 256 * 4 + 4000 * 2
        );
        assert!(plan.total_bytes <= DEFAULT_MEMORY_BUDGET_BYTES);

        let shrunk = plan_tiles(&meta, &recipe, output, 3_000_000).expect("shrink plan");
        assert_eq!(shrunk.tile_size, 128);
        assert_eq!(shrunk.window_rows_max, 136);
        assert!(shrunk.total_bytes <= 3_000_000);

        assert_eq!(
            plan_tiles(&meta, &recipe, output, 100_000),
            Err(PhotoError::MemoryBudget {
                required: 1_238_592,
                budget: 100_000
            })
        );
    }

    #[test]
    fn plan_tiles_rejects_oversized_output() {
        let meta = raw_meta(8, 8);
        assert_eq!(
            plan_tiles(
                &meta,
                &Recipe::default(),
                (16_384, 6_105),
                DEFAULT_MEMORY_BUDGET_BYTES
            ),
            Err(PhotoError::OutputTooLarge {
                width: 16_384,
                height: 6_105,
                limit: MAX_OUTPUT_PIXELS
            })
        );
    }
}
