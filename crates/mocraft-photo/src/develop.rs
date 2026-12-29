//! Streaming, bounded-memory raw development: source rows → RGBA [`Surface`].
//!
//! Fuses calibrate, Bayer/X-Trans demosaic, camera matrix, and
//! tone/HSL/grading over an identity geometry and lens; lens/geometry arrive in
//! 16c and local masks in 16d, but the stage boundaries and progress contract
//! are already final.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use mocraft_core::Color;
use mocraft_raster::Surface;

use crate::color::{camera_to_linear_srgb, mat3_vec};
use crate::error::PhotoError;
use crate::raw::{RawMetadata, RawSource, validate_metadata};
use crate::recipe::{GradingParams, HslParams, Recipe, ToneParams, validate_recipe};
use crate::stages::calibrate::{
    apply_bad_pixels, linearize, resolve_white_balance, validate_levels,
};
use crate::stages::demosaic::demosaic;
use crate::stages::tone::{
    apply_grading, apply_hsl, apply_tone, srgb_decode_channel, srgb_encode, srgb_encode_channel,
};
pub use crate::stages::{STAGE_COUNT, StageId};
use crate::tile::{RawNeed, plan_tiles, raw_need_bounds};

const CANCEL_CHECK_ROWS: u32 = 16;

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevelopProgress {
    pub stage: StageId,
    pub tile_index: u32,
    pub tile_total: u32,
}

