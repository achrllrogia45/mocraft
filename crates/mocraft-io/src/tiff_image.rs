//! Baseline little-endian TIFF import/export for [`mocraft_raster::Surface`].
//!
//! Import reads the first IFD only (subsequent IFDs are ignored) and supports 8-bit
//! grayscale, RGB, and straight-alpha RGBA pixels stored in strips with no compression
//! or PackBits compression. Every other variant is rejected with a typed [`IoError`].
//!
//! `shortcut: little-endian baseline strips only; upgrade when BigTIFF, tiling, or other compressions are needed.`

use std::borrow::Cow;
use std::collections::BTreeMap;

use mocraft_core::Color;
use mocraft_raster::Surface;

use crate::IoError;
use crate::png_image::checked_pixels;

const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;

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
const TAG_PREDICTOR: u16 = 317;
const TAG_TILE_WIDTH: u16 = 322;
const TAG_TILE_LENGTH: u16 = 323;
const TAG_TILE_OFFSETS: u16 = 324;
const TAG_TILE_BYTE_COUNTS: u16 = 325;
const TAG_EXTRA_SAMPLES: u16 = 338;
const TAG_SAMPLE_FORMAT: u16 = 339;

const COMPRESSION_NONE: u32 = 1;
const COMPRESSION_PACKBITS: u32 = 32_773;
const PHOTOMETRIC_WHITE_IS_ZERO: u32 = 0;
const PHOTOMETRIC_BLACK_IS_ZERO: u32 = 1;
const PHOTOMETRIC_RGB: u32 = 2;
const MAX_IFD_ENTRIES: u16 = 512;

