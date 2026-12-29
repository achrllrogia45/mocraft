//! Raw frame metadata, the streaming [`RawSource`] seam, deterministic
//! in-memory sources, and the baseline std-only DNG reader.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};

use mocraft_core::Rect;

use crate::color::invert_3x3;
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

/// Default 6×6 X-Trans CFA layout (20 G, 8 R, 8 B); DNG metadata overrides it.
pub const XTRANS_PATTERN: [CfaColor; 36] = {
    use CfaColor::{Blue, Green, Red};
    [
        Green, Blue, Green, Green, Red, Green, Red, Green, Red, Blue, Green, Blue, Green, Blue,
        Green, Green, Red, Green, Green, Red, Green, Green, Blue, Green, Blue, Green, Blue, Red,
        Green, Red, Green, Red, Green, Green, Blue, Green,
    ]
};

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

const READ_BUFFER_BYTES: usize = 8192;
const TIFF_MAGIC: u16 = 42;
const BIGTIFF_MAGIC: u16 = 43;
const MAX_IFD_ENTRIES: u16 = 512;
const MAX_STRIP_COUNT: u32 = 65_535;
const PHOTOMETRIC_CFA: u16 = 32_803;
const COMPRESSION_NONE: u16 = 1;
const COMPRESSION_PACKBITS: u16 = 32_773;

const TAG_ORIENTATION: u16 = 274;
const TAG_IMAGE_WIDTH: u16 = 256;
const TAG_IMAGE_LENGTH: u16 = 257;
const TAG_BITS_PER_SAMPLE: u16 = 258;
const TAG_COMPRESSION: u16 = 259;
const TAG_PHOTOMETRIC: u16 = 262;
const TAG_STRIP_OFFSETS: u16 = 273;
const TAG_SAMPLES_PER_PIXEL: u16 = 277;
const TAG_ROWS_PER_STRIP: u16 = 278;
const TAG_STRIP_BYTE_COUNTS: u16 = 279;
const TAG_PLANAR_CONFIGURATION: u16 = 284;
const TAG_TILE_WIDTH: u16 = 322;
const TAG_TILE_LENGTH: u16 = 323;
const TAG_TILE_OFFSETS: u16 = 324;
const TAG_TILE_BYTE_COUNTS: u16 = 325;
const TAG_SAMPLE_FORMAT: u16 = 339;
const TAG_CFA_REPEAT_PATTERN_DIM: u16 = 33_421;
const TAG_CFA_PATTERN: u16 = 33_422;
const TAG_DNG_VERSION: u16 = 50_706;
const TAG_BLACK_LEVEL: u16 = 50_714;
const TAG_WHITE_LEVEL: u16 = 50_717;
const TAG_COLOR_MATRIX_1: u16 = 50_721;
const TAG_COLOR_MATRIX_2: u16 = 50_722;
const TAG_AS_SHOT_NEUTRAL: u16 = 50_728;
const TAG_AS_SHOT_WHITE_XY: u16 = 50_729;
const TAG_CALIBRATION_ILLUMINANT_1: u16 = 50_778;
const TAG_CALIBRATION_ILLUMINANT_2: u16 = 50_779;
const TAG_ACTIVE_AREA: u16 = 50_829;

fn io_error(err: std::io::Error) -> PhotoError {
    if err.kind() == std::io::ErrorKind::UnexpectedEof {
        PhotoError::RawTruncated
    } else {
        PhotoError::RawMalformed(format!("io error: {err}"))
    }
}

#[derive(Clone, Copy)]
struct Entry {
    ty: u16,
    count: u32,
    inline: [u8; 4],
}

struct Strip {
    offset: u64,
    byte_count: u64,
}

fn type_size(ty: u16) -> Option<usize> {
    match ty {
        1 | 2 | 6 | 7 => Some(1),
        3 | 8 => Some(2),
        4 | 9 | 11 => Some(4),
        5 | 10 | 12 | 13 => Some(8),
        _ => None,
    }
}

fn entry_bytes<R: Read + Seek>(
    reader: &mut R,
    entry: &Entry,
    file_len: u64,
) -> Result<Vec<u8>, PhotoError> {
    let size = type_size(entry.ty)
        .ok_or_else(|| PhotoError::RawMalformed(format!("unsupported TIFF type {}", entry.ty)))?;
    let len_u64 = u64::from(entry.count)
        .checked_mul(size as u64)
        .ok_or_else(|| PhotoError::RawMalformed("TIFF value length overflow".into()))?;
    let len = usize::try_from(len_u64)
        .map_err(|_| PhotoError::RawMalformed("TIFF value too large".into()))?;
    if len <= 4 {
        return Ok(entry.inline[..len].to_vec());
    }
    let offset = u64::from(u32::from_le_bytes(entry.inline));
    if !offset
        .checked_add(len_u64)
        .is_some_and(|end| end <= file_len)
    {
        return Err(PhotoError::RawTruncated);
    }
    reader.seek(SeekFrom::Start(offset)).map_err(io_error)?;
    let mut data = vec![0u8; len];
    reader.read_exact(&mut data).map_err(io_error)?;
    Ok(data)
}

