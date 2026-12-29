//! Project save/load binding for documents, layer pixels, and selection masks.
//!
//! Container chunk layout (little-endian, see `mocraft-io::container`):
//! - `DOC ` — version u16 (1), name len u32 + UTF-8 name bytes, width u32,
//!   height u32, active layer id u64, layer count u32, then per layer: id u64,
//!   name len u32 + UTF-8 bytes, visible u8, opacity f32 bits u32,
//!   blend mode u8 (0=Normal, 1=Multiply, 2=Screen, 3=Erase).
//! - `LYR ` — layer id u64, then PNG bytes (straight-alpha RGBA8).
//! - `SEL ` — width u32, height u32, then `width * height` coverage bytes in
//!   row-major order (0=outside, 1..=255=coverage).
//! - `END ` — optional terminator; any chunk after it is rejected.
//!
//! Only version 1 is accepted. Saved layer ids are not preserved: core assigns
//! sequential ids from 1 on load. `LYR ` chunks are matched to rebuilt layers
//! by saved layer id. Names are capped at 1024 bytes, layers at 4096, and
//! canvas pixels at `mocraft_io::png_image::MAX_PIXELS`; save rejects projects
//! beyond those limits so every saved project can be loaded back.

pub mod package;

pub use package::{
    LinkedResource, LinkedResourceInput, PackageError, PackageManifest, UnpackedPackage,
    linked_checksum, pack_project, unpack_project, verify_linked, write_back_linked,
};

use std::fmt;

use mocraft_core::{BlendMode, CoreError, Document, Size};
use mocraft_io::IoError;
use mocraft_io::container::{ContainerReader, ContainerWriter};
use mocraft_io::png_image::{MAX_PIXELS, decode_png, encode_png};
use mocraft_raster::SelectionMask;
use mocraft_render::{LayerPixels, compose};

const VERSION: u16 = 1;
const MAX_STRINGS: usize = 1024;
const MAX_LAYERS: u32 = 4096;
const MAX_MASK_BYTES: usize = 64 * 1024 * 1024;
const MAX_DIMENSION: u32 = 4096;
/// Aggregate decoded layer pixels allowed per project load.
const MAX_TOTAL_LAYER_PIXELS: u64 = MAX_PIXELS as u64;

/// A serializable document with its per-layer pixels and optional selection.
#[derive(Clone, Debug)]
pub struct Project {
    pub document: Document,
    pub pixels: LayerPixels,
    pub selection: Option<SelectionMask>,
}

/// Errors from saving, loading, or exporting a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectError {
    Io(IoError),
    Core(CoreError),
    UnsupportedVersion(u16),
    Malformed(&'static str),
    MissingDocument,
    DuplicateDocument,
    MissingLayer(u64),
    MissingPixels(u64),
    DuplicatePixels(u64),
    UnknownChunk([u8; 4]),
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Core(e) => write!(f, "core error: {e:?}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported project version {v}"),
            Self::Malformed(what) => write!(f, "malformed project: {what}"),
            Self::MissingDocument => f.write_str("missing DOC chunk"),
            Self::DuplicateDocument => f.write_str("duplicate DOC chunk"),
            Self::MissingLayer(id) => write!(f, "missing LYR chunk for layer {id}"),
            Self::MissingPixels(id) => write!(f, "pixels missing for layer {id}"),
            Self::DuplicatePixels(id) => write!(f, "duplicate LYR chunk for layer {id}"),
            Self::UnknownChunk(kind) => {
                write!(f, "unknown chunk {:?}", String::from_utf8_lossy(kind))
            }
        }
    }
}

impl std::error::Error for ProjectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<IoError> for ProjectError {
    fn from(e: IoError) -> Self {
        Self::Io(e)
    }
}

impl From<CoreError> for ProjectError {
    fn from(e: CoreError) -> Self {
        Self::Core(e)
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ProjectError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(ProjectError::Malformed("length overflow"))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(ProjectError::Malformed("truncated payload"))?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, ProjectError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, ProjectError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, ProjectError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, ProjectError> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn string(&mut self) -> Result<String, ProjectError> {
        let len = self.u32()? as usize;
        if len > MAX_STRINGS {
            return Err(ProjectError::Malformed("string too long"));
        }
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| ProjectError::Malformed("invalid UTF-8"))
    }

    fn done(&self) -> Result<(), ProjectError> {
        if self.pos == self.bytes.len() {
            Ok(())
        } else {
            Err(ProjectError::Malformed("trailing bytes in payload"))
        }
    }
}

fn mode_byte(mode: BlendMode) -> u8 {
    match mode {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
        BlendMode::Screen => 2,
        BlendMode::Erase => 3,
    }
}

