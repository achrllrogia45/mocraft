//! Clean-room PSD layer export for [`mocraft_raster::Surface`].
//!
//! Writes an 8-bit RGB PSD v1 matching the subset accepted by
//! [`crate::psd_image::import_psd`]: RAW (uncompressed) channel data, alpha
//! from channel id `-1`, straight RGBA8 pixels, and the `norm`, `mul `, and
//! `scrn` blend keys. [`BlendMode::Erase`] has no PSD blend key in that
//! subset and is written as `norm`; re-importing yields
//! [`BlendMode::Normal`].

use mocraft_core::BlendMode;
use mocraft_raster::Surface;

use crate::IoError;
use crate::png_image::MAX_PIXELS;
use crate::psd_image::{MAX_LAYERS, MAX_PSD_BYTES, MAX_SIDE};

/// A layer to write into a PSD file.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportLayer {
    pub name: String,
    pub visible: bool,
    /// Opacity in `0.0..=1.0`; stored as 8-bit PSD opacity.
    pub opacity: f32,
    pub blend_mode: BlendMode,
    /// Horizontal offset of the layer rectangle in document space.
    pub left: i32,
    /// Vertical offset of the layer rectangle in document space.
    pub top: i32,
    /// Straight-alpha RGBA8 pixels of the layer's own rectangle.
    pub surface: Surface,
}

const MAX_NAME_BYTES: usize = 255;

/// Encode layers and a merged composite as an 8-bit RGB PSD v1.
///
/// Layers are written in file order, bottom first then top, matching
/// [`crate::psd_image::ImportedPsd::layers`].
pub fn export_psd(
    width: u32,
    height: u32,
    layers: &[ExportLayer],
    composite: &Surface,
) -> Result<Vec<u8>, IoError> {
    let size = validate(width, height, layers, composite)?;
    let mut out = Vec::with_capacity(size as usize);

    out.extend_from_slice(b"8BPS");
    push_u16(&mut out, 1);
    out.extend_from_slice(&[0u8; 6]);
    push_u16(&mut out, 4);
    push_u32(&mut out, height);
    push_u32(&mut out, width);
    push_u16(&mut out, 8);
    push_u16(&mut out, 3);
    push_u32(&mut out, 0); // color mode data
    push_u32(&mut out, 0); // image resources

    let mut raw_info_len = 2u64;
    for layer in layers {
        let lw = u64::from(layer.surface.width());
        let lh = u64::from(layer.surface.height());
        let name_len = layer.name.len();
        let pad = (4 - ((1 + name_len) % 4)) % 4;
        raw_info_len += 67 + name_len as u64 + pad as u64 + 4 * (2 + lw * lh);
    }
    let layer_info_len = raw_info_len + (raw_info_len % 2);
    let mask_len = 4 + layer_info_len + 4;

    push_u32(&mut out, mask_len as u32);
    push_u32(&mut out, layer_info_len as u32);
    push_u16(&mut out, layers.len() as u16);
    for layer in layers {
        write_layer_record(&mut out, layer);
    }
    for layer in layers {
        let rgba = layer.surface.to_rgba();
        for channel in 0..4 {
            push_u16(&mut out, 0);
            out.extend(rgba.as_chunks::<4>().0.iter().map(|pixel| pixel[channel]));
        }
    }
    if raw_info_len % 2 == 1 {
        out.push(0);
    }
    push_u32(&mut out, 0); // global layer mask info

    push_u16(&mut out, 0); // RAW composite
    write_planes(&mut out, composite);
    Ok(out)
}

fn validate(
    width: u32,
    height: u32,
    layers: &[ExportLayer],
    composite: &Surface,
) -> Result<u64, IoError> {
    let canvas_pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || canvas_pixels > MAX_PIXELS as u64
    {
        return Err(IoError::InvalidDimensions(width, height));
    }
    if composite.width() != width || composite.height() != height {
        return Err(IoError::InvalidImage(format!(
            "composite is {}x{}, canvas is {width}x{height}",
            composite.width(),
            composite.height()
        )));
    }
    if layers.is_empty() {
        return Err(IoError::InvalidImage(
            "PSD export needs at least one layer".to_owned(),
        ));
    }
    if layers.len() > MAX_LAYERS {
        return Err(IoError::TooLarge {
            what: "PSD layers",
            limit: MAX_LAYERS,
        });
    }

    let mut layer_info_len = 2u64;
    let mut total_layer_pixels = 0u64;
    for layer in layers {
        if !(0.0..=1.0).contains(&layer.opacity) {
            return Err(IoError::InvalidImage(format!(
                "layer opacity {} is outside 0..=1",
                layer.opacity
            )));
        }
        let name_len = layer.name.len();
        if name_len > MAX_NAME_BYTES {
            return Err(IoError::InvalidImage(
                "layer name exceeds 255 bytes".to_owned(),
            ));
        }
        let (lw, lh) = (layer.surface.width(), layer.surface.height());
        if lw == 0 || lh == 0 {
            return Err(IoError::InvalidImage("layer rectangle is empty".to_owned()));
        }
        let right = i64::from(layer.left) + i64::from(lw);
        let bottom = i64::from(layer.top) + i64::from(lh);
        if layer.left < 0 || layer.top < 0 || right > i64::from(width) || bottom > i64::from(height)
        {
            return Err(IoError::InvalidImage(
                "layer rectangle extends outside the canvas".to_owned(),
            ));
        }
        let pixels = u64::from(lw) * u64::from(lh);
        total_layer_pixels += pixels;
        if total_layer_pixels > MAX_PIXELS as u64 {
            return Err(IoError::TooLarge {
                what: "PSD layer pixels",
                limit: MAX_PIXELS,
            });
        }
        let pad = (4 - ((1 + name_len) % 4)) % 4;
        layer_info_len += 67 + name_len as u64 + pad as u64 + 4 * (2 + pixels);
    }
    let layer_info_len = layer_info_len + (layer_info_len % 2);
    let size = 26 + 4 + 4 + 4 + (4 + layer_info_len + 4) + 2 + 4 * canvas_pixels;
    if size > MAX_PSD_BYTES as u64 {
        return Err(IoError::TooLarge {
            what: "PSD file",
            limit: MAX_PSD_BYTES,
        });
    }
    Ok(size)
}

