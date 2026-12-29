//! Clean-room PSD layer import for [`mocraft_raster::Surface`].
//!
//! Only the common 8-bit RGB case is supported: RAW and PackBits RLE
//! channels, alpha from channel id `-1` (straight RGBA8; opaque when the
//! channel is absent). 16-bit, CMYK, Grayscale, and ZIP-compressed data are
//! rejected with typed [`IoError`]s.
//!
//! Layers are returned in PSD file order, bottom to top, matching
//! `Document::layers`. Each layer's `pixels` surface covers the layer's own
//! rectangle, positioned at `(left, top)` in document space. A PSD with no
//! layer records falls back to its merged composite image data as a single
//! visible, opaque, normal-blend layer named `"Composite"` at the document
//! origin.

use mocraft_core::{BlendMode, Color};
use mocraft_raster::Surface;

use crate::IoError;
use crate::png_image::MAX_PIXELS;

/// Largest accepted document or layer side length in pixels.
pub const MAX_SIDE: u32 = 30_000;
/// Largest accepted PSD file size in bytes.
pub const MAX_PSD_BYTES: usize = 256 * 1024 * 1024;
/// Largest accepted number of layer records.
pub const MAX_LAYERS: usize = 4096;

const MAX_CHANNELS: u16 = 56;

/// A decoded PSD layer.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedLayer {
    pub name: String,
    pub visible: bool,
    /// Opacity in `0.0..=1.0` (PSD stores 0..=255).
    pub opacity: f32,
    pub blend_mode: BlendMode,
    /// Horizontal offset of the layer rectangle in document space.
    pub left: i32,
    /// Vertical offset of the layer rectangle in document space.
    pub top: i32,
    /// Straight-alpha RGBA8 pixels of the layer's own rectangle.
    pub pixels: Surface,
}

/// Result of importing a PSD document.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedPsd {
    pub width: u32,
    pub height: u32,
    /// Layers in PSD file order: bottom first, then top.
    pub layers: Vec<ImportedLayer>,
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

    fn read_i16(&mut self) -> Result<i16, IoError> {
        Ok(self.read_u16()? as i16)
    }

    fn read_u32(&mut self) -> Result<u32, IoError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, IoError> {
        Ok(self.read_u32()? as i32)
    }
}

struct ChannelInfo {
    id: i16,
    len: usize,
}

struct LayerRecord {
    name: String,
    visible: bool,
    opacity: f32,
    blend_mode: BlendMode,
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    channels: Vec<ChannelInfo>,
}

/// Import the layers of an 8-bit RGB PSD file.
pub fn import_psd(bytes: &[u8]) -> Result<ImportedPsd, IoError> {
    if bytes.len() > MAX_PSD_BYTES {
        return Err(IoError::TooLarge {
            what: "PSD file",
            limit: MAX_PSD_BYTES,
        });
    }

    let mut r = Cursor::new(bytes);
    if r.read_bytes(4)? != b"8BPS" {
        return Err(IoError::BadHeader);
    }
    let version = r.read_u16()?;
    if version != 1 {
        return Err(IoError::InvalidImage(format!(
            "unsupported PSD version {version}"
        )));
    }
    if r.read_bytes(6)?.iter().any(|&b| b != 0) {
        return Err(IoError::BadHeader);
    }
    let channels = r.read_u16()?;
    if !(1..=MAX_CHANNELS).contains(&channels) {
        return Err(IoError::InvalidImage(format!(
            "invalid PSD channel count {channels}"
        )));
    }
    let height = r.read_u32()?;
    let width = r.read_u32()?;
    let depth = r.read_u16()?;
    if depth != 8 {
        return Err(IoError::InvalidImage(format!(
            "unsupported PSD depth {depth}; only 8-bit is supported"
        )));
    }
    let color_mode = r.read_u16()?;
    if color_mode != 3 {
        return Err(IoError::InvalidImage(format!(
            "unsupported PSD color mode {color_mode}; only RGB is supported"
        )));
    }
    check_document_dimensions(width, height)?;

    let color_mode_len = r.read_u32()? as usize;
    r.skip(color_mode_len)?;
    let resources_len = r.read_u32()? as usize;
    r.skip(resources_len)?;
    let mask_len = r.read_u32()? as usize;
    let mask_section = r.read_bytes(mask_len)?;

    let mut layers = parse_layer_and_mask(mask_section)?;
    let composite = read_composite(&mut r, width, height, channels)?;
    if r.remaining() != 0 {
        return Err(IoError::Truncated);
    }

    if layers.is_empty() {
        layers.push(ImportedLayer {
            name: "Composite".to_owned(),
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            left: 0,
            top: 0,
            pixels: composite,
        });
    }

    Ok(ImportedPsd {
        width,
        height,
        layers,
    })
}

