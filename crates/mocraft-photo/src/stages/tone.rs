//! Tone, grading, HSL, and the sRGB transfer function.

use crate::recipe::{GradingParams, HslParams, ToneParams};

pub const LUMA_REC709: [f32; 3] = [0.2126, 0.7152, 0.0722];

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[must_use]
pub fn apply_tone(rgb: [f32; 3], p: &ToneParams) -> [f32; 3] {
    let mut c = [rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0)];
    let identity =
        p.exposure_ev == 0.0 && p.shadows == 0.0 && p.highlights == 0.0 && p.contrast == 0.0;
    if identity {
        return c;
    }
    if p.exposure_ev != 0.0 {
        let gain = 2f32.powf(p.exposure_ev);
        for channel in &mut c {
            *channel *= gain;
        }
    }
    if p.shadows != 0.0 || p.highlights != 0.0 {
        let luma = c[0] * LUMA_REC709[0] + c[1] * LUMA_REC709[1] + c[2] * LUMA_REC709[2];
        let w_s = 1.0 - smoothstep(0.0, 0.25, luma);
        let w_h = smoothstep(0.5, 1.0, luma);
        // Positive shadows lift shadows; negative highlights recover highlights.
        let gain = 2f32.powf(p.shadows * w_s + p.highlights * w_h);
        for channel in &mut c {
            *channel *= gain;
        }
    }
    if p.contrast != 0.0 {
        let k = 2f32.powf(p.contrast);
        for channel in &mut c {
            *channel = ((*channel - 0.18) * k + 0.18).max(0.0);
        }
    }
    c
}

#[must_use]
pub fn apply_grading(rgb: [f32; 3], p: &GradingParams) -> [f32; 3] {
    let zero =
        p.shadows_tint.iter().all(|&v| v == 0.0) && p.highlights_tint.iter().all(|&v| v == 0.0);
    if zero {
        return rgb;
    }
    let luma = rgb[0] * LUMA_REC709[0] + rgb[1] * LUMA_REC709[1] + rgb[2] * LUMA_REC709[2];
    let m = 0.5 + 0.4 * p.balance;
    let w_h = smoothstep(m - 0.25, m + 0.25, luma);
    let w_s = 1.0 - w_h;
    std::array::from_fn(|i| {
        let tint = p.shadows_tint[i] * w_s + p.highlights_tint[i] * w_h;
        (rgb[i] * (1.0 + 0.25 * tint)).max(0.0)
    })
}

fn rgb_to_hsl(rgb: [f32; 3]) -> (f32, f32, f32) {
    let (r, g, b) = (rgb[0], rgb[1], rgb[2]);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if max == min {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) * 60.0
    } else if max == g {
        ((b - r) / d + 2.0) * 60.0
    } else {
        ((r - g) / d + 4.0) * 60.0
    };
    (h, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [f32; 3] {
    if s == 0.0 {
        return [l, l, l];
    }
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - ((hp % 2.0) - 1.0).abs());
    let (r1, g1, b1) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [r1 + m, g1 + m, b1 + m]
}

/// Apply hue shift, saturation, and lightness in sRGB-encoded space.
#[must_use]
pub fn apply_hsl(encoded: [f32; 3], p: &HslParams) -> [f32; 3] {
    let (h, s, l) = rgb_to_hsl(encoded);
    let h = (h + p.hue_shift_deg).rem_euclid(360.0);
    let s = (s * (1.0 + p.saturation)).clamp(0.0, 1.0);
    let l = if p.lightness >= 0.0 {
        l + (1.0 - l) * p.lightness
    } else {
        l * (1.0 + p.lightness)
    };
    hsl_to_rgb(h, s, l.clamp(0.0, 1.0))
}

