//! Straight-alpha RGBA8 JPEG encoding and decoding for [`mocraft_raster::Surface`].
//!
//! JPEG has no alpha channel: encoding flattens each pixel over opaque white,
//! and decoding always produces opaque RGBA pixels.
//!
//! Decoding supports 1/3/4-component baseline JPEGs. Adobe CMYK JPEGs are inverted
//! (0 = full ink, 255 = no ink), which the decoder converts directly to RGB; YCCK
//! and other four-component transforms are rejected with [`IoError::UnsupportedColorSpace`]
//! instead of being mis-decoded.
//!
//! `shortcut: per-side and encoder limits are deliberate ceilings; upgrade when tiled encode/decode is needed.`

use jpeg_encoder::{ColorType, Encoder};
use mocraft_core::Color;
use mocraft_raster::Surface;
use zune_jpeg::JpegDecoder;
use zune_jpeg::errors::DecodeErrors;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::IoError;
use crate::png_image::MAX_PIXELS;

/// Maximum width or height accepted when decoding a JPEG.
pub const MAX_JPEG_SIDE: u32 = 16_384;
/// Maximum width or height accepted when encoding a JPEG (encoder takes `u16`).
pub const MAX_JPEG_ENCODE_SIDE: u32 = u16::MAX as u32;

fn check_dimensions(width: u32, height: u32, max_side: u32) -> Result<usize, IoError> {
    if width == 0 || height == 0 {
        return Err(IoError::InvalidDimensions(width, height));
    }
    if width > max_side || height > max_side {
        return Err(IoError::TooLarge {
            what: "JPEG dimensions",
            limit: max_side as usize,
        });
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_PIXELS as u64 {
        return Err(IoError::InvalidDimensions(width, height));
    }
    Ok(pixels as usize)
}

fn checked_pixels(width: u32, height: u32) -> Result<usize, IoError> {
    check_dimensions(width, height, MAX_JPEG_SIDE)
}

fn flatten_to_white(color: Color) -> [u8; 3] {
    // Straight-alpha source-over onto opaque white: out = c*a + 255*(1-a).
    let a = u16::from(color.a);
    let inverse = 255 - a;
    [
        ((u16::from(color.r) * a + 255 * inverse + 127) / 255) as u8,
        ((u16::from(color.g) * a + 255 * inverse + 127) / 255) as u8,
        ((u16::from(color.b) * a + 255 * inverse + 127) / 255) as u8,
    ]
}

/// Encode a surface as JPEG, flattening alpha over white.
///
/// Quality is clamped to `1..=100` (zero becomes 1); invalid dimensions and
/// pixel budgets are rejected before allocating the RGB buffer.
pub fn encode_jpeg(surface: &Surface, quality: u8) -> Result<Vec<u8>, IoError> {
    let (width, height) = (surface.width(), surface.height());
    // jpeg-encoder takes u16 dimensions; reject larger canvases before allocation.
    let pixels = check_dimensions(width, height, MAX_JPEG_ENCODE_SIDE)?;

    let mut rgb = Vec::with_capacity(pixels * 3);
    for y in 0..height as i32 {
        for x in 0..width as i32 {
            // Surface::get also returns None for out-of-range, which cannot happen here.
            let color = surface.get(x, y).unwrap_or(Color::TRANSPARENT);
            if color.a == 255 {
                rgb.extend_from_slice(&[color.r, color.g, color.b]);
            } else {
                rgb.extend_from_slice(&flatten_to_white(color));
            }
        }
    }

    let mut bytes = Vec::new();
    Encoder::new(&mut bytes, quality.clamp(1, 100))
        .encode(&rgb, width as u16, height as u16, ColorType::Rgb)
        .map_err(|e| IoError::InvalidImage(e.to_string()))?;
    Ok(bytes)
}

/// Decode a JPEG into an opaque RGBA surface.
///
/// Dimensions and pixel budget are checked from the header before decoding;
/// malformed or truncated input yields a typed error.
pub fn decode_jpeg(bytes: &[u8]) -> Result<Surface, IoError> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(MAX_JPEG_SIDE as usize)
        .set_max_height(MAX_JPEG_SIDE as usize);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);

    decoder
        .decode_headers()
        .map_err(|e| decode_error("header", e))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| IoError::InvalidImage("JPEG dimensions unavailable".to_owned()))?;
    // DNL images report height 0 in the header and are not supported here.
    let pixels = checked_pixels(width as u32, height as u32)?;
    let components = decoder.info().map_or(0, |info| info.components);
    match decoder.input_colorspace() {
        Some(ColorSpace::CMYK) if components == 4 => {}
        Some(ColorSpace::RGB | ColorSpace::YCbCr | ColorSpace::Luma) => {}
        Some(other) => {
            return Err(IoError::UnsupportedColorSpace(format!("{other:?}")));
        }
        None => {
            return Err(IoError::InvalidImage(
                "JPEG colorspace unavailable".to_owned(),
            ));
        }
    }
    let expected = pixels.checked_mul(4).ok_or(IoError::TooLarge {
        what: "image bytes",
        limit: MAX_PIXELS.saturating_mul(4),
    })?;

    let rgba = decoder.decode().map_err(|e| decode_error("data", e))?;
    if rgba.len() != expected {
        return Err(IoError::InvalidImage(
            "JPEG output does not match header dimensions".to_owned(),
        ));
    }

    let mut surface = Surface::new(width as u32, height as u32);
    for (i, chunk) in rgba.as_chunks::<4>().0.iter().enumerate() {
        let x = (i % width) as i32;
        let y = (i / width) as i32;
        surface.set(x, y, Color::rgba(chunk[0], chunk[1], chunk[2], 255));
    }
    Ok(surface)
}