fn write_layer_record(out: &mut Vec<u8>, layer: &ExportLayer) {
    let lw = layer.surface.width() as i32;
    let lh = layer.surface.height() as i32;
    out.extend_from_slice(&layer.top.to_be_bytes());
    out.extend_from_slice(&layer.left.to_be_bytes());
    out.extend_from_slice(&(layer.top + lh).to_be_bytes());
    out.extend_from_slice(&(layer.left + lw).to_be_bytes());

    out.extend_from_slice(&4u16.to_be_bytes());
    let channel_len = 2 + layer.surface.width() * layer.surface.height();
    for id in [0i16, 1, 2, -1] {
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&channel_len.to_be_bytes());
    }
    out.extend_from_slice(b"8BIM");
    out.extend_from_slice(blend_key(layer.blend_mode));
    out.push((layer.opacity * 255.0).round() as u8);
    out.push(0); // clipping
    out.push(if layer.visible { 0 } else { 0x02 });
    out.push(0); // filler

    let name = layer.name.as_bytes();
    let pad = (4 - ((1 + name.len()) % 4)) % 4;
    out.extend_from_slice(&((9 + name.len() + pad) as u32).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // layer mask data
    out.extend_from_slice(&0u32.to_be_bytes()); // blending ranges
    out.push(name.len() as u8);
    out.extend_from_slice(name);
    out.resize(out.len() + pad, 0);
}

fn blend_key(mode: BlendMode) -> &'static [u8; 4] {
    match mode {
        // Erase has no PSD blend key in the supported subset; lossy Normal.
        BlendMode::Normal | BlendMode::Erase => b"norm",
        BlendMode::Multiply => b"mul ",
        BlendMode::Screen => b"scrn",
    }
}