fn unsigned_vec<R: Read + Seek>(
    reader: &mut R,
    map: &BTreeMap<u16, Entry>,
    file_len: u64,
    tag: u16,
) -> Result<Option<Vec<u32>>, PhotoError> {
    let Some(entry) = map.get(&tag) else {
        return Ok(None);
    };
    let data = entry_bytes(reader, entry, file_len)?;
    let values: Vec<u32> = match entry.ty {
        1 | 7 => data.iter().map(|&b| u32::from(b)).collect(),
        3 => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u32::from(u16::from_le_bytes(*c)))
            .collect(),
        4 => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect(),
        other => {
            return Err(PhotoError::RawMalformed(format!(
                "unsupported TIFF type {other}"
            )));
        }
    };
    Ok(Some(values))
}

fn numbers<R: Read + Seek>(
    reader: &mut R,
    map: &BTreeMap<u16, Entry>,
    file_len: u64,
    tag: u16,
) -> Result<Option<Vec<f32>>, PhotoError> {
    let Some(entry) = map.get(&tag) else {
        return Ok(None);
    };
    let data = entry_bytes(reader, entry, file_len)?;
    let values: Vec<f32> = match entry.ty {
        1 | 7 => data.iter().map(|&b| f32::from(b)).collect(),
        3 => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| f32::from(u16::from_le_bytes(*c)))
            .collect(),
        4 => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c) as f32)
            .collect(),
        5 => {
            let mut out = Vec::with_capacity(data.len() / 8);
            for c in data.as_chunks::<8>().0 {
                let numerator = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f32;
                let denominator = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
                if denominator == 0 {
                    return Err(PhotoError::RawMalformed("zero rational denominator".into()));
                }
                out.push(numerator / denominator as f32);
            }
            out
        }
        10 => {
            let mut out = Vec::with_capacity(data.len() / 8);
            for c in data.as_chunks::<8>().0 {
                let numerator = i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f32;
                let denominator = i32::from_le_bytes([c[4], c[5], c[6], c[7]]);
                if denominator == 0 {
                    return Err(PhotoError::RawMalformed("zero rational denominator".into()));
                }
                out.push(numerator / denominator as f32);
            }
            out
        }
        other => {
            return Err(PhotoError::RawMalformed(format!(
                "unsupported TIFF type {other}"
            )));
        }
    };
    Ok(Some(values))
}

fn scalar_u32<R: Read + Seek>(
    reader: &mut R,
    map: &BTreeMap<u16, Entry>,
    file_len: u64,
    tag: u16,
) -> Result<Option<u32>, PhotoError> {
    match unsigned_vec(reader, map, file_len, tag)? {
        None => Ok(None),
        Some(values) => values
            .first()
            .copied()
            .map(Some)
            .ok_or_else(|| PhotoError::RawMalformed("empty TIFF tag".into())),
    }
}

fn matrix_from_values(values: &[f32]) -> Result<[[f32; 3]; 3], PhotoError> {
    if values.len() != 9 {
        return Err(PhotoError::RawMalformed(
            "ColorMatrix must have 9 entries".into(),
        ));
    }
    let matrix = [
        [values[0], values[1], values[2]],
        [values[3], values[4], values[5]],
        [values[6], values[7], values[8]],
    ];
    if invert_3x3(matrix).is_none() {
        return Err(PhotoError::RawMalformed("singular ColorMatrix".into()));
    }
    Ok(matrix)
}

struct ParsedDng {
    meta: RawMetadata,
    strips: Vec<Strip>,
    rows_per_strip: u32,
    compression: u16,
}