fn check_document_dimensions(width: u32, height: u32) -> Result<(), IoError> {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || pixels > MAX_PIXELS as u64
    {
        return Err(IoError::InvalidDimensions(width, height));
    }
    Ok(())
}

fn check_layer_dimensions(width: i64, height: i64) -> Result<(u32, u32), IoError> {
    if width < 0 || height < 0 {
        return Err(IoError::InvalidImage(
            "layer rectangle is inverted".to_owned(),
        ));
    }
    let to_u32 = |value: i64| u32::try_from(value).unwrap_or(u32::MAX);
    let (ew, eh) = (to_u32(width), to_u32(height));
    if width > i64::from(MAX_SIDE) || height > i64::from(MAX_SIDE) {
        return Err(IoError::InvalidDimensions(ew, eh));
    }
    if width * height > MAX_PIXELS as i64 {
        return Err(IoError::InvalidDimensions(ew, eh));
    }
    Ok((ew, eh))
}

fn parse_layer_and_mask(section: &[u8]) -> Result<Vec<ImportedLayer>, IoError> {
    if section.is_empty() {
        return Ok(Vec::new());
    }
    let mut r = Cursor::new(section);
    let layer_info_len = r.read_u32()? as usize;
    if layer_info_len == 0 {
        return Ok(Vec::new());
    }
    let layer_info = r.read_bytes(layer_info_len)?;
    parse_layer_info(layer_info)
}

fn parse_layer_info(data: &[u8]) -> Result<Vec<ImportedLayer>, IoError> {
    let mut r = Cursor::new(data);
    let count = r.read_i16()?.unsigned_abs() as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    if count > MAX_LAYERS {
        return Err(IoError::TooLarge {
            what: "PSD layers",
            limit: MAX_LAYERS,
        });
    }

    let mut records = Vec::with_capacity(count);
    let mut total_pixels = 0usize;
    for _ in 0..count {
        let record = parse_layer_record(&mut r, &mut total_pixels)?;
        records.push(record);
    }

    let mut layers = Vec::with_capacity(count);
    for record in records {
        layers.push(read_layer_pixels(&mut r, record)?);
    }
    Ok(layers)
}

fn parse_layer_record(
    r: &mut Cursor<'_>,
    total_pixels: &mut usize,
) -> Result<LayerRecord, IoError> {
    let top = r.read_i32()?;
    let left = r.read_i32()?;
    let bottom = r.read_i32()?;
    let right = r.read_i32()?;
    let (width, height) = check_layer_dimensions(
        i64::from(right) - i64::from(left),
        i64::from(bottom) - i64::from(top),
    )?;
    let pixels = u64::from(width) * u64::from(height);
    let new_total = u64::try_from(*total_pixels)
        .unwrap_or(u64::MAX)
        .saturating_add(pixels);
    if new_total > MAX_PIXELS as u64 {
        return Err(IoError::TooLarge {
            what: "PSD layer pixels",
            limit: MAX_PIXELS,
        });
    }
    *total_pixels = new_total as usize;

    let channel_count = r.read_u16()?;
    if !(1..=MAX_CHANNELS).contains(&channel_count) {
        return Err(IoError::InvalidImage(format!(
            "invalid layer channel count {channel_count}"
        )));
    }
    let mut channels = Vec::with_capacity(usize::from(channel_count));
    for _ in 0..channel_count {
        let id = r.read_i16()?;
        let len = r.read_u32()? as usize;
        channels.push(ChannelInfo { id, len });
    }

    if r.read_bytes(4)? != b"8BIM" {
        return Err(IoError::InvalidImage(
            "invalid layer blend signature".to_owned(),
        ));
    }
    let blend_mode = map_blend_mode(r.read_bytes(4)?);
    let opacity = f32::from(r.read_u8()?) / 255.0;
    let _clipping = r.read_u8()?;
    let flags = r.read_u8()?;
    let _filler = r.read_u8()?;
    let visible = flags & 0x02 == 0;
    let extra_len = r.read_u32()? as usize;
    let extra = r.read_bytes(extra_len)?;
    let name = parse_layer_extra(extra)?;

    Ok(LayerRecord {
        name,
        visible,
        opacity,
        blend_mode,
        left,
        top,
        width,
        height,
        channels,
    })
}

fn map_blend_mode(key: &[u8]) -> BlendMode {
    match key {
        b"mul " => BlendMode::Multiply,
        b"scrn" => BlendMode::Screen,
        // shortcut: only Normal, Multiply, and Screen are modelled; other PSD modes import as Normal until the core model grows more modes.
        _ => BlendMode::Normal,
    }
}