fn byte_mode(byte: u8) -> Result<BlendMode, ProjectError> {
    match byte {
        0 => Ok(BlendMode::Normal),
        1 => Ok(BlendMode::Multiply),
        2 => Ok(BlendMode::Screen),
        3 => Ok(BlendMode::Erase),
        _ => Err(ProjectError::Malformed("unknown blend mode")),
    }
}

fn push_string(out: &mut Vec<u8>, value: &str) -> Result<(), ProjectError> {
    if value.len() > MAX_STRINGS {
        return Err(ProjectError::Malformed("string too long"));
    }
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn checked_size(size: Size) -> Result<Size, ProjectError> {
    let pixels = u64::from(size.width) * u64::from(size.height);
    if size.width == 0
        || size.height == 0
        || size.width > MAX_DIMENSION
        || size.height > MAX_DIMENSION
        || pixels > MAX_PIXELS as u64
    {
        return Err(ProjectError::Malformed("invalid canvas size"));
    }
    Ok(size)
}

fn checked_mask_size(mask: &SelectionMask) -> Result<(), ProjectError> {
    let pixels = (mask.width() as usize)
        .checked_mul(mask.height() as usize)
        .ok_or(ProjectError::Malformed("mask size overflow"))?;
    if mask.width() == 0 || mask.height() == 0 || pixels > MAX_MASK_BYTES {
        return Err(ProjectError::Malformed("invalid mask size"));
    }
    Ok(())
}

/// Serialize a project into a chunked container.
pub fn save_project(project: &Project) -> Result<Vec<u8>, ProjectError> {
    let layers = project.document.layers();
    if layers.is_empty() || layers.len() > MAX_LAYERS as usize {
        return Err(ProjectError::Malformed("invalid layer count"));
    }
    if let Some(mask) = &project.selection {
        checked_mask_size(mask)?;
    }
    let mut writer = ContainerWriter::new();
    let mut doc = Vec::new();
    doc.extend_from_slice(&VERSION.to_le_bytes());
    push_string(&mut doc, project.document.name())?;
    let size = checked_size(project.document.size())?;
    doc.extend_from_slice(&size.width.to_le_bytes());
    doc.extend_from_slice(&size.height.to_le_bytes());
    let active = project.document.active_layer_id().map_or(0, |id| id.0);
    doc.extend_from_slice(&active.to_le_bytes());
    doc.extend_from_slice(&(layers.len() as u32).to_le_bytes());
    for layer in layers {
        doc.extend_from_slice(&layer.id().0.to_le_bytes());
        push_string(&mut doc, layer.name())?;
        doc.push(u8::from(layer.visible()));
        doc.extend_from_slice(&layer.opacity().to_bits().to_le_bytes());
        doc.push(mode_byte(layer.blend_mode()));
    }
    writer.push(*b"DOC ", &doc)?;

    for layer in layers {
        let surface = project
            .pixels
            .get(layer.id())
            .ok_or(ProjectError::MissingPixels(layer.id().0))?;
        let mut payload = layer.id().0.to_le_bytes().to_vec();
        payload.extend_from_slice(&encode_png(surface)?);
        writer.push(*b"LYR ", &payload)?;
    }

    if let Some(mask) = &project.selection {
        let mut payload = mask.width().to_le_bytes().to_vec();
        payload.extend_from_slice(&mask.height().to_le_bytes());
        for y in 0..mask.height() as i32 {
            for x in 0..mask.width() as i32 {
                payload.push(mask.get(x, y).unwrap_or(0));
            }
        }
        writer.push(*b"SEL ", &payload)?;
    }
    writer.push(*b"END ", &[])?;
    Ok(writer.finish())
}

/// Parse a project from a chunked container, rejecting malformed input.
pub fn load_project(bytes: &[u8]) -> Result<Project, ProjectError> {
    load_project_limited(bytes, MAX_TOTAL_LAYER_PIXELS)
}

fn load_project_limited(
    bytes: &[u8],
    max_total_layer_pixels: u64,
) -> Result<Project, ProjectError> {
    let mut reader = ContainerReader::new(bytes)?;
    let mut doc_chunk = None;
    let mut lyr_chunks = Vec::new();
    let mut sel_chunk = None;
    let mut ended = false;

    while let Some(chunk) = reader.next_chunk()? {
        if ended {
            return Err(ProjectError::Malformed("chunk after END"));
        }
        match &chunk.kind {
            b"DOC " if doc_chunk.is_none() => doc_chunk = Some(chunk.payload),
            b"DOC " => return Err(ProjectError::DuplicateDocument),
            b"LYR " => lyr_chunks.push(chunk.payload),
            b"SEL " if sel_chunk.is_none() => sel_chunk = Some(chunk.payload),
            b"SEL " => return Err(ProjectError::Malformed("duplicate SEL chunk")),
            b"END " => ended = true,
            other => return Err(ProjectError::UnknownChunk(*other)),
        }
    }

    let doc_bytes = doc_chunk.ok_or(ProjectError::MissingDocument)?;
    let mut doc = Reader::new(&doc_bytes);
    let version = doc.u16()?;
    if version != VERSION {
        return Err(ProjectError::UnsupportedVersion(version));
    }
    let name = doc.string()?;
    let width = doc.u32()?;
    let height = doc.u32()?;
    checked_size(Size::new(width, height))?;
    let active = doc.u64()?;
    let count = doc.u32()?;
    if count == 0 || count > MAX_LAYERS || count as usize != lyr_chunks.len() {
        return Err(ProjectError::Malformed("layer count mismatch"));
    }

    struct SavedLayer {
        id: u64,
        name: String,
        visible: bool,
        opacity: u32,
        mode: BlendMode,
    }
    let mut saved = Vec::with_capacity(count as usize);
    for _ in 0..count {
        saved.push(SavedLayer {
            id: doc.u64()?,
            name: doc.string()?,
            visible: match doc.u8()? {
                0 => false,
                1 => true,
                _ => return Err(ProjectError::Malformed("invalid visible flag")),
            },
            opacity: doc.u32()?,
            mode: byte_mode(doc.u8()?)?,
        });
    }
    doc.done()?;

    let mut document = Document::new(name, Size::new(width, height));
    let mut ids = Vec::with_capacity(count as usize);
    ids.push(
        document
            .active_layer_id()
            .ok_or(ProjectError::MissingLayer(0))?,
    );
    for layer in saved.iter().skip(1) {
        ids.push(document.add_layer(layer.name.clone())?);
    }
    for (i, layer) in saved.iter().enumerate() {
        document.rename_layer(ids[i], layer.name.clone())?;
        document.set_layer_visible(ids[i], layer.visible)?;
        document.set_layer_opacity(ids[i], f32::from_bits(layer.opacity))?;
        document.set_blend_mode(ids[i], layer.mode)?;
    }
    let active_index = saved
        .iter()
        .position(|l| l.id == active)
        .ok_or(ProjectError::MissingLayer(active))?;
    document.set_active_layer(ids[active_index])?;

    let mut pixels = LayerPixels::new();
    let mut seen = vec![false; saved.len()];
    let mut total_layer_pixels = 0u64;
    for payload in &lyr_chunks {
        let mut chunk = Reader::new(payload);
        let id = chunk.u64()?;
        let index = saved
            .iter()
            .position(|l| l.id == id)
            .ok_or(ProjectError::MissingLayer(id))?;
        if seen[index] {
            return Err(ProjectError::DuplicatePixels(id));
        }
        seen[index] = true;
        let surface = decode_png(chunk.take(chunk.bytes.len() - chunk.pos)?)?;
        let layer_pixels = u64::from(surface.width()) * u64::from(surface.height());
        total_layer_pixels = total_layer_pixels
            .checked_add(layer_pixels)
            .ok_or(ProjectError::Malformed("layer pixel budget overflow"))?;
        if total_layer_pixels > max_total_layer_pixels {
            return Err(ProjectError::Malformed("layer pixel budget exceeded"));
        }
        pixels.insert(ids[index], surface);
    }
    for (i, flag) in seen.iter().enumerate() {
        if !flag {
            return Err(ProjectError::MissingPixels(saved[i].id));
        }
    }

    let selection = match sel_chunk {
        None => None,
        Some(payload) => {
            let mut sel = Reader::new(&payload);
            let w = sel.u32()?;
            let h = sel.u32()?;
            let expected = (w as usize)
                .checked_mul(h as usize)
                .ok_or(ProjectError::Malformed("mask size overflow"))?;
            if w == 0
                || h == 0
                || expected > MAX_MASK_BYTES
                || expected != sel.bytes.len() - sel.pos
            {
                return Err(ProjectError::Malformed("invalid mask size"));
            }
            let mut mask = SelectionMask::new(w, h);
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    mask.set(x, y, u16::from(sel.u8()?));
                }
            }
            sel.done()?;
            Some(mask)
        }
    };

    Ok(Project {
        document,
        pixels,
        selection,
    })
}

/// Encode the composed project surface as PNG bytes.
pub fn export_png(project: &Project) -> Result<Vec<u8>, ProjectError> {
    checked_size(project.document.size())?;
    Ok(encode_png(&compose(&project.document, &project.pixels))?)
}

#[cfg(test)]
mod tests;