fn parse_dng<R: Read + Seek>(reader: &mut R, file_len: u64) -> Result<ParsedDng, PhotoError> {
    let mut header = [0u8; 8];
    reader.read_exact(&mut header).map_err(io_error)?;
    match (header[0], header[1]) {
        (b'I', b'I') => {}
        (b'M', b'M') => return Err(PhotoError::RawUnsupported("big-endian TIFF".into())),
        _ => return Err(PhotoError::RawMalformed("invalid TIFF byte order".into())),
    }
    let magic = u16::from_le_bytes([header[2], header[3]]);
    if magic == BIGTIFF_MAGIC {
        return Err(PhotoError::RawUnsupported("BigTIFF".into()));
    }
    if magic != TIFF_MAGIC {
        return Err(PhotoError::RawMalformed("invalid TIFF magic".into()));
    }
    let ifd_offset = u64::from(u32::from_le_bytes([
        header[4], header[5], header[6], header[7],
    ]));
    if !ifd_offset.checked_add(2).is_some_and(|end| end <= file_len) {
        return Err(PhotoError::RawTruncated);
    }
    reader.seek(SeekFrom::Start(ifd_offset)).map_err(io_error)?;
    let mut count_bytes = [0u8; 2];
    reader.read_exact(&mut count_bytes).map_err(io_error)?;
    let entry_count = u16::from_le_bytes(count_bytes);
    if entry_count > MAX_IFD_ENTRIES {
        return Err(PhotoError::RawTooLarge {
            what: "IFD entries",
            limit: u64::from(MAX_IFD_ENTRIES),
        });
    }
    let entries_end = ifd_offset + 2 + u64::from(entry_count) * 12;
    if entries_end > file_len {
        return Err(PhotoError::RawTruncated);
    }
    let mut map = BTreeMap::new();
    for _ in 0..entry_count {
        let mut raw = [0u8; 12];
        reader.read_exact(&mut raw).map_err(io_error)?;
        let tag = u16::from_le_bytes([raw[0], raw[1]]);
        let ty = u16::from_le_bytes([raw[2], raw[3]]);
        let count = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let inline = [raw[8], raw[9], raw[10], raw[11]];
        map.insert(tag, Entry { ty, count, inline });
    }

    if [
        TAG_TILE_WIDTH,
        TAG_TILE_LENGTH,
        TAG_TILE_OFFSETS,
        TAG_TILE_BYTE_COUNTS,
    ]
    .iter()
    .any(|tag| map.contains_key(tag))
    {
        return Err(PhotoError::RawUnsupported("tiled DNG".into()));
    }

    let version = unsigned_vec(reader, &map, file_len, TAG_DNG_VERSION)?
        .ok_or_else(|| PhotoError::RawMalformed("missing DNGVersion".into()))?;
    if version.len() != 4 {
        return Err(PhotoError::RawMalformed("invalid DNGVersion".into()));
    }

    let compression =
        scalar_u32(reader, &map, file_len, TAG_COMPRESSION)?.unwrap_or(u32::from(COMPRESSION_NONE));
    let compression = u16::try_from(compression)
        .map_err(|_| PhotoError::RawMalformed("invalid Compression".into()))?;
    if compression != COMPRESSION_NONE && compression != COMPRESSION_PACKBITS {
        return Err(PhotoError::RawUnsupported(format!(
            "DNG compression {compression}"
        )));
    }

    let photometric = scalar_u32(reader, &map, file_len, TAG_PHOTOMETRIC)?
        .ok_or_else(|| PhotoError::RawMalformed("missing PhotometricInterpretation".into()))?;
    if photometric != u32::from(PHOTOMETRIC_CFA) {
        return Err(PhotoError::RawUnsupported(format!(
            "photometric interpretation {photometric}"
        )));
    }

    let samples_per_pixel = scalar_u32(reader, &map, file_len, TAG_SAMPLES_PER_PIXEL)?.unwrap_or(1);
    if samples_per_pixel != 1 {
        return Err(PhotoError::RawUnsupported(format!(
            "SamplesPerPixel {samples_per_pixel}"
        )));
    }
    let bits = numbers(reader, &map, file_len, TAG_BITS_PER_SAMPLE)?
        .ok_or_else(|| PhotoError::RawMalformed("missing BitsPerSample".into()))?;
    let bits_value = bits
        .first()
        .copied()
        .ok_or_else(|| PhotoError::RawMalformed("empty BitsPerSample".into()))?;
    if bits_value != 16.0 {
        return Err(PhotoError::RawUnsupported(format!(
            "BitsPerSample {bits_value}"
        )));
    }
    let sample_format = scalar_u32(reader, &map, file_len, TAG_SAMPLE_FORMAT)?.unwrap_or(1);
    match sample_format {
        1 => {}
        3 => return Err(PhotoError::RawUnsupported("floating-point samples".into())),
        other => {
            return Err(PhotoError::RawUnsupported(format!("SampleFormat {other}")));
        }
    }
    let planar = scalar_u32(reader, &map, file_len, TAG_PLANAR_CONFIGURATION)?.unwrap_or(1);
    if planar != 1 {
        return Err(PhotoError::RawUnsupported(format!(
            "PlanarConfiguration {planar}"
        )));
    }

    let width = scalar_u32(reader, &map, file_len, TAG_IMAGE_WIDTH)?
        .ok_or_else(|| PhotoError::RawMalformed("missing ImageWidth".into()))?;
    let height = scalar_u32(reader, &map, file_len, TAG_IMAGE_LENGTH)?
        .ok_or_else(|| PhotoError::RawMalformed("missing ImageLength".into()))?;
    if width == 0 || height == 0 {
        return Err(PhotoError::RawMalformed("zero raw dimensions".into()));
    }
    if width > MAX_RAW_SIDE || height > MAX_RAW_SIDE {
        return Err(PhotoError::RawTooLarge {
            what: "raw dimensions",
            limit: u64::from(MAX_RAW_SIDE),
        });
    }
    if u64::from(width) * u64::from(height) > MAX_RAW_PIXELS {
        return Err(PhotoError::RawTooLarge {
            what: "raw pixels",
            limit: MAX_RAW_PIXELS,
        });
    }

    let cfa_dims = unsigned_vec(reader, &map, file_len, TAG_CFA_REPEAT_PATTERN_DIM)?
        .ok_or_else(|| PhotoError::RawMalformed("missing CFARepeatPatternDim".into()))?;
    if cfa_dims.len() != 2 || cfa_dims[0] != cfa_dims[1] || !matches!(cfa_dims[0], 2 | 6) {
        return Err(PhotoError::RawMalformed(
            "unsupported CFARepeatPatternDim".into(),
        ));
    }
    let raw_pattern = unsigned_vec(reader, &map, file_len, TAG_CFA_PATTERN)?
        .ok_or_else(|| PhotoError::RawMalformed("missing CFAPattern".into()))?;
    let expected = (cfa_dims[0] * cfa_dims[1]) as usize;
    if raw_pattern.len() != expected {
        return Err(PhotoError::RawMalformed("CFAPattern size mismatch".into()));
    }
    let mut colors = Vec::with_capacity(expected);
    for &value in &raw_pattern {
        colors.push(match value {
            0 => CfaColor::Red,
            1 => CfaColor::Green,
            2 => CfaColor::Blue,
            _ => return Err(PhotoError::RawMalformed("invalid CFAPattern value".into())),
        });
    }
    let cfa = if cfa_dims[0] == 2 {
        let pattern = match (colors[0], colors[1], colors[2], colors[3]) {
            (CfaColor::Red, CfaColor::Green, CfaColor::Green, CfaColor::Blue) => BayerPattern::Rggb,
            (CfaColor::Green, CfaColor::Red, CfaColor::Blue, CfaColor::Green) => BayerPattern::Grbg,
            (CfaColor::Green, CfaColor::Blue, CfaColor::Red, CfaColor::Green) => BayerPattern::Gbrg,
            (CfaColor::Blue, CfaColor::Green, CfaColor::Green, CfaColor::Red) => BayerPattern::Bggr,
            _ => return Err(PhotoError::RawMalformed("invalid Bayer CFAPattern".into())),
        };
        ColorFilter::Bayer(pattern)
    } else {
        let mut pattern = [CfaColor::Red; 36];
        pattern.copy_from_slice(&colors);
        ColorFilter::XTrans(pattern)
    };

    let active = match unsigned_vec(reader, &map, file_len, TAG_ACTIVE_AREA)? {
        None => Rect::new(0, 0, width, height),
        Some(area) => {
            if area.len() != 4 {
                return Err(PhotoError::RawMalformed("invalid ActiveArea".into()));
            }
            let (top, left, bottom, right) = (area[0], area[1], area[2], area[3]);
            if bottom <= top || right <= left || bottom > height || right > width {
                return Err(PhotoError::RawMalformed(
                    "active area outside raw frame".into(),
                ));
            }
            Rect::new(left as i32, top as i32, right - left, bottom - top)
        }
    };

    let black_level = match numbers(reader, &map, file_len, TAG_BLACK_LEVEL)? {
        None => [0.0; 3],
        Some(values) if values.len() == 1 => [values[0]; 3],
        Some(values) if values.len() == 3 => [values[0], values[1], values[2]],
        Some(_) => {
            return Err(PhotoError::RawMalformed(
                "unsupported BlackLevel count".into(),
            ));
        }
    };
    let white_level = match numbers(reader, &map, file_len, TAG_WHITE_LEVEL)? {
        Some(values) if !values.is_empty() => values[0],
        _ => return Err(PhotoError::RawMalformed("missing WhiteLevel".into())),
    };

    let cm1_values = numbers(reader, &map, file_len, TAG_COLOR_MATRIX_1)?
        .ok_or_else(|| PhotoError::RawMalformed("missing ColorMatrix1".into()))?;
    let xyz_to_camera_1 = matrix_from_values(&cm1_values)?;
    let xyz_to_camera_2 = match numbers(reader, &map, file_len, TAG_COLOR_MATRIX_2)? {
        None => None,
        Some(values) => Some(matrix_from_values(&values)?),
    };
    let illuminant_1 = scalar_u32(reader, &map, file_len, TAG_CALIBRATION_ILLUMINANT_1)?
        .map(|code| {
            u16::try_from(code)
                .map_err(|_| PhotoError::RawMalformed("invalid CalibrationIlluminant1".into()))
        })
        .transpose()?
        .unwrap_or(0);
    let illuminant_2 = if xyz_to_camera_2.is_some() {
        let code = scalar_u32(reader, &map, file_len, TAG_CALIBRATION_ILLUMINANT_2)?
            .ok_or_else(|| PhotoError::RawMalformed("missing CalibrationIlluminant2".into()))?;
        Some(
            u16::try_from(code)
                .map_err(|_| PhotoError::RawMalformed("invalid CalibrationIlluminant2".into()))?,
        )
    } else {
        None
    };

    let as_shot_neutral = match numbers(reader, &map, file_len, TAG_AS_SHOT_NEUTRAL)? {
        None => None,
        Some(values) if values.len() == 3 => Some([values[0], values[1], values[2]]),
        Some(_) => return Err(PhotoError::RawMalformed("invalid AsShotNeutral".into())),
    };
    let as_shot_white_xy = match numbers(reader, &map, file_len, TAG_AS_SHOT_WHITE_XY)? {
        None => None,
        Some(values) if values.len() == 2 => Some([values[0], values[1]]),
        Some(_) => return Err(PhotoError::RawMalformed("invalid AsShotWhiteXY".into())),
    };

    let orientation = scalar_u32(reader, &map, file_len, TAG_ORIENTATION)?.unwrap_or(1);
    if !(1..=8).contains(&orientation) {
        return Err(PhotoError::RawMalformed("invalid Orientation".into()));
    }

    let offsets = unsigned_vec(reader, &map, file_len, TAG_STRIP_OFFSETS)?
        .ok_or_else(|| PhotoError::RawMalformed("missing StripOffsets".into()))?;
    let byte_counts = unsigned_vec(reader, &map, file_len, TAG_STRIP_BYTE_COUNTS)?
        .ok_or_else(|| PhotoError::RawMalformed("missing StripByteCounts".into()))?;
    let rows_per_strip_raw =
        scalar_u32(reader, &map, file_len, TAG_ROWS_PER_STRIP)?.unwrap_or(height);
    if rows_per_strip_raw == 0 {
        return Err(PhotoError::RawMalformed("RowsPerStrip is zero".into()));
    }
    let rows_per_strip = rows_per_strip_raw.min(height);
    let strip_count = height.div_ceil(rows_per_strip);
    if strip_count > MAX_STRIP_COUNT {
        return Err(PhotoError::RawTooLarge {
            what: "strip count",
            limit: u64::from(MAX_STRIP_COUNT),
        });
    }
    if offsets.len() < strip_count as usize || byte_counts.len() < strip_count as usize {
        return Err(PhotoError::RawMalformed("strip table mismatch".into()));
    }
    let mut strips = Vec::with_capacity(strip_count as usize);
    for (&offset, &byte_count) in offsets
        .iter()
        .zip(byte_counts.iter())
        .take(strip_count as usize)
    {
        let offset = u64::from(offset);
        let byte_count = u64::from(byte_count);
        if !offset
            .checked_add(byte_count)
            .is_some_and(|end| end <= file_len)
        {
            return Err(PhotoError::RawTruncated);
        }
        strips.push(Strip { offset, byte_count });
    }

    let meta = RawMetadata {
        width,
        height,
        bit_depth: 16,
        cfa,
        black_level,
        white_level,
        active,
        xyz_to_camera_1,
        xyz_to_camera_2,
        illuminant_1,
        illuminant_2,
        as_shot_neutral,
        as_shot_white_xy,
        orientation: orientation as u16,
    };
    validate_metadata(&meta)?;
    Ok(ParsedDng {
        meta,
        strips,
        rows_per_strip,
        compression,
    })
}