fn decode_error(stage: &str, error: DecodeErrors) -> IoError {
    if matches!(error, DecodeErrors::Format(ref msg) if msg.contains("greater than width limit") || msg.contains("greater than height limit"))
    {
        IoError::TooLarge {
            what: "JPEG dimensions",
            limit: MAX_JPEG_SIDE as usize,
        }
    } else if matches!(error, DecodeErrors::ZeroError) {
        IoError::InvalidDimensions(0, 0)
    } else if error.is_recoverable_eof() {
        IoError::Truncated
    } else {
        IoError::InvalidImage(format!("JPEG {stage}: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel_error(got: Color, expected: Color) -> u8 {
        let dr = got.r.abs_diff(expected.r);
        let dg = got.g.abs_diff(expected.g);
        let db = got.b.abs_diff(expected.b);
        dr.max(dg).max(db)
    }

    fn encode_solid(width: u32, height: u32, color: Color, quality: u8) -> Vec<u8> {
        let mut surface = Surface::new(width, height);
        surface.clear(color);
        encode_jpeg(&surface, quality).expect("encode")
    }

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0xff, marker];
        out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// Build a minimal baseline JPEG with flat 8x8 blocks given signed DC diffs.
    fn synthetic_jpeg(
        components: u8,
        app14_transform: Option<u8>,
        dc_diffs: &[i16],
        width: u16,
        height: u16,
    ) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        out.extend_from_slice(&segment(0xdb, &[&[0x00][..], &[16; 64]].concat()));
        let mut huffman = vec![0x00];
        huffman.extend_from_slice(&[1; 9]);
        huffman.extend_from_slice(&[0; 7]);
        huffman.extend_from_slice(&(0..9).collect::<Vec<u8>>());
        huffman.extend_from_slice(&[0x10, 1]);
        huffman.extend_from_slice(&[0; 15]);
        huffman.push(0x00);
        out.extend_from_slice(&segment(0xc4, &huffman));
        if let Some(transform) = app14_transform {
            let mut adobe = b"Adobe".to_vec();
            adobe.extend_from_slice(&[100, 0, 0, 0, 0, 0, transform]);
            out.extend_from_slice(&segment(0xee, &adobe));
        }
        let mut sof = vec![8];
        sof.extend_from_slice(&height.to_be_bytes());
        sof.extend_from_slice(&width.to_be_bytes());
        sof.push(components);
        for id in 1..=components {
            sof.extend_from_slice(&[id, 0x11, 0]);
        }
        out.extend_from_slice(&segment(0xc0, &sof));
        let mut sos = vec![components];
        for id in 1..=components {
            sos.extend_from_slice(&[id, 0x00]);
        }
        sos.extend_from_slice(&[0, 63, 0]);
        out.extend_from_slice(&segment(0xda, &sos));

        let mut bits = String::new();
        for &diff in dc_diffs {
            if diff == 0 {
                bits.push('0');
            } else {
                let category = (diff.unsigned_abs().ilog2() + 1) as usize;
                let amplitude = if diff > 0 {
                    diff as u16
                } else {
                    (i32::from(diff) + (1 << category) - 1) as u16
                };
                bits.push_str(&"1".repeat(category));
                bits.push('0');
                bits.push_str(&format!("{amplitude:0category$b}"));
            }
            bits.push('0'); // AC end-of-block
        }
        while !bits.len().is_multiple_of(8) {
            bits.push('1');
        }
        for chunk in bits.as_bytes().chunks(8) {
            let byte = u8::from_str_radix(std::str::from_utf8(chunk).unwrap(), 2).unwrap();
            out.push(byte);
            if byte == 0xff {
                out.push(0x00);
            }
        }
        out.extend_from_slice(&[0xff, 0xd9]);
        out
    }

    fn crafted_header(width: u16, height: u16) -> Vec<u8> {
        // SOI + SOF0 with one 8-bit Y component, then a minimal SOS and EOI.
        // Reaching SOS makes decode_headers complete, so dimension checks run.
        vec![
            0xff,
            0xd8,
            0xff,
            0xc0,
            0,
            11,
            8,
            height.to_be_bytes()[0],
            height.to_be_bytes()[1],
            width.to_be_bytes()[0],
            width.to_be_bytes()[1],
            1,
            1,
            0x11,
            0,
            0xff,
            0xda,
            0,
            8,
            1,
            1,
            0x00,
            0,
            63,
            0,
            0xff,
            0xd9,
        ]
    }

    #[test]
    fn opaque_round_trip_stays_within_lossy_tolerance() {
        let color = Color::rgb(120, 90, 60);
        let decoded = decode_jpeg(&encode_solid(8, 8, color, 90)).expect("decode");
        assert_eq!((decoded.width(), decoded.height()), (8, 8));
        for y in 0..8 {
            for x in 0..8 {
                let got = decoded.get(x, y).expect("pixel in bounds");
                assert_eq!(got.a, 255);
                assert!(channel_error(got, color) <= 8, "got {got:?}");
            }
        }
    }

    #[test]
    fn transparent_pixels_flatten_to_white() {
        let bytes = encode_solid(8, 8, Color::TRANSPARENT, 100);
        let decoded = decode_jpeg(&bytes).expect("decode");
        for y in 0..8 {
            for x in 0..8 {
                let got = decoded.get(x, y).expect("pixel in bounds");
                assert_eq!(got.a, 255);
                assert!(channel_error(got, Color::WHITE) <= 8, "got {got:?}");
            }
        }
    }

    #[test]
    fn semi_transparent_color_flattens_toward_white() {
        let bytes = encode_solid(8, 8, Color::rgba(200, 50, 50, 128), 100);
        let decoded = decode_jpeg(&bytes).expect("decode");
        let got = decoded.get(0, 0).expect("pixel in bounds");
        assert_eq!(got.a, 255);
        assert!(got.r > 200 && got.r <= 245, "got {got:?}");
        assert!(got.g > 50 && got.g < 180, "got {got:?}");
        assert!(got.g.abs_diff(got.b) <= 2, "got {got:?}");
    }

    #[test]
    fn quality_is_clamped_to_supported_range() {
        let color = Color::rgb(120, 90, 60);
        let clamped = encode_solid(8, 8, color, 0);
        let lowest = encode_solid(8, 8, color, 1);
        assert!(clamped.starts_with(&[0xff, 0xd8]));
        assert!(lowest.starts_with(&[0xff, 0xd8]));
        assert!(
            clamped.len() <= lowest.len() + 8,
            "quality 0 should match 1"
        );
        let decoded = decode_jpeg(&clamped).expect("decode clamped");
        assert!(channel_error(decoded.get(0, 0).expect("pixel"), color) <= 24);
    }

    #[test]
    fn zero_size_surfaces_are_rejected_like_png() {
        for (w, h) in [(0, 0), (0, 10), (10, 0)] {
            let surface = Surface::new(w, h);
            assert_eq!(
                encode_jpeg(&surface, 90),
                Err(IoError::InvalidDimensions(w, h))
            );
        }
    }

    #[test]
    fn malformed_and_truncated_input_is_typed() {
        assert!(decode_jpeg(b"not a jpeg").is_err());
        let bytes = encode_solid(8, 8, Color::rgb(100, 120, 140), 90);
        assert_eq!(
            decode_jpeg(&bytes[..bytes.len() / 2]),
            Err(IoError::Truncated)
        );
    }

    #[test]
    fn oversized_headers_are_rejected_before_decoding() {
        let huge = crafted_header(u16::MAX, u16::MAX);
        assert_eq!(
            decode_jpeg(&huge),
            Err(IoError::TooLarge {
                what: "JPEG dimensions",
                limit: MAX_JPEG_SIDE as usize,
            })
        );
        let zero_width = crafted_header(0, 10);
        assert_eq!(
            decode_jpeg(&zero_width),
            Err(IoError::InvalidDimensions(0, 0))
        );
        let zero_height = crafted_header(10, 0);
        assert_eq!(
            decode_jpeg(&zero_height),
            Err(IoError::InvalidDimensions(10, 0))
        );
    }

    #[test]
    fn flatten_formula_preserves_opaque_and_white() {
        assert_eq!(flatten_to_white(Color::rgb(12, 34, 56)), [12, 34, 56]);
        assert_eq!(flatten_to_white(Color::TRANSPARENT), [255, 255, 255]);
        assert_eq!(
            flatten_to_white(Color::rgba(255, 255, 255, 128)),
            [255, 255, 255]
        );
    }

    #[test]
    fn pixel_budget_is_checked_before_allocation() {
        assert_eq!(checked_pixels(1, 1), Ok(1));
        assert_eq!(
            checked_pixels(u32::MAX, u32::MAX),
            Err(IoError::TooLarge {
                what: "JPEG dimensions",
                limit: MAX_JPEG_SIDE as usize,
            })
        );
        assert_eq!(
            checked_pixels(MAX_JPEG_SIDE, MAX_JPEG_SIDE),
            Err(IoError::InvalidDimensions(MAX_JPEG_SIDE, MAX_JPEG_SIDE))
        );
    }

    #[test]
    fn adobe_cmyk_solid_colors_decode_to_correct_rgb() {
        // Adobe CMYK stores inverted ink (0 = full ink): DC +127 yields no ink,
        // DC -128 yields full ink. With no K ink, RGB = 255 * (1 - C/M/Y ink).
        let none = 127;
        let full = -128;
        let cases = [
            (vec![none, full, full, none], Color::rgb(255, 0, 0)),
            (vec![full, none, full, none], Color::rgb(0, 255, 0)),
            (vec![full, full, none, none], Color::rgb(0, 0, 255)),
            (vec![full, full, full, full], Color::rgb(0, 0, 0)),
            (vec![none, none, none, none], Color::WHITE),
        ];
        for (diffs, expected) in cases {
            let bytes = synthetic_jpeg(4, Some(0), &diffs, 8, 8);
            let surface = decode_jpeg(&bytes).expect("decode CMYK");
            assert_eq!((surface.width(), surface.height()), (8, 8));
            for y in 0..8 {
                for x in 0..8 {
                    let got = surface.get(x, y).expect("pixel in bounds");
                    assert_eq!(got.a, 255);
                    assert!(
                        channel_error(got, expected) <= 2,
                        "diffs={diffs:?} got {got:?} expected {expected:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn ycck_and_unknown_four_component_variants_are_typed() {
        // Non-zero Adobe transforms (YCCK) and untagged 4-component frames must
        // be rejected rather than mis-decoded as inverted CMYK or YCbCr.
        for (transform, diffs) in [
            (Some(2u8), vec![64, 0, 0, 0]),
            (Some(9u8), vec![64, 0, 0, 0]),
        ] {
            let bytes = synthetic_jpeg(4, transform, &diffs, 8, 8);
            let result = decode_jpeg(&bytes);
            assert!(
                matches!(result, Err(IoError::UnsupportedColorSpace(_))),
                "transform {transform:?} decoded instead of being rejected: {result:?}"
            );
        }
        // A 4-component frame with no Adobe APP14 is treated as CMYK by convention
        // and decodes normally.
        let untagged = synthetic_jpeg(4, None, &[0, 0, 0, 0], 8, 8);
        assert!(decode_jpeg(&untagged).is_ok());
    }

    #[test]
    fn side_limit_is_rejected_before_header_decode() {
        let err = IoError::TooLarge {
            what: "JPEG dimensions",
            limit: MAX_JPEG_SIDE as usize,
        };
        assert_eq!(
            decode_jpeg(&crafted_header((MAX_JPEG_SIDE + 1) as u16, 1)),
            Err(err.clone())
        );
        assert_eq!(
            decode_jpeg(&crafted_header(1, (MAX_JPEG_SIDE + 1) as u16)),
            Err(err)
        );
    }

    #[test]
    fn unsupported_color_space_error_is_actionable() {
        let msg = IoError::UnsupportedColorSpace("YCCK".to_owned()).to_string();
        assert!(msg.contains("YCCK") && msg.contains("RGB"));
    }
}
