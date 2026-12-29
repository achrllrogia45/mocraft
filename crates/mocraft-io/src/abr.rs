//! Clean-room ABR brush-pack import.
//!
//! Supports the sectioned ABR layouts (version 6 and 10, subversion 1 or 2)
//! whose `samp` section holds sampled brush tips. Each sampled entry becomes
//! one [`AbrBrush`] with an 8-bit row-major coverage mask. Raw and PackBits
//! (compression 1) rows are decoded; PackBits rows that overshoot or undershoot
//! the row width are clipped and zero-padded, matching how encoders produce
//! them.
//!
//! The `name` is the sample identifier stored in the `samp` entry; preset
//! display names live in the descriptor section, which this reader skips.
//! Computed-only packs (no `samp` entries) import as an empty brush list.
//! Legacy flat layouts (versions 1 and 2) and 16-bit samples are rejected with
//! typed [`IoError`]s.
//!
//! `shortcut: 8-bit samples only and descriptor names are not resolved; upgrade when presets need preset names or 16-bit tips.`

use crate::IoError;

/// Largest accepted number of sampled brushes in one pack.
const MAX_BRUSHES: usize = 1024;
/// Largest accepted brush side length in pixels.
const MAX_BRUSH_SIDE: u32 = 4096;
/// Largest accepted total decoded coverage across one pack.
const MAX_COVERAGE_BYTES: usize = 256 * 1024 * 1024;
/// Largest accepted ABR input size in bytes.
const MAX_ABR_BYTES: usize = 64 * 1024 * 1024;
const SECTION_HEADER_LEN: usize = 12;

/// Result of importing an ABR brush pack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbrPack {
    pub brushes: Vec<AbrBrush>,
}