fn write_planes(out: &mut Vec<u8>, surface: &Surface) {
    let rgba = surface.to_rgba();
    for channel in 0..4 {
        out.extend(rgba.as_chunks::<4>().0.iter().map(|pixel| pixel[channel]));
    }
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::psd_image::import_psd;
    use mocraft_core::Color;

    fn filled_surface(width: u32, height: u32, seed: u8) -> Surface {
        let mut surface = Surface::new(width, height);
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                let i = (y as u32 * width + x as u32) as u8;
                surface.set(
                    x,
                    y,
                    Color::rgba(
                        i.wrapping_mul(7).wrapping_add(seed),
                        seed,
                        90,
                        i.wrapping_add(seed),
                    ),
                );
            }
        }
        surface
    }

    fn layer(
        name: &str,
        left: i32,
        top: i32,
        surface: Surface,
        blend_mode: BlendMode,
    ) -> ExportLayer {
        ExportLayer {
            name: name.to_owned(),
            visible: true,
            opacity: 1.0,
            blend_mode,
            left,
            top,
            surface,
        }
    }

    #[test]
    fn export_round_trips_layers_composite_and_blend_modes() {
        let background = filled_surface(3, 2, 10);
        let mut multiply = layer(
            "Multiply",
            1,
            1,
            filled_surface(2, 1, 20),
            BlendMode::Multiply,
        );
        multiply.opacity = 0.5;
        let mut screen = layer(
            "Café Screen",
            0,
            0,
            filled_surface(1, 1, 30),
            BlendMode::Screen,
        );
        screen.visible = false;
        screen.opacity = 64.0 / 255.0;
        let erase = layer("Erase", 2, 0, filled_surface(1, 2, 40), BlendMode::Erase);
        let layers = [
            layer("Background", 0, 0, background.clone(), BlendMode::Normal),
            multiply,
            screen.clone(),
            erase.clone(),
        ];
        let composite = filled_surface(3, 2, 99);

        let bytes = export_psd(3, 2, &layers, &composite).expect("export");
        let imported = import_psd(&bytes).expect("import");

        assert_eq!((imported.width, imported.height), (3, 2));
        assert_eq!(imported.layers.len(), 4);

        let bg = &imported.layers[0];
        assert_eq!(bg.name, "Background");
        assert!(bg.visible);
        assert_eq!(bg.opacity, 1.0);
        assert_eq!(bg.blend_mode, BlendMode::Normal);
        assert_eq!((bg.left, bg.top), (0, 0));
        assert_eq!(bg.pixels, background);

        let mul = &imported.layers[1];
        assert_eq!(mul.name, "Multiply");
        assert!((mul.opacity - 128.0 / 255.0).abs() < 1.0 / 255.0);
        assert_eq!(mul.blend_mode, BlendMode::Multiply);
        assert_eq!((mul.left, mul.top), (1, 1));
        assert_eq!((mul.pixels.width(), mul.pixels.height()), (2, 1));

        let scr = &imported.layers[2];
        assert_eq!(scr.name, "Café Screen");
        assert!(!scr.visible);
        assert!((scr.opacity - 64.0 / 255.0).abs() < 1e-6);
        assert_eq!(scr.blend_mode, BlendMode::Screen);
        assert_eq!(scr.pixels, screen.surface);

        let era = &imported.layers[3];
        assert_eq!(era.name, "Erase");
        assert_eq!(era.blend_mode, BlendMode::Normal);
        assert_eq!((era.left, era.top), (2, 0));
        assert_eq!(era.pixels, erase.surface);

        let mut tail = vec![0u8, 0];
        let rgba = composite.to_rgba();
        for channel in 0..4 {
            tail.extend(rgba.as_chunks::<4>().0.iter().map(|pixel| pixel[channel]));
        }
        assert!(bytes.ends_with(&tail), "merged composite must be present");
    }

    #[test]
    fn offset_layer_round_trip_preserves_bounds_and_pixels() {
        let base = filled_surface(4, 3, 1);
        let patch = filled_surface(2, 2, 2);
        let layers = [
            layer("Base", 0, 0, base.clone(), BlendMode::Normal),
            layer("Patch", 2, 1, patch.clone(), BlendMode::Normal),
        ];
        let bytes = export_psd(4, 3, &layers, &base).expect("export");
        let imported = import_psd(&bytes).expect("import");
        assert_eq!(imported.layers.len(), 2);
        let got = &imported.layers[1];
        assert_eq!((got.left, got.top), (2, 1));
        assert_eq!((got.pixels.width(), got.pixels.height()), (2, 2));
        assert_eq!(got.pixels, patch);
    }

    #[test]
    fn invalid_exports_are_rejected_with_typed_errors() {
        let base = filled_surface(2, 2, 1);
        let layers = [layer("Base", 0, 0, base.clone(), BlendMode::Normal)];

        let mut bad_opacity = layers.clone();
        bad_opacity[0].opacity = 1.5;
        assert!(matches!(
            export_psd(2, 2, &bad_opacity, &base),
            Err(IoError::InvalidImage(_))
        ));
        bad_opacity[0].opacity = f32::NAN;
        assert!(matches!(
            export_psd(2, 2, &bad_opacity, &base),
            Err(IoError::InvalidImage(_))
        ));

        let mut outside = layers.clone();
        outside[0].left = 1;
        assert!(matches!(
            export_psd(2, 2, &outside, &base),
            Err(IoError::InvalidImage(_))
        ));
        outside[0].left = -1;
        assert!(matches!(
            export_psd(2, 2, &outside, &base),
            Err(IoError::InvalidImage(_))
        ));

        assert!(matches!(
            export_psd(2, 2, &[], &base),
            Err(IoError::InvalidImage(_))
        ));
        assert!(matches!(
            export_psd(3, 2, &layers, &base),
            Err(IoError::InvalidImage(_))
        ));
        assert_eq!(
            export_psd(MAX_SIDE + 1, 1, &layers, &base),
            Err(IoError::InvalidDimensions(MAX_SIDE + 1, 1))
        );
        assert_eq!(
            export_psd(20_000, 20_000, &layers, &Surface::new(1, 1)),
            Err(IoError::InvalidDimensions(20_000, 20_000))
        );

        let too_many: Vec<ExportLayer> = (0..=MAX_LAYERS)
            .map(|i| layer("L", 0, 0, filled_surface(1, 1, i as u8), BlendMode::Normal))
            .collect();
        assert_eq!(
            export_psd(1, 1, &too_many, &Surface::new(1, 1)),
            Err(IoError::TooLarge {
                what: "PSD layers",
                limit: MAX_LAYERS,
            })
        );

        let long_name = vec![layer(
            &"n".repeat(256),
            0,
            0,
            filled_surface(1, 1, 1),
            BlendMode::Normal,
        )];
        assert!(matches!(
            export_psd(1, 1, &long_name, &Surface::new(1, 1)),
            Err(IoError::InvalidImage(_))
        ));
    }
}