pub(crate) fn srgb_encode(linear: f32) -> f32 {
    let v = linear.clamp(0.0, 1.0);
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// Encode linear `[0, 1]` to an 8-bit sRGB channel value.
#[must_use]
pub fn srgb_encode_channel(linear: f32) -> u8 {
    let encoded = srgb_encode(linear);
    (encoded * 255.0 + 0.5).floor().clamp(0.0, 255.0) as u8
}

/// Decode an sRGB-encoded channel value in `[0, 1]` to linear.
#[must_use]
pub fn srgb_decode_channel(encoded: f32) -> f32 {
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn tone_exposure_contrast_masks_and_identity() {
        let input = [0.1f32, 0.2, 0.3];
        let identity = ToneParams::default();
        assert_eq!(apply_tone(input, &identity), input);

        let exposure = ToneParams {
            exposure_ev: 1.0,
            ..ToneParams::default()
        };
        let out = apply_tone(input, &exposure);
        assert!(close(out[0], 0.2, 1e-6) && close(out[1], 0.4, 1e-6) && close(out[2], 0.6, 1e-6));

        let contrast = ToneParams {
            contrast: 1.0,
            ..ToneParams::default()
        };
        let out = apply_tone([0.18; 3], &contrast);
        assert!(close(out[0], 0.18, 1e-6));
        let out = apply_tone([0.28; 3], &contrast);
        assert!(close(out[0], 0.38, 1e-6));

        let shadows = ToneParams {
            shadows: 1.0,
            ..ToneParams::default()
        };
        let lifted = apply_tone([0.02; 3], &shadows);
        assert!(lifted[0] > 0.02);
        let mid = apply_tone([0.25; 3], &shadows);
        assert!(close(mid[0], 0.25, 1e-6));
        let bright = apply_tone([1.0; 3], &shadows);
        assert!(close(bright[0], 1.0, 1e-6));

        let highlights = ToneParams {
            highlights: -1.0,
            ..ToneParams::default()
        };
        let dark = apply_tone([1.0; 3], &highlights);
        assert!(close(dark[0], 0.5, 1e-6));
        let low = apply_tone([0.02; 3], &highlights);
        assert!(close(low[0], 0.02, 1e-6));
    }

    #[test]
    fn hsl_grey_invariant_and_hue_rotation() {
        for hue in [-180.0f32, -60.0, 0.0, 45.0, 180.0] {
            for saturation in [-1.0f32, 0.0, 0.5, 1.0] {
                for lightness in [-1.0f32, -0.25, 0.0, 0.5, 1.0] {
                    let params = HslParams {
                        hue_shift_deg: hue,
                        saturation,
                        lightness,
                    };
                    let out = apply_hsl([0.4, 0.4, 0.4], &params);
                    assert!(close(out[0], out[1], 1e-6) && close(out[1], out[2], 1e-6));
                }
            }
        }
        let rotate = HslParams {
            hue_shift_deg: 120.0,
            ..HslParams::default()
        };
        let out = apply_hsl([1.0, 0.0, 0.0], &rotate);
        assert!(close(out[0], 0.0, 1e-5) && close(out[1], 1.0, 1e-5) && close(out[2], 0.0, 1e-5));

        let desaturate = HslParams {
            saturation: -1.0,
            ..HslParams::default()
        };
        let out = apply_hsl([0.8, 0.2, 0.2], &desaturate);
        assert!(close(out[0], 0.5, 1e-6) && close(out[1], 0.5, 1e-6) && close(out[2], 0.5, 1e-6));
    }

    #[test]
    fn grading_tints_apply_by_luminance_and_balance() {
        let input = [0.3f32, 0.4, 0.5];
        assert_eq!(apply_grading(input, &GradingParams::default()), input);

        let shadows_red = GradingParams {
            shadows_tint: [1.0, 0.0, 0.0],
            ..GradingParams::default()
        };
        let low = [0.001f32, 0.0, 0.0];
        let out = apply_grading(low, &shadows_red);
        assert!(close(out[0] / low[0], 1.25, 1e-5));
        let high = apply_grading([1.0, 1.0, 1.0], &shadows_red);
        assert!(close(high[0], 1.0, 1e-6));

        let balanced = GradingParams {
            shadows_tint: [1.0, 0.0, 0.0],
            balance: 1.0,
            ..GradingParams::default()
        };
        let mid = apply_grading([0.5, 0.5, 0.5], &balanced);
        assert!(close(mid[0], 0.625, 1e-5), "{mid:?}");
        let neutral = apply_grading([0.5, 0.5, 0.5], &shadows_red);
        assert!(mid[0] > neutral[0]);
    }

    #[test]
    fn srgb_transfer_known_fixture() {
        assert_eq!(srgb_encode_channel(0.0), 0);
        assert_eq!(srgb_encode_channel(0.0031308), 10);
        assert_eq!(srgb_encode_channel(0.18), 118);
        assert_eq!(srgb_encode_channel(0.5), 188);
        assert_eq!(srgb_encode_channel(1.0), 255);
        assert!(close(srgb_decode_channel(0.5), 0.21404, 1e-4));
        for linear in [0.0f32, 0.0031308, 0.18, 0.5, 1.0] {
            let byte = srgb_encode_channel(linear);
            let back = srgb_decode_channel(f32::from(byte) / 255.0);
            assert!(
                (back - linear).abs() <= 1.0 / 255.0,
                "{linear} -> {byte} -> {back}"
            );
        }
    }
}