impl DevelopProgress {
    /// Completed fraction after this stage boundary; final call is `1.0`.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        let total = u64::from(self.tile_total) * u64::from(STAGE_COUNT);
        if total == 0 {
            return 0.0;
        }
        let done =
            u64::from(self.tile_index) * u64::from(STAGE_COUNT) + u64::from(self.stage as u32) + 1;
        done as f32 / total as f32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevelopOptions {
    pub memory_budget_bytes: usize,
}

impl Default for DevelopOptions {
    fn default() -> Self {
        Self {
            memory_budget_bytes: crate::tile::DEFAULT_MEMORY_BUDGET_BYTES,
        }
    }
}

pub struct DevelopOutput {
    pub surface: Surface,
    pub recipe_hash: u64,
}

#[derive(Clone, Copy)]
struct Tile {
    ox: u32,
    oy: u32,
    w: u32,
    h: u32,
    need: RawNeed,
}

fn build_tiles(meta: &RawMetadata, output: (u32, u32), tile_size: u32) -> Vec<Tile> {
    let mut tiles = Vec::new();
    let mut oy = 0u32;
    while oy < output.1 {
        let th = tile_size.min(output.1 - oy);
        let mut ox = 0u32;
        while ox < output.0 {
            let tw = tile_size.min(output.0 - ox);
            let need = raw_need_bounds(meta, ox, oy, tw, th);
            tiles.push(Tile {
                ox,
                oy,
                w: tw,
                h: th,
                need,
            });
            ox += tw;
        }
        oy += th;
    }
    tiles.sort_by_key(|tile| (tile.need.y0, tile.need.x0, tile.oy, tile.ox));
    tiles
}

fn report_progress(
    progress: &mut dyn FnMut(DevelopProgress),
    cancel: &Cancellation,
    stage: StageId,
    tile_index: u32,
    tile_total: u32,
) -> Result<(), PhotoError> {
    progress(DevelopProgress {
        stage,
        tile_index,
        tile_total,
    });
    if cancel.is_cancelled() {
        Err(PhotoError::Cancelled)
    } else {
        Ok(())
    }
}

fn finish_pixel(
    sampled: [f32; 3],
    camera: [[f32; 3]; 3],
    tone: &ToneParams,
    hsl: &HslParams,
    grading: &GradingParams,
) -> Color {
    let linear = mat3_vec(camera, sampled);
    let toned = apply_tone(linear, tone);
    let graded = apply_grading(toned, grading);
    let encoded = [
        srgb_encode(graded[0]),
        srgb_encode(graded[1]),
        srgb_encode(graded[2]),
    ];
    let adjusted = apply_hsl(encoded, hsl);
    let back = [
        srgb_decode_channel(adjusted[0]),
        srgb_decode_channel(adjusted[1]),
        srgb_decode_channel(adjusted[2]),
    ];
    Color::rgb(
        srgb_encode_channel(back[0]),
        srgb_encode_channel(back[1]),
        srgb_encode_channel(back[2]),
    )
}

/// Develop a raw source into an opaque sRGB RGBA surface.
///
/// shortcut: identity lens/geometry and no local adjustments in slice 16a;
/// lanes 16c/16d add those stages behind the same tile loop and recipe hash.
pub fn develop(
    source: &mut dyn RawSource,
    recipe: &Recipe,
    options: &DevelopOptions,
    cancel: &Cancellation,
    progress: &mut dyn FnMut(DevelopProgress),
) -> Result<DevelopOutput, PhotoError> {
    validate_recipe(recipe)?;
    let meta = source.metadata().clone();
    validate_metadata(&meta)?;
    validate_levels(&meta)?;
    for pixel in &recipe.bad_pixels {
        if pixel.x >= meta.width || pixel.y >= meta.height {
            return Err(PhotoError::RecipeInvalid {
                field: "badPixels",
                reason: "outside raw frame".into(),
            });
        }
    }
    let wb = resolve_white_balance(&meta, &recipe.white_balance)?;
    let output = (meta.active.width, meta.active.height);
    let plan = plan_tiles(&meta, recipe, output, options.memory_budget_bytes)?;
    let camera = camera_to_linear_srgb(&meta)?;
    let mut surface = Surface::new(output.0, output.1);
    let tiles = build_tiles(&meta, output, plan.tile_size);
    let tile_total = tiles.len() as u32;
    let raw_width = meta.width as usize;
    let mut window: Vec<f32> = Vec::new();
    let mut window_start = 0u32;
    let mut window_rows = 0u32;
    let mut next_raw_y = 0u32;
    let mut row_buf: Vec<u16> = Vec::new();
    // shortcut: contiguous per-tile CFA copy adds 4 bytes per demosaic pixel
    // beyond TilePlan.scratch; fold it into the planner when 16c expands windows.
    let mut cfa_window: Vec<f32> = Vec::new();

    for (index, tile) in tiles.iter().enumerate() {
        let tile_index = index as u32;
        if cancel.is_cancelled() {
            return Err(PhotoError::Cancelled);
        }
        report_progress(progress, cancel, StageId::Calibrate, tile_index, tile_total)?;

        let need = tile.need;
        if window_rows > 0 && window_start < need.y0 {
            let drop_count = (need.y0 - window_start).min(window_rows);
            let _ = window.drain(..drop_count as usize * raw_width);
            window_start += drop_count;
            window_rows -= drop_count;
        }
        while window_rows == 0 || window_start + window_rows < need.y1 {
            if cancel.is_cancelled() {
                return Err(PhotoError::Cancelled);
            }
            row_buf.clear();
            let got = source.next_rows(1, &mut row_buf)?;
            if got == 0 {
                return Err(PhotoError::RawTruncated);
            }
            if row_buf.len() != got as usize * raw_width {
                return Err(PhotoError::RawTruncated);
            }
            for (row_index, row) in row_buf.chunks_exact(raw_width).enumerate() {
                let y = next_raw_y + row_index as u32;
                if y < need.y0 {
                    continue;
                }
                if window_rows == 0 {
                    window_start = y;
                }
                for (x, &sample) in row.iter().enumerate() {
                    let channel = meta.cfa.color_at(x as u32, y).index();
                    let value = linearize(sample, meta.black_level[channel], meta.white_level)
                        * wb[channel];
                    window.push(value);
                }
                window_rows += 1;
            }
            next_raw_y += got;
        }

        report_progress(progress, cancel, StageId::Demosaic, tile_index, tile_total)?;
        let win_w = (need.x1 - need.x0) as usize;
        let win_h = (need.y1 - need.y0) as usize;
        cfa_window.clear();
        cfa_window.reserve(win_w * win_h);
        for y in need.y0..need.y1 {
            let row_start = (y - window_start) as usize * raw_width + need.x0 as usize;
            cfa_window.extend_from_slice(&window[row_start..row_start + win_w]);
        }
        apply_bad_pixels(
            &mut cfa_window,
            win_w,
            win_h,
            (need.x0, need.y0),
            &meta.cfa,
            &recipe.bad_pixels,
        );
        let rgb = demosaic(&cfa_window, win_w, win_h, &meta.cfa)?;

        report_progress(progress, cancel, StageId::Lens, tile_index, tile_total)?;
        report_progress(progress, cancel, StageId::Geometry, tile_index, tile_total)?;
        report_progress(progress, cancel, StageId::Tone, tile_index, tile_total)?;
        for row_in_tile in 0..tile.h {
            if (row_in_tile & (CANCEL_CHECK_ROWS - 1)) == 0 && cancel.is_cancelled() {
                return Err(PhotoError::Cancelled);
            }
            let oy = tile.oy + row_in_tile;
            let raw_y = meta.active.y as u32 + oy;
            let ly = (raw_y - need.y0) as usize;
            for col_in_tile in 0..tile.w {
                let ox = tile.ox + col_in_tile;
                let raw_x = meta.active.x as u32 + ox;
                let lx = (raw_x - need.x0) as usize;
                let sampled = rgb[ly * win_w + lx];
                let color =
                    finish_pixel(sampled, camera, &recipe.tone, &recipe.hsl, &recipe.grading);
                surface.set(ox as i32, oy as i32, color);
            }
        }
        report_progress(progress, cancel, StageId::Local, tile_index, tile_total)?;
    }

    Ok(DevelopOutput {
        surface,
        recipe_hash: recipe.hash,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{BayerPattern, ColorFilter, MAX_RAW_SIDE, SyntheticRaw};
    use crate::recipe::{BadPixel, Recipe};
    use crate::tile::{DEFAULT_MEMORY_BUDGET_BYTES, MAX_OUTPUT_PIXELS};
    use mocraft_core::Rect;

    fn meta(width: u32, height: u32) -> RawMetadata {
        RawMetadata {
            width,
            height,
            bit_depth: 16,
            cfa: ColorFilter::Bayer(BayerPattern::Rggb),
            black_level: [0.0; 3],
            white_level: 4000.0,
            active: Rect::new(0, 0, width, height),
            xyz_to_camera_1: crate::color::XYZ_TO_LINEAR_SRGB_D50,
            xyz_to_camera_2: None,
            illuminant_1: 21,
            illuminant_2: None,
            as_shot_neutral: Some([1.0, 1.0, 1.0]),
            as_shot_white_xy: None,
            orientation: 1,
        }
    }

    #[test]
    fn develop_synthetic_raw_matches_golden_pixels() {
        let m = meta(8, 8);
        let mut samples = vec![1000u16; 64];
        samples[3 * 8 + 3] = 4000;
        let recipe = Recipe {
            bad_pixels: vec![BadPixel { x: 3, y: 3 }],
            ..Recipe::default()
        };
        let mut raw = SyntheticRaw::new(m.clone(), samples.clone()).expect("raw");
        let out = develop(
            &mut raw,
            &recipe,
            &DevelopOptions::default(),
            &Cancellation::new(),
            &mut |_| {},
        )
        .expect("develop");
        assert_eq!((out.surface.width(), out.surface.height()), (8, 8));
        assert_eq!(out.recipe_hash, recipe.hash);
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(
                    out.surface.get(x, y),
                    Some(Color::rgb(137, 137, 137)),
                    "({x}, {y})"
                );
            }
        }

        let hot_recipe = Recipe::default();
        let mut hot_raw = SyntheticRaw::new(m, samples).expect("raw");
        let out = develop(
            &mut hot_raw,
            &hot_recipe,
            &DevelopOptions::default(),
            &Cancellation::new(),
            &mut |_| {},
        )
        .expect("develop hot");
        let uniform = (0..8)
            .all(|y| (0..8).all(|x| out.surface.get(x, y) == Some(Color::rgb(137, 137, 137))));
        assert!(!uniform, "unlisted hot pixel must not be repaired");
    }

    struct RecordingRaw {
        meta: RawMetadata,
        samples: Vec<u16>,
        next_row: u32,
        requested: Vec<u32>,
    }

    impl RawSource for RecordingRaw {
        fn metadata(&self) -> &RawMetadata {
            &self.meta
        }

        fn next_rows(&mut self, count: u32, out: &mut Vec<u16>) -> Result<u32, PhotoError> {
            let remaining = self.meta.height - self.next_row;
            let take = count.min(remaining);
            self.requested.push(self.next_row);
            let width = self.meta.width as usize;
            let start = self.next_row as usize * width;
            let end = start + take as usize * width;
            out.extend_from_slice(&self.samples[start..end]);
            self.next_row += take;
            Ok(take)
        }
    }

    #[test]
    fn develop_is_deterministic_and_never_reads_rows_backwards() {
        let samples = vec![1000u16; 300 * 100];
        let recipe = Recipe::default();
        let mut first = RecordingRaw {
            meta: meta(300, 100),
            samples: samples.clone(),
            next_row: 0,
            requested: Vec::new(),
        };
        let out_a = develop(
            &mut first,
            &recipe,
            &DevelopOptions::default(),
            &Cancellation::new(),
            &mut |_| {},
        )
        .expect("first");
        let mut second = RecordingRaw {
            meta: meta(300, 100),
            samples,
            next_row: 0,
            requested: Vec::new(),
        };
        let out_b = develop(
            &mut second,
            &recipe,
            &DevelopOptions::default(),
            &Cancellation::new(),
            &mut |_| {},
        )
        .expect("second");
        assert_eq!(out_a.surface, out_b.surface);
        assert!(!first.requested.is_empty());
        let requested = &first.requested;
        assert!(
            requested.windows(2).all(|pair| pair[0] < pair[1]),
            "{requested:?}"
        );
    }

    #[test]
    fn cancel_mid_develop_returns_cancelled_without_output() {
        let mut raw = SyntheticRaw::new(meta(8, 8), vec![1000; 64]).expect("raw");
        let recipe = Recipe::default();
        let cancel = Cancellation::new();
        let mut calls = 0u32;
        let result = develop(
            &mut raw,
            &recipe,
            &DevelopOptions::default(),
            &cancel,
            &mut |_| {
                calls += 1;
                if calls == 3 {
                    cancel.cancel();
                }
            },
        );
        assert_eq!(result.err(), Some(PhotoError::Cancelled));
        assert_eq!(calls, 3);
    }

    #[test]
    fn progress_is_monotonic_and_finishes_at_one() {
        let mut raw = SyntheticRaw::new(meta(300, 100), vec![1000; 300 * 100]).expect("raw");
        let recipe = Recipe::default();
        let mut seen: Vec<DevelopProgress> = Vec::new();
        develop(
            &mut raw,
            &recipe,
            &DevelopOptions::default(),
            &Cancellation::new(),
            &mut |progress| seen.push(progress),
        )
        .expect("develop");
        assert_eq!(seen.len(), 2 * STAGE_COUNT as usize);
        assert!(
            seen.windows(2)
                .all(|pair| pair[0].fraction() < pair[1].fraction())
        );
        let last = seen.last().expect("progress");
        assert_eq!(last.fraction(), 1.0);
        assert_eq!(last.stage, StageId::Local);
        assert!(seen.iter().all(|progress| progress.tile_total == 2));
    }

    #[test]
    fn limits_reject_oversized_raw_and_output() {
        let wide = meta(MAX_RAW_SIDE + 1, 1);
        assert_eq!(
            SyntheticRaw::new(wide, Vec::new()).err(),
            Some(PhotoError::RawTooLarge {
                what: "raw dimensions",
                limit: u64::from(MAX_RAW_SIDE)
            })
        );
        let many = meta(10_001, 10_000);
        assert_eq!(
            SyntheticRaw::new(many, Vec::new()).err(),
            Some(PhotoError::RawTooLarge {
                what: "raw pixels",
                limit: crate::raw::MAX_RAW_PIXELS
            })
        );
        assert_eq!(
            plan_tiles(
                &meta(8, 8),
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
        assert_eq!(
            DevelopOptions::default().memory_budget_bytes,
            DEFAULT_MEMORY_BUDGET_BYTES
        );
    }
}