fn parse_layer_extra(extra: &[u8]) -> Result<String, IoError> {
    let mut r = Cursor::new(extra);
    let mask_len = r.read_u32()? as usize;
    r.skip(mask_len)?;
    let ranges_len = r.read_u32()? as usize;
    r.skip(ranges_len)?;

    let name_len = usize::from(r.read_u8()?);
    let name_bytes = r.read_bytes(name_len)?;
    let mut name = String::from_utf8_lossy(name_bytes).into_owned();
    let pad = (4 - ((1 + name_len) % 4)) % 4;
    r.skip(pad)?;

    while r.remaining() >= 12 {
        if r.read_bytes(4)? != b"8BIM" {
            return Err(IoError::InvalidImage(
                "invalid additional layer info signature".to_owned(),
            ));
        }
        let key = r.read_bytes(4)?;
        let len = r.read_u32()? as usize;
        let block = r.read_bytes(len)?;
        if len % 2 == 1 {
            r.skip(1)?;
        }
        if key == b"luni" {
            name = parse_unicode_name(block)?;
        }
    }
    Ok(name)
}

fn parse_unicode_name(block: &[u8]) -> Result<String, IoError> {
    let mut r = Cursor::new(block);
    let count = r.read_u32()? as usize;
    let byte_len = count.checked_mul(2).ok_or(IoError::Truncated)?;
    let bytes = r.read_bytes(byte_len)?;
    let mut units = Vec::with_capacity(count);
    for chunk in bytes.as_chunks::<2>().0 {
        units.push(u16::from_be_bytes([chunk[0], chunk[1]]));
    }
    Ok(String::from_utf16_lossy(&units))
}

fn read_layer_pixels(r: &mut Cursor<'_>, record: LayerRecord) -> Result<ImportedLayer, IoError> {
    let mut planes: [Option<Vec<u8>>; 4] = [None, None, None, None];
    for channel in &record.channels {
        let data = r.read_bytes(channel.len)?;
        let slot = match channel.id {
            0 => Some(0),
            1 => Some(1),
            2 => Some(2),
            -1 => Some(3),
            _ => None,
        };
        // Only colour and transparency channels are imported; masks and spot channels are skipped.
        let Some(slot) = slot else { continue };
        let plane = decode_channel(data, record.width, record.height)?;
        if planes[slot].is_some() {
            return Err(IoError::InvalidImage("duplicate layer channel".to_owned()));
        }
        planes[slot] = Some(plane);
    }

    let missing =
        |what: &str| IoError::InvalidImage(format!("layer is missing its {what} channel"));
    let red = planes[0].take().ok_or_else(|| missing("red"))?;
    let green = planes[1].take().ok_or_else(|| missing("green"))?;
    let blue = planes[2].take().ok_or_else(|| missing("blue"))?;
    let alpha = planes[3].take();
    let pixels = build_surface(record.width, record.height, red, green, blue, alpha)?;

    Ok(ImportedLayer {
        name: record.name,
        visible: record.visible,
        opacity: record.opacity,
        blend_mode: record.blend_mode,
        left: record.left,
        top: record.top,
        pixels,
    })
}

fn decode_channel(data: &[u8], width: u32, height: u32) -> Result<Vec<u8>, IoError> {
    let pixels = (width as usize) * (height as usize);
    if data.is_empty() {
        return if pixels == 0 {
            Ok(Vec::new())
        } else {
            Err(IoError::Truncated)
        };
    }
    if data.len() < 2 {
        return Err(IoError::Truncated);
    }
    let compression = u16::from_be_bytes([data[0], data[1]]);
    let payload = &data[2..];
    match compression {
        0 => decode_raw(payload, pixels),
        1 => decode_rle_channel(payload, width, height),
        other => Err(IoError::InvalidImage(format!(
            "unsupported PSD channel compression {other}"
        ))),
    }
}

fn decode_raw(payload: &[u8], expected: usize) -> Result<Vec<u8>, IoError> {
    if payload.len() < expected {
        return Err(IoError::Truncated);
    }
    if payload.len() > expected {
        return Err(IoError::InvalidImage(
            "channel data is larger than its bounds".to_owned(),
        ));
    }
    Ok(payload.to_vec())
}

