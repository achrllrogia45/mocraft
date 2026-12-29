//! CFA demosaic: Bayer (Malvar–He–Cutler) and X-Trans (Hamilton–Adams-style
//! directional green interpolation with colour-difference chroma).

use crate::error::PhotoError;
use crate::raw::{BayerPattern, CfaColor, ColorFilter};

const MIN_WINDOW: usize = 5;

/// Demosaic a calibrated CFA buffer into RGB triples (row-major, pixel centres).
pub fn demosaic(
    cfa: &[f32],
    width: usize,
    height: usize,
    filter: &ColorFilter,
) -> Result<Vec<[f32; 3]>, PhotoError> {
    match filter {
        ColorFilter::Bayer(pattern) => demosaic_bayer(cfa, width, height, *pattern),
        ColorFilter::XTrans(pattern) => demosaic_xtrans(cfa, width, height, pattern),
    }
}

fn demosaic_bayer(
    cfa: &[f32],
    width: usize,
    height: usize,
    pattern: BayerPattern,
) -> Result<Vec<[f32; 3]>, PhotoError> {
    if width < MIN_WINDOW || height < MIN_WINDOW {
        return Err(PhotoError::RawMalformed("demosaic window too small".into()));
    }
    if cfa.len() != width * height {
        return Err(PhotoError::RawMalformed("demosaic size mismatch".into()));
    }
    let mut out = vec![[0.0f32; 3]; width * height];
    let max_x = width as isize - 1;
    let max_y = height as isize - 1;
    for (y, out_row) in out.chunks_exact_mut(width).enumerate() {
        for (x, cell) in out_row.iter_mut().enumerate() {
            let center = cfa[y * width + x];
            let at = |dx: isize, dy: isize| -> f32 {
                let sx = (x as isize + dx).clamp(0, max_x) as usize;
                let sy = (y as isize + dy).clamp(0, max_y) as usize;
                cfa[sy * width + sx]
            };
            // Malvar–He–Cutler 5×5 kernels, all scaled by 1/8.
            let g_at_rb = || {
                (-at(0, -2) + 2.0 * at(0, -1) - at(-2, 0)
                    + 2.0 * at(-1, 0)
                    + 4.0 * center
                    + 2.0 * at(1, 0)
                    - at(2, 0)
                    + 2.0 * at(0, 1)
                    - at(0, 2))
                    / 8.0
            };
            let same_row = || {
                (0.5 * (at(0, -2) + at(0, 2))
                    - (at(-1, -1) + at(1, -1) + at(-1, 1) + at(1, 1))
                    - (at(-2, 0) + at(2, 0))
                    + 4.0 * (at(-1, 0) + at(1, 0))
                    + 5.0 * center)
                    / 8.0
            };
            let other_row = || {
                (-(at(0, -2) + at(0, 2)) - (at(-1, -1) + at(1, -1) + at(-1, 1) + at(1, 1))
                    + 4.0 * (at(0, -1) + at(0, 1))
                    + 0.5 * (at(-2, 0) + at(2, 0))
                    + 5.0 * center)
                    / 8.0
            };
            let other_at_rb = || {
                (-1.5 * (at(-2, 0) + at(2, 0) + at(0, -2) + at(0, 2))
                    + 2.0 * (at(-1, -1) + at(1, -1) + at(-1, 1) + at(1, 1))
                    + 6.0 * center)
                    / 8.0
            };
            let site = pattern.color_at(x as u32, y as u32);
            let rgb = match site {
                CfaColor::Red => [center, g_at_rb(), other_at_rb()],
                CfaColor::Blue => [other_at_rb(), g_at_rb(), center],
                CfaColor::Green => {
                    let horizontal = pattern.color_at(x as u32 + 1, y as u32);
                    if horizontal == CfaColor::Red {
                        [same_row(), center, other_row()]
                    } else {
                        [other_row(), center, same_row()]
                    }
                }
            };
            *cell = rgb;
        }
    }
    Ok(out)
}

fn xtrans_color(pattern: &[CfaColor; 36], x: isize, y: isize) -> CfaColor {
    let px = x.rem_euclid(6) as usize;
    let py = y.rem_euclid(6) as usize;
    pattern[py * 6 + px]
}

/// Nearest same-colour sites in the 5×5 window, ordered by Manhattan distance
/// then ascending `(dy, dx)`.
fn xtrans_nearest(
    pattern: &[CfaColor; 36],
    x: usize,
    y: usize,
    target: CfaColor,
    limit: usize,
) -> ([(isize, isize); 8], usize) {
    let mut found = [(usize::MAX, 0isize, 0isize); 24];
    let mut count = 0usize;
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            if dx == 0 && dy == 0 {
                continue;
            }
            if xtrans_color(pattern, x as isize + dx, y as isize + dy) == target {
                found[count] = ((dx.abs() + dy.abs()) as usize, dy, dx);
                count += 1;
            }
        }
    }
    found[..count].sort_unstable();
    let take = limit.min(count);
    let mut out = [(0isize, 0isize); 8];
    for (slot, &(_, dy, dx)) in out.iter_mut().zip(found[..take].iter()) {
        *slot = (dx, dy);
    }
    (out, take)
}