/// Streaming baseline DNG reader: single-IFD little-endian CFA TIFF with
/// uncompressed or PackBits strips.
///
/// shortcut: uncompressed/PackBits baseline DNG only; lossless-JPEG and
/// Deflate DNG need the decoder seam once a permissive decoder is chosen.
pub struct DngSource<R: Read + Seek> {
    reader: R,
    meta: RawMetadata,
    strips: Vec<Strip>,
    rows_per_strip: u32,
    compression: u16,
    rows_read: u32,
    strip_remaining: u64,
    buf: Vec<u8>,
    buf_pos: usize,
    buf_len: usize,
    pb_literal: usize,
    pb_repeat: Option<(u8, usize)>,
    row_buf: Vec<u8>,
}

impl<R: Read + Seek> DngSource<R> {
    pub fn new(mut reader: R) -> Result<Self, PhotoError> {
        let file_len = reader.seek(SeekFrom::End(0)).map_err(io_error)?;
        if file_len > MAX_RAW_FILE_BYTES {
            return Err(PhotoError::RawTooLarge {
                what: "raw file bytes",
                limit: MAX_RAW_FILE_BYTES,
            });
        }
        reader.seek(SeekFrom::Start(0)).map_err(io_error)?;
        let parsed = parse_dng(&mut reader, file_len)?;
        let row_bytes = parsed.meta.width as usize * 2;
        Ok(Self {
            reader,
            meta: parsed.meta,
            strips: parsed.strips,
            rows_per_strip: parsed.rows_per_strip,
            compression: parsed.compression,
            rows_read: 0,
            strip_remaining: 0,
            buf: vec![0u8; READ_BUFFER_BYTES],
            buf_pos: 0,
            buf_len: 0,
            pb_literal: 0,
            pb_repeat: None,
            row_buf: vec![0u8; row_bytes],
        })
    }