fn u16_le(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_le(bytes: &[u8], at: usize) -> u32 {
    u32::from(bytes[at])
        | u32::from(bytes[at + 1]) << 8
        | u32::from(bytes[at + 2]) << 16
        | u32::from(bytes[at + 3]) << 24
}

fn read_values(bytes: &[u8], ty: u16, count: u32, value: u32) -> Result<Vec<u32>, IoError> {
    let elem = match ty {
        TYPE_SHORT => 2usize,
        TYPE_LONG => 4usize,
        _ => {
            return Err(IoError::InvalidImage(format!(
                "unsupported TIFF tag type {ty}"
            )));
        }
    };
    let n = usize::try_from(count).map_err(|_| IoError::TooLarge {
        what: "TIFF tag values",
        limit: bytes.len(),
    })?;
    let total = n.checked_mul(elem).ok_or(IoError::TooLarge {
        what: "TIFF tag values",
        limit: bytes.len(),
    })?;
    let data: &[u8] = if total <= 4 {
        &value.to_le_bytes()[..total]
    } else {
        let start = value as usize;
        let end = start.checked_add(total).ok_or(IoError::Truncated)?;
        if end > bytes.len() {
            return Err(IoError::Truncated);
        }
        &bytes[start..end]
    };
    Ok((0..n)
        .map(|i| {
            if elem == 2 {
                u32::from(u16_le(data, i * 2))
            } else {
                u32_le(data, i * 4)
            }
        })
        .collect())
}

fn read_ifd(bytes: &[u8], offset: usize) -> Result<BTreeMap<u16, Vec<u32>>, IoError> {
    let entries_at = offset.checked_add(2).ok_or(IoError::Truncated)?;
    if entries_at > bytes.len() {
        return Err(IoError::Truncated);
    }
    let count = u16_le(bytes, offset);
    if count > MAX_IFD_ENTRIES {
        return Err(IoError::TooLarge {
            what: "TIFF IFD entries",
            limit: usize::from(MAX_IFD_ENTRIES),
        });
    }
    let end = entries_at
        .checked_add(usize::from(count) * 12)
        .and_then(|at| at.checked_add(4))
        .ok_or(IoError::Truncated)?;
    if end > bytes.len() {
        return Err(IoError::Truncated);
    }

    let mut tags = BTreeMap::new();
    for i in 0..usize::from(count) {
        let at = entries_at + i * 12;
        let tag = u16_le(bytes, at);
        if matches!(
            tag,
            TAG_TILE_WIDTH | TAG_TILE_LENGTH | TAG_TILE_OFFSETS | TAG_TILE_BYTE_COUNTS
        ) {
            return Err(IoError::InvalidImage(
                "tiled TIFF is unsupported".to_owned(),
            ));
        }
        if !matches!(
            tag,
            TAG_IMAGE_WIDTH
                | TAG_IMAGE_LENGTH
                | TAG_BITS_PER_SAMPLE
                | TAG_COMPRESSION
                | TAG_PHOTOMETRIC
                | TAG_STRIP_OFFSETS
                | TAG_SAMPLES_PER_PIXEL
                | TAG_ROWS_PER_STRIP
                | TAG_STRIP_BYTE_COUNTS
                | TAG_PLANAR_CONFIGURATION
                | TAG_PREDICTOR
                | TAG_EXTRA_SAMPLES
                | TAG_SAMPLE_FORMAT
        ) {
            continue;
        }
        let values = read_values(
            bytes,
            u16_le(bytes, at + 2),
            u32_le(bytes, at + 4),
            u32_le(bytes, at + 8),
        )?;
        if tags.insert(tag, values).is_some() {
            return Err(IoError::InvalidImage(format!("duplicate TIFF tag {tag}")));
        }
    }
    Ok(tags)
}

fn one(tags: &BTreeMap<u16, Vec<u32>>, tag: u16) -> Result<Option<u32>, IoError> {
    match tags.get(&tag) {
        None => Ok(None),
        Some(values) if values.len() == 1 => Ok(Some(values[0])),
        Some(_) => Err(IoError::InvalidImage(format!(
            "unexpected value count for TIFF tag {tag}"
        ))),
    }
}

fn decode_packbits(input: &[u8], expected: usize) -> Result<Vec<u8>, IoError> {
    let mut out = Vec::with_capacity(expected);
    let mut i = 0;
    while i < input.len() {
        let header = input[i] as i8;
        i += 1;
        if header >= 0 {
            let n = usize::from(header as u8) + 1;
            let end = i.checked_add(n).ok_or(IoError::Truncated)?;
            if end > input.len() {
                return Err(IoError::Truncated);
            }
            if out.len() + n > expected {
                return Err(IoError::InvalidImage(
                    "PackBits data exceeds strip size".to_owned(),
                ));
            }
            out.extend_from_slice(&input[i..end]);
            i = end;
        } else if header != -128 {
            if i >= input.len() {
                return Err(IoError::Truncated);
            }
            let n = (1 - i32::from(header)) as usize;
            if out.len() + n > expected {
                return Err(IoError::InvalidImage(
                    "PackBits data exceeds strip size".to_owned(),
                ));
            }
            out.resize(out.len() + n, input[i]);
            i += 1;
        }
    }
    if out.len() != expected {
        return Err(IoError::Truncated);
    }
    Ok(out)
}

/// Import the first IFD of a baseline 8-bit little-endian TIFF into an RGBA8 surface.
///
/// Grayscale samples become opaque gray, RGB becomes opaque RGB, and RGBA is interpreted
/// as straight (unassociated) alpha. Subsequent IFDs, if any, are ignored.
pub fn import_tiff(bytes: &[u8]) -> Result<Surface, IoError> {
    if bytes.len() < 8 {
        return Err(IoError::Truncated);
    }
    if &bytes[0..2] != b"II" || u16_le(bytes, 2) != 42 {
        // Version 43 is BigTIFF, also rejected here.
        return Err(IoError::BadHeader);
    }
    let first_ifd = u32_le(bytes, 4) as usize;
    if first_ifd < 8 {
        return Err(IoError::BadHeader);
    }
    let tags = read_ifd(bytes, first_ifd)?;

    let width = one(&tags, TAG_IMAGE_WIDTH)?
        .ok_or_else(|| IoError::InvalidImage("missing ImageWidth".to_owned()))?;
    let height = one(&tags, TAG_IMAGE_LENGTH)?
        .ok_or_else(|| IoError::InvalidImage("missing ImageLength".to_owned()))?;
    let pixels = checked_pixels(width, height)?;

    let photometric = one(&tags, TAG_PHOTOMETRIC)?
        .ok_or_else(|| IoError::InvalidImage("missing PhotometricInterpretation".to_owned()))?;
    let spp = one(&tags, TAG_SAMPLES_PER_PIXEL)?.unwrap_or(1);
    let channels = match (photometric, spp) {
        (PHOTOMETRIC_WHITE_IS_ZERO | PHOTOMETRIC_BLACK_IS_ZERO, 1) => 1usize,
        (PHOTOMETRIC_RGB, 3 | 4) => spp as usize,
        (PHOTOMETRIC_WHITE_IS_ZERO | PHOTOMETRIC_BLACK_IS_ZERO | PHOTOMETRIC_RGB, _) => {
            return Err(IoError::InvalidImage(
                "unsupported SamplesPerPixel for this photometric interpretation".to_owned(),
            ));
        }
        _ => {
            return Err(IoError::UnsupportedColorSpace(format!(
                "TIFF {photometric}"
            )));
        }
    };

    let bits = tags
        .get(&TAG_BITS_PER_SAMPLE)
        .ok_or_else(|| IoError::InvalidImage("missing BitsPerSample".to_owned()))?;
    if bits.is_empty()
        || !(bits.len() == 1 || bits.len() == channels)
        || !bits.iter().all(|&b| b == 8)
    {
        return Err(IoError::InvalidImage(
            "unsupported BitsPerSample; only 8-bit samples are supported".to_owned(),
        ));
    }
    if let Some(formats) = tags.get(&TAG_SAMPLE_FORMAT) {
        if formats.is_empty()
            || !(formats.len() == 1 || formats.len() == channels)
            || !formats.iter().all(|&f| f == 1)
        {
            return Err(IoError::InvalidImage(
                "unsupported SampleFormat; only unsigned integer samples are supported".to_owned(),
            ));
        }
    }

    let compression = one(&tags, TAG_COMPRESSION)?.unwrap_or(COMPRESSION_NONE);
    if compression != COMPRESSION_NONE && compression != COMPRESSION_PACKBITS {
        return Err(IoError::InvalidImage(format!(
            "unsupported TIFF compression {compression}"
        )));
    }
    if one(&tags, TAG_PLANAR_CONFIGURATION)?.unwrap_or(1) != 1 {
        return Err(IoError::InvalidImage(
            "unsupported PlanarConfiguration; only chunky layout is supported".to_owned(),
        ));
    }
    if one(&tags, TAG_PREDICTOR)?.unwrap_or(1) != 1 {
        return Err(IoError::InvalidImage(
            "unsupported TIFF Predictor".to_owned(),
        ));
    }
    if channels == 4 {
        if let Some(extra) = tags.get(&TAG_EXTRA_SAMPLES) {
            if extra.len() != 1 || !matches!(extra[0], 0 | 2) {
                return Err(IoError::InvalidImage(
                    "unsupported ExtraSamples; only unassociated or unspecified alpha is supported"
                        .to_owned(),
                ));
            }
        }
    }

    let rows_per_strip = one(&tags, TAG_ROWS_PER_STRIP)?.unwrap_or(1).min(height);
    if rows_per_strip == 0 {
        return Err(IoError::InvalidImage(
            "RowsPerStrip must be nonzero".to_owned(),
        ));
    }
    let strip_count = height.div_ceil(rows_per_strip) as usize;
    // StripOffsets and StripByteCounts together need at least 8 bytes per strip.
    if strip_count
        .checked_mul(8)
        .is_none_or(|min_bytes| min_bytes > bytes.len())
    {
        return Err(IoError::Truncated);
    }
    let offsets = tags
        .get(&TAG_STRIP_OFFSETS)
        .ok_or_else(|| IoError::InvalidImage("missing StripOffsets".to_owned()))?;
    let byte_counts = tags
        .get(&TAG_STRIP_BYTE_COUNTS)
        .ok_or_else(|| IoError::InvalidImage("missing StripByteCounts".to_owned()))?;
    if offsets.len() != strip_count || byte_counts.len() != strip_count {
        return Err(IoError::InvalidImage(
            "strip count does not match image geometry".to_owned(),
        ));
    }
    let row_bytes = (width as usize)
        .checked_mul(channels)
        .ok_or(IoError::TooLarge {
            what: "TIFF row bytes",
            limit: pixels * 4,
        })?;
    let mut strip_sizes = Vec::with_capacity(strip_count);
    for s in 0..strip_count {
        let start = offsets[s] as usize;
        let size = byte_counts[s] as usize;
        let end = start.checked_add(size).ok_or(IoError::Truncated)?;
        if end > bytes.len() {
            return Err(IoError::Truncated);
        }
        let rows = (height as usize - s * rows_per_strip as usize).min(rows_per_strip as usize);
        let expected = rows.checked_mul(row_bytes).ok_or(IoError::TooLarge {
            what: "TIFF strip bytes",
            limit: pixels * 4,
        })?;
        if compression == COMPRESSION_NONE && size < expected {
            return Err(IoError::Truncated);
        }
        strip_sizes.push((start, size, expected));
    }

    let mut rgba = vec![0u8; pixels * 4];
    for (s, &(start, size, expected)) in strip_sizes.iter().enumerate() {
        let stored = &bytes[start..start + size];
        let strip: Cow<'_, [u8]> = match compression {
            COMPRESSION_NONE => Cow::Borrowed(&stored[..expected]),
            _ => Cow::Owned(decode_packbits(stored, expected)?),
        };
        let first_row = s * rows_per_strip as usize;
        let rows = expected / row_bytes;
        for row in 0..rows {
            let src = &strip[row * row_bytes..(row + 1) * row_bytes];
            let dst = (first_row + row) * width as usize * 4;
            for x in 0..width as usize {
                let pixel = match channels {
                    1 => {
                        let v = if photometric == PHOTOMETRIC_WHITE_IS_ZERO {
                            255 - src[x]
                        } else {
                            src[x]
                        };
                        [v, v, v, 255]
                    }
                    3 => [src[x * 3], src[x * 3 + 1], src[x * 3 + 2], 255],
                    _ => [src[x * 4], src[x * 4 + 1], src[x * 4 + 2], src[x * 4 + 3]],
                };
                rgba[dst + x * 4..dst + x * 4 + 4].copy_from_slice(&pixel);
            }
        }
    }
    Surface::from_rgba(width, height, &rgba).ok_or(IoError::Truncated)
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_entry(out: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32) {
    put_u16(out, tag);
    put_u16(out, ty);
    put_u32(out, count);
    put_u32(out, value);
}

/// Export a surface as a baseline 8-bit RGBA TIFF with one uncompressed strip.
///
/// Dimensions are validated against the pixel budget before allocating the output.
pub fn export_tiff(surface: &Surface) -> Result<Vec<u8>, IoError> {
    let (width, height) = (surface.width(), surface.height());
    let pixels = checked_pixels(width, height)?;
    let rgba = surface.to_rgba();

    const ENTRY_COUNT: u16 = 11;
    const BITS_OFFSET: u32 = 8 + 2 + 12 * 11 + 4;
    const DATA_OFFSET: u32 = BITS_OFFSET + 8;
    let byte_count = u32::try_from(rgba.len()).map_err(|_| IoError::TooLarge {
        what: "TIFF pixel data",
        limit: pixels * 4,
    })?;

    let mut out = Vec::with_capacity(DATA_OFFSET as usize + rgba.len());
    out.extend_from_slice(b"II");
    put_u16(&mut out, 42);
    put_u32(&mut out, 8);
    put_u16(&mut out, ENTRY_COUNT);
    put_entry(&mut out, TAG_IMAGE_WIDTH, TYPE_LONG, 1, width);
    put_entry(&mut out, TAG_IMAGE_LENGTH, TYPE_LONG, 1, height);
    put_entry(&mut out, TAG_BITS_PER_SAMPLE, TYPE_SHORT, 4, BITS_OFFSET);
    put_entry(&mut out, TAG_COMPRESSION, TYPE_SHORT, 1, COMPRESSION_NONE);
    put_entry(&mut out, TAG_PHOTOMETRIC, TYPE_SHORT, 1, PHOTOMETRIC_RGB);
    put_entry(&mut out, TAG_STRIP_OFFSETS, TYPE_LONG, 1, DATA_OFFSET);
    put_entry(&mut out, TAG_SAMPLES_PER_PIXEL, TYPE_SHORT, 1, 4);
    put_entry(&mut out, TAG_ROWS_PER_STRIP, TYPE_LONG, 1, height);
    put_entry(&mut out, TAG_STRIP_BYTE_COUNTS, TYPE_LONG, 1, byte_count);
    put_entry(&mut out, TAG_PLANAR_CONFIGURATION, TYPE_SHORT, 1, 1);
    put_entry(&mut out, TAG_EXTRA_SAMPLES, TYPE_SHORT, 1, 2);
    put_u32(&mut out, 0);
    for _ in 0..4 {
        put_u16(&mut out, 8);
    }
    out.extend_from_slice(&rgba);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::png_image::MAX_PIXELS;

    fn all_pixels(surface: &Surface) -> Vec<Color> {
        (0..surface.height() as i32)
            .flat_map(|y| (0..surface.width() as i32).map(move |x| surface.get(x, y).unwrap()))
            .collect()
    }

    fn put_u16_to(out: &mut Vec<u8>, value: u16) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn put_u32_to(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    /// Build a little-endian TIFF from raw tags and strips, independent of `export_tiff`.
    fn fixture(tags: &[(u16, u16, &[u32])], strips: &[&[u8]]) -> Vec<u8> {
        let mut entries: Vec<(u16, u16, Vec<u32>)> = tags
            .iter()
            .map(|&(tag, ty, values)| (tag, ty, values.to_vec()))
            .collect();
        let has_offsets = entries.iter().any(|(tag, ..)| *tag == TAG_STRIP_OFFSETS);
        let has_counts = entries
            .iter()
            .any(|(tag, ..)| *tag == TAG_STRIP_BYTE_COUNTS);
        assert_eq!(has_offsets, has_counts);
        if !has_offsets {
            entries.push((TAG_STRIP_OFFSETS, TYPE_LONG, vec![0; strips.len()]));
            entries.push((TAG_STRIP_BYTE_COUNTS, TYPE_LONG, vec![0; strips.len()]));
        }
        entries.sort_by_key(|(tag, ..)| *tag);
        let count = entries.len();
        let ifd_end = 8 + 2 + 12 * count + 4;
        let elem_size = |ty: u16| if ty == TYPE_SHORT { 2 } else { 4 };
        let extra_len: u32 = entries
            .iter()
            .map(|(_, ty, values)| (values.len() * elem_size(*ty)) as u32)
            .filter(|&size| size > 4)
            .sum();
        let mut offsets = Vec::new();
        let mut byte_counts = Vec::new();
        let mut cursor = ifd_end as u32 + extra_len;
        for strip in strips {
            offsets.push(cursor);
            byte_counts.push(strip.len() as u32);
            cursor += strip.len() as u32;
        }
        for (tag, .., values) in &mut entries {
            match *tag {
                TAG_STRIP_OFFSETS => *values = offsets.clone(),
                TAG_STRIP_BYTE_COUNTS => *values = byte_counts.clone(),
                _ => {}
            }
        }

        let mut extra = Vec::new();
        let mut out = Vec::new();
        out.extend_from_slice(b"II");
        put_u16_to(&mut out, 42);
        put_u32_to(&mut out, 8);
        put_u16_to(&mut out, count as u16);
        let mut extra_offset = 0u32;
        for (tag, ty, values) in &entries {
            let elem = elem_size(*ty);
            let size = values.len() * elem;
            let value = if size > 4 {
                let offset = ifd_end as u32 + extra_offset;
                extra_offset += size as u32;
                for &v in values {
                    if elem == 2 {
                        put_u16_to(&mut extra, v as u16);
                    } else {
                        put_u32_to(&mut extra, v);
                    }
                }
                offset
            } else {
                let mut field = [0u8; 4];
                for (i, &v) in values.iter().enumerate() {
                    let bytes = if elem == 2 {
                        (v as u16).to_le_bytes().to_vec()
                    } else {
                        v.to_le_bytes().to_vec()
                    };
                    field[i * elem..(i + 1) * elem].copy_from_slice(&bytes);
                }
                u32::from_le_bytes(field)
            };
            put_u16_to(&mut out, *tag);
            put_u16_to(&mut out, *ty);
            put_u32_to(&mut out, values.len() as u32);
            put_u32_to(&mut out, value);
        }
        put_u32_to(&mut out, 0); // no next IFD
        assert_eq!(out.len(), ifd_end);
        assert_eq!(extra.len() as u32, extra_offset);
        out.extend_from_slice(&extra);
        for strip in strips {
            out.extend_from_slice(strip);
        }
        out
    }

    #[test]
    fn export_import_round_trip_preserves_exact_pixels() {
        let mut surface = Surface::new(3, 2);
        let colors = [
            Color::rgba(0, 1, 2, 0),
            Color::rgba(255, 128, 64, 1),
            Color::rgba(12, 34, 56, 127),
            Color::rgba(240, 240, 240, 254),
            Color::WHITE,
            Color::rgba(5, 6, 7, 200),
        ];
        for (i, color) in colors.iter().enumerate() {
            surface.set((i % 3) as i32, (i / 3) as i32, *color);
        }
        let decoded = import_tiff(&export_tiff(&surface).expect("export")).expect("import");
        assert_eq!(decoded, surface);
        assert_eq!(all_pixels(&decoded), colors);
    }

    #[test]
    fn import_8bit_grayscale_strips() {
        // WhiteIsZero (photometric 0), two 2x1 strips.
        let bytes = fixture(
            &[
                (TAG_IMAGE_WIDTH, TYPE_SHORT, &[2]),
                (TAG_IMAGE_LENGTH, TYPE_SHORT, &[2]),
                (TAG_BITS_PER_SAMPLE, TYPE_SHORT, &[8]),
                (TAG_PHOTOMETRIC, TYPE_SHORT, &[0]),
                (TAG_ROWS_PER_STRIP, TYPE_SHORT, &[1]),
                (TAG_STRIP_OFFSETS, TYPE_LONG, &[0, 0]),
                (TAG_STRIP_BYTE_COUNTS, TYPE_LONG, &[0, 0]),
            ],
            &[&[0, 255], &[128, 64]],
        );
        let surface = import_tiff(&bytes).expect("import");
        assert_eq!(
            all_pixels(&surface),
            vec![
                Color::rgba(255, 255, 255, 255),
                Color::rgb(0, 0, 0),
                Color::rgba(127, 127, 127, 255),
                Color::rgba(191, 191, 191, 255),
            ]
        );
    }

    #[test]
    fn import_8bit_rgb_strips() {
        let bytes = fixture(
            &[
                (TAG_IMAGE_WIDTH, TYPE_SHORT, &[2]),
                (TAG_IMAGE_LENGTH, TYPE_SHORT, &[2]),
                (TAG_BITS_PER_SAMPLE, TYPE_SHORT, &[8, 8, 8]),
                (TAG_PHOTOMETRIC, TYPE_SHORT, &[2]),
                (TAG_SAMPLES_PER_PIXEL, TYPE_SHORT, &[3]),
                (TAG_ROWS_PER_STRIP, TYPE_LONG, &[1]),
            ],
            &[&[10, 20, 30, 40, 50, 60], &[70, 80, 90, 100, 110, 120]],
        );
        let surface = import_tiff(&bytes).expect("import");
        assert_eq!(
            all_pixels(&surface),
            vec![
                Color::rgb(10, 20, 30),
                Color::rgb(40, 50, 60),
                Color::rgb(70, 80, 90),
                Color::rgb(100, 110, 120),
            ]
        );
    }

    #[test]
    fn import_8bit_rgba_strips_with_unassociated_alpha() {
        for extra in [0, 2] {
            let bytes = fixture(
                &[
                    (TAG_IMAGE_WIDTH, TYPE_SHORT, &[1]),
                    (TAG_IMAGE_LENGTH, TYPE_SHORT, &[2]),
                    (TAG_BITS_PER_SAMPLE, TYPE_SHORT, &[8]),
                    (TAG_PHOTOMETRIC, TYPE_SHORT, &[2]),
                    (TAG_SAMPLES_PER_PIXEL, TYPE_SHORT, &[4]),
                    (TAG_ROWS_PER_STRIP, TYPE_SHORT, &[1]),
                    (TAG_EXTRA_SAMPLES, TYPE_SHORT, &[extra]),
                    (TAG_SAMPLE_FORMAT, TYPE_SHORT, &[1]),
                ],
                &[&[1, 2, 3, 0], &[4, 5, 6, 128]],
            );
            let surface = import_tiff(&bytes).expect("import");
            assert_eq!(
                all_pixels(&surface),
                vec![Color::rgba(1, 2, 3, 0), Color::rgba(4, 5, 6, 128)]
            );
        }
    }

    #[test]
    fn import_packbits_compressed_strip() {
        // Literal run of 3 bytes, repeat of 3, no-op, literal of 6 bytes.
        let compressed: &[u8] = &[2, 10, 20, 30, 254, 40, 128, 5, 50, 60, 70, 80, 90, 100];
        let bytes = fixture(
            &[
                (TAG_IMAGE_WIDTH, TYPE_SHORT, &[2]),
                (TAG_IMAGE_LENGTH, TYPE_SHORT, &[2]),
                (TAG_BITS_PER_SAMPLE, TYPE_SHORT, &[8]),
                (TAG_COMPRESSION, TYPE_SHORT, &[COMPRESSION_PACKBITS as u32]),
                (TAG_PHOTOMETRIC, TYPE_SHORT, &[2]),
                (TAG_SAMPLES_PER_PIXEL, TYPE_SHORT, &[3]),
                (TAG_ROWS_PER_STRIP, TYPE_SHORT, &[2]),
            ],
            &[compressed],
        );
        let surface = import_tiff(&bytes).expect("import");
        assert_eq!(
            all_pixels(&surface),
            vec![
                Color::rgb(10, 20, 30),
                Color::rgb(40, 40, 40),
                Color::rgb(50, 60, 70),
                Color::rgb(80, 90, 100),
            ]
        );
    }

    #[test]
    fn packbits_rejects_unbounded_expansion() {
        assert!(decode_packbits(&[0], 0).is_err());
        assert!(decode_packbits(&[0xff, 7], 2).is_err());
        assert!(decode_packbits(&[0], 2).is_err());
    }

    #[test]
    fn truncation_and_strip_overrun_are_rejected() {
        let valid = export_tiff(&Surface::new(2, 2)).expect("export");
        assert_eq!(import_tiff(&[]), Err(IoError::Truncated));
        assert_eq!(
            import_tiff(&valid[..valid.len() - 1]),
            Err(IoError::Truncated)
        );
        let mut short_count = valid.clone();
        // StripByteCounts is the 9th entry: 8 + 2 + 8*12 + 8 = 114.
        short_count[114..118].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(import_tiff(&short_count), Err(IoError::Truncated));
    }

    #[test]
    fn unsupported_compression_and_bit_depths_are_rejected() {
        let mut base = export_tiff(&Surface::new(1, 1)).expect("export");
        // Compression is the 4th entry: 8 + 2 + 3*12 + 8 = 54.
        base[54..56].copy_from_slice(&5u16.to_le_bytes());
        assert!(matches!(import_tiff(&base), Err(IoError::InvalidImage(_))));

        let sixteen_bit = fixture(
            &[
                (TAG_IMAGE_WIDTH, TYPE_SHORT, &[1]),
                (TAG_IMAGE_LENGTH, TYPE_SHORT, &[1]),
                (TAG_BITS_PER_SAMPLE, TYPE_SHORT, &[16]),
                (TAG_PHOTOMETRIC, TYPE_SHORT, &[1]),
            ],
            &[&[0, 1]],
        );
        assert!(matches!(
            import_tiff(&sixteen_bit),
            Err(IoError::InvalidImage(_))
        ));

        let float_sample = fixture(
            &[
                (TAG_IMAGE_WIDTH, TYPE_SHORT, &[1]),
                (TAG_IMAGE_LENGTH, TYPE_SHORT, &[1]),
                (TAG_BITS_PER_SAMPLE, TYPE_SHORT, &[8]),
                (TAG_PHOTOMETRIC, TYPE_SHORT, &[1]),
                (TAG_SAMPLE_FORMAT, TYPE_SHORT, &[3]),
            ],
            &[&[0]],
        );
        assert!(matches!(
            import_tiff(&float_sample),
            Err(IoError::InvalidImage(_))
        ));
    }

    #[test]
    fn palette_cmyk_tiled_bigendian_and_bigtiff_are_rejected() {
        for photometric in [3, 5] {
            let bytes = fixture(
                &[
                    (TAG_IMAGE_WIDTH, TYPE_SHORT, &[1]),
                    (TAG_IMAGE_LENGTH, TYPE_SHORT, &[1]),
                    (TAG_BITS_PER_SAMPLE, TYPE_SHORT, &[8]),
                    (TAG_PHOTOMETRIC, TYPE_SHORT, &[photometric]),
                    (TAG_SAMPLES_PER_PIXEL, TYPE_SHORT, &[photometric - 2]),
                ],
                &[&[0; 4]],
            );
            assert!(matches!(
                import_tiff(&bytes),
                Err(IoError::UnsupportedColorSpace(_))
            ));
        }
        let tiled = fixture(
            &[
                (TAG_IMAGE_WIDTH, TYPE_SHORT, &[1]),
                (TAG_IMAGE_LENGTH, TYPE_SHORT, &[1]),
                (TAG_TILE_WIDTH, TYPE_SHORT, &[1]),
            ],
            &[&[0]],
        );
        assert!(matches!(import_tiff(&tiled), Err(IoError::InvalidImage(_))));
        assert_eq!(
            import_tiff(b"MM\x00\x2a\x00\x00\x00\x08"),
            Err(IoError::BadHeader)
        );
        assert_eq!(
            import_tiff(b"II\x00\x2b\x00\x00\x00\x08"),
            Err(IoError::BadHeader)
        );
    }

    #[test]
    fn associated_alpha_is_rejected() {
        let bytes = fixture(
            &[
                (TAG_IMAGE_WIDTH, TYPE_SHORT, &[1]),
                (TAG_IMAGE_LENGTH, TYPE_SHORT, &[1]),
                (TAG_BITS_PER_SAMPLE, TYPE_SHORT, &[8]),
                (TAG_PHOTOMETRIC, TYPE_SHORT, &[2]),
                (TAG_SAMPLES_PER_PIXEL, TYPE_SHORT, &[4]),
                (TAG_EXTRA_SAMPLES, TYPE_SHORT, &[1]),
            ],
            &[&[1, 2, 3, 4]],
        );
        assert!(matches!(import_tiff(&bytes), Err(IoError::InvalidImage(_))));
    }

    #[test]
    fn invalid_dimensions_are_rejected_before_allocation() {
        for (width, height) in [(0, 1), (1, 0), (u32::MAX, u32::MAX), (100_000, 100_000)] {
            let bytes = fixture(
                &[
                    (TAG_IMAGE_WIDTH, TYPE_LONG, &[width]),
                    (TAG_IMAGE_LENGTH, TYPE_LONG, &[height]),
                    (TAG_BITS_PER_SAMPLE, TYPE_SHORT, &[8]),
                    (TAG_PHOTOMETRIC, TYPE_SHORT, &[1]),
                ],
                &[&[]],
            );
            assert_eq!(
                import_tiff(&bytes),
                Err(IoError::InvalidDimensions(width, height))
            );
            assert_eq!(
                checked_pixels(width, height),
                Err(IoError::InvalidDimensions(width, height))
            );
        }
    }

    #[test]
    fn absurd_ifd_counts_are_rejected() {
        let mut bytes = export_tiff(&Surface::new(1, 1)).expect("export");
        // First entry (ImageWidth) count field: 8 + 2 + 4 = 14.
        bytes[14..18].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            import_tiff(&bytes),
            Err(IoError::TooLarge { .. } | IoError::Truncated)
        ));
        // IFD entry count field at offset 8.
        bytes[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(
            import_tiff(&bytes),
            Err(IoError::TooLarge {
                what: "TIFF IFD entries",
                limit: MAX_IFD_ENTRIES as usize
            })
        );
    }
}
