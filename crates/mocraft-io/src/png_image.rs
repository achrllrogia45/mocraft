//! Straight-alpha RGBA8 PNG encoding and decoding for [`mocraft_raster::Surface`].

use std::io::{BufReader, Cursor};

use mocraft_core::Color;
use mocraft_raster::Surface;
use png::{BitDepth, ColorType, Decoder, Encoder, Limits, Transformations};

use crate::IoError;

/// Maximum number of pixels allowed in a decoded or encoded image.
pub const MAX_PIXELS: usize = 100_000_000;

fn checked_pixels(width: u32, height: u32) -> Result<usize, IoError> {
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .unwrap_or(u64::MAX);
    if width == 0 || height == 0 || pixels > MAX_PIXELS as u64 {
        return Err(IoError::InvalidDimensions(width, height));
    }
    Ok(pixels as usize)
}

/// Encode a surface as a straight-alpha RGBA8 PNG.
pub fn encode_png(surface: &Surface) -> Result<Vec<u8>, IoError> {
    let (width, height) = (surface.width(), surface.height());
    let pixels = checked_pixels(width, height)?;

    let mut bytes = Vec::with_capacity(pixels.saturating_mul(4).saturating_add(1024));
    let mut encoder = Encoder::new(&mut bytes, width, height);
    encoder.set_color(ColorType::Rgba);
    encoder.set_depth(BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| IoError::InvalidImage(e.to_string()))?;

    let mut raw = Vec::with_capacity(pixels * 4);
    for y in 0..height as i32 {
        for x in 0..width as i32 {
            // Surface::get also returns None for out-of-range, which cannot happen here.
            let color = surface.get(x, y).unwrap_or(Color::TRANSPARENT);
            raw.extend_from_slice(&[color.r, color.g, color.b, color.a]);
        }
    }
    writer
        .write_image_data(&raw)
        .map_err(|e| IoError::InvalidImage(e.to_string()))?;
    writer
        .finish()
        .map_err(|e| IoError::InvalidImage(e.to_string()))?;
    Ok(bytes)
}

/// Decode a PNG into a surface, preserving straight alpha exactly.
pub fn decode_png(bytes: &[u8]) -> Result<Surface, IoError> {
    let mut decoder = Decoder::new(BufReader::new(Cursor::new(bytes)));
    decoder.set_limits(Limits {
        // The output buffer alone needs 4 bytes per pixel; give the decoder some headroom.
        bytes: MAX_PIXELS.saturating_mul(4).saturating_add(1024 * 1024),
    });
    decoder.set_transformations(
        Transformations::EXPAND | Transformations::STRIP_16 | Transformations::ALPHA,
    );

    let mut reader = decoder
        .read_info()
        .map_err(|e| IoError::InvalidImage(e.to_string()))?;
    let (width, height) = (reader.info().width, reader.info().height);
    let pixels = checked_pixels(width, height)?;

    if reader.output_color_type() != (ColorType::Rgba, BitDepth::Eight) {
        return Err(IoError::InvalidImage(
            "unsupported output color type or bit depth".to_owned(),
        ));
    }

    let expected = pixels.checked_mul(4).ok_or(IoError::TooLarge {
        what: "image bytes",
        limit: MAX_PIXELS.saturating_mul(4),
    })?;
    let mut raw = vec![0u8; expected];
    let info = reader
        .next_frame(&mut raw)
        .map_err(|e| IoError::InvalidImage(e.to_string()))?;

    if (info.width, info.height) != (width, height)
        || info.color_type != ColorType::Rgba
        || info.bit_depth != BitDepth::Eight
        || info.buffer_size() != expected
    {
        return Err(IoError::InvalidImage(
            "frame does not match the PNG header".to_owned(),
        ));
    }

    let mut surface = Surface::new(width, height);
    for (i, chunk) in raw.chunks_exact(4).enumerate() {
        let x = (i % width as usize) as i32;
        let y = (i / width as usize) as i32;
        surface.set(x, y, Color::rgba(chunk[0], chunk[1], chunk[2], chunk[3]));
    }
    Ok(surface)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_pixels(surface: &Surface) -> Vec<Color> {
        let mut out = Vec::new();
        for y in 0..surface.height() as i32 {
            for x in 0..surface.width() as i32 {
                out.push(surface.get(x, y).expect("pixel in bounds"));
            }
        }
        out
    }

    #[test]
    fn opaque_round_trip() {
        let mut surface = Surface::new(2, 2);
        let colors = [
            Color::rgba(255, 0, 0, 255),
            Color::rgba(0, 255, 0, 255),
            Color::rgba(0, 0, 255, 255),
            Color::WHITE,
        ];
        for (i, color) in colors.iter().enumerate() {
            surface.set((i % 2) as i32, (i / 2) as i32, *color);
        }
        let decoded = decode_png(&encode_png(&surface).expect("encode")).expect("decode");
        assert_eq!(all_pixels(&decoded), colors);
    }

    #[test]
    fn alpha_round_trip_preserves_semi_transparent_values() {
        let mut surface = Surface::new(2, 2);
        let colors = [
            Color::rgba(1, 2, 3, 0),
            Color::rgba(200, 100, 50, 1),
            Color::rgba(12, 34, 56, 127),
            Color::rgba(240, 240, 240, 254),
        ];
        for (i, color) in colors.iter().enumerate() {
            surface.set((i % 2) as i32, (i / 2) as i32, *color);
        }
        let decoded = decode_png(&encode_png(&surface).expect("encode")).expect("decode");
        assert_eq!(all_pixels(&decoded), colors);
    }

    #[test]
    fn fully_transparent_round_trip() {
        let mut surface = Surface::new(1, 1);
        surface.set(0, 0, Color::TRANSPARENT);
        let decoded = decode_png(&encode_png(&surface).expect("encode")).expect("decode");
        assert_eq!(all_pixels(&decoded), vec![Color::TRANSPARENT]);
    }

    #[test]
    fn malformed_bytes_are_rejected() {
        assert!(decode_png(b"not a png").is_err());
    }

    #[test]
    fn zero_dimension_encode_is_rejected() {
        let surface = Surface::new(0, 0);
        assert_eq!(encode_png(&surface), Err(IoError::InvalidDimensions(0, 0)));
        let wide = Surface::new(0, 10);
        assert_eq!(encode_png(&wide), Err(IoError::InvalidDimensions(0, 10)));
    }

    #[test]
    fn pixel_budget_is_enforced_before_allocation() {
        assert_eq!(checked_pixels(1, 1), Ok(1));
        assert_eq!(
            checked_pixels(0, 10),
            Err(IoError::InvalidDimensions(0, 10))
        );
        assert_eq!(
            checked_pixels(u32::MAX, u32::MAX),
            Err(IoError::InvalidDimensions(u32::MAX, u32::MAX))
        );
    }
}