fn decode_rle_channel(payload: &[u8], width: u32, height: u32) -> Result<Vec<u8>, IoError> {
    let w = width as usize;
    let h = height as usize;
    let counts_len = h.checked_mul(2).ok_or(IoError::Truncated)?;
    if payload.len() < counts_len {
        return Err(IoError::Truncated);
    }

    let mut counts = Vec::with_capacity(h);
    let mut total = 0usize;
    for chunk in payload[..counts_len].as_chunks::<2>().0 {
        let count = usize::from(u16::from_be_bytes([chunk[0], chunk[1]]));
        total = total.checked_add(count).ok_or(IoError::Truncated)?;
        counts.push(count);
    }
    let compressed = &payload[counts_len..];
    if compressed.len() < total {
        return Err(IoError::Truncated);
    }
    if compressed.len() > total {
        return Err(IoError::InvalidImage(
            "trailing bytes in RLE channel".to_owned(),
        ));
    }

    let mut out = Vec::with_capacity(w * h);
    let mut row = Vec::with_capacity(w);
    let mut offset = 0usize;
    for count in counts {
        let end = offset.checked_add(count).ok_or(IoError::Truncated)?;
        let row_input = compressed.get(offset..end).ok_or(IoError::Truncated)?;
        decode_packbits(row_input, w, &mut row)?;
        out.extend_from_slice(&row);
        offset = end;
    }
    Ok(out)
}

fn decode_packbits(input: &[u8], expected: usize, out: &mut Vec<u8>) -> Result<(), IoError> {
    out.clear();
    let mut i = 0usize;
    while i < input.len() && out.len() < expected {
        let header = input[i] as i8;
        i += 1;
        if header >= 0 {
            let count = usize::from(header as u8) + 1;
            let end = i.checked_add(count).ok_or(IoError::Truncated)?;
            if end > input.len() {
                return Err(IoError::Truncated);
            }
            if out.len() + count > expected {
                return Err(IoError::InvalidImage(
                    "RLE row overflows its width".to_owned(),
                ));
            }
            out.extend_from_slice(&input[i..end]);
            i = end;
        } else if header != -128 {
            let count = (1 - i32::from(header)) as usize;
            if i >= input.len() {
                return Err(IoError::Truncated);
            }
            if out.len() + count > expected {
                return Err(IoError::InvalidImage(
                    "RLE row overflows its width".to_owned(),
                ));
            }
            out.resize(out.len() + count, input[i]);
            i += 1;
        }
    }
    if out.len() != expected {
        return Err(IoError::Truncated);
    }
    if i != input.len() {
        return Err(IoError::InvalidImage(
            "trailing bytes in RLE row".to_owned(),
        ));
    }
    Ok(())
}

fn read_composite(
    r: &mut Cursor<'_>,
    width: u32,
    height: u32,
    channels: u16,
) -> Result<Surface, IoError> {
    if channels < 3 {
        return Err(IoError::InvalidImage(format!(
            "RGB composite needs at least 3 channels, got {channels}"
        )));
    }
    let w = width as usize;
    let h = height as usize;
    let pixels = w * h;
    let compression = r.read_u16()?;
    let mut planes: [Option<Vec<u8>>; 4] = [None, None, None, None];

    match compression {
        0 => {
            for c in 0..usize::from(channels) {
                let data = r.read_bytes(pixels)?;
                if let Some(slot) = planes.get_mut(c) {
                    *slot = Some(data.to_vec());
                }
            }
        }
        1 => {
            let counts_len = h
                .checked_mul(usize::from(channels))
                .and_then(|n| n.checked_mul(2))
                .ok_or(IoError::Truncated)?;
            let counts_bytes = r.read_bytes(counts_len)?;
            let mut counts = Vec::with_capacity(h * usize::from(channels));
            for chunk in counts_bytes.as_chunks::<2>().0 {
                counts.push(usize::from(u16::from_be_bytes([chunk[0], chunk[1]])));
            }
            for (c, group) in counts.chunks_exact(h).enumerate() {
                let mut plane = if c < 4 {
                    Vec::with_capacity(pixels)
                } else {
                    Vec::new()
                };
                for &count in group {
                    let compressed = r.read_bytes(count)?;
                    let mut row = Vec::with_capacity(w);
                    decode_packbits(compressed, w, &mut row)?;
                    if c < 4 {
                        plane.extend_from_slice(&row);
                    }
                }
                if c < 4 {
                    planes[c] = Some(plane);
                }
            }
        }
        other => {
            return Err(IoError::InvalidImage(format!(
                "unsupported PSD image compression {other}"
            )));
        }
    }

    let missing =
        |what: &str| IoError::InvalidImage(format!("composite is missing its {what} channel"));
    let red = planes[0].take().ok_or_else(|| missing("red"))?;
    let green = planes[1].take().ok_or_else(|| missing("green"))?;
    let blue = planes[2].take().ok_or_else(|| missing("blue"))?;
    let alpha = planes[3].take();
    build_surface(width, height, red, green, blue, alpha)
}

