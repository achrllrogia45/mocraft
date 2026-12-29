//! Four-connected flood fill over straight-alpha RGBA8 surfaces.

use crate::blend::blend_pixel;
use crate::{BlendMode, SelectionMask, Surface};
use mocraft_core::Color;

/// Flood-fill the contiguous region matching the start pixel within `tolerance`.
///
/// Tolerance is the maximum per-channel absolute difference (including alpha) from the
/// start pixel's color, evaluated against the original (pre-fill) surface. With a mask,
/// only pixels with coverage > 0 are visited and the fill stops at mask boundary:
/// zero-coverage pixels are never traversed. Coordinates are pixel centers; out-of-bounds
/// starts do nothing and return `false`.
#[must_use]
pub fn flood_fill(
    surface: &mut Surface,
    start: (i32, i32),
    color: Color,
    tolerance: u8,
    mask: Option<&SelectionMask>,
    mode: BlendMode,
    opacity: f32,
) -> bool {
    let indices = region_indices(surface, start, tolerance, mask);
    apply_indices(surface, &indices, color, mode, opacity)
}

/// Flood-fill `target` over the contiguous region sampled from `sample`.
///
/// Lets a region be sampled from a composited view while paint lands on a layer surface.
/// Returns `false` if the surfaces differ in size or nothing changed.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn flood_fill_from(
    sample: &Surface,
    target: &mut Surface,
    start: (i32, i32),
    color: Color,
    tolerance: u8,
    mask: Option<&SelectionMask>,
    mode: BlendMode,
    opacity: f32,
) -> bool {
    if sample.width() != target.width() || sample.height() != target.height() {
        return false;
    }
    let indices = region_indices(sample, start, tolerance, mask);
    apply_indices(target, &indices, color, mode, opacity)
}

fn region_indices(
    sample: &Surface,
    start: (i32, i32),
    tolerance: u8,
    mask: Option<&SelectionMask>,
) -> Vec<(i32, i32)> {
    let width = sample.width();
    let height = sample.height();
    let (sx, sy) = start;
    if sx < 0 || sy < 0 || sx >= width as i32 || sy >= height as i32 {
        return Vec::new();
    }
    if let Some(mask) = mask
        && (mask.width() != width
            || mask.height() != height
            || mask.get(sx, sy).is_none_or(|coverage| coverage == 0))
    {
        return Vec::new();
    }
    let Some(seed) = sample.get(sx, sy) else {
        return Vec::new();
    };
    let limit = u16::from(tolerance);
    let matches = |x: i32, y: i32| -> bool {
        let Some(pixel) = sample.get(x, y) else {
            return false;
        };
        let channels = [
            (pixel.r, seed.r),
            (pixel.g, seed.g),
            (pixel.b, seed.b),
            (pixel.a, seed.a),
        ];
        channels
            .iter()
            .all(|&(a, b)| u16::from(a).abs_diff(u16::from(b)) <= limit)
    };
    if !matches(sx, sy) {
        return Vec::new();
    }

    let mut visited = vec![false; width as usize * height as usize];
    let mut stack = vec![(sx, sy)];
    let mut region = Vec::new();
    visited[sy as usize * width as usize + sx as usize] = true;
    while let Some((x, y)) = stack.pop() {
        region.push((x, y));
        for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
            let (Ok(nx), Ok(ny)) = (u32::try_from(nx), u32::try_from(ny)) else {
                continue;
            };
            if nx >= width || ny >= height {
                continue;
            }
            let (nx, ny) = (nx as i32, ny as i32);
            let neighbor = ny as usize * width as usize + nx as usize;
            if visited[neighbor]
                || mask.is_some_and(|mask| mask.get(nx, ny).is_none_or(|coverage| coverage == 0))
                || !matches(nx, ny)
            {
                continue;
            }
            visited[neighbor] = true;
            stack.push((nx, ny));
        }
    }
    region
}

