//! CFA demosaic. Lane 16a implements Bayer (Malvar–He–Cutler); X-Trans is a
//! later-lane stage.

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
        // shortcut: X-Trans demosaic arrives in lane 16b; 16a rejects it.
        ColorFilter::XTrans(_) => Err(PhotoError::RawUnsupported("X-Trans demosaic".into())),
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn demosaic_rejects_small_windows_and_xtrans() {
        let small = constant_cfa(4, 5, 0.5);
        assert_eq!(
            demosaic(&small, 4, 5, &ColorFilter::Bayer(BayerPattern::Rggb)),
            Err(PhotoError::RawMalformed("demosaic window too small".into()))
        );
        let cfa = constant_cfa(6, 6, 0.5);
        assert_eq!(
            demosaic(&cfa, 6, 6, &ColorFilter::XTrans([CfaColor::Green; 36])),
            Err(PhotoError::RawUnsupported("X-Trans demosaic".into()))
        );
    }
}
