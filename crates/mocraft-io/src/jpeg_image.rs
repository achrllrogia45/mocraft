//! Straight-alpha RGBA8 JPEG encoding and decoding for [`mocraft_raster::Surface`].
//!
//! JPEG has no alpha channel: encoding flattens each pixel over opaque white,
//! and decoding always produces opaque RGBA pixels.
//!
//! `shortcut: the encoder accepts u16 dimensions; larger canvases are rejected, upgrade when a chunked encoder is needed.`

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

fn checked_pixels(width: u32, height: u32) -> Result<usize, IoError> {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if width == 0 || height == 0 || pixels > MAX_PIXELS as u64 {
        return Err(IoError::InvalidDimensions(width, height));
    }
    Ok(pixels as usize)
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
    let pixels = checked_pixels(width, height)?;
    // jpeg-encoder takes u16 dimensions; reject larger canvases before allocation.
    if width > u16::MAX as u32 || height > u16::MAX as u32 {
        return Err(IoError::TooLarge {
            what: "JPEG dimensions",
            limit: u16::MAX as usize,
        });
    }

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
        .set_max_width(MAX_PIXELS)
        .set_max_height(MAX_PIXELS);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);

    decoder
        .decode_headers()
        .map_err(|e| decode_error("header", e))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| IoError::InvalidImage("JPEG dimensions unavailable".to_owned()))?;
    // DNL images report height 0 in the header and are not supported here.
    let pixels = checked_pixels(width as u32, height as u32)?;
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
    if error.is_recoverable_eof() {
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
            Err(IoError::InvalidDimensions(
                u32::from(u16::MAX),
                u32::from(u16::MAX)
            ))
        );
        let zero_width = crafted_header(0, 10);
        assert!(decode_jpeg(&zero_width).is_err());
        let zero_height = crafted_header(10, 0);
        assert!(decode_jpeg(&zero_height).is_err());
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
            Err(IoError::InvalidDimensions(u32::MAX, u32::MAX))
        );
    }
}