fn build_surface(
    width: u32,
    height: u32,
    red: Vec<u8>,
    green: Vec<u8>,
    blue: Vec<u8>,
    alpha: Option<Vec<u8>>,
) -> Result<Surface, IoError> {
    let w = width as usize;
    let h = height as usize;
    let pixels = w * h;
    let mismatch = || IoError::InvalidImage("channel size does not match layer bounds".to_owned());
    if red.len() != pixels || green.len() != pixels || blue.len() != pixels {
        return Err(mismatch());
    }
    if alpha.as_ref().is_some_and(|plane| plane.len() != pixels) {
        return Err(mismatch());
    }

    let mut surface = Surface::new(width, height);
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let a = alpha.as_ref().map_or(255, |plane| plane[i]);
            surface.set(
                x as i32,
                y as i32,
                Color::rgba(red[i], green[i], blue[i], a),
            );
        }
    }
    Ok(surface)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestLayer {
        name: &'static str,
        unicode_name: Option<&'static str>,
        visible: bool,
        opacity: u8,
        blend: [u8; 4],
        left: i32,
        top: i32,
        width: u16,
        height: u16,
        has_alpha: bool,
        rle: bool,
        rgba: Vec<[u8; 4]>,
    }

    fn be16(v: u16) -> [u8; 2] {
        v.to_be_bytes()
    }

    fn be32(v: u32) -> [u8; 4] {
        v.to_be_bytes()
    }

    fn header(width: u32, height: u32, channels: u16, depth: u16, color_mode: u16) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"8BPS");
        out.extend_from_slice(&be16(1));
        out.extend_from_slice(&[0u8; 6]);
        out.extend_from_slice(&be16(channels));
        out.extend_from_slice(&be32(height));
        out.extend_from_slice(&be32(width));
        out.extend_from_slice(&be16(depth));
        out.extend_from_slice(&be16(color_mode));
        out
    }

    fn composite_pixel(index: usize) -> [u8; 4] {
        [(index % 251) as u8, 100, 50, 255]
    }

    fn packbits_row(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let mut run = 1;
            while i + run < bytes.len() && bytes[i + run] == bytes[i] && run < 128 {
                run += 1;
            }
            if run >= 2 {
                out.push((1 - run as i16) as i8 as u8);
                out.push(bytes[i]);
                i += run;
            } else {
                let start = i;
                let mut len = 0;
                while i < bytes.len() && len < 128 {
                    if i + 1 < bytes.len() && bytes[i] == bytes[i + 1] && len > 0 {
                        break;
                    }
                    i += 1;
                    len += 1;
                }
                out.push((len - 1) as u8);
                out.extend_from_slice(&bytes[start..start + len]);
            }
        }
        out
    }

    fn encode_channel(plane: &[u8], width: u16, height: u16, rle: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if rle {
            out.extend_from_slice(&be16(1));
            let mut counts = Vec::new();
            let mut rows = Vec::new();
            for y in 0..usize::from(height) {
                let start = y * usize::from(width);
                let row = &plane[start..start + usize::from(width)];
                let encoded = packbits_row(row);
                counts.extend_from_slice(&be16(encoded.len() as u16));
                rows.extend_from_slice(&encoded);
            }
            out.extend_from_slice(&counts);
            out.extend_from_slice(&rows);
        } else {
            out.extend_from_slice(&be16(0));
            out.extend_from_slice(plane);
        }
        out
    }

    fn layer_planes(layer: &TestLayer) -> Vec<Vec<u8>> {
        let channels = if layer.has_alpha { 4 } else { 3 };
        let mut planes = vec![Vec::with_capacity(layer.rgba.len()); channels];
        for px in &layer.rgba {
            for (c, plane) in planes.iter_mut().enumerate() {
                plane.push(px[c]);
            }
        }
        planes
    }

    fn encode_layer_record(layer: &TestLayer, channel_data: &[Vec<u8>]) -> Vec<u8> {
        let mut rec = Vec::new();
        rec.extend_from_slice(&be32(layer.top as u32));
        rec.extend_from_slice(&be32(layer.left as u32));
        rec.extend_from_slice(&be32((layer.top + i32::from(layer.height)) as u32));
        rec.extend_from_slice(&be32((layer.left + i32::from(layer.width)) as u32));
        let ids: Vec<i16> = if layer.has_alpha {
            vec![0, 1, 2, -1]
        } else {
            vec![0, 1, 2]
        };
        rec.extend_from_slice(&be16(ids.len() as u16));
        for (id, data) in ids.iter().zip(channel_data) {
            rec.extend_from_slice(&be16(*id as u16));
            rec.extend_from_slice(&be32(data.len() as u32));
        }
        rec.extend_from_slice(b"8BIM");
        rec.extend_from_slice(&layer.blend);
        rec.push(layer.opacity);
        rec.push(0);
        rec.push(if layer.visible { 0 } else { 0x02 });
        rec.push(0);

        let mut extra = Vec::new();
        extra.extend_from_slice(&be32(0));
        extra.extend_from_slice(&be32(0));
        let name_bytes = layer.name.as_bytes();
        extra.push(name_bytes.len() as u8);
        extra.extend_from_slice(name_bytes);
        let pad = (4 - ((1 + name_bytes.len()) % 4)) % 4;
        let extra_len = extra.len();
        extra.resize(extra_len + pad, 0);

        if let Some(unicode_name) = layer.unicode_name {
            let units: Vec<u16> = unicode_name.encode_utf16().collect();
            let mut block = Vec::new();
            block.extend_from_slice(&be32(units.len() as u32));
            for unit in &units {
                block.extend_from_slice(&be16(*unit));
            }
            extra.extend_from_slice(b"8BIM");
            extra.extend_from_slice(b"luni");
            extra.extend_from_slice(&be32(block.len() as u32));
            extra.extend_from_slice(&block);
            if block.len() % 2 == 1 {
                extra.push(0);
            }
        }

        rec.extend_from_slice(&be32(extra.len() as u32));
        rec.extend_from_slice(&extra);
        rec
    }

    fn build_psd_with(
        width: u32,
        height: u32,
        layers: &[TestLayer],
        rle_composite: bool,
    ) -> Vec<u8> {
        let mut out = header(width, height, 4, 8, 3);
        out.extend_from_slice(&be32(0));
        out.extend_from_slice(&be32(0));

        if layers.is_empty() {
            out.extend_from_slice(&be32(0));
        } else {
            let mut records = Vec::new();
            let mut channel_blob = Vec::new();
            for layer in layers {
                let channel_data: Vec<Vec<u8>> = layer_planes(layer)
                    .iter()
                    .map(|plane| encode_channel(plane, layer.width, layer.height, layer.rle))
                    .collect();
                records.extend_from_slice(&encode_layer_record(layer, &channel_data));
                for data in &channel_data {
                    channel_blob.extend_from_slice(data);
                }
            }
            let mut layer_info = Vec::new();
            layer_info.extend_from_slice(&be16(layers.len() as u16));
            layer_info.extend_from_slice(&records);
            layer_info.extend_from_slice(&channel_blob);
            if layer_info.len() % 2 == 1 {
                layer_info.push(0);
            }
            let mut mask_section = Vec::new();
            mask_section.extend_from_slice(&be32(layer_info.len() as u32));
            mask_section.extend_from_slice(&layer_info);
            mask_section.extend_from_slice(&be32(0));
            out.extend_from_slice(&be32(mask_section.len() as u32));
            out.extend_from_slice(&mask_section);
        }

        let pixels = (width as usize) * (height as usize);
        if rle_composite {
            out.extend_from_slice(&be16(1));
            let mut counts = Vec::new();
            let mut rows = Vec::new();
            for c in 0..4usize {
                for y in 0..height as usize {
                    let row: Vec<u8> = (0..width as usize)
                        .map(|x| composite_pixel(y * width as usize + x)[c])
                        .collect();
                    let encoded = packbits_row(&row);
                    counts.extend_from_slice(&be16(encoded.len() as u16));
                    rows.extend_from_slice(&encoded);
                }
            }
            out.extend_from_slice(&counts);
            out.extend_from_slice(&rows);
        } else {
            out.extend_from_slice(&be16(0));
            for c in 0..4usize {
                for i in 0..pixels {
                    out.push(composite_pixel(i)[c]);
                }
            }
        }
        out
    }

    fn build_psd(width: u32, height: u32, layers: &[TestLayer]) -> Vec<u8> {
        build_psd_with(width, height, layers, false)
    }

    fn assert_pixel(surface: &Surface, x: i32, y: i32, expected: [u8; 4]) {
        assert_eq!(
            surface.get(x, y),
            Some(Color::rgba(
                expected[0],
                expected[1],
                expected[2],
                expected[3]
            )),
            "pixel ({x}, {y})"
        );
    }

    #[test]
    fn multi_layer_round_trip_preserves_metadata_and_pixels() {
        let bg_pixels: Vec<[u8; 4]> = (0..12).map(|i| [(i * 10) as u8, 20, 30, 255]).collect();
        let mul_pixels: Vec<[u8; 4]> = vec![
            [1, 2, 3, 0],
            [4, 5, 6, 64],
            [7, 8, 9, 128],
            [10, 11, 12, 255],
            [13, 14, 15, 0],
            [16, 17, 18, 32],
            [19, 20, 21, 96],
            [22, 23, 24, 200],
            [25, 26, 27, 1],
            [28, 29, 30, 2],
            [31, 32, 33, 3],
            [34, 35, 36, 4],
        ];
        let screen_pixels: Vec<[u8; 4]> = vec![[201, 202, 203, 204], [205, 206, 207, 208]];
        let layers = [
            TestLayer {
                name: "Background",
                unicode_name: None,
                visible: true,
                opacity: 255,
                blend: *b"norm",
                left: 0,
                top: 0,
                width: 4,
                height: 3,
                has_alpha: false,
                rle: false,
                rgba: bg_pixels.clone(),
            },
            TestLayer {
                name: "Multiply RLE",
                unicode_name: None,
                visible: true,
                opacity: 128,
                blend: *b"mul ",
                left: 0,
                top: 0,
                width: 4,
                height: 3,
                has_alpha: true,
                rle: true,
                rgba: mul_pixels.clone(),
            },
            TestLayer {
                name: "Hidden Screen",
                unicode_name: Some("Café"),
                visible: false,
                opacity: 64,
                blend: *b"scrn",
                left: 1,
                top: 1,
                width: 2,
                height: 1,
                has_alpha: true,
                rle: false,
                rgba: screen_pixels.clone(),
            },
        ];

        let psd = build_psd(4, 3, &layers);
        let imported = import_psd(&psd).expect("import");

        assert_eq!((imported.width, imported.height), (4, 3));
        assert_eq!(imported.layers.len(), 3);

        let bg = &imported.layers[0];
        assert_eq!(bg.name, "Background");
        assert!(bg.visible);
        assert_eq!(bg.opacity, 1.0);
        assert_eq!(bg.blend_mode, BlendMode::Normal);
        assert_eq!((bg.left, bg.top), (0, 0));
        assert_eq!((bg.pixels.width(), bg.pixels.height()), (4, 3));
        for (i, px) in bg_pixels.iter().enumerate() {
            assert_pixel(&bg.pixels, (i % 4) as i32, (i / 4) as i32, *px);
        }

        let mul = &imported.layers[1];
        assert_eq!(mul.name, "Multiply RLE");
        assert!(mul.visible);
        assert!((mul.opacity - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(mul.blend_mode, BlendMode::Multiply);
        assert_eq!((mul.left, mul.top), (0, 0));
        for (i, px) in mul_pixels.iter().enumerate() {
            assert_pixel(&mul.pixels, (i % 4) as i32, (i / 4) as i32, *px);
        }

        let scr = &imported.layers[2];
        assert_eq!(scr.name, "Café");
        assert!(!scr.visible);
        assert!((scr.opacity - 64.0 / 255.0).abs() < 1e-6);
        assert_eq!(scr.blend_mode, BlendMode::Screen);
        assert_eq!((scr.left, scr.top), (1, 1));
        assert_eq!((scr.pixels.width(), scr.pixels.height()), (2, 1));
        for (i, px) in screen_pixels.iter().enumerate() {
            assert_pixel(&scr.pixels, i as i32, 0, *px);
        }
    }

    #[test]
    fn unknown_blend_modes_map_to_normal() {
        assert_eq!(map_blend_mode(b"norm"), BlendMode::Normal);
        assert_eq!(map_blend_mode(b"mul "), BlendMode::Multiply);
        assert_eq!(map_blend_mode(b"scrn"), BlendMode::Screen);
        assert_eq!(map_blend_mode(b"over"), BlendMode::Normal);
        assert_eq!(map_blend_mode(b"pass"), BlendMode::Normal);
    }

    #[test]
    fn zero_layer_psd_falls_back_to_composite() {
        let psd = build_psd(3, 2, &[]);
        let imported = import_psd(&psd).expect("import");
        assert_eq!((imported.width, imported.height), (3, 2));
        assert_eq!(imported.layers.len(), 1);
        let layer = &imported.layers[0];
        assert_eq!(layer.name, "Composite");
        assert!(layer.visible);
        assert_eq!(layer.opacity, 1.0);
        assert_eq!(layer.blend_mode, BlendMode::Normal);
        assert_eq!((layer.left, layer.top), (0, 0));
        for i in 0..6 {
            assert_pixel(
                &layer.pixels,
                (i % 3) as i32,
                (i / 3) as i32,
                composite_pixel(i),
            );
        }
    }

    #[test]
    fn rle_composite_is_decoded_for_zero_layer_psd() {
        let psd = build_psd_with(3, 2, &[], true);
        let imported = import_psd(&psd).expect("import");
        let layer = &imported.layers[0];
        for i in 0..6 {
            assert_pixel(
                &layer.pixels,
                (i % 3) as i32,
                (i / 3) as i32,
                composite_pixel(i),
            );
        }
    }

    #[test]
    fn truncated_inputs_are_rejected() {
        let layers = [TestLayer {
            name: "Layer",
            unicode_name: None,
            visible: true,
            opacity: 255,
            blend: *b"norm",
            left: 0,
            top: 0,
            width: 2,
            height: 2,
            has_alpha: true,
            rle: true,
            rgba: vec![
                [1, 2, 3, 4],
                [5, 6, 7, 8],
                [9, 10, 11, 12],
                [13, 14, 15, 16],
            ],
        }];
        let psd = build_psd(2, 2, &layers);
        import_psd(&psd).expect("fixture is valid");
        for len in 0..psd.len() {
            assert!(
                import_psd(&psd[..len]).is_err(),
                "prefix of length {len} must be rejected"
            );
        }
        assert_eq!(import_psd(&psd[..10]), Err(IoError::Truncated));
    }

    #[test]
    fn malformed_header_is_rejected() {
        assert_eq!(import_psd(b"not a psd"), Err(IoError::BadHeader));
        let mut bad = header(4, 3, 4, 8, 3);
        bad[5] = 2;
        bad.extend_from_slice(b"unused");
        assert!(matches!(import_psd(&bad), Err(IoError::InvalidImage(_))));
    }

    #[test]
    fn unsupported_depth_and_color_mode_are_typed_errors() {
        for depth in [1u16, 16, 32] {
            let bytes = header(4, 3, 4, depth, 3);
            assert!(matches!(import_psd(&bytes), Err(IoError::InvalidImage(_))));
        }
        for mode in [0u16, 1, 2, 4, 7, 8, 9] {
            let bytes = header(4, 3, 4, 8, mode);
            assert!(matches!(import_psd(&bytes), Err(IoError::InvalidImage(_))));
        }
    }

    #[test]
    fn over_limit_document_dimensions_are_rejected() {
        let wide = header(MAX_SIDE + 1, 1, 4, 8, 3);
        assert_eq!(
            import_psd(&wide),
            Err(IoError::InvalidDimensions(MAX_SIDE + 1, 1))
        );
        let large = header(20_000, 20_000, 4, 8, 3);
        assert_eq!(
            import_psd(&large),
            Err(IoError::InvalidDimensions(20_000, 20_000))
        );
        let empty = header(0, 5, 4, 8, 3);
        assert_eq!(import_psd(&empty), Err(IoError::InvalidDimensions(0, 5)));
    }

    #[test]
    fn over_limit_layer_dimensions_are_rejected() {
        let mut layer_info = Vec::new();
        layer_info.extend_from_slice(&be16(1));
        layer_info.extend_from_slice(&be32(0));
        layer_info.extend_from_slice(&be32(0));
        layer_info.extend_from_slice(&be32(1));
        layer_info.extend_from_slice(&be32(MAX_SIDE + 1));
        let mut bytes = header(4, 4, 4, 8, 3);
        bytes.extend_from_slice(&be32(0));
        bytes.extend_from_slice(&be32(0));
        let mut mask = Vec::new();
        mask.extend_from_slice(&be32(layer_info.len() as u32));
        mask.extend_from_slice(&layer_info);
        bytes.extend_from_slice(&be32(mask.len() as u32));
        bytes.extend_from_slice(&mask);
        assert_eq!(
            import_psd(&bytes),
            Err(IoError::InvalidDimensions(MAX_SIDE + 1, 1))
        );
    }

    #[test]
    fn packbits_decodes_literals_runs_and_noops() {
        let mut out = Vec::new();
        decode_packbits(&[0x80, 1, 10, 20, 0xFE, 7], 5, &mut out).expect("decode");
        assert_eq!(out, vec![10, 20, 7, 7, 7]);

        assert_eq!(
            decode_packbits(&[3, 1, 2], 4, &mut out),
            Err(IoError::Truncated)
        );
        assert_eq!(
            decode_packbits(&[2, 1, 2, 3], 2, &mut out),
            Err(IoError::InvalidImage(
                "RLE row overflows its width".to_owned()
            ))
        );
    }
}
