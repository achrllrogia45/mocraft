//! Colour matrices and the camera → linear sRGB conversion seam.
//!
//! Published constants are derived in code; the camera matrix itself is the
//! identity in this slice and gains DNG ColorMatrix handling in lane 16b.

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

/// Camera RGB → linear sRGB (Rec.709/D65).
///
/// shortcut: identity camera matrix in slice 16a; lane 16b adds DNG
/// ColorMatrix1/2 with Bradford adaptation and dual-illuminant blending.
pub fn camera_to_linear_srgb(_meta: &RawMetadata) -> Result<[[f32; 3]; 3], PhotoError> {
    Ok([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