    fn begin_strip(&mut self, index: usize) -> Result<(), PhotoError> {
        let strip = self.strips.get(index).ok_or(PhotoError::RawTruncated)?;
        let offset = strip.offset;
        let byte_count = strip.byte_count;
        self.reader
            .seek(SeekFrom::Start(offset))
            .map_err(io_error)?;
        self.strip_remaining = byte_count;
        self.buf_pos = 0;
        self.buf_len = 0;
        self.pb_literal = 0;
        self.pb_repeat = None;
        Ok(())
    }

    fn read_byte(&mut self) -> Result<u8, PhotoError> {
        if self.buf_pos == self.buf_len {
            if self.strip_remaining == 0 {
                return Err(PhotoError::RawTruncated);
            }
            let want = (self.strip_remaining as usize).min(self.buf.len());
            let n = self.reader.read(&mut self.buf[..want]).map_err(io_error)?;
            if n == 0 {
                return Err(PhotoError::RawTruncated);
            }
            self.strip_remaining -= n as u64;
            self.buf_len = n;
            self.buf_pos = 0;
        }
        let byte = self.buf[self.buf_pos];
        self.buf_pos += 1;
        Ok(byte)
    }

    fn fill_row(&mut self) -> Result<(), PhotoError> {
        let mut row = std::mem::take(&mut self.row_buf);
        let result = self.fill_row_into(&mut row);
        self.row_buf = row;
        result
    }

