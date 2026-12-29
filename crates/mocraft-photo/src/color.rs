//! Colour matrices, illuminants, and the DNG camera → linear sRGB transform.

use crate::error::PhotoError;
use crate::raw::RawMetadata;

pub const BRADFORD: [[f32; 3]; 3] = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

pub const BRADFORD_INV: [[f32; 3]; 3] = [
    [0.9869929, -0.1470543, 0.1599627],
    [0.4323053, 0.5183603, 0.0492912],
    [-0.0085287, 0.0400428, 0.9684867],
];

pub const XYZ_D65: [f32; 3] = [0.95047, 1.0, 1.08883];
pub const XYZ_D50: [f32; 3] = [0.96422, 1.0, 0.82521];

pub const XYZ_TO_LINEAR_SRGB_D65: [[f32; 3]; 3] = [
    [3.2406, -1.5372, -0.4986],
    [-0.9689, 1.8758, 0.0415],
    [0.0557, -0.2040, 1.0570],
];

pub const BRADFORD_D65_TO_D50: [[f32; 3]; 3] = [
    [1.0478112, 0.0228866, -0.0501270],
    [0.0295424, 0.9904844, -0.0170491],
    [-0.0092345, 0.0150436, 0.7521316],
];

pub const BRADFORD_D50_TO_D65: [[f32; 3]; 3] = [
    [0.9555766, -0.0230393, 0.0631636],
    [-0.0282895, 1.0099416, 0.0210077],
    [0.0122982, -0.0204830, 1.3299098],
];

pub const XYZ_TO_LINEAR_SRGB_D50: [[f32; 3]; 3] = mul3(XYZ_TO_LINEAR_SRGB_D65, BRADFORD_D50_TO_D65);

const fn mul3(a: [[f32; 3]; 3], b: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0f32; 3]; 3];
    let mut i = 0;
    while i < 3 {
        let mut j = 0;
        while j < 3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
            j += 1;
        }
        i += 1;
    }
    out
}

#[must_use]
pub fn mat3_mul(a: [[f32; 3]; 3], b: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    mul3(a, b)
}

