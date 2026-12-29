//! Sensor calibration: linearisation, white balance, and bad-pixel repair.

use crate::error::PhotoError;
use crate::raw::{ColorFilter, RawMetadata};
use crate::recipe::{BadPixel, WhiteBalance, WhiteBalanceMode};

/// Linearise one raw code value into `[0, 1]` relative to black/white levels.
#[must_use]
pub fn linearize(sample: u16, black: f32, white: f32) -> f32 {
    ((f32::from(sample) - black) / (white - black)).clamp(0.0, 1.0)
}

pub(crate) fn validate_levels(meta: &RawMetadata) -> Result<(), PhotoError> {
    let white = meta.white_level;
    if !white.is_finite()
        || meta
            .black_level
            .iter()
            .any(|&black| !black.is_finite() || white <= black)
    {
        return Err(PhotoError::RawMalformed(
            "white level <= black level".into(),
        ));
    }
    Ok(())
}

/// Resolve per-CFA-colour white-balance multipliers (R, G, B), green-normalised.
pub fn resolve_white_balance(
    meta: &RawMetadata,
    wb: &WhiteBalance,
) -> Result<[f32; 3], PhotoError> {
    match wb.mode {
        WhiteBalanceMode::Custom => Ok(wb.multipliers),
        WhiteBalanceMode::AsShot => {
            let neutral = meta
                .as_shot_neutral
                .ok_or_else(|| PhotoError::RawMalformed("missing AsShotNeutral".into()))?;
            if !neutral
                .iter()
                .all(|&value| value.is_finite() && value > 0.0)
            {
                return Err(PhotoError::RawMalformed("missing AsShotNeutral".into()));
            }
            let inv = [1.0 / neutral[0], 1.0 / neutral[1], 1.0 / neutral[2]];
            let green = inv[1];
            Ok([inv[0] / green, 1.0, inv[2] / green])
        }
    }
}

/// Replace bad pixels with the mean of same-colour neighbours in the 5×5 window.
///
/// `origin` is the raw-frame coordinate of buffer pixel `(0, 0)`; only pixels
/// whose full 5×5 neighbourhood lies inside the buffer are repaired.
pub fn apply_bad_pixels(
    cfa: &mut [f32],
    width: usize,
    height: usize,
    origin: (u32, u32),
    filter: &ColorFilter,
    bad: &[BadPixel],
) {
    if width < 5 || height < 5 || cfa.len() != width * height {
        return;
    }
    for pixel in bad {
        let local_x = i64::from(pixel.x) - i64::from(origin.0);
        let local_y = i64::from(pixel.y) - i64::from(origin.1);
        if local_x < 2 || local_y < 2 || local_x + 2 >= width as i64 || local_y + 2 >= height as i64
        {
            continue;
        }
        let color = filter.color_at(pixel.x, pixel.y);
        let mut sum = 0.0f32;
        let mut count = 0u32;
        for dy in -2i64..=2 {
            for dx in -2i64..=2 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let nx = i64::from(pixel.x) + dx;
                let ny = i64::from(pixel.y) + dy;
                if filter.color_at(nx as u32, ny as u32) != color {
                    continue;
                }
                let sx = (local_x + dx) as usize;
                let sy = (local_y + dy) as usize;
                sum += cfa[sy * width + sx];
                count += 1;
            }
        }
        if count > 0 {
            let index = local_y as usize * width + local_x as usize;
            cfa[index] = sum / count as f32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{BayerPattern, CfaColor};
    use mocraft_core::Rect;

    fn meta_with_neutral(neutral: Option<[f32; 3]>) -> RawMetadata {
        RawMetadata {
            width: 2,
            height: 2,
            bit_depth: 16,
            cfa: ColorFilter::Bayer(BayerPattern::Rggb),
            black_level: [0.0; 3],
            white_level: 4000.0,
            active: Rect::new(0, 0, 2, 2),
            xyz_to_camera_1: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            xyz_to_camera_2: None,
            illuminant_1: 21,
            illuminant_2: None,
            as_shot_neutral: neutral,
            as_shot_white_xy: None,
            orientation: 1,
        }
    }

    #[test]
    fn calibrate_linearises_bad_pixel_and_wb() {
        assert!((linearize(500, 100.0, 4100.0) - 0.1).abs() < 1e-6);
        assert_eq!(linearize(0, 100.0, 4100.0), 0.0);
        assert_eq!(linearize(5000, 100.0, 4100.0), 1.0);

        let width = 7usize;
        let height = 7usize;
        let mut buffer = vec![0.0f32; width * height];
        let mut value = 1.0f32;
        for dy in [-2i64, 0, 2] {
            for dx in [-2i64, 0, 2] {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let x = (3 + dx) as usize;
                let y = (3 + dy) as usize;
                buffer[y * width + x] = value;
                value += 1.0;
            }
        }
        buffer[3 * width + 3] = 99.0;
        buffer[2 * width + 2] = 100.0;
        let filter = ColorFilter::Bayer(BayerPattern::Rggb);
        assert_eq!(filter.color_at(3, 3), CfaColor::Blue);
        assert_eq!(filter.color_at(2, 2), CfaColor::Red);
        apply_bad_pixels(
            &mut buffer,
            width,
            height,
            (0, 0),
            &filter,
            &[BadPixel { x: 3, y: 3 }],
        );
        assert!((buffer[3 * width + 3] - 4.5).abs() < 1e-6);
        assert_eq!(buffer[2 * width + 2], 100.0);
        assert_eq!(buffer[0], 0.0);

        let meta = meta_with_neutral(Some([0.5, 1.0, 0.25]));
        let wb = resolve_white_balance(&meta, &WhiteBalance::default()).expect("as shot");
        assert_eq!(wb, [2.0, 1.0, 4.0]);
        let custom = WhiteBalance {
            mode: WhiteBalanceMode::Custom,
            multipliers: [1.25, 1.0, 0.8],
        };
        assert_eq!(
            resolve_white_balance(&meta, &custom).expect("custom"),
            [1.25, 1.0, 0.8]
        );
        let missing = meta_with_neutral(None);
        assert_eq!(
            resolve_white_balance(&missing, &WhiteBalance::default()),
            Err(PhotoError::RawMalformed("missing AsShotNeutral".into()))
        );
        let zero = meta_with_neutral(Some([0.0, 1.0, 1.0]));
        assert_eq!(
            resolve_white_balance(&zero, &WhiteBalance::default()),
            Err(PhotoError::RawMalformed("missing AsShotNeutral".into()))
        );
        assert!(validate_levels(&meta).is_ok());
    }
}