    fn fill_row_into(&mut self, row: &mut [u8]) -> Result<(), PhotoError> {
        if self.compression == COMPRESSION_NONE {
            for slot in row.iter_mut() {
                *slot = self.read_byte()?;
            }
            return Ok(());
        }
        let mut filled = 0usize;
        while filled < row.len() {
            if self.pb_literal > 0 {
                let n = self.pb_literal.min(row.len() - filled);
                for slot in &mut row[filled..filled + n] {
                    *slot = self.read_byte()?;
                }
                self.pb_literal -= n;
                filled += n;
            } else if let Some((byte, left)) = self.pb_repeat {
                let n = left.min(row.len() - filled);
                row[filled..filled + n].fill(byte);
                let left = left - n;
                self.pb_repeat = if left == 0 { None } else { Some((byte, left)) };
                filled += n;
            } else {
                let header = self.read_byte()? as i8;
                match header {
                    0..=127 => self.pb_literal = header as usize + 1,
                    -127..=-1 => {
                        let byte = self.read_byte()?;
                        self.pb_repeat = Some((byte, (1 - i16::from(header)) as usize));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn decode_rows(&mut self, count: u32, out: &mut Vec<u16>) -> Result<u32, PhotoError> {
        let remaining = self.meta.height - self.rows_read;
        let take = count.min(remaining);
        if take == 0 {
            return Ok(0);
        }
        for _ in 0..take {
            let y = self.rows_read;
            if y.is_multiple_of(self.rows_per_strip) {
                self.begin_strip((y / self.rows_per_strip) as usize)?;
            }
            self.fill_row()?;
            for pair in self.row_buf.as_chunks::<2>().0 {
                out.push(u16::from_le_bytes(*pair));
            }
            self.rows_read += 1;
        }
        Ok(take)
    }
}

impl<R: Read + Seek> RawSource for DngSource<R> {
    fn metadata(&self) -> &RawMetadata {
        &self.meta
    }

    fn next_rows(&mut self, count: u32, out: &mut Vec<u16>) -> Result<u32, PhotoError> {
        self.decode_rows(count, out)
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

    use std::io::Cursor;

    struct TagEntry {
        tag: u16,
        ty: u16,
        count: u32,
        data: Vec<u8>,
    }

    fn byte_entry(tag: u16, values: &[u8]) -> TagEntry {
        TagEntry {
            tag,
            ty: 1,
            count: values.len() as u32,
            data: values.to_vec(),
        }
    }

    fn short_entry(tag: u16, values: &[u16]) -> TagEntry {
        let mut data = Vec::with_capacity(values.len() * 2);
        for value in values {
            data.extend_from_slice(&value.to_le_bytes());
        }
        TagEntry {
            tag,
            ty: 3,
            count: values.len() as u32,
            data,
        }
    }

    fn long_entry(tag: u16, values: &[u32]) -> TagEntry {
        let mut data = Vec::with_capacity(values.len() * 4);
        for value in values {
            data.extend_from_slice(&value.to_le_bytes());
        }
        TagEntry {
            tag,
            ty: 4,
            count: values.len() as u32,
            data,
        }
    }

    fn rational_entry(tag: u16, values: &[(u32, u32)]) -> TagEntry {
        let mut data = Vec::with_capacity(values.len() * 8);
        for &(num, den) in values {
            data.extend_from_slice(&num.to_le_bytes());
            data.extend_from_slice(&den.to_le_bytes());
        }
        TagEntry {
            tag,
            ty: 5,
            count: values.len() as u32,
            data,
        }
    }

    fn srational_entry(tag: u16, values: &[(i32, i32)]) -> TagEntry {
        let mut data = Vec::with_capacity(values.len() * 8);
        for &(num, den) in values {
            data.extend_from_slice(&num.to_le_bytes());
            data.extend_from_slice(&den.to_le_bytes());
        }
        TagEntry {
            tag,
            ty: 10,
            count: values.len() as u32,
            data,
        }
    }

    fn build_tiff(mut entries: Vec<TagEntry>, payload: &[u8]) -> Vec<u8> {
        entries.sort_by_key(|entry| entry.tag);
        let count = entries.len();
        let ifd_end = 8 + 2 + count * 12 + 4;
        let extras_len: usize = entries
            .iter()
            .filter(|entry| entry.data.len() > 4)
            .map(|entry| entry.data.len() + (entry.data.len() & 1))
            .sum();
        let payload_offset = ifd_end + extras_len;
        for entry in &mut entries {
            if entry.tag == TAG_STRIP_OFFSETS && entry.data.is_empty() {
                entry.ty = 4;
                entry.count = 1;
                entry.data = (payload_offset as u32).to_le_bytes().to_vec();
            }
        }
        let mut out = Vec::with_capacity(payload_offset + payload.len());
        out.extend_from_slice(b"II");
        out.extend_from_slice(&TIFF_MAGIC.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&(count as u16).to_le_bytes());
        let mut extra: Vec<u8> = Vec::new();
        for entry in &entries {
            out.extend_from_slice(&entry.tag.to_le_bytes());
            out.extend_from_slice(&entry.ty.to_le_bytes());
            out.extend_from_slice(&entry.count.to_le_bytes());
            if entry.data.len() <= 4 {
                let mut inline = [0u8; 4];
                inline[..entry.data.len()].copy_from_slice(&entry.data);
                out.extend_from_slice(&inline);
            } else {
                out.extend_from_slice(&((ifd_end + extra.len()) as u32).to_le_bytes());
                extra.extend_from_slice(&entry.data);
                if entry.data.len() % 2 == 1 {
                    extra.push(0);
                }
            }
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&extra);
        debug_assert_eq!(out.len(), payload_offset);
        out.extend_from_slice(payload);
        out
    }

    fn base_dng_entries(width: u32, height: u32, strip_bytes: u32) -> Vec<TagEntry> {
        vec![
            long_entry(TAG_IMAGE_WIDTH, &[width]),
            long_entry(TAG_IMAGE_LENGTH, &[height]),
            short_entry(TAG_BITS_PER_SAMPLE, &[16]),
            short_entry(TAG_COMPRESSION, &[1]),
            short_entry(TAG_PHOTOMETRIC, &[PHOTOMETRIC_CFA]),
            long_entry(TAG_STRIP_OFFSETS, &[]),
            short_entry(TAG_SAMPLES_PER_PIXEL, &[1]),
            long_entry(TAG_ROWS_PER_STRIP, &[height]),
            long_entry(TAG_STRIP_BYTE_COUNTS, &[strip_bytes]),
            short_entry(TAG_PLANAR_CONFIGURATION, &[1]),
            short_entry(TAG_CFA_REPEAT_PATTERN_DIM, &[2, 2]),
            byte_entry(TAG_CFA_PATTERN, &[0, 1, 1, 2]),
            byte_entry(TAG_DNG_VERSION, &[1, 4, 0, 0]),
            short_entry(TAG_BLACK_LEVEL, &[100]),
            long_entry(TAG_WHITE_LEVEL, &[4000]),
            srational_entry(
                TAG_COLOR_MATRIX_1,
                &[
                    (2, 1),
                    (0, 1),
                    (0, 1),
                    (0, 1),
                    (3, 1),
                    (0, 1),
                    (0, 1),
                    (0, 1),
                    (4, 1),
                ],
            ),
            short_entry(TAG_CALIBRATION_ILLUMINANT_1, &[21]),
            rational_entry(TAG_AS_SHOT_NEUTRAL, &[(1, 2), (1, 1), (1, 4)]),
            long_entry(TAG_ACTIVE_AREA, &[0, 0, 2, 4]),
        ]
    }

    fn sample_payload(samples: &[u16]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            payload.extend_from_slice(&sample.to_le_bytes());
        }
        payload
    }

    fn replace_tag(entries: &mut Vec<TagEntry>, tag: u16, new: TagEntry) {
        entries.retain(|entry| entry.tag != tag);
        entries.push(new);
    }

    fn set_short(entries: &mut Vec<TagEntry>, tag: u16, value: u16) {
        replace_tag(entries, tag, short_entry(tag, &[value]));
    }

    fn packbits_encode(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < data.len() {
            let mut run = 1usize;
            while i + run < data.len() && data[i + run] == data[i] && run < 128 {
                run += 1;
            }
            if run >= 3 {
                out.push((257 - run) as u8);
                out.push(data[i]);
                i += run;
            } else {
                let start = i;
                let mut len = 0usize;
                while i < data.len() && len < 128 {
                    if i + 2 < data.len() && data[i] == data[i + 1] && data[i] == data[i + 2] {
                        break;
                    }
                    i += 1;
                    len += 1;
                }
                out.push((len - 1) as u8);
                out.extend_from_slice(&data[start..start + len]);
            }
        }
        out
    }

    #[test]
    fn dng_reader_reads_synthetic_fixture() {
        let width = 4u32;
        let height = 2u32;
        let samples: Vec<u16> = vec![
            0x1111, 0x1111, 0x2222, 0x3333, 0x1111, 0x1111, 0x2222, 0x3333,
        ];
        let payload = sample_payload(&samples);
        let entries = base_dng_entries(width, height, payload.len() as u32);
        let bytes = build_tiff(entries, &payload);
        let mut src = DngSource::new(Cursor::new(bytes)).expect("dng");
        {
            let meta = src.metadata();
            assert_eq!((meta.width, meta.height), (4, 2));
            assert_eq!(meta.bit_depth, 16);
            assert_eq!(meta.cfa, ColorFilter::Bayer(BayerPattern::Rggb));
            assert_eq!(meta.black_level, [100.0; 3]);
            assert_eq!(meta.white_level, 4000.0);
            assert_eq!(meta.active, Rect::new(0, 0, 4, 2));
            assert_eq!(
                meta.xyz_to_camera_1,
                [[2.0, 0.0, 0.0], [0.0, 3.0, 0.0], [0.0, 0.0, 4.0]]
            );
            assert_eq!(meta.illuminant_1, 21);
            assert_eq!(meta.illuminant_2, None);
            assert_eq!(meta.as_shot_neutral, Some([0.5, 1.0, 0.25]));
            assert_eq!(meta.as_shot_white_xy, None);
            assert_eq!(meta.orientation, 1);
        }
        let mut first = Vec::new();
        assert_eq!(src.next_rows(1, &mut first).expect("row 0"), 1);
        assert_eq!(first, samples[..4]);
        let mut rest = Vec::new();
        assert_eq!(src.next_rows(5, &mut rest).expect("row 1"), 1);
        assert_eq!(rest, samples[4..]);
        let mut eof = Vec::new();
        assert_eq!(src.next_rows(1, &mut eof).expect("eof"), 0);

        let compressed = packbits_encode(&payload);
        let mut entries = base_dng_entries(width, height, compressed.len() as u32);
        set_short(&mut entries, TAG_COMPRESSION, 32773);
        let bytes = build_tiff(entries, &compressed);
        let mut packbits = DngSource::new(Cursor::new(bytes)).expect("packbits");
        let mut rows = Vec::new();
        assert_eq!(packbits.next_rows(2, &mut rows).expect("rows"), 2);
        assert_eq!(rows, samples);
        let mut after = Vec::new();
        assert_eq!(packbits.next_rows(1, &mut after).expect("eof"), 0);
    }

    #[test]
    fn dng_reader_rejects_malformed_and_unsupported() {
        let samples: Vec<u16> = vec![100, 200, 300, 400, 500, 600, 700, 800];
        let payload = sample_payload(&samples);
        let base = || base_dng_entries(4, 2, payload.len() as u32);
        let run = |entries: Vec<TagEntry>| -> Result<(), PhotoError> {
            let bytes = build_tiff(entries, &payload);
            DngSource::new(Cursor::new(bytes)).map(|_| ())
        };

        let valid = build_tiff(base(), &payload);
        let mut bad_order = valid.clone();
        bad_order[0..2].copy_from_slice(b"XX");
        assert_eq!(
            DngSource::new(Cursor::new(bad_order)).err(),
            Some(PhotoError::RawMalformed("invalid TIFF byte order".into()))
        );
        let mut big_endian = valid.clone();
        big_endian[0..2].copy_from_slice(b"MM");
        assert_eq!(
            DngSource::new(Cursor::new(big_endian)).err(),
            Some(PhotoError::RawUnsupported("big-endian TIFF".into()))
        );
        let mut bigtiff = valid.clone();
        bigtiff[2..4].copy_from_slice(&43u16.to_le_bytes());
        assert_eq!(
            DngSource::new(Cursor::new(bigtiff)).err(),
            Some(PhotoError::RawUnsupported("BigTIFF".into()))
        );
        let mut bad_magic = valid.clone();
        bad_magic[2..4].copy_from_slice(&41u16.to_le_bytes());
        assert_eq!(
            DngSource::new(Cursor::new(bad_magic)).err(),
            Some(PhotoError::RawMalformed("invalid TIFF magic".into()))
        );
        let mut too_many = valid;
        too_many[8..10].copy_from_slice(&513u16.to_le_bytes());
        assert_eq!(
            DngSource::new(Cursor::new(too_many)).err(),
            Some(PhotoError::RawTooLarge {
                what: "IFD entries",
                limit: 512
            })
        );

        let mut entries = base();
        entries.retain(|entry| entry.tag != TAG_DNG_VERSION);
        assert_eq!(
            run(entries),
            Err(PhotoError::RawMalformed("missing DNGVersion".into()))
        );

        let mut entries = base();
        entries.push(short_entry(TAG_SAMPLE_FORMAT, &[3]));
        assert_eq!(
            run(entries),
            Err(PhotoError::RawUnsupported("floating-point samples".into()))
        );

        let mut entries = base();
        entries.push(long_entry(TAG_TILE_WIDTH, &[16]));
        assert_eq!(
            run(entries),
            Err(PhotoError::RawUnsupported("tiled DNG".into()))
        );

        let mut entries = base();
        set_short(&mut entries, TAG_COMPRESSION, 7);
        assert_eq!(
            run(entries),
            Err(PhotoError::RawUnsupported("DNG compression 7".into()))
        );

        let mut entries = base();
        set_short(&mut entries, TAG_COMPRESSION, 8);
        assert_eq!(
            run(entries),
            Err(PhotoError::RawUnsupported("DNG compression 8".into()))
        );

        let mut entries = base();
        replace_tag(
            &mut entries,
            TAG_STRIP_BYTE_COUNTS,
            long_entry(TAG_STRIP_BYTE_COUNTS, &[10_000]),
        );
        assert_eq!(run(entries), Err(PhotoError::RawTruncated));

        let mut entries = base();
        replace_tag(
            &mut entries,
            TAG_AS_SHOT_NEUTRAL,
            rational_entry(TAG_AS_SHOT_NEUTRAL, &[(1, 0), (1, 1), (1, 4)]),
        );
        assert_eq!(
            run(entries),
            Err(PhotoError::RawMalformed("zero rational denominator".into()))
        );

        let mut entries = base();
        replace_tag(
            &mut entries,
            TAG_COLOR_MATRIX_1,
            srational_entry(TAG_COLOR_MATRIX_1, &[(0, 1); 9]),
        );
        assert_eq!(
            run(entries),
            Err(PhotoError::RawMalformed("singular ColorMatrix".into()))
        );

        let mut entries = base();
        entries.retain(|entry| entry.tag != TAG_WHITE_LEVEL);
        assert_eq!(
            run(entries),
            Err(PhotoError::RawMalformed("missing WhiteLevel".into()))
        );

        let path =
            std::env::temp_dir().join(format!("mocraft-dng-oversize-{}.tmp", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("temp file");
        file.set_len(MAX_RAW_FILE_BYTES + 1).expect("sparse size");
        let result = DngSource::new(file).err();
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            result,
            Some(PhotoError::RawTooLarge {
                what: "raw file bytes",
                limit: MAX_RAW_FILE_BYTES
            })
        );
    }
}