#[must_use]
pub fn mat3_vec(m: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

#[must_use]
pub fn invert_3x3(m: [[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = m[1][2] * m[2][0] - m[1][0] * m[2][2];
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let s = 1.0 / det;
    Some([
        [
            c00 * s,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * s,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * s,
        ],
        [
            c01 * s,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * s,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * s,
        ],
        [
            c02 * s,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * s,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * s,
        ],
    ])
}

#[must_use]
pub fn xyz_d65_to_xyz_d50(xyz: [f32; 3]) -> [f32; 3] {
    mat3_vec(BRADFORD_D65_TO_D50, xyz)
}

#[must_use]
pub fn xyz_d50_to_xyz_d65(xyz: [f32; 3]) -> [f32; 3] {
    mat3_vec(BRADFORD_D50_TO_D65, xyz)
}

#[must_use]
pub fn xy_to_xyz(xy: [f32; 2]) -> [f32; 3] {
    if xy[1] == 0.0 || !xy[0].is_finite() || !xy[1].is_finite() {
        return [0.0; 3];
    }
    [xy[0] / xy[1], 1.0, (1.0 - xy[0] - xy[1]) / xy[1]]
}

#[must_use]
pub fn xyz_to_xy(xyz: [f32; 3]) -> [f32; 2] {
    let sum = xyz[0] + xyz[1] + xyz[2];
    if sum == 0.0 || !sum.is_finite() {
        return [0.0; 2];
    }
    [xyz[0] / sum, xyz[1] / sum]
}

#[must_use]
pub fn xy_to_uv1960(xy: [f32; 2]) -> [f32; 2] {
    let denom = -2.0 * xy[0] + 12.0 * xy[1] + 3.0;
    if denom == 0.0 {
        return [0.0; 2];
    }
    [4.0 * xy[0] / denom, 6.0 * xy[1] / denom]
}

/// CIE daylight locus chromaticity for a correlated colour temperature (K).
#[must_use]
pub fn daylight_xy_cct(kelvin: f32) -> [f32; 2] {
    let t = kelvin;
    let t2 = t * t;
    let t3 = t2 * t;
    let x = -4.6070e9 / t3 + 2.9678e6 / t2 + 0.09911e3 / t + 0.244063;
    let y = -3.0 * x * x + 2.87 * x - 0.275;
    [x, y]
}

/// Planckian locus chromaticity (Kang et al. cubic approximation).
#[must_use]
pub fn planckian_xy_cct(kelvin: f32) -> [f32; 2] {
    let t = kelvin;
    let t2 = t * t;
    let t3 = t2 * t;
    let x = if t <= 4000.0 {
        -0.2661239e9 / t3 - 0.2343589e6 / t2 + 0.8776956e3 / t + 0.179910
    } else {
        -3.0258469e9 / t3 + 2.107038e6 / t2 + 0.2226347e3 / t + 0.240390
    };
    let x2 = x * x;
    let x3 = x2 * x;
    let y = if t <= 2222.0 {
        -1.1063814 * x3 - 1.3481102 * x2 + 2.1855583 * x - 0.20219683
    } else if t <= 4000.0 {
        -0.9549476 * x3 - 1.3741859 * x2 + 2.09137 * x - 0.16748867
    } else {
        3.081758 * x3 - 5.873387 * x2 + 3.75113 * x - 0.37001483
    };
    [x, y]
}

/// Map an EXIF LightSource code to its chromaticity.
pub fn illuminant_xy(code: u16) -> Result<[f32; 2], PhotoError> {
    match code {
        17 => Ok(planckian_xy_cct(2856.0)),
        20 => Ok(daylight_xy_cct(5503.0)),
        21 => Ok(daylight_xy_cct(6504.0)),
        22 => Ok(daylight_xy_cct(7504.0)),
        23 => Ok(daylight_xy_cct(5003.0)),
        other => Err(PhotoError::RawUnsupported(format!(
            "CalibrationIlluminant {other}"
        ))),
    }
}

/// Blend weight `t` of illuminant 2 along the CIE 1960 `(u, v)` line from `w1`.
#[must_use]
pub fn dual_illuminant_weight(neutral_xy: [f32; 2], w1: [f32; 2], w2: [f32; 2]) -> f32 {
    let n = xy_to_uv1960(neutral_xy);
    let a = xy_to_uv1960(w1);
    let b = xy_to_uv1960(w2);
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let denom = dx * dx + dy * dy;
    if denom <= 0.0 {
        return 0.0;
    }
    (((n[0] - a[0]) * dx + (n[1] - a[1]) * dy) / denom).clamp(0.0, 1.0)
}

fn blend_mat(a: [[f32; 3]; 3], b: [[f32; 3]; 3], t: f32) -> [[f32; 3]; 3] {
    let mut out = [[0.0f32; 3]; 3];
    let mut i = 0;
    while i < 3 {
        let mut j = 0;
        while j < 3 {
            out[i][j] = (1.0 - t) * a[i][j] + t * b[i][j];
            j += 1;
        }
        i += 1;
    }
    out
}

/// Camera RGB → linear sRGB (Rec.709/D65) from the DNG colour matrices.
pub fn camera_to_linear_srgb(meta: &RawMetadata) -> Result<[[f32; 3]; 3], PhotoError> {
    let inv1 = invert_3x3(meta.xyz_to_camera_1)
        .ok_or_else(|| PhotoError::RawMalformed("singular ColorMatrix".into()))?;
    let Some(cm2) = meta.xyz_to_camera_2 else {
        return Ok(mat3_mul(XYZ_TO_LINEAR_SRGB_D50, inv1));
    };
    let inv2 =
        invert_3x3(cm2).ok_or_else(|| PhotoError::RawMalformed("singular ColorMatrix".into()))?;
    let w1 = illuminant_xy(meta.illuminant_1)?;
    let code2 = meta
        .illuminant_2
        .ok_or_else(|| PhotoError::RawMalformed("missing CalibrationIlluminant2".into()))?;
    let w2 = illuminant_xy(code2)?;
    let t = if let Some(xy) = meta.as_shot_white_xy {
        dual_illuminant_weight(xy, w1, w2)
    } else {
        let neutral = meta
            .as_shot_neutral
            .ok_or_else(|| PhotoError::RawMalformed("missing AsShotNeutral".into()))?;
        // One fixed-point iteration from the midpoint matrix.
        let mid = blend_mat(inv1, inv2, 0.5);
        let n = xyz_to_xy(mat3_vec(mid, neutral));
        dual_illuminant_weight(n, w1, w2)
    };
    Ok(mat3_mul(XYZ_TO_LINEAR_SRGB_D50, blend_mat(inv1, inv2, t)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{BayerPattern, ColorFilter};

    fn approx(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn matrix_helpers_multiply_invert_and_adapt_whites() {
        let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert_eq!(
            mat3_mul(identity, XYZ_TO_LINEAR_SRGB_D65),
            XYZ_TO_LINEAR_SRGB_D65
        );
        assert_eq!(mat3_vec(identity, [0.2, 0.4, 0.6]), [0.2, 0.4, 0.6]);

        let diag = [[2.0, 0.0, 0.0], [0.0, 4.0, 0.0], [0.0, 0.0, 5.0]];
        let inv = invert_3x3(diag).expect("invertible");
        let product = mat3_mul(diag, inv);
        for (i, row) in product.iter().enumerate() {
            for (j, &value) in row.iter().enumerate() {
                let expected = if i == j { 1.0 } else { 0.0 };
                assert!(approx(value, expected, 1e-6), "({i},{j}) = {value}");
            }
        }
        assert_eq!(invert_3x3([[0.0; 3]; 3]), None);

        let adapted = xyz_d65_to_xyz_d50(XYZ_D65);
        for (got, want) in adapted.iter().zip(XYZ_D50.iter()) {
            assert!(approx(*got, *want, 1e-4), "{adapted:?}");
        }
        let round_trip = xyz_d50_to_xyz_d65(adapted);
        for (got, want) in round_trip.iter().zip(XYZ_D65.iter()) {
            assert!(approx(*got, *want, 1e-4), "{round_trip:?}");
        }

        let expected_d50 = [
            [3.133997, -1.616931, -0.490698],
            [-0.978413, 1.915921, 0.033398],
            [0.071996, -0.228962, 1.404947],
        ];
        for (row_got, row_want) in XYZ_TO_LINEAR_SRGB_D50.iter().zip(expected_d50.iter()) {
            for (got, want) in row_got.iter().zip(row_want.iter()) {
                assert!(approx(*got, *want, 5e-4), "{got} vs {want}");
            }
        }

        let white = mat3_vec(XYZ_TO_LINEAR_SRGB_D65, XYZ_D65);
        for channel in white {
            assert!(approx(channel, 1.0, 1e-3), "{white:?}");
        }
        let xy = [0.3127, 0.3290];
        let xyz = xy_to_xyz(xy);
        let back = xyz_to_xy(xyz);
        assert!(approx(back[0], xy[0], 1e-5) && approx(back[1], xy[1], 1e-5));
        assert_eq!(xy_to_xyz([0.3, 0.0]), [0.0; 3]);
        assert_eq!(xyz_to_xy([0.0; 3]), [0.0; 2]);
        let uv = xy_to_uv1960(xy);
        assert!(uv[0] > 0.0 && uv[1] > 0.0);
    }

    fn base_meta() -> RawMetadata {
        RawMetadata {
            width: 2,
            height: 2,
            bit_depth: 16,
            cfa: ColorFilter::Bayer(BayerPattern::Rggb),
            black_level: [0.0; 3],
            white_level: 4000.0,
            active: mocraft_core::Rect::new(0, 0, 2, 2),
            xyz_to_camera_1: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            xyz_to_camera_2: None,
            illuminant_1: 21,
            illuminant_2: None,
            as_shot_neutral: Some([1.0, 1.0, 1.0]),
            as_shot_white_xy: None,
            orientation: 1,
        }
    }

    fn assert_mat_close(got: [[f32; 3]; 3], want: [[f32; 3]; 3], eps: f32) {
        for (i, (row_got, row_want)) in got.iter().zip(want.iter()).enumerate() {
            for (j, (g, w)) in row_got.iter().zip(row_want.iter()).enumerate() {
                assert!(approx(*g, *w, eps), "({i},{j}) got {g} want {w}");
            }
        }
    }

    #[test]
    fn bradford_adapts_published_white_points() {
        let adapted = xyz_d65_to_xyz_d50(XYZ_D65);
        for (got, want) in adapted.iter().zip(XYZ_D50.iter()) {
            assert!(approx(*got, *want, 1e-4), "{adapted:?}");
        }
        let round_trip = xyz_d50_to_xyz_d65(adapted);
        for (got, want) in round_trip.iter().zip(XYZ_D65.iter()) {
            assert!(approx(*got, *want, 1e-5), "{round_trip:?}");
        }

        let product = mat3_mul(BRADFORD, BRADFORD_INV);
        for (i, row) in product.iter().enumerate() {
            for (j, &value) in row.iter().enumerate() {
                let expected = if i == j { 1.0 } else { 0.0 };
                assert!(approx(value, expected, 1e-5), "({i},{j}) = {value}");
            }
        }

        let c65 = mat3_vec(BRADFORD, XYZ_D65);
        let c50 = mat3_vec(BRADFORD, XYZ_D50);
        let diag = [
            [c50[0] / c65[0], 0.0, 0.0],
            [0.0, c50[1] / c65[1], 0.0],
            [0.0, 0.0, c50[2] / c65[2]],
        ];
        let derived = mat3_mul(mat3_mul(BRADFORD_INV, diag), BRADFORD);
        assert_mat_close(derived, BRADFORD_D65_TO_D50, 1e-5);
    }

    #[test]
    fn srgb_matrices_map_white_to_one() {
        let white65 = mat3_vec(XYZ_TO_LINEAR_SRGB_D65, XYZ_D65);
        let white50 = mat3_vec(XYZ_TO_LINEAR_SRGB_D50, XYZ_D50);
        for channel in white65.into_iter().chain(white50) {
            assert!(approx(channel, 1.0, 1e-3), "{white65:?} {white50:?}");
        }
        let expected = [
            [3.133997, -1.616931, -0.490698],
            [-0.978413, 1.915921, 0.033398],
            [0.071996, -0.228962, 1.404947],
        ];
        assert_mat_close(XYZ_TO_LINEAR_SRGB_D50, expected, 5e-4);
    }

    #[test]
    fn daylight_and_planckian_loci_known_values() {
        let d50 = daylight_xy_cct(5003.0);
        let d65 = daylight_xy_cct(6504.0);
        let a = planckian_xy_cct(2856.0);
        let p3200 = planckian_xy_cct(3200.0);
        assert!(approx(d50[0], 0.34565, 1e-4) && approx(d50[1], 0.35860, 1e-4));
        assert!(approx(d65[0], 0.31271, 1e-4) && approx(d65[1], 0.32912, 1e-4));
        assert!(approx(a[0], 0.44707, 1e-4) && approx(a[1], 0.40751, 1e-4));
        assert!(approx(p3200[0], 0.42318, 1e-4) && approx(p3200[1], 0.39908, 1e-4));
        assert_eq!(illuminant_xy(21).expect("D65"), d65);
        assert_eq!(illuminant_xy(23).expect("D50"), d50);
        assert_eq!(illuminant_xy(17).expect("A"), a);
        assert_eq!(
            illuminant_xy(99),
            Err(PhotoError::RawUnsupported(
                "CalibrationIlluminant 99".into()
            ))
        );
    }

    #[test]
    fn dual_illuminant_weight_known_fixture() {
        let w1 = daylight_xy_cct(6504.0);
        let w2 = planckian_xy_cct(2856.0);
        let n = daylight_xy_cct(5003.0);
        assert!(approx(dual_illuminant_weight(n, w1, w2), 0.241903, 1e-4));
        assert!(approx(dual_illuminant_weight(w1, w1, w2), 0.0, 1e-6));
        assert!(approx(dual_illuminant_weight(w2, w1, w2), 1.0, 1e-6));
        assert_eq!(dual_illuminant_weight([0.60, 0.38], w1, w2), 1.0);
    }

    #[test]
    fn camera_matrix_single_and_dual_illuminant() {
        const CM1: [[f32; 3]; 3] = [
            [0.6722, -0.0635, -0.0963],
            [-0.4287, 1.2465, 0.2028],
            [-0.0908, 0.2162, 0.5668],
        ];
        let mut cm2 = CM1;
        for value in &mut cm2[0] {
            *value *= 1.1;
        }
        let expected_cm1 = [
            [3.969197, -1.132037, 0.213678],
            [-0.506549, 1.616245, -0.605429],
            [0.058452, -0.652871, 2.722263],
        ];

        let mut single = base_meta();
        single.xyz_to_camera_1 = CM1;
        let got_single = camera_to_linear_srgb(&single).expect("single");
        assert_mat_close(got_single, expected_cm1, 1e-4);

        let inv1 = invert_3x3(CM1).expect("inv1");
        let inv2 = invert_3x3(cm2).expect("inv2");
        let mut dual = base_meta();
        dual.xyz_to_camera_1 = CM1;
        dual.xyz_to_camera_2 = Some(cm2);
        dual.illuminant_1 = 21;
        dual.illuminant_2 = Some(23);

        dual.as_shot_white_xy = Some(daylight_xy_cct(6504.0));
        let got_d65 = camera_to_linear_srgb(&dual).expect("dual D65");
        assert_mat_close(got_d65, expected_cm1, 1e-4);

        dual.as_shot_white_xy = Some(daylight_xy_cct(5003.0));
        let got_d50 = camera_to_linear_srgb(&dual).expect("dual D50");
        let want_d50 = mat3_mul(XYZ_TO_LINEAR_SRGB_D50, inv2);
        assert_mat_close(got_d50, want_d50, 1e-4);

        let mut neutral_meta = dual;
        neutral_meta.illuminant_2 = Some(17);
        neutral_meta.as_shot_white_xy = None;
        let mid = blend_mat(inv1, inv2, 0.5);
        let mid_inv = invert_3x3(mid).expect("mid inverse");
        // DESIGN's t = 0.241903 is the D50 daylight locus (5003 K), not the
        // rounded XYZ_D50 white point, so project the neutral onto that xy.
        let d50_locus = xy_to_xyz(daylight_xy_cct(5003.0));
        neutral_meta.as_shot_neutral = Some(mat3_vec(mid_inv, d50_locus));
        let got_neutral = camera_to_linear_srgb(&neutral_meta).expect("neutral");
        let t = 0.241903;
        let want_neutral = mat3_mul(XYZ_TO_LINEAR_SRGB_D50, blend_mat(inv1, inv2, t));
        assert_mat_close(got_neutral, want_neutral, 1e-4);
    }

    #[test]
    fn singular_matrix_is_a_typed_error() {
        let mut zero = base_meta();
        zero.xyz_to_camera_1 = [[0.0; 3]; 3];
        assert_eq!(
            camera_to_linear_srgb(&zero),
            Err(PhotoError::RawMalformed("singular ColorMatrix".into()))
        );
        let mut zero_second = base_meta();
        zero_second.xyz_to_camera_2 = Some([[0.0; 3]; 3]);
        zero_second.illuminant_2 = Some(23);
        assert_eq!(
            camera_to_linear_srgb(&zero_second),
            Err(PhotoError::RawMalformed("singular ColorMatrix".into()))
        );

        let mut missing_neutral = base_meta();
        missing_neutral.xyz_to_camera_2 = Some([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        missing_neutral.illuminant_2 = Some(23);
        missing_neutral.as_shot_neutral = None;
        assert!(matches!(
            camera_to_linear_srgb(&missing_neutral),
            Err(PhotoError::RawMalformed(_))
        ));
    }

    #[test]
    fn white_pixel_sanity() {
        let mut meta = base_meta();
        meta.xyz_to_camera_1 = [
            [1.0 / XYZ_D50[0], 0.0, 0.0],
            [0.0, 1.0 / XYZ_D50[1], 0.0],
            [0.0, 0.0, 1.0 / XYZ_D50[2]],
        ];
        let m = camera_to_linear_srgb(&meta).expect("white matrix");
        let white = mat3_vec(m, [1.0, 1.0, 1.0]);
        for channel in white {
            assert!(approx(channel, 1.0, 1e-3), "{white:?}");
        }
    }
}
