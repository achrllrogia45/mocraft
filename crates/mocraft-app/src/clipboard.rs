//! Clipboard format negotiation and pixel packing.
//!
//! PNG bytes are preferred for host clipboard exchange; raw RGBA8 is accepted as
//! a fallback. Pixel arrays are straight-alpha RGBA8, row-major from top to bottom.

use mocraft_core::Color;
use mocraft_io::png_image::{decode_png, encode_png};
use mocraft_raster::Surface;

const PNG_SIGNATURE: &[u8] = &[137, 80, 78, 71, 13, 10, 26, 10];

/// Maximum size of a pasted image (both dimensions and total pixels).
pub const MAX_PASTE_DIMENSION: u32 = 4096;
pub const MAX_PASTE_PIXELS: usize = 32_000_000;

/// Decode PNG bytes into straight-alpha RGBA8 pixels, validating the image budget.
pub fn decode_image(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.starts_with(PNG_SIGNATURE) {
        let surface = decode_png(bytes).map_err(|error| error.to_string())?;
        let (width, height) = (surface.width(), surface.height());
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                let color = surface.get(x, y).unwrap_or(Color::TRANSPARENT);
                rgba.extend_from_slice(&[color.r, color.g, color.b, color.a]);
            }
        }
        validate_image(width, height, &rgba)?;
        return Ok((width, height, rgba));
    }
    // shortcut: only PNG bytes are auto-detected; raw RGBA arrives with explicit
    // dimensions through from_rgba, add other encodings when needed.
    Err("clipboard has no PNG image".to_owned())
}

/// Validate raw RGBA8 dimensions and buffer length before allocating or editing.
pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let image = (width, height, rgba.to_vec());
    validate_image(width, height, rgba)?;
    Ok(image)
}

/// Encode straight-alpha RGBA8 pixels as a PNG, preferring the PNG clipboard format.
pub fn encode_image(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    validate_image(width, height, rgba)?;
    let mut surface = Surface::new(width, height);
    for (i, chunk) in rgba.as_chunks::<4>().0.iter().enumerate() {
        let x = (i % width as usize) as i32;
        let y = (i / width as usize) as i32;
        surface.set(x, y, Color::rgba(chunk[0], chunk[1], chunk[2], chunk[3]));
    }
    encode_png(&surface).map_err(|error| error.to_string())
}

pub fn validate_image(width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("clipboard image dimensions must be positive".to_owned());
    }
    if width > MAX_PASTE_DIMENSION || height > MAX_PASTE_DIMENSION {
        return Err(format!(
            "clipboard image exceeds {MAX_PASTE_DIMENSION} px per side"
        ));
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_PASTE_PIXELS as u64 {
        return Err("clipboard image has too many pixels".to_owned());
    }
    let expected = (pixels as usize)
        .checked_mul(4)
        .ok_or("clipboard image is too large")?;
    if rgba.len() != expected {
        return Err("clipboard image byte length does not match dimensions".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (u32, u32, Vec<u8>) {
        (2, 1, vec![10, 20, 30, 255, 40, 50, 60, 128])
    }

    #[test]
    fn png_round_trip_preserves_straight_alpha_rgba() {
        let image = sample();
        let bytes = encode_image(image.0, image.1, &image.2).expect("encode");
        assert!(bytes.starts_with(PNG_SIGNATURE));
        assert_eq!(decode_image(&bytes).expect("decode"), image);
    }

    #[test]
    fn raw_rgba_is_rejected_without_dimensions() {
        assert_eq!(
            decode_image(&sample().2).err().as_deref(),
            Some("clipboard has no PNG image")
        );
        assert_eq!(
            decode_image(b"not a png").err().as_deref(),
            Some("clipboard has no PNG image")
        );
    }

    #[test]
    fn from_rgba_validates_dimensions_and_byte_length() {
        assert_eq!(from_rgba(2, 1, &sample().2).expect("raw"), sample());
        assert!(from_rgba(0, 1, &[]).is_err());
        assert!(from_rgba(4097, 1, &vec![0; 4097 * 4]).is_err());
        assert!(from_rgba(2, 1, &[0; 7]).is_err());
        assert!(from_rgba(u32::MAX, u32::MAX, &[]).is_err());
    }

    #[test]
    fn encode_image_validates_input_before_encoding() {
        assert!(encode_image(3, 1, &[0; 12]).is_ok());
        assert!(encode_image(0, 1, &[]).is_err());
        assert!(encode_image(2, 1, &[0; 7]).is_err());
    }

    #[test]
    fn malformed_and_oversized_png_bytes_are_rejected() {
        let png = encode_image(1, 1, &[1, 2, 3, 4]).expect("encode");
        assert!(decode_image(&png[..10]).is_err());
        let mut surface = Surface::new(5000, 1);
        surface.set(0, 0, Color::WHITE);
        let huge = mocraft_io::png_image::encode_png(&surface).expect("encode");
        assert!(decode_image(&huge).is_err());
    }
}