fn demosaic_xtrans(
    cfa: &[f32],
    width: usize,
    height: usize,
    pattern: &[CfaColor; 36],
) -> Result<Vec<[f32; 3]>, PhotoError> {
    if width < MIN_WINDOW || height < MIN_WINDOW {
        return Err(PhotoError::RawMalformed("demosaic window too small".into()));
    }
    if cfa.len() != width * height {
        return Err(PhotoError::RawMalformed("demosaic size mismatch".into()));
    }
    let max_x = width as isize - 1;
    let max_y = height as isize - 1;
    let at = |x: usize, y: usize, dx: isize, dy: isize| -> f32 {
        let sx = (x as isize + dx).clamp(0, max_x) as usize;
        let sy = (y as isize + dy).clamp(0, max_y) as usize;
        cfa[sy * width + sx]
    };

    let mut green = vec![0.0f32; width * height];
    for (y, green_row) in green.chunks_exact_mut(width).enumerate() {
        for (x, slot) in green_row.iter_mut().enumerate() {
            let site = xtrans_color(pattern, x as isize, y as isize);
            if site == CfaColor::Green {
                *slot = cfa[y * width + x];
                continue;
            }
            let center = cfa[y * width + x];
            let axis = |sx: isize, sy: isize| -> Option<(f32, f32)> {
                let is_green = |dx: isize, dy: isize| {
                    xtrans_color(pattern, x as isize + dx, y as isize + dy) == CfaColor::Green
                };
                let neg = is_green(-sx, -sy).then(|| at(x, y, -sx, -sy));
                let pos = is_green(sx, sy).then(|| at(x, y, sx, sy));
                match (neg, pos) {
                    (Some(a), Some(b)) => {
                        let mut grad = (a - b).abs();
                        let mut est = 0.5 * (a + b);
                        let same_colour = |dx: isize, dy: isize| {
                            xtrans_color(pattern, x as isize + dx, y as isize + dy) == site
                        };
                        if same_colour(-2 * sx, -2 * sy) && same_colour(2 * sx, 2 * sy) {
                            let second = 2.0 * center
                                - at(x, y, -2 * sx, -2 * sy)
                                - at(x, y, 2 * sx, 2 * sy);
                            est += 0.25 * second;
                            grad += second.abs();
                        }
                        Some((est, grad))
                    }
                    (Some(v), None) | (None, Some(v)) => Some((v, f32::INFINITY)),
                    (None, None) => None,
                }
            };
            let h = axis(1, 0);
            let v = axis(0, 1);
            *slot = match (h, v) {
                (Some((gh, dh)), Some((gv, dv))) => {
                    if dh <= dv {
                        gh
                    } else {
                        gv
                    }
                }
                (Some((gh, _)), None) => gh,
                (None, Some((gv, _))) => gv,
                (None, None) => {
                    let (offs, count) = xtrans_nearest(pattern, x, y, CfaColor::Green, 4);
                    if count == 0 {
                        center
                    } else {
                        let mut sum = 0.0;
                        for &(dx, dy) in &offs[..count] {
                            sum += at(x, y, dx, dy);
                        }
                        sum / count as f32
                    }
                }
            };
        }
    }

    let sample_at = |x: usize, y: usize, dx: isize, dy: isize| -> usize {
        let sx = (x as isize + dx).clamp(0, max_x) as usize;
        let sy = (y as isize + dy).clamp(0, max_y) as usize;
        sy * width + sx
    };
    let colour_difference = |x: usize, y: usize, target: CfaColor, limit: usize| -> f32 {
        let (offs, count) = xtrans_nearest(pattern, x, y, target, limit);
        if count == 0 {
            return 0.0;
        }
        let mut sum = 0.0;
        for &(dx, dy) in &offs[..count] {
            let nidx = sample_at(x, y, dx, dy);
            sum += cfa[nidx] - green[nidx];
        }
        sum / count as f32
    };

    let mut out = vec![[0.0f32; 3]; width * height];
    for (y, out_row) in out.chunks_exact_mut(width).enumerate() {
        for (x, cell) in out_row.iter_mut().enumerate() {
            let idx = y * width + x;
            let site = xtrans_color(pattern, x as isize, y as isize);
            let g = green[idx];
            let mut pixel = [0.0f32; 3];
            match site {
                CfaColor::Green => {
                    pixel[1] = g;
                    pixel[0] = g + colour_difference(x, y, CfaColor::Red, 4);
                    pixel[2] = g + colour_difference(x, y, CfaColor::Blue, 4);
                }
                CfaColor::Red | CfaColor::Blue => {
                    pixel[site.index()] = cfa[idx];
                    pixel[1] = g;
                    let other = if site == CfaColor::Red {
                        CfaColor::Blue
                    } else {
                        CfaColor::Red
                    };
                    pixel[other.index()] = g + colour_difference(x, y, other, 8);
                }
            }
            *cell = pixel;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::XTRANS_PATTERN;

    fn constant_cfa(width: usize, height: usize, value: f32) -> Vec<f32> {
        vec![value; width * height]
    }

    #[test]
    fn bayer_mhc_constant_field_and_kernel_values() {
        for pattern in [
            BayerPattern::Rggb,
            BayerPattern::Grbg,
            BayerPattern::Gbrg,
            BayerPattern::Bggr,
        ] {
            let cfa = constant_cfa(7, 7, 0.6);
            let out = demosaic(&cfa, 7, 7, &ColorFilter::Bayer(pattern)).expect("demosaic");
            for pixel in out {
                for channel in pixel {
                    assert!((channel - 0.6).abs() < 1e-6, "{pattern:?}: {pixel:?}");
                }
            }
        }

        let mut impulse = vec![0.0f32; 25];
        impulse[12] = 1.0;
        let out = demosaic(&impulse, 5, 5, &ColorFilter::Bayer(BayerPattern::Rggb)).expect("ok");
        let center = out[12];
        assert!((center[0] - 1.0).abs() < 1e-6);
        assert!((center[1] - 0.5).abs() < 1e-6);
        assert!((center[2] - 0.75).abs() < 1e-6);

        let out = demosaic(&impulse, 5, 5, &ColorFilter::Bayer(BayerPattern::Grbg)).expect("ok");
        assert!((out[12][0] - 0.625).abs() < 1e-6);
        assert!((out[12][1] - 1.0).abs() < 1e-6);

        let out = demosaic(&impulse, 5, 5, &ColorFilter::Bayer(BayerPattern::Bggr)).expect("ok");
        assert!((out[12][0] - 0.75).abs() < 1e-6);
        assert!((out[12][2] - 1.0).abs() < 1e-6);

        let pattern = ColorFilter::Bayer(BayerPattern::Rggb);
        let mut uniform = Vec::with_capacity(49);
        for y in 0..7u32 {
            for x in 0..7u32 {
                uniform.push(match (x & 1, y & 1) {
                    (0, 0) => 0.7,
                    (1, 1) => 0.2,
                    _ => 0.4,
                });
            }
        }
        let out = demosaic(&uniform, 7, 7, &pattern).expect("ok");
        for y in 2..=4 {
            for x in 2..=4 {
                let pixel = out[y * 7 + x];
                assert!((pixel[0] - 0.7).abs() < 1e-6, "{pixel:?}");
                assert!((pixel[1] - 0.4).abs() < 1e-6, "{pixel:?}");
                assert!((pixel[2] - 0.2).abs() < 1e-6, "{pixel:?}");
            }
        }
    }

    #[test]
    fn demosaic_rejects_small_windows() {
        let small = constant_cfa(4, 5, 0.5);
        assert_eq!(
            demosaic(&small, 4, 5, &ColorFilter::Bayer(BayerPattern::Rggb)),
            Err(PhotoError::RawMalformed("demosaic window too small".into()))
        );
        let cfa = constant_cfa(4, 5, 0.5);
        assert_eq!(
            demosaic(&cfa, 4, 5, &ColorFilter::XTrans(XTRANS_PATTERN)),
            Err(PhotoError::RawMalformed("demosaic window too small".into()))
        );
    }

    #[test]
    fn xtrans_constant_field_and_smooth_patch() {
        let mut counts = [0usize; 3];
        for color in &XTRANS_PATTERN {
            counts[color.index()] += 1;
        }
        assert_eq!(counts, [8, 20, 8]);

        let filter = ColorFilter::XTrans(XTRANS_PATTERN);
        let field = constant_cfa(12, 12, 0.4);
        let out = demosaic(&field, 12, 12, &filter).expect("constant");
        for pixel in out {
            for channel in pixel {
                assert!((channel - 0.4).abs() < 1e-6, "{pixel:?}");
            }
        }

        let width = 12usize;
        let mut patch = vec![0.0f32; width * width];
        for (y, row) in patch.chunks_exact_mut(width).enumerate() {
            if !(2..10).contains(&y) {
                continue;
            }
            for (x, cell) in row.iter_mut().enumerate() {
                if (2..10).contains(&x) {
                    let color = XTRANS_PATTERN[(y % 6) * 6 + (x % 6)];
                    *cell = match color {
                        CfaColor::Red => 0.2,
                        CfaColor::Green => 0.4,
                        CfaColor::Blue => 0.6,
                    };
                }
            }
        }
        let out = demosaic(&patch, width, width, &filter).expect("patch");
        for (y, row) in out.chunks_exact(width).enumerate().take(8).skip(4) {
            for (x, pixel) in row.iter().enumerate().take(8).skip(4) {
                assert!((pixel[0] - 0.2).abs() < 1e-3, "({x},{y}) {pixel:?}");
                assert!((pixel[1] - 0.4).abs() < 1e-3, "({x},{y}) {pixel:?}");
                assert!((pixel[2] - 0.6).abs() < 1e-3, "({x},{y}) {pixel:?}");
            }
        }
    }
}