/// A sampled brush tip as an 8-bit coverage mask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbrBrush {
    /// Sample identifier from the `samp` entry.
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// `width * height` coverage bytes, `0..=255`, row-major.
    pub coverage: Vec<u8>,
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], IoError> {
        let end = self.pos.checked_add(len).ok_or(IoError::Truncated)?;
        if end > self.data.len() {
            return Err(IoError::Truncated);
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn skip(&mut self, len: usize) -> Result<(), IoError> {
        self.read_bytes(len).map(|_| ())
    }

    fn read_u8(&mut self) -> Result<u8, IoError> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, IoError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, IoError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, IoError> {
        Ok(self.read_u32()? as i32)
    }
}

/// Import sampled brush tips from an ABR brush pack.
pub fn import_abr(bytes: &[u8]) -> Result<AbrPack, IoError> {
    if bytes.len() > MAX_ABR_BYTES {
        return Err(IoError::TooLarge {
            what: "ABR file",
            limit: MAX_ABR_BYTES,
        });
    }
    let mut cursor = Cursor::new(bytes);
    if cursor.read_bytes(4)? != b"8BPS" {
        return Err(IoError::BadHeader);
    }
    let version = cursor.read_u16()?;
    if version != 6 && version != 10 {
        return Err(IoError::BadHeader);
    }
    let subversion = cursor.read_u16()?;
    let header_skip = match subversion {
        1 => 10,
        2 => 264,
        _ => return Err(IoError::BadHeader),
    };

    let mut pack = AbrPack {
        brushes: Vec::new(),
    };
    let mut total_coverage = 0usize;

    while cursor.remaining() >= SECTION_HEADER_LEN {
        if cursor.read_bytes(4)? != b"8BIM" {
            return Err(IoError::BadHeader);
        }
        let key = cursor.read_bytes(4)?;
        let len = cursor.read_u32()? as usize;
        if len > cursor.remaining() {
            return Err(IoError::Truncated);
        }
        let payload = cursor.read_bytes(len)?;
        if key == b"samp" {
            parse_samp(payload, header_skip, &mut pack, &mut total_coverage)?;
        }
        // Sections may be padded to a four-byte boundary.
        let pad = (4 - cursor.pos % 4) % 4;
        if pad > 0
            && cursor.remaining() >= pad
            && bytes[cursor.pos..cursor.pos + pad].iter().all(|&b| b == 0)
        {
            cursor.skip(pad)?;
        }
    }
    let rest = cursor.remaining();
    if rest > 0 {
        let tail = cursor.read_bytes(rest)?;
        if rest >= SECTION_HEADER_LEN || tail.iter().any(|&b| b != 0) {
            return Err(IoError::Truncated);
        }
    }
    Ok(pack)
}

fn parse_samp(
    payload: &[u8],
    header_skip: usize,
    pack: &mut AbrPack,
    total_coverage: &mut usize,
) -> Result<(), IoError> {
    let mut cursor = Cursor::new(payload);
    // Remaining bytes shorter than a length prefix are padding.
    while cursor.remaining() >= 4 {
        let entry_len = cursor.read_u32()? as usize;
        if entry_len == 0 {
            continue;
        }
        if entry_len > cursor.remaining() {
            return Err(IoError::Truncated);
        }
        if pack.brushes.len() >= MAX_BRUSHES {
            return Err(IoError::TooLarge {
                what: "brush count",
                limit: MAX_BRUSHES,
            });
        }
        let entry = cursor.read_bytes(entry_len)?;
        let brush = parse_sample(entry, header_skip, pack.brushes.len(), total_coverage)?;
        pack.brushes.push(brush);
    }
    Ok(())
}

fn parse_sample(
    entry: &[u8],
    header_skip: usize,
    brush_index: usize,
    total_coverage: &mut usize,
) -> Result<AbrBrush, IoError> {
    let mut cursor = Cursor::new(entry);
    let name_len = cursor.read_u8()? as usize;
    let name_bytes = cursor.read_bytes(name_len)?;
    let name = std::str::from_utf8(name_bytes)
        .map_err(|_| IoError::InvalidImage("brush name is not UTF-8".to_string()))?
        .trim_end_matches('\0')
        .to_string();
    cursor.skip(header_skip)?;

    let top = cursor.read_i32()?;
    let left = cursor.read_i32()?;
    let bottom = cursor.read_i32()?;
    let right = cursor.read_i32()?;
    let depth = cursor.read_u16()?;
    let compression = cursor.read_u8()?;

    let width = i64::from(right) - i64::from(left);
    let height = i64::from(bottom) - i64::from(top);
    if width <= 0 || height <= 0 {
        return Err(IoError::InvalidImage(format!(
            "brush {brush_index} has empty bounds"
        )));
    }
    let width = u32::try_from(width)
        .map_err(|_| IoError::InvalidImage("brush width out of range".to_string()))?;
    let height = u32::try_from(height)
        .map_err(|_| IoError::InvalidImage("brush height out of range".to_string()))?;
    if width > MAX_BRUSH_SIDE || height > MAX_BRUSH_SIDE {
        return Err(IoError::TooLarge {
            what: "brush side",
            limit: MAX_BRUSH_SIDE as usize,
        });
    }
    if depth != 8 {
        return Err(IoError::InvalidImage(format!(
            "unsupported sample depth {depth}"
        )));
    }
    charge_coverage(total_coverage, width as usize * height as usize)?;

    let coverage = match compression {
        0 => {
            let data = cursor.read_bytes(width as usize * height as usize)?;
            data.to_vec()
        }
        1 => decode_packbits(&mut cursor, width, height)?,
        other => {
            return Err(IoError::InvalidImage(format!(
                "unsupported compression {other}"
            )));
        }
    };
    Ok(AbrBrush {
        name,
        width,
        height,
        coverage,
    })
}

fn charge_coverage(total: &mut usize, pixels: usize) -> Result<(), IoError> {
    let next = total
        .checked_add(pixels)
        .filter(|&sum| sum <= MAX_COVERAGE_BYTES)
        .ok_or(IoError::TooLarge {
            what: "total coverage",
            limit: MAX_COVERAGE_BYTES,
        })?;
    *total = next;
    Ok(())
}

fn decode_packbits(cursor: &mut Cursor<'_>, width: u32, height: u32) -> Result<Vec<u8>, IoError> {
    let row_len = width as usize;
    let mut row_sizes = Vec::with_capacity(height as usize);
    for _ in 0..height {
        row_sizes.push(cursor.read_u16()? as usize);
    }
    let mut coverage = vec![0u8; row_len * height as usize];
    for (row, compressed_len) in row_sizes.into_iter().enumerate() {
        let compressed = cursor.read_bytes(compressed_len)?;
        decode_packbits_row(
            compressed,
            &mut coverage[row * row_len..(row + 1) * row_len],
        );
    }
    Ok(coverage)
}

fn decode_packbits_row(compressed: &[u8], out: &mut [u8]) {
    let mut src = 0;
    let mut dst = 0;
    while src < compressed.len() && dst < out.len() {
        let header = compressed[src];
        src += 1;
        match header {
            0..=127 => {
                let count = usize::from(header) + 1;
                let copy = count.min(out.len() - dst).min(compressed.len() - src);
                out[dst..dst + copy].copy_from_slice(&compressed[src..src + copy]);
                dst += copy;
                src += count.min(compressed.len() - src);
            }
            129..=255 => {
                if src >= compressed.len() {
                    break;
                }
                let value = compressed[src];
                src += 1;
                let count = 257 - usize::from(header);
                let fill = count.min(out.len() - dst);
                out[dst..dst + fill].fill(value);
                dst += fill;
            }
            _ => {} // 128 is a no-op
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(version: u16, subversion: u16) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"8BPS");
        out.extend_from_slice(&version.to_be_bytes());
        out.extend_from_slice(&subversion.to_be_bytes());
        out
    }

    fn section(key: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"8BIM");
        out.extend_from_slice(key);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        out
    }

    fn sample_entry(
        name: &str,
        bounds: [i32; 4],
        depth: u16,
        compression: u8,
        image_data: &[u8],
        skip: usize,
    ) -> Vec<u8> {
        let mut entry = Vec::new();
        entry.push(name.len() as u8);
        entry.extend_from_slice(name.as_bytes());
        entry.resize(entry.len() + skip, 0);
        for value in bounds {
            entry.extend_from_slice(&value.to_be_bytes());
        }
        entry.extend_from_slice(&depth.to_be_bytes());
        entry.push(compression);
        entry.extend_from_slice(image_data);
        let mut out = Vec::new();
        out.extend_from_slice(&(entry.len() as u32).to_be_bytes());
        out.extend_from_slice(&entry);
        out
    }

    fn sampled_entry(
        name: &str,
        width: u32,
        height: u32,
        depth: u16,
        compression: u8,
        image_data: &[u8],
    ) -> Vec<u8> {
        sample_entry(
            name,
            [0, 0, height as i32, width as i32],
            depth,
            compression,
            image_data,
            264,
        )
    }

    fn packbits_literal(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in bytes.chunks(128) {
            out.push((chunk.len() - 1) as u8);
            out.extend_from_slice(chunk);
        }
        out
    }

    #[test]
    fn imports_8bit_sampled_tip_with_exact_mask() {
        let pixels = vec![0, 64, 255, 10, 20, 30];
        let mut file = header(6, 2);
        file.extend_from_slice(&section(
            b"samp",
            &sampled_entry("tip-a", 3, 2, 8, 0, &pixels),
        ));

        assert_eq!(
            import_abr(&file),
            Ok(AbrPack {
                brushes: vec![AbrBrush {
                    name: "tip-a".to_string(),
                    width: 3,
                    height: 2,
                    coverage: pixels,
                }],
            })
        );
    }

    #[test]
    fn imports_multiple_brushes_in_order() {
        let first_pixels = vec![1, 2];
        let second_pixels = vec![0, 128, 255, 64, 3, 4, 5, 6];
        let row0 = packbits_literal(&second_pixels[..4]);
        let row1 = packbits_literal(&second_pixels[4..]);
        let mut image = Vec::new();
        image.extend_from_slice(&(row0.len() as u16).to_be_bytes());
        image.extend_from_slice(&(row1.len() as u16).to_be_bytes());
        image.extend_from_slice(&row0);
        image.extend_from_slice(&row1);

        let mut payload = sampled_entry("first", 2, 1, 8, 0, &first_pixels);
        payload.extend_from_slice(&sampled_entry("second", 4, 2, 8, 1, &image));
        let mut file = header(6, 2);
        file.extend_from_slice(&section(b"samp", &payload));

        let pack = import_abr(&file).expect("import");
        assert_eq!(pack.brushes.len(), 2);
        assert_eq!(pack.brushes[0].name, "first");
        assert_eq!((pack.brushes[0].width, pack.brushes[0].height), (2, 1));
        assert_eq!(pack.brushes[0].coverage, first_pixels);
        assert_eq!(pack.brushes[1].name, "second");
        assert_eq!((pack.brushes[1].width, pack.brushes[1].height), (4, 2));
        assert_eq!(pack.brushes[1].coverage, second_pixels);
    }

    #[test]
    fn packbits_rows_clip_and_zero_pad() {
        // Row 0: repeat 4 x 200. Row 1: literal [7, 8] then a run clipped at
        // the row edge. Row 2: short literal, zero-padded.
        let row0 = vec![0xFD, 200];
        let row1 = vec![0x01, 7, 8, 0xFD, 9];
        let row2 = vec![0x00, 7];
        let mut image = Vec::new();
        for row in [&row0, &row1, &row2] {
            image.extend_from_slice(&(row.len() as u16).to_be_bytes());
        }
        for row in [&row0, &row1, &row2] {
            image.extend_from_slice(row);
        }
        let mut file = header(6, 2);
        file.extend_from_slice(&section(
            b"samp",
            &sampled_entry("runs", 4, 3, 8, 1, &image),
        ));

        let pack = import_abr(&file).expect("import");
        assert_eq!(
            pack.brushes[0].coverage,
            vec![200, 200, 200, 200, 7, 8, 9, 9, 7, 0, 0, 0]
        );
    }

    #[test]
    fn imports_version_10_subversion_1_tip() {
        let pixels = vec![9, 8, 7, 6];
        let mut entry = Vec::new();
        entry.push(3);
        entry.extend_from_slice(b"v10");
        entry.resize(entry.len() + 10, 0);
        for value in [0i32, 0, 2, 2] {
            entry.extend_from_slice(&value.to_be_bytes());
        }
        entry.extend_from_slice(&8u16.to_be_bytes());
        entry.push(0);
        entry.extend_from_slice(&pixels);
        let mut payload = Vec::new();
        payload.extend_from_slice(&(entry.len() as u32).to_be_bytes());
        payload.extend_from_slice(&entry);

        let mut file = header(10, 1);
        file.extend_from_slice(&section(b"samp", &payload));
        let pack = import_abr(&file).expect("import");
        assert_eq!(pack.brushes.len(), 1);
        assert_eq!(pack.brushes[0].name, "v10");
        assert_eq!(pack.brushes[0].coverage, pixels);
    }

    #[test]
    fn rejects_truncated_header_and_body() {
        assert_eq!(import_abr(b"8BP"), Err(IoError::Truncated));
        assert_eq!(import_abr(&header(6, 2)[..6]), Err(IoError::Truncated));

        let mut short_section = header(6, 2);
        short_section.extend_from_slice(b"8BIMsa");
        assert_eq!(import_abr(&short_section), Err(IoError::Truncated));

        let mut declared = header(6, 2);
        declared.extend_from_slice(b"8BIMsamp");
        declared.extend_from_slice(&100u32.to_be_bytes());
        declared.extend_from_slice(&[0u8; 8]);
        assert_eq!(import_abr(&declared), Err(IoError::Truncated));

        let mut payload = sampled_entry("tip", 2, 2, 8, 0, &[1, 2, 3, 4]);
        payload.truncate(payload.len() - 2);
        let mut file = header(6, 2);
        file.extend_from_slice(&section(b"samp", &payload));
        assert_eq!(import_abr(&file), Err(IoError::Truncated));
    }

    #[test]
    fn rejects_oversize_brush() {
        let mut file = header(6, 2);
        file.extend_from_slice(&section(
            b"samp",
            &sampled_entry("wide", MAX_BRUSH_SIDE + 1, 1, 8, 0, &[]),
        ));
        assert_eq!(
            import_abr(&file),
            Err(IoError::TooLarge {
                what: "brush side",
                limit: MAX_BRUSH_SIDE as usize,
            })
        );

        let mut total = MAX_COVERAGE_BYTES - 1;
        assert_eq!(
            charge_coverage(&mut total, 2),
            Err(IoError::TooLarge {
                what: "total coverage",
                limit: MAX_COVERAGE_BYTES,
            })
        );
        assert_eq!(total, MAX_COVERAGE_BYTES - 1);
    }

    #[test]
    fn rejects_bad_signature_and_unknown_version() {
        let mut bad_magic = header(6, 2);
        bad_magic[..4].copy_from_slice(b"8BPX");
        assert_eq!(import_abr(&bad_magic), Err(IoError::BadHeader));
        assert_eq!(import_abr(&header(7, 2)), Err(IoError::BadHeader));
        assert_eq!(import_abr(&header(9, 2)), Err(IoError::BadHeader));
        assert_eq!(import_abr(&header(6, 3)), Err(IoError::BadHeader));
        assert_eq!(import_abr(&header(6, 0)), Err(IoError::BadHeader));
    }

    #[test]
    fn rejects_unsupported_sample_metadata() {
        let mut depth_file = header(6, 2);
        depth_file.extend_from_slice(&section(
            b"samp",
            &sampled_entry("sixteen", 1, 1, 16, 0, &[0, 1]),
        ));
        assert!(matches!(
            import_abr(&depth_file),
            Err(IoError::InvalidImage(_))
        ));

        let mut compression_file = header(6, 2);
        compression_file.extend_from_slice(&section(
            b"samp",
            &sampled_entry("unknown", 1, 1, 8, 2, &[1]),
        ));
        assert!(matches!(
            import_abr(&compression_file),
            Err(IoError::InvalidImage(_))
        ));

        let mut bounds_file = header(6, 2);
        let payload = sample_entry("empty", [0, 0, 0, 3], 8, 0, &[], 264);
        bounds_file.extend_from_slice(&section(b"samp", &payload));
        assert!(matches!(
            import_abr(&bounds_file),
            Err(IoError::InvalidImage(_))
        ));
    }

    #[test]
    fn computed_only_pack_imports_no_brushes() {
        let mut file = header(6, 1);
        file.extend_from_slice(&section(b"desc", &[0u8; 16]));
        file.extend_from_slice(&section(b"patt", &[1, 2, 3]));
        assert_eq!(
            import_abr(&file),
            Ok(AbrPack {
                brushes: Vec::new()
            })
        );
    }
}
