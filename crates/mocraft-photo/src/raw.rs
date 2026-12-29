//! Raw frame metadata, the streaming [`RawSource`] seam, and [`SyntheticRaw`].
//!
//! Baseline DNG parsing arrives in a later lane; this module only defines the
//! metadata vocabulary and deterministic in-memory sources.

use mocraft_core::Rect;

use crate::error::PhotoError;
use crate::tile::{DEMOSAIC_HALO_BAYER, DEMOSAIC_HALO_XTRANS};

pub const MAX_RAW_SIDE: u32 = 16_384;
pub const MAX_RAW_PIXELS: u64 = 100_000_000;
pub const MAX_RAW_FILE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CfaColor {
    Red,
    Green,
    Blue,
}

impl CfaColor {
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Red => 0,
            Self::Green => 1,
            Self::Blue => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BayerPattern {
    Rggb,
    Grbg,
    Gbrg,
    Bggr,
}

impl BayerPattern {
    #[must_use]
    pub fn color_at(self, x: u32, y: u32) -> CfaColor {
        use CfaColor::{Blue, Green, Red};
        let (odd_x, odd_y) = ((x & 1) == 1, (y & 1) == 1);
        match self {
            Self::Rggb => match (odd_x, odd_y) {
                (false, false) => Red,
                (true, true) => Blue,
                _ => Green,
            },
            Self::Grbg => match (odd_x, odd_y) {
                (true, false) => Red,
                (false, true) => Blue,
                _ => Green,
            },
            Self::Gbrg => match (odd_x, odd_y) {
                (false, true) => Red,
                (true, false) => Blue,
                _ => Green,
            },
            Self::Bggr => match (odd_x, odd_y) {
                (true, true) => Red,
                (false, false) => Blue,
                _ => Green,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColorFilter {
    Bayer(BayerPattern),
    XTrans([CfaColor; 36]),
}

impl ColorFilter {
    #[must_use]
    pub fn color_at(&self, x: u32, y: u32) -> CfaColor {
        match self {
            Self::Bayer(pattern) => pattern.color_at(x, y),
            Self::XTrans(pattern) => pattern[((y % 6) * 6 + (x % 6)) as usize],
        }
    }

    #[must_use]
    pub const fn halo(&self) -> u32 {
        match self {
            Self::Bayer(_) => DEMOSAIC_HALO_BAYER,
            Self::XTrans(_) => DEMOSAIC_HALO_XTRANS,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RawMetadata {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub cfa: ColorFilter,
    pub black_level: [f32; 3],
    pub white_level: f32,
    pub active: Rect,
    pub xyz_to_camera_1: [[f32; 3]; 3],
    pub xyz_to_camera_2: Option<[[f32; 3]; 3]>,
    pub illuminant_1: u16,
    pub illuminant_2: Option<u16>,
    pub as_shot_neutral: Option<[f32; 3]>,
    pub as_shot_white_xy: Option<[f32; 2]>,
    pub orientation: u16,
}

pub trait RawSource {
    fn metadata(&self) -> &RawMetadata;

    /// Append the next `count.min(remaining)` full-width CFA rows and return
    /// rows appended; 0 at end of image. Rows arrive in increasing y.
    fn next_rows(&mut self, count: u32, out: &mut Vec<u16>) -> Result<u32, PhotoError>;
}

/// In-memory CFA source for deterministic tests.
pub struct SyntheticRaw {
    meta: RawMetadata,
    samples: Vec<u16>,
    rows_read: u32,
}

impl SyntheticRaw {
    pub fn new(meta: RawMetadata, samples: Vec<u16>) -> Result<Self, PhotoError> {
        validate_metadata(&meta)?;
        let expected = meta.width as usize * meta.height as usize;
        if samples.len() != expected {
            let got = samples.len();
            return Err(PhotoError::RawMalformed(format!(
                "expected {expected} samples, got {got}"
            )));
        }
        Ok(Self {
            meta,
            samples,
            rows_read: 0,
        })
    }
}

impl RawSource for SyntheticRaw {
    fn metadata(&self) -> &RawMetadata {
        &self.meta
    }

    fn next_rows(&mut self, count: u32, out: &mut Vec<u16>) -> Result<u32, PhotoError> {
        let remaining = self.meta.height - self.rows_read;
        let take = count.min(remaining);
        let width = self.meta.width as usize;
        let start = self.rows_read as usize * width;
        let end = start + take as usize * width;
        out.extend_from_slice(&self.samples[start..end]);
        self.rows_read += take;
        Ok(take)
    }
}

pub(crate) fn validate_metadata(meta: &RawMetadata) -> Result<(), PhotoError> {
    if meta.width == 0 || meta.height == 0 {
        return Err(PhotoError::RawMalformed("zero raw dimensions".into()));
    }
    if meta.width > MAX_RAW_SIDE || meta.height > MAX_RAW_SIDE {
        return Err(PhotoError::RawTooLarge {
            what: "raw dimensions",
            limit: u64::from(MAX_RAW_SIDE),
        });
    }
    let pixels = u64::from(meta.width) * u64::from(meta.height);
    if pixels > MAX_RAW_PIXELS {
        return Err(PhotoError::RawTooLarge {
            what: "raw pixels",
            limit: MAX_RAW_PIXELS,
        });
    }
    let active = meta.active;
    let inside = active.x >= 0
        && active.y >= 0
        && active.width > 0
        && active.height > 0
        && i64::from(active.x) + i64::from(active.width) <= i64::from(meta.width)
        && i64::from(active.y) + i64::from(active.height) <= i64::from(meta.height);
    if !inside {
        return Err(PhotoError::RawMalformed(
            "active area outside raw frame".into(),
        ));
    }
    if let ColorFilter::XTrans(pattern) = &meta.cfa {
        let mut counts = [0usize; 3];
        for color in pattern {
            counts[color.index()] += 1;
        }
        if counts != [8, 20, 8] {
            return Err(PhotoError::RawMalformed(
                "invalid X-Trans CFAPattern".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn test_meta(width: u32, height: u32) -> RawMetadata {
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
    fn synthetic_raw_streams_rows_forward_and_stops() {
        let meta = test_meta(2, 2);
        let mut raw = SyntheticRaw::new(meta, vec![1, 2, 3, 4]).expect("synthetic");
        let mut out = Vec::new();
        assert_eq!(raw.next_rows(1, &mut out).expect("row"), 1);
        assert_eq!(out, vec![1, 2]);
        assert_eq!(raw.next_rows(5, &mut out).expect("rest"), 1);
        assert_eq!(out, vec![1, 2, 3, 4]);
        assert_eq!(raw.next_rows(1, &mut out).expect("eof"), 0);
        assert_eq!(raw.metadata().width, 2);
    }

    #[test]
    fn synthetic_raw_validates_metadata_and_length() {
        let bad = [CfaColor::Red; 36];
        let mut meta = test_meta(2, 2);
        meta.cfa = ColorFilter::XTrans(bad);
        assert_eq!(
            SyntheticRaw::new(meta, vec![0; 4]).err(),
            Some(PhotoError::RawMalformed(
                "invalid X-Trans CFAPattern".into()
            ))
        );
        let meta = test_meta(2, 2);
        assert!(matches!(
            SyntheticRaw::new(meta, vec![0; 3]),
            Err(PhotoError::RawMalformed(_))
        ));
    }

    #[test]
    fn bayer_patterns_place_colors_on_the_2x2_grid() {
        assert_eq!(BayerPattern::Rggb.color_at(0, 0), CfaColor::Red);
        assert_eq!(BayerPattern::Rggb.color_at(1, 0), CfaColor::Green);
        assert_eq!(BayerPattern::Rggb.color_at(0, 1), CfaColor::Green);
        assert_eq!(BayerPattern::Rggb.color_at(1, 1), CfaColor::Blue);
        assert_eq!(BayerPattern::Grbg.color_at(0, 0), CfaColor::Green);
        assert_eq!(BayerPattern::Grbg.color_at(1, 0), CfaColor::Red);
        assert_eq!(BayerPattern::Grbg.color_at(0, 1), CfaColor::Blue);
        assert_eq!(BayerPattern::Grbg.color_at(1, 1), CfaColor::Green);
        assert_eq!(BayerPattern::Gbrg.color_at(0, 1), CfaColor::Red);
        assert_eq!(BayerPattern::Bggr.color_at(1, 1), CfaColor::Red);
        assert_eq!(BayerPattern::Bggr.color_at(3, 5), CfaColor::Red);
        assert_eq!(ColorFilter::Bayer(BayerPattern::Rggb).halo(), 2);
        assert_eq!(ColorFilter::XTrans([CfaColor::Green; 36]).halo(), 3);
    }
}