fn apply_indices(
    target: &mut Surface,
    indices: &[(i32, i32)],
    color: Color,
    mode: BlendMode,
    opacity: f32,
) -> bool {
    let mut changed = false;
    for &(x, y) in indices {
        let Some(original) = target.get(x, y) else {
            continue;
        };
        let blended = blend_pixel(mode, original, color, opacity);
        if blended != original {
            target.set(x, y, blended);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(rows: &[&[u8]]) -> Surface {
        let height = rows.len() as u32;
        let width = rows[0].len() as u32;
        let mut surface = Surface::new(width, height);
        for (y, row) in rows.iter().enumerate() {
            for (x, &value) in row.iter().enumerate() {
                surface.set(x as i32, y as i32, Color::rgb(value, value, value));
            }
        }
        surface
    }

    fn values(surface: &Surface) -> Vec<Vec<u8>> {
        (0..surface.height() as i32)
            .map(|y| {
                (0..surface.width() as i32)
                    .map(|x| surface.get(x, y).expect("in bounds").r)
                    .collect()
            })
            .collect()
    }

    #[test]
    fn fills_only_four_connected_region() {
        let mut surface = grid(&[
            &[0, 0, 99, 0],
            &[0, 99, 0, 0],
            &[99, 99, 99, 0],
            &[0, 0, 0, 0],
        ]);
        assert!(flood_fill(
            &mut surface,
            (3, 3),
            Color::rgb(200, 200, 200),
            0,
            None,
            BlendMode::Normal,
            1.0
        ));
        assert_eq!(
            values(&surface),
            vec![
                vec![0, 0, 99, 200],
                vec![0, 99, 200, 200],
                vec![99, 99, 99, 200],
                vec![200, 200, 200, 200],
            ]
        );
    }

    #[test]
    fn tolerance_is_strict_max_per_channel_difference() {
        let mut surface = grid(&[&[100, 104, 105, 255]]);
        assert!(flood_fill(
            &mut surface,
            (0, 0),
            Color::rgb(1, 2, 3),
            4,
            None,
            BlendMode::Normal,
            1.0
        ));
        assert_eq!(
            values(&surface),
            vec![vec![1, 1, 105, 255]],
            "104 is within 4; 105 is not"
        );
        // 105 is now an isolated seed: neither 1 nor 255 is within 4 of it.
        assert!(flood_fill(
            &mut surface,
            (2, 0),
            Color::rgb(9, 9, 9),
            4,
            None,
            BlendMode::Normal,
            1.0
        ));
        assert_eq!(values(&surface), vec![vec![1, 1, 9, 255]]);
    }

    #[test]
    fn mask_limits_fill_and_stops_at_zero_coverage() {
        let mut surface = grid(&[&[0, 0, 0, 0], &[0, 0, 0, 0]]);
        let mut mask = SelectionMask::new(4, 2);
        mask.select_rect(0, 0, 1, 1);
        mask.select_rect(3, 0, 3, 1);
        assert!(flood_fill(
            &mut surface,
            (0, 0),
            Color::WHITE,
            0,
            Some(&mask),
            BlendMode::Normal,
            1.0
        ));
        assert_eq!(
            values(&surface),
            vec![vec![255, 255, 0, 0], vec![255, 255, 0, 0]]
        );
        assert!(!flood_fill(
            &mut surface,
            (2, 0),
            Color::WHITE,
            0,
            Some(&mask),
            BlendMode::Normal,
            1.0
        ));
    }

    #[test]
    fn respects_blend_mode_opacity_and_alpha_tolerance() {
        let mut surface = Surface::new(2, 1);
        surface.set(0, 0, Color::TRANSPARENT);
        surface.set(1, 0, Color::rgba(0, 0, 0, 5));
        assert!(flood_fill(
            &mut surface,
            (0, 0),
            Color::rgba(255, 0, 0, 255),
            4,
            None,
            BlendMode::Normal,
            0.5
        ));
        assert_eq!(surface.get(0, 0), Some(Color::rgba(255, 0, 0, 128)));
        assert_eq!(surface.get(1, 0), Some(Color::rgba(0, 0, 0, 5)));
    }

    #[test]
    fn out_of_bounds_start_changes_nothing() {
        let mut surface = grid(&[&[0, 0]]);
        for start in [(-1, 0), (0, -1), (2, 0), (0, 1)] {
            assert!(!flood_fill(
                &mut surface,
                start,
                Color::WHITE,
                0,
                None,
                BlendMode::Normal,
                1.0
            ));
        }
        assert_eq!(values(&surface), vec![vec![0, 0]]);
    }

    #[test]
    fn tolerance_is_measured_from_start_pixel_not_adjacent_neighbors() {
        let mut surface = grid(&[&[100, 103, 106], &[0, 0, 0]]);
        assert!(flood_fill(
            &mut surface,
            (0, 0),
            Color::rgb(200, 200, 200),
            4,
            None,
            BlendMode::Normal,
            1.0
        ));
        assert_eq!(
            values(&surface),
            vec![vec![200, 200, 106], vec![0, 0, 0]],
            "106 is within 3 of 103 but 6 from seed 100, so it stays"
        );
    }

    #[test]
    fn fill_from_samples_region_on_reference_surface() {
        let view = grid(&[&[0, 0, 0], &[0, 9, 0]]);
        let mut target = grid(&[&[0, 0, 0], &[0, 0, 0]]);
        assert!(flood_fill_from(
            &view,
            &mut target,
            (0, 0),
            Color::WHITE,
            0,
            None,
            BlendMode::Normal,
            1.0
        ));
        assert_eq!(
            values(&target),
            vec![vec![255, 255, 255], vec![255, 0, 255]]
        );
        let wrong_size = Surface::new(1, 1);
        assert!(!flood_fill_from(
            &wrong_size,
            &mut target,
            (0, 0),
            Color::WHITE,
            0,
            None,
            BlendMode::Normal,
            1.0
        ));
    }
}
