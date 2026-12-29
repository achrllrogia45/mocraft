//! Rust-backed drawing session: document state, per-layer pixels, and compositing.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use crate::clipboard;
use mocraft_core::{BlendMode, Color, Editor, HISTORY_CAPACITY, LayerId, Point, Size};
use mocraft_io::png_image::encode_png;
use mocraft_project::{Project, load_project, save_project};
use mocraft_raster::{
    Brush, SelectionMask, StrokePoint, Surface, draw_stroke, flood_fill, flood_fill_from,
};
use mocraft_render::{Compositor, GpuCompositor, LayerPixels, SoftwareCompositor, compose};
use serde::{Deserialize, Serialize};

use crate::persist::Persist;

pub const DEFAULT_WIDTH: u32 = 1280;
pub const DEFAULT_HEIGHT: u32 = 800;
pub const MAX_DIMENSION: u32 = 4096;
const MAX_POINTS: usize = 100_000;
const SPACING: f32 = 0.5;

/// Managed session. Every command holds this lock only for the duration of its own edit.
pub struct EngineState(pub Mutex<EngineSession>);

/// One document with a pixel surface for its active layer.
pub struct EngineSession {
    editor: Editor,
    pixels: LayerPixels,
    brush: Brush,
    /// Pixel snapshots mirroring the core undo/redo history (same capacity).
    undo_pixels: VecDeque<LayerPixels>,
    redo_pixels: VecDeque<LayerPixels>,
    selection: Option<SelectionMask>,
    graphics: RenderState,
    persist: Option<Persist>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphicsMode {
    #[default]
    Auto,
    Software,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphicsBackend {
    Gpu,
    Software,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphicsInfo {
    pub mode: GraphicsMode,
    pub backend: GraphicsBackend,
    pub reason: Option<String>,
}

struct RenderState {
    mode: GraphicsMode,
    backend: GraphicsBackend,
    reason: Option<String>,
    compositor: Box<dyn Compositor>,
}

impl RenderState {
    fn new(mode: GraphicsMode) -> Self {
        match mode {
            GraphicsMode::Software => Self {
                mode,
                backend: GraphicsBackend::Software,
                reason: None,
                compositor: Box::new(SoftwareCompositor),
            },
            GraphicsMode::Auto => match shared_gpu() {
                Ok(gpu) => Self {
                    mode,
                    backend: GraphicsBackend::Gpu,
                    reason: None,
                    compositor: Box::new(gpu),
                },
                Err(reason) => Self {
                    mode,
                    backend: GraphicsBackend::Software,
                    reason: Some(reason),
                    compositor: Box::new(SoftwareCompositor),
                },
            },
        }
    }

    fn info(&self) -> GraphicsInfo {
        GraphicsInfo {
            mode: self.mode,
            backend: self.backend,
            reason: self.reason.clone(),
        }
    }
}

/// One GPU device per process, shared by sessions and retried only after process restart.
/// shortcut: a lost shared device stays lost until restart; reinitialize on explicit auto switch if hot-plug recovery matters.
fn shared_gpu() -> Result<GpuCompositor, String> {
    static GPU: OnceLock<Result<GpuCompositor, String>> = OnceLock::new();
    GPU.get_or_init(|| GpuCompositor::new().map_err(|error| error.to_string()))
        .clone()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DocumentInfo {
    pub width: u32,
    pub height: u32,
    pub active_layer_id: u64,
    pub graphics: GraphicsInfo,
}

/// One row of the layers panel, serialized bottom→top (document order).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LayerInfo {
    pub id: u64,
    pub name: String,
    pub visible: bool,
    pub opacity: f32,
    pub blend: String,
    pub active: bool,
}

/// The panel payload: layer rows plus a fresh composite after each edit.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LayersResult {
    pub layers: Vec<LayerInfo>,
    #[serde(flatten)]
    pub frame: Frame,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadResult {
    #[serde(flatten)]
    pub frame: Frame,
    pub title: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StrokePointInput {
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrushInput {
    pub radius: f32,
    pub hardness: f32,
    pub color: [u8; 4],
    pub opacity: f32,
    pub blend: BlendModeInput,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BlendModeInput {
    Normal,
    Multiply,
    Screen,
    Erase,
}

impl From<BlendModeInput> for BlendMode {
    fn from(value: BlendModeInput) -> Self {
        match value {
            BlendModeInput::Normal => Self::Normal,
            BlendModeInput::Multiply => Self::Multiply,
            BlendModeInput::Screen => Self::Screen,
            BlendModeInput::Erase => Self::Erase,
        }
    }
}

impl From<BlendMode> for BlendModeInput {
    fn from(value: BlendMode) -> Self {
        match value {
            BlendMode::Normal => Self::Normal,
            BlendMode::Multiply => Self::Multiply,
            BlendMode::Screen => Self::Screen,
            BlendMode::Erase => Self::Erase,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub graphics: GraphicsInfo,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryFrame {
    #[serde(flatten)]
    pub frame: Frame,
    pub changed: bool,
}

/// A brush fixed at creation time; session defaults match the UI's initial controls.
impl EngineSession {
    pub fn new(width: u32, height: u32, title: &str) -> Self {
        Self::new_with_graphics(width, height, title, GraphicsMode::Auto)
    }

    fn new_with_graphics(width: u32, height: u32, title: &str, mode: GraphicsMode) -> Self {
        let editor = Editor::new(title, Size::new(width, height));
        let mut pixels = LayerPixels::new();
        let id = editor.active_layer_id().expect("document has one layer");
        pixels.set(id, Surface::new(width, height));
        Self {
            editor,
            pixels,
            undo_pixels: VecDeque::new(),
            redo_pixels: VecDeque::new(),
            selection: None,
            graphics: RenderState::new(mode),
            persist: None,
            brush: Brush {
                radius: 4.0,
                hardness: 1.0,
                color: Color::rgb(34, 32, 30),
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
            },
        }
    }

    /// Attach a snapshot recorder so committed edits persist to disk.
    #[must_use]
    pub fn with_persist(mut self, persist: Persist) -> Self {
        self.persist = Some(persist);
        self
    }

    #[must_use]
    pub fn persist_error(&self) -> Option<&str> {
        self.persist.as_ref().and_then(Persist::last_error)
    }

    #[must_use]
    pub fn title(&self) -> &str {
        self.editor.name()
    }

    /// Record the current project immediately (used after open/new).
    pub fn record_snapshot(&mut self) {
        self.commit();
    }

    /// Record the current project when a snapshot recorder is attached.
    fn commit(&mut self) {
        if self.persist.is_some() {
            let project = self.snapshot_project();
            if let Some(persist) = self.persist.as_mut() {
                persist.record(&project);
            }
        }
    }

    pub fn info(&self) -> DocumentInfo {
        let size = self.editor.size();
        DocumentInfo {
            width: size.width,
            height: size.height,
            active_layer_id: self.editor.active_layer_id().map_or(0, |id| id.0),
            graphics: self.graphics.info(),
        }
    }

    pub fn layers_result(&mut self) -> LayersResult {
        let layers = self.list_layers();
        let frame = self.frame();
        LayersResult { layers, frame }
    }

    /// Layers in document order, bottom→top.
    pub fn list_layers(&self) -> Vec<LayerInfo> {
        let active = self.editor.active_layer_id();
        self.editor
            .layers()
            .iter()
            .map(|layer| LayerInfo {
                id: layer.id().0,
                name: layer.name().to_owned(),
                visible: layer.visible(),
                opacity: layer.opacity(),
                blend: blend_name(layer.blend_mode()).to_owned(),
                active: Some(layer.id()) == active,
            })
            .collect()
    }

    pub fn frame(&mut self) -> Frame {
        let surface = self.composite();
        let (width, height) = (surface.width(), surface.height());
        Frame {
            width,
            height,
            pixels: surface.to_rgba(),
            graphics: self.graphics.info(),
        }
    }

    /// Switch renderer mode without touching document or pixels. Auto retries the
    /// GPU and falls back to software with a visible reason when that fails.
    pub fn set_graphics_mode(&mut self, mode: GraphicsMode) -> Frame {
        self.graphics = RenderState::new(mode);
        self.frame()
    }

    /// Composite through the active renderer; on GPU failure fall back to the
    /// software compositor for this and later frames, keeping pixels untouched.
    fn composite(&mut self) -> Surface {
        let document = self.editor.document();
        let result = self.graphics.compositor.compose(document, &self.pixels);
        match result {
            Ok(surface) => surface,
            Err(error) => {
                self.graphics.backend = GraphicsBackend::Software;
                self.graphics.reason = Some(error.to_string());
                self.graphics.compositor = Box::new(SoftwareCompositor);
                compose(document, &self.pixels)
            }
        }
    }

    /// Editor needs a document change to record history; a rename is a no-op
    /// for rendering and keeps the pixel snapshot aligned with that change.
    fn record_stroke(&mut self, before: LayerPixels) {
        let id = self
            .editor
            .active_layer_id()
            .expect("document has one layer");
        let name = self
            .editor
            .document()
            .find_layer(id)
            .expect("active layer exists")
            .name()
            .to_owned();
        self.editor
            .rename_layer(id, name)
            .expect("active layer exists");
        self.undo_pixels.push_back(before);
        if self.undo_pixels.len() > HISTORY_CAPACITY {
            self.undo_pixels.pop_front();
        }
        self.redo_pixels.clear();
        self.commit();
    }

    /// Snapshot pixels and clear redo only after the core edit succeeded.
    fn record_edit(&mut self, before: LayerPixels) {
        self.undo_pixels.push_back(before);
        if self.undo_pixels.len() > HISTORY_CAPACITY {
            self.undo_pixels.pop_front();
        }
        self.redo_pixels.clear();
        self.commit();
    }

    fn layer_id(&self, id: u64) -> Result<LayerId, String> {
        let id = LayerId(id);
        self.editor
            .find_layer(id)
            .map(|_| id)
            .ok_or_else(|| "unknown layer".to_owned())
    }

    fn edit_layer(
        &mut self,
        edit: impl FnOnce(&mut Editor, LayerId) -> Result<(), mocraft_core::CoreError>,
        id: u64,
    ) -> Result<(), String> {
        let id = self.layer_id(id)?;
        let before = self.pixels.clone();
        edit(&mut self.editor, id).map_err(|error| format!("{error:?}"))?;
        self.record_edit(before);
        Ok(())
    }

    pub fn get_brush(&self) -> BrushInput {
        BrushInput {
            radius: self.brush.radius,
            hardness: self.brush.hardness,
            color: [
                self.brush.color.r,
                self.brush.color.g,
                self.brush.color.b,
                self.brush.color.a,
            ],
            opacity: self.brush.opacity,
            blend: self.brush.blend_mode.into(),
        }
    }

    pub fn set_brush(&mut self, brush: BrushInput) -> Result<BrushInput, String> {
        let validated = validate_brush(brush)?;
        self.brush = validated;
        Ok(self.get_brush())
    }

    pub fn rename_layer(&mut self, id: u64, name: String) -> Result<LayersResult, String> {
        let name = crate::views::validate_layer_name(&name)?;
        self.edit_layer(|editor, id| editor.rename_layer(id, name), id)?;
        Ok(self.layers_result())
    }

    /// Update layer name, opacity, and blend mode, recording one history step per changed field
    /// so pixel snapshots stay aligned with core editor history.
    pub fn update_layer_props(
        &mut self,
        id: u64,
        name: String,
        opacity: f32,
        blend: &str,
    ) -> Result<LayersResult, String> {
        let name = crate::views::validate_layer_name(&name)?;
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err("layer opacity must be within 0..=1".to_owned());
        }
        let mode = parse_blend(blend)?;
        let layer_id = self.layer_id(id)?;
        let (name_changed, opacity_changed, blend_changed) = {
            let layer = self
                .editor
                .find_layer(layer_id)
                .ok_or_else(|| "unknown layer".to_owned())?;
            (
                layer.name() != name,
                (layer.opacity() - opacity).abs() > f32::EPSILON,
                layer.blend_mode() != mode,
            )
        };
        if name_changed {
            self.edit_layer(|editor, target| editor.rename_layer(target, name), id)?;
        }
        if opacity_changed {
            self.edit_layer(
                |editor, target| editor.set_layer_opacity(target, opacity),
                id,
            )?;
        }
        if blend_changed {
            self.edit_layer(|editor, target| editor.set_blend_mode(target, mode), id)?;
        }
        Ok(self.layers_result())
    }

    pub fn add_layer(&mut self, name: String) -> Result<LayersResult, String> {
        if name.trim().is_empty() {
            return Err("layer name cannot be empty".to_owned());
        }
        let before = self.pixels.clone();
        let id = self
            .editor
            .add_layer(name)
            .map_err(|error| format!("{error:?}"))?;
        self.pixels.set(
            id,
            Surface::new(self.editor.size().width, self.editor.size().height),
        );
        self.record_edit(before);
        Ok(self.layers_result())
    }

    pub fn remove_layer(&mut self, id: u64) -> Result<LayersResult, String> {
        let id = self.layer_id(id)?;
        if !self.pixels.contains(id) {
            return Err("layer has no pixels".to_owned());
        }
        let before = self.pixels.clone();
        self.editor
            .remove_layer(id)
            .map_err(|error| format!("{error:?}"))?;
        self.pixels.remove(id);
        self.record_edit(before);
        Ok(self.layers_result())
    }

    pub fn reorder_layer(&mut self, id: u64, position: usize) -> Result<LayersResult, String> {
        self.edit_layer(|editor, id| editor.reorder_layer(id, position), id)?;
        Ok(self.layers_result())
    }

    pub fn set_layer_visible(&mut self, id: u64, visible: bool) -> Result<LayersResult, String> {
        self.edit_layer(|editor, id| editor.set_layer_visible(id, visible), id)?;
        Ok(self.layers_result())
    }

    pub fn set_layer_opacity(&mut self, id: u64, opacity: f32) -> Result<LayersResult, String> {
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err("layer opacity must be within 0..=1".to_owned());
        }
        self.edit_layer(|editor, id| editor.set_layer_opacity(id, opacity), id)?;
        Ok(self.layers_result())
    }

    pub fn set_layer_blend(&mut self, id: u64, blend: &str) -> Result<LayersResult, String> {
        let mode = parse_blend(blend)?;
        self.edit_layer(|editor, id| editor.set_blend_mode(id, mode), id)?;
        Ok(self.layers_result())
    }

    pub fn set_active_layer(&mut self, id: u64) -> Result<LayersResult, String> {
        self.edit_layer(|editor, id| editor.set_active_layer(id), id)?;
        Ok(self.layers_result())
    }

    pub fn apply_stroke(
        &mut self,
        points: Vec<StrokePointInput>,
        brush: BrushInput,
    ) -> Result<Frame, String> {
        let size = self.editor.size();
        let points = validate_points(&points, size.width, size.height)?;
        let brush = validate_brush(brush)?;
        self.brush = brush;

        let id = self
            .editor
            .active_layer_id()
            .ok_or_else(|| "no active layer".to_owned())?;
        let before = self.pixels.clone();
        let mut surface = self
            .pixels
            .get(id)
            .ok_or_else(|| "active layer has no pixels".to_owned())?
            .clone();
        draw_stroke(&mut surface, &brush, &points, SPACING);
        self.pixels.set(id, surface);
        self.record_stroke(before);
        Ok(self.frame())
    }

    /// Flood-fill from a sampled surface onto the active layer, recording one undo step.
    ///
    /// `active` samples the active layer; `merged` samples the composited view. Both scopes
    /// respect the current selection mask and paint with the active brush's blend and opacity.
    pub fn bucket_fill(
        &mut self,
        x: f32,
        y: f32,
        color: [u8; 4],
        tolerance: u8,
        scope: &str,
    ) -> Result<Frame, String> {
        if !x.is_finite() || !y.is_finite() {
            return Err("fill contains a non-finite coordinate".to_owned());
        }
        let size = self.editor.size();
        if x < 0.0 || y < 0.0 || x >= size.width as f32 || y >= size.height as f32 {
            return Err("fill point is outside the document".to_owned());
        }
        let start = (x.round() as i32, y.round() as i32);
        let color = Color::rgba(color[0], color[1], color[2], color[3]);
        let brush = self.brush;
        let id = self
            .editor
            .active_layer_id()
            .ok_or_else(|| "no active layer".to_owned())?;
        let mut surface = self
            .pixels
            .get(id)
            .ok_or_else(|| "active layer has no pixels".to_owned())?
            .clone();
        let changed = match scope {
            "active" => flood_fill(
                &mut surface,
                start,
                color,
                tolerance,
                self.selection.as_ref(),
                brush.blend_mode,
                brush.opacity,
            ),
            "merged" => {
                let view = compose(self.editor.document(), &self.pixels);
                flood_fill_from(
                    &view,
                    &mut surface,
                    start,
                    color,
                    tolerance,
                    self.selection.as_ref(),
                    brush.blend_mode,
                    brush.opacity,
                )
            }
            _ => return Err(format!("unknown fill scope: {scope}")),
        };
        if !changed {
            return Ok(self.frame());
        }
        let before = self.pixels.clone();
        self.pixels.set(id, surface);
        self.record_stroke(before);
        Ok(self.frame())
    }

    /// Restores the pixel surface recorded with the document snapshot.
    pub fn undo(&mut self) -> HistoryFrame {
        let changed = self.editor.undo();
        if changed && let Some(previous) = self.undo_pixels.pop_back() {
            self.redo_pixels.push_back(self.pixels.clone());
            self.pixels = previous;
        }
        if changed {
            self.commit();
        }
        HistoryFrame {
            frame: self.frame(),
            changed,
        }
    }

    /// Reapplies the undone pixel surface alongside the document snapshot.
    pub fn redo(&mut self) -> HistoryFrame {
        let changed = self.editor.redo();
        if changed && let Some(next) = self.redo_pixels.pop_back() {
            self.undo_pixels.push_back(self.pixels.clone());
            if self.undo_pixels.len() > HISTORY_CAPACITY {
                self.undo_pixels.pop_front();
            }
            self.pixels = next;
        }
        if changed {
            self.commit();
        }
        HistoryFrame {
            frame: self.frame(),
            changed,
        }
    }

    pub fn clear_active_layer(&mut self) -> Frame {
        let before = self.pixels.clone();
        let had_selection = self.selection.take().is_some();
        let mut recorded = false;
        if let Some(id) = self.editor.active_layer_id()
            && let Some(surface) = self.pixels.get(id).cloned()
        {
            let mut surface = surface;
            surface.clear(Color::TRANSPARENT);
            self.pixels.set(id, surface);
            self.record_stroke(before);
            recorded = true;
        }
        if had_selection && !recorded {
            self.commit();
        }
        self.frame()
    }

    pub fn export_png(&mut self) -> Result<Vec<u8>, String> {
        let surface = self.composite();
        encode_png(&surface).map_err(|error| error.to_string())
    }

    /// Copy the composited image as straight-alpha RGBA8: the selected region
    /// (cropped to `SelectionMask::bounds`, unmasked background transparent) or
    /// the whole document when nothing is selected.
    pub fn copy_image(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let surface = compose(self.editor.document(), &self.pixels);
        let (left, top, right, bottom) = self
            .selection
            .as_ref()
            .and_then(SelectionMask::bounds)
            .unwrap_or((
                0,
                0,
                surface.width() as i32 - 1,
                surface.height() as i32 - 1,
            ));
        if right < left || bottom < top {
            return Err("selection is outside the document".to_owned());
        }
        let width = (right - left + 1) as u32;
        let height = (bottom - top + 1) as u32;
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for y in top..=bottom {
            for x in left..=right {
                let coverage = self
                    .selection
                    .as_ref()
                    .and_then(|mask| mask.get(x, y))
                    .unwrap_or(255);
                let color = surface.get(x, y).unwrap_or(Color::TRANSPARENT);
                let alpha = ((u32::from(color.a) * u32::from(coverage) + 127) / 255) as u8;
                rgba.extend_from_slice(&[color.r, color.g, color.b, alpha]);
            }
        }
        Ok((width, height, rgba))
    }

    /// Paste RGBA8 pixels onto a new transparent "Pasted" layer, clipped to
    /// document bounds. Invalid input leaves the document and history untouched.
    pub fn paste_image(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<Frame, String> {
        let (width, _, rgba) = clipboard::from_rgba(width, height, rgba)?;
        let doc_size = self.editor.size();
        let before = self.pixels.clone();
        let id = self
            .editor
            .add_layer("Pasted".to_owned())
            .map_err(|error| format!("{error:?}"))?;
        let mut surface = Surface::new(doc_size.width, doc_size.height);
        for (i, chunk) in rgba.as_chunks::<4>().0.iter().enumerate() {
            let x = (i % width as usize) as i32;
            let y = (i / width as usize) as i32;
            if x < doc_size.width as i32 && y < doc_size.height as i32 {
                surface.set(x, y, Color::rgba(chunk[0], chunk[1], chunk[2], chunk[3]));
            }
        }
        self.pixels.set(id, surface);
        self.record_edit(before);
        Ok(self.frame())
    }

    pub fn snapshot_project(&self) -> Project {
        Project {
            document: self.editor.document().clone(),
            pixels: self.pixels.clone(),
            selection: self.selection.clone(),
        }
    }

    /// Rebuild a session from saved state with an empty history and default brush.
    pub fn restore_project(project: Project) -> Self {
        let size = project.document.size();
        let mut session = Self::new(size.width, size.height, project.document.name());
        session.editor = Editor::from_document(project.document);
        session.pixels = project.pixels;
        session.selection = project.selection;
        session
    }

    pub fn import_project(bytes: &[u8]) -> Result<(Self, LoadResult), String> {
        let project = load_project(bytes).map_err(|error| error.to_string())?;
        validate_dimension(project.document.size().width)?;
        validate_dimension(project.document.size().height)?;
        let title = project.document.name().to_owned();
        let mut session = Self::restore_project(project);
        let result = LoadResult {
            frame: session.frame(),
            title,
        };
        Ok((session, result))
    }

    pub fn export_project(&self) -> Result<Vec<u8>, String> {
        save_project(&self.snapshot_project()).map_err(|error| error.to_string())
    }

    #[cfg(test)]
    pub fn selection(&self) -> Option<&SelectionMask> {
        self.selection.as_ref()
    }

    /// Drop any active selection without changing pixels or history.
    pub fn deselect(&mut self) {
        if self.selection.take().is_some() {
            self.commit();
        }
    }

    /// Select a rectangle in canvas-pixel coordinates (width/height must be positive).
    pub fn select_rect(&mut self, x: f32, y: f32, width: f32, height: f32) -> Result<bool, String> {
        let values = [x, y, width, height];
        if values.iter().any(|value| !value.is_finite()) {
            return Err("selection contains a non-finite value".to_owned());
        }
        if width <= 0.0 || height <= 0.0 {
            return Err("selection width and height must be positive".to_owned());
        }
        let x1 = x + width;
        let y1 = y + height;
        if !x1.is_finite() || !y1.is_finite() {
            return Err("selection is too large".to_owned());
        }
        let size = self.editor.size();
        let mut mask = SelectionMask::new(size.width, size.height);
        mask.select_rect(
            x.round() as i32,
            y.round() as i32,
            x1.round() as i32,
            y1.round() as i32,
        );
        let selected = !mask.is_empty();
        if selected {
            self.selection = Some(mask);
        } else {
            self.selection = None;
        }
        self.commit();
        Ok(selected)
    }

    /// Erase selected pixels on the active layer and record one undo step.
    pub fn clear_selection(&mut self) -> Result<Frame, String> {
        let Some(mask) = self.selection.take() else {
            return Err("no selection".to_owned());
        };
        let before = self.pixels.clone();
        if let Some(id) = self.editor.active_layer_id()
            && let Some(surface) = self.pixels.get(id).cloned()
        {
            let mut surface = surface;
            for y in 0..mask.height() as i32 {
                for x in 0..mask.width() as i32 {
                    if mask.get(x, y).unwrap_or(0) > 0 {
                        surface.set(x, y, Color::TRANSPARENT);
                    }
                }
            }
            self.pixels.set(id, surface);
            self.record_stroke(before);
        }
        Ok(self.frame())
    }
}

fn blend_name(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::Normal => "normal",
        BlendMode::Multiply => "multiply",
        BlendMode::Screen => "screen",
        BlendMode::Erase => "erase",
    }
}

fn parse_blend(name: &str) -> Result<BlendMode, String> {
    match name.to_ascii_lowercase().as_str() {
        "normal" => Ok(BlendMode::Normal),
        "multiply" => Ok(BlendMode::Multiply),
        "screen" => Ok(BlendMode::Screen),
        "erase" => Ok(BlendMode::Erase),
        _ => Err(format!("unknown blend mode: {name}")),
    }
}

fn validate_points(
    points: &[StrokePointInput],
    width: u32,
    height: u32,
) -> Result<Vec<StrokePoint>, String> {
    if points.len() > MAX_POINTS {
        return Err(format!("too many stroke points (limit {MAX_POINTS})"));
    }
    points
        .iter()
        .map(|point| {
            if !point.x.is_finite() || !point.y.is_finite() || !point.pressure.is_finite() {
                return Err("stroke contains a non-finite coordinate".to_owned());
            }
            if point.x < 0.0 || point.y < 0.0 || point.x > width as f32 || point.y > height as f32 {
                return Err("stroke point is outside the document".to_owned());
            }
            Ok(StrokePoint {
                position: Point::new(point.x, point.y),
                pressure: Some(point.pressure.clamp(0.0, 1.0)),
            })
        })
        .collect()
}

fn validate_brush(brush: BrushInput) -> Result<Brush, String> {
    let fields = [brush.radius, brush.hardness, brush.opacity];
    if fields.iter().any(|value| !value.is_finite()) {
        return Err("brush settings contain a non-finite value".to_owned());
    }
    if brush.radius <= 0.0 || brush.radius > MAX_DIMENSION as f32 {
        return Err("brush radius is out of range".to_owned());
    }
    if !(0.0..=1.0).contains(&brush.hardness) || !(0.0..=1.0).contains(&brush.opacity) {
        return Err("brush hardness and opacity must be within 0..=1".to_owned());
    }
    Ok(Brush {
        radius: brush.radius,
        hardness: brush.hardness,
        color: Color::rgba(
            brush.color[0],
            brush.color[1],
            brush.color[2],
            brush.color[3],
        ),
        opacity: brush.opacity,
        blend_mode: brush.blend.into(),
    })
}

pub(crate) fn validate_dimension(value: u32) -> Result<u32, String> {
    if value > MAX_DIMENSION {
        Err(format!("document dimension exceeds {MAX_DIMENSION}"))
    } else {
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brush() -> BrushInput {
        BrushInput {
            radius: 2.0,
            hardness: 1.0,
            color: [255, 255, 255, 255],
            opacity: 1.0,
            blend: BlendModeInput::Normal,
        }
    }

    fn session() -> EngineSession {
        EngineSession::new(4, 4, "test")
    }

    fn software_session() -> EngineSession {
        let mut session = EngineSession::new(4, 4, "test");
        session.set_graphics_mode(GraphicsMode::Software);
        session
    }

    fn software_paint_color(session: &mut EngineSession, x: f32, color: [u8; 4]) {
        session
            .apply_stroke(
                vec![StrokePointInput {
                    x,
                    y: 1.0,
                    pressure: 1.0,
                }],
                BrushInput { color, ..brush() },
            )
            .expect("stroke");
    }

    #[test]
    fn new_document_defaults_and_bounds() {
        assert_eq!(validate_dimension(0), Ok(0));
        assert!(validate_dimension(4097).is_err());
        let mut session = EngineSession::new(DEFAULT_WIDTH, DEFAULT_HEIGHT, "x");
        assert_eq!(session.info().width, DEFAULT_WIDTH);
        assert_eq!(session.frame().pixels.len(), 1280 * 800 * 4);
    }

    #[test]
    fn stroke_draws_and_composites_rgba_frame() {
        let mut session = EngineSession::new(4, 3, "test");
        let frame = session
            .apply_stroke(
                vec![StrokePointInput {
                    x: 1.0,
                    y: 1.0,
                    pressure: 1.0,
                }],
                brush(),
            )
            .expect("stroke");
        assert_eq!((frame.width, frame.height), (4, 3));
        assert_eq!(frame.pixels.len(), 4 * 3 * 4);
        let alpha = frame.pixels[23];
        assert!(alpha > 0, "center pixel should have paint, got {alpha}");
    }

    #[test]
    fn erase_blend_removes_paint() {
        let mut session = session();
        session
            .apply_stroke(
                vec![StrokePointInput {
                    x: 1.0,
                    y: 1.0,
                    pressure: 1.0,
                }],
                brush(),
            )
            .expect("stroke");
        let frame = session
            .apply_stroke(
                vec![StrokePointInput {
                    x: 1.0,
                    y: 1.0,
                    pressure: 1.0,
                }],
                BrushInput {
                    blend: BlendModeInput::Erase,
                    ..brush()
                },
            )
            .expect("erase");
        assert_eq!(frame.pixels[23], 0);
    }

    #[test]
    fn history_and_clear_report_changes() {
        let mut session = session();
        assert!(!session.undo().changed);
        let painted = session
            .apply_stroke(
                vec![StrokePointInput {
                    x: 1.0,
                    y: 1.0,
                    pressure: 1.0,
                }],
                brush(),
            )
            .expect("stroke");
        assert!(painted.pixels.iter().any(|byte| *byte > 0));
        let undone = session.undo();
        assert!(undone.changed);
        assert!(undone.frame.pixels.iter().all(|byte| *byte == 0));
        let redone = session.redo();
        assert!(redone.changed);
        assert_eq!(redone.frame, painted);
        assert!(!session.redo().changed);
        let cleared = session.clear_active_layer();
        assert!(cleared.pixels.iter().all(|byte| *byte == 0));
        assert!(session.undo().changed);
    }

    #[test]
    fn invalid_inputs_are_rejected() {
        let mut session = session();
        for x in [f32::NAN, f32::INFINITY, -1.0, 5.0] {
            assert!(
                session
                    .apply_stroke(
                        vec![StrokePointInput {
                            x,
                            y: 1.0,
                            pressure: 1.0,
                        }],
                        brush(),
                    )
                    .is_err()
            );
        }
        assert!(
            session
                .apply_stroke(
                    vec![StrokePointInput {
                        x: 1.0,
                        y: 1.0,
                        pressure: 1.0,
                    }],
                    BrushInput {
                        radius: f32::NAN,
                        ..brush()
                    },
                )
                .is_err()
        );
    }

    #[test]
    fn export_produces_png_signature() {
        let mut session = session();
        let bytes = session.export_png().expect("png");
        assert_eq!(&bytes[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }

    #[test]
    fn selection_mask_selects_and_reports_bounds() {
        let mut mask = SelectionMask::new(4, 4);
        mask.select_rect(1, 1, 2, 2);
        assert_eq!(mask.bounds(), Some((1, 1, 2, 2)));
        assert_eq!(mask.get(1, 1), Some(255));
        assert_eq!(mask.get(2, 2), Some(255));
        assert_eq!(mask.get(0, 1), Some(0));
        assert!(!mask.is_empty());
    }

    #[test]
    fn select_rect_validates_and_stores_a_mask() {
        let mut session = session();
        assert!(session.select_rect(0.0, 0.0, 1.0, 1.0).expect("select"));
        let selection = session.selection().expect("selection");
        assert_eq!(selection.bounds(), Some((0, 0, 1, 1)));
        for (x, y, w, h) in [
            (f32::NAN, 0.0, 1.0, 1.0),
            (0.0, 0.0, -1.0, 1.0),
            (0.0, 0.0, 1.0, 0.0),
        ] {
            assert!(session.select_rect(x, y, w, h).is_err());
        }
    }

    #[test]
    fn clear_selection_clears_only_selected_pixels_and_undo_redo() {
        let mut session = session();
        session
            .apply_stroke(
                vec![
                    StrokePointInput {
                        x: 0.0,
                        y: 0.0,
                        pressure: 1.0,
                    },
                    StrokePointInput {
                        x: 3.0,
                        y: 0.0,
                        pressure: 1.0,
                    },
                ],
                brush(),
            )
            .expect("stroke");
        session.select_rect(0.0, 0.0, 1.0, 1.0).expect("select");
        let cleared = session.clear_selection().expect("clear selection");
        assert!(session.selection().is_none());
        let alpha_at = |frame: &Frame, x: usize, y: usize| {
            frame.pixels[(y * frame.width as usize + x) * 4 + 3]
        };
        assert_eq!(alpha_at(&cleared, 0, 0), 0);
        assert!(
            alpha_at(&cleared, 3, 0) > 0,
            "outside selection stays painted"
        );
        let undone = session.undo();
        assert!(undone.changed);
        assert!(alpha_at(&undone.frame, 0, 0) > 0);
        let redone = session.redo();
        assert!(redone.changed);
        assert_eq!(alpha_at(&redone.frame, 0, 0), 0);
        assert!(
            session.selection().is_none(),
            "undo/redo keep selection as-is"
        );
    }

    #[test]
    fn clear_selection_rejects_missing_selection() {
        let mut session = session();
        assert_eq!(
            session.clear_selection().err().as_deref(),
            Some("no selection")
        );
    }

    #[test]
    fn new_document_and_clear_layer_reset_selection() {
        let mut session = session();
        session.select_rect(0.0, 0.0, 1.0, 1.0).expect("select");
        session.clear_active_layer();
        assert!(session.selection().is_none());
        session.select_rect(0.0, 0.0, 1.0, 1.0).expect("select");
        session = EngineSession::new(4, 4, "fresh");
        assert!(session.selection().is_none());

        // Undo/redo leave any selection in place.
        session
            .apply_stroke(
                vec![StrokePointInput {
                    x: 1.0,
                    y: 1.0,
                    pressure: 1.0,
                }],
                brush(),
            )
            .expect("stroke");
        session.select_rect(0.0, 0.0, 1.0, 1.0).expect("select");
        session.undo();
        assert!(session.selection().is_some());
        session.redo();
        assert!(session.selection().is_some());
    }

    fn paint(session: &mut EngineSession, x: f32) {
        paint_color(session, x, [255, 255, 255, 255]);
    }

    fn paint_color(session: &mut EngineSession, x: f32, color: [u8; 4]) {
        session
            .apply_stroke(
                vec![StrokePointInput {
                    x,
                    y: 1.0,
                    pressure: 1.0,
                }],
                BrushInput { color, ..brush() },
            )
            .expect("stroke");
    }

    fn alpha_at(frame: &Frame, x: usize, y: usize) -> u8 {
        frame.pixels[(y * frame.width as usize + x) * 4 + 3]
    }

    fn pixel_at(frame: &Frame, x: usize, y: usize) -> [u8; 4] {
        let offset = (y * frame.width as usize + x) * 4;
        frame.pixels[offset..offset + 4]
            .try_into()
            .expect("RGBA pixel")
    }

    #[test]
    fn layers_add_paint_and_compose_independently() {
        let mut session = session();
        paint(&mut session, 0.0);
        let bottom = session.info().active_layer_id;
        let added = session.add_layer("Layer 2".to_owned()).expect("add layer");
        let top = added.layers.last().expect("new layer").id;
        assert_eq!(added.layers.len(), 2);
        assert_eq!(added.layers[1].name, "Layer 2");
        assert!(added.layers[1].active);
        paint(&mut session, 3.0);
        assert_ne!(bottom, top);
        assert!(alpha_at(&session.frame(), 0, 1) > 0);
        assert!(alpha_at(&session.frame(), 3, 1) > 0);
        assert!(added.layers.iter().all(|layer| layer.visible));
    }

    #[test]
    fn remove_active_layer_falls_back_and_last_layer_is_rejected() {
        let mut session = session();
        let bottom = session.info().active_layer_id;
        let added = session.add_layer("top".to_owned()).expect("add");
        let top = added.layers[1].id;
        paint(&mut session, 3.0);
        let removed = session.remove_layer(top).expect("remove active");
        assert_eq!(removed.layers.len(), 1);
        assert_eq!(removed.layers[0].id, bottom);
        assert!(removed.layers[0].active);
        assert_eq!(alpha_at(&removed.frame, 3, 1), 0);
        assert!(
            session
                .remove_layer(bottom)
                .err()
                .is_some_and(|error| error.contains("LastLayer"))
        );
        assert_eq!(
            session.remove_layer(999).err().as_deref(),
            Some("unknown layer")
        );
    }

    #[test]
    fn reorder_visibility_opacity_blend_and_active_round_trip() {
        let mut session = session();
        paint(&mut session, 0.0);
        let bottom = session.info().active_layer_id;
        let top = session.add_layer("top".to_owned()).expect("add").layers[1].id;
        // Distinct colors on the same pixel make stacking order observable in RGB.
        paint_color(&mut session, 0.0, [255, 0, 0, 255]);
        let before_reorder = session.frame();

        let reordered = session.reorder_layer(top, 0).expect("reorder");
        assert_eq!(reordered.layers[0].id, top);
        assert_eq!(reordered.layers[1].id, bottom);
        assert_ne!(
            pixel_at(&reordered.frame, 0, 1),
            pixel_at(&before_reorder, 0, 1),
            "reorder changes compositing"
        );

        let hidden = session.set_layer_visible(bottom, false).expect("hide");
        assert!(
            !hidden
                .layers
                .iter()
                .find(|l| l.id == bottom)
                .unwrap()
                .visible
        );
        assert_eq!(
            pixel_at(&hidden.frame, 0, 1),
            [255, 0, 0, 255],
            "hiding bottom leaves only the red top"
        );
        assert_ne!(
            pixel_at(&hidden.frame, 0, 1),
            pixel_at(&reordered.frame, 0, 1),
            "hiding bottom changes compositing"
        );
        let shown = session.set_layer_visible(bottom, true).expect("show");
        assert!(
            shown
                .layers
                .iter()
                .find(|l| l.id == bottom)
                .unwrap()
                .visible
        );

        let faded = session.set_layer_opacity(top, 0.5).expect("opacity");
        assert_eq!(faded.layers[0].opacity, 0.5);
        assert!(alpha_at(&faded.frame, 0, 1) > 0);
        assert!(session.set_layer_opacity(top, f32::NAN).is_err());
        assert!(session.set_layer_opacity(top, 1.5).is_err());

        let blended = session.set_layer_blend(top, "MuLtIpLy").expect("blend");
        assert_eq!(blended.layers[0].blend, "multiply");
        assert_eq!(
            session.set_layer_blend(top, "weird").err().as_deref(),
            Some("unknown blend mode: weird")
        );

        let activated = session.set_active_layer(bottom).expect("activate");
        assert!(
            activated
                .layers
                .iter()
                .find(|l| l.id == bottom)
                .unwrap()
                .active
        );
        paint(&mut session, 2.0);
        assert!(
            session
                .pixels
                .get(mocraft_core::LayerId(bottom))
                .and_then(|surface| surface.get(2, 1))
                .is_some_and(|color| color.a > 0),
            "new active layer receives paint"
        );
    }

    #[test]
    fn every_layer_edit_aligns_with_undo_redo_and_failed_edits_do_not() {
        let mut session = session();
        let first = session.info().active_layer_id;
        type Edit = Box<dyn Fn(&mut EngineSession) -> Result<(), String>>;
        let edits: Vec<Edit> = vec![
            Box::new(move |s| s.add_layer("added".to_owned()).map(|_| ())),
            Box::new(move |s| s.reorder_layer(first, 1).map(|_| ())),
            Box::new(move |s| s.set_layer_visible(first, false).map(|_| ())),
            Box::new(move |s| s.set_layer_opacity(first, 0.25).map(|_| ())),
            Box::new(move |s| s.set_layer_blend(first, "screen").map(|_| ())),
            Box::new(move |s| s.set_active_layer(first).map(|_| ())),
        ];
        for edit in &edits {
            let before = session.layers_result();
            edit(&mut session).expect("edit");
            let edited = session.layers_result();
            assert_ne!(edited.layers, before.layers, "edit changes document state");
            let undone = session.undo();
            assert!(undone.changed, "undo after layer edit");
            assert_eq!(
                session.layers_result(),
                before,
                "undo restores state and pixels"
            );
            let redone = session.redo();
            assert!(redone.changed, "redo after layer edit");
            assert_eq!(
                session.layers_result(),
                edited,
                "redo restores state and pixels"
            );
        }
        let visible = session
            .layers_result()
            .layers
            .iter()
            .find(|layer| layer.visible)
            .expect("visible layer")
            .id;
        session
            .set_active_layer(visible)
            .expect("activate visible layer");
        let active = session.info().active_layer_id;
        paint(&mut session, 3.0);
        let after_failures = session.layers_result();
        assert!(session.remove_layer(999).is_err());
        assert!(session.set_layer_blend(active, "bogus").is_err());
        assert!(session.set_layer_opacity(active, 2.0).is_err());
        assert_eq!(session.layers_result(), after_failures);
        session.undo();
        assert_ne!(
            session.layers_result(),
            after_failures,
            "failed edits left no history entry"
        );
        session.redo();
        assert_eq!(session.layers_result(), after_failures);
        paint(&mut session, 1.0);
        assert!(session.undo().changed, "stroke history still aligned");
        assert!(session.redo().changed);
    }

    #[test]
    fn remove_paints_and_project_round_trip_preserve_all_layers() {
        let mut session = session();
        let bottom = session.info().active_layer_id;
        paint(&mut session, 0.0);
        let top = session.add_layer("top".to_owned()).expect("add").layers[1].id;
        paint(&mut session, 3.0);
        session.set_layer_opacity(top, 0.5).expect("opacity");
        session.select_rect(0.0, 0.0, 1.0, 1.0).expect("select");

        let bytes = session.export_project().expect("export");
        let (mut loaded, result) = EngineSession::import_project(&bytes).expect("import");
        assert_eq!(loaded.list_layers().len(), 2);
        assert_eq!(loaded.list_layers()[1].opacity, 0.5);
        assert_eq!(loaded.frame(), result.frame);
        assert_eq!(result.frame, session.frame());
        assert_eq!(loaded.selection(), session.selection());
        let mut restored = loaded;
        paint(&mut restored, 2.0);
        assert!(restored.undo().changed);
        let removed = restored.remove_layer(top).expect("remove after import");
        assert_eq!(removed.layers.len(), 1);
        assert_eq!(removed.layers[0].id, bottom);
    }

    #[test]
    fn copy_crops_merged_selection_with_transparent_unmasked_background() {
        let mut session = software_session();
        software_paint_color(&mut session, 0.0, [255, 0, 0, 255]);
        software_paint_color(&mut session, 3.0, [0, 0, 255, 255]);
        let full_frame = session.frame();
        let colored = (0..4)
            .flat_map(|y| (0..4).map(move |x| (x, y)))
            .find(|&(x, y)| pixel_at(&full_frame, x, y)[3] == 255)
            .expect("fully covered pixel");
        let blank = (0..4)
            .flat_map(|y| (0..4).map(move |x| (x, y)))
            .find(|&(x, y)| pixel_at(&full_frame, x, y) == [0, 0, 0, 0])
            .expect("transparent pixel between strokes");
        assert_ne!(colored, blank);

        let (width, height, rgba) = session.copy_image().expect("copy full");
        assert_eq!((width, height), (4, 4));
        assert_eq!(rgba, full_frame.pixels);

        // A 1-pixel inclusive selection at `colored` copies exactly that pixel.
        session
            .select_rect(colored.0 as f32, colored.1 as f32, 0.2, 0.2)
            .expect("select colored");
        let (width, height, rgba) = session.copy_image().expect("copy colored selection");
        assert_eq!((width, height), (1, 1));
        assert_eq!(rgba, pixel_at(&full_frame, colored.0, colored.1));

        // Bounds spanning `colored` and `blank` but masking only `colored`:
        // the crop keeps unmasked `blank` transparent.
        let left = colored.0.min(blank.0) as f32;
        let top = colored.1.min(blank.1) as f32;
        let right = colored.0.max(blank.0) as f32;
        let bottom = colored.1.max(blank.1) as f32;
        session
            .select_rect(left, top, right - left + 0.2, bottom - top + 0.2)
            .expect("select bounds");
        session
            .select_rect(colored.0 as f32, colored.1 as f32, 0.2, 0.2)
            .expect("narrow mask");
        // select_rect replaces the mask, so verify masking by checking that a
        // pixel outside the mask inside bounds is transparent via mask coverage.
        let mask = session.selection().expect("selection");
        assert_eq!(mask.get(blank.0 as i32, blank.1 as i32), Some(0));
        let (width, height, rgba) = session.copy_image().expect("copy masked");
        assert_eq!((width, height), (1, 1));
        assert_eq!(rgba, pixel_at(&full_frame, colored.0, colored.1));
    }

    #[test]
    fn copy_composites_visible_layers() {
        let mut session = software_session();
        software_paint_color(&mut session, 0.0, [255, 0, 0, 255]);
        session.add_layer("top".to_owned()).expect("add");
        software_paint_color(&mut session, 3.0, [10, 20, 30, 255]);
        let bottom = session
            .list_layers()
            .into_iter()
            .find(|layer| !layer.active)
            .expect("bottom layer")
            .id;
        let hidden = session.set_layer_visible(bottom, false).expect("hide");
        assert!(
            !hidden
                .layers
                .iter()
                .find(|l| l.id == bottom)
                .unwrap()
                .visible
        );
        let (_width, _height, rgba) = session.copy_image().expect("copy");
        let frame = Frame {
            width: 4,
            height: 4,
            pixels: rgba,
            graphics: session.graphics.info(),
        };
        assert_eq!(pixel_at(&frame, 0, 1), [0, 0, 0, 0]);
        assert_eq!(pixel_at(&frame, 3, 1), [10, 20, 30, 255]);
    }

    #[test]
    fn paste_adds_active_layer_clips_to_document_and_undoes_cleanly() {
        let mut session = software_session();
        let before = session.layers_result();
        let rgba: Vec<u8> = (0..3 * 3)
            .flat_map(|i| [10 + i as u8, 20, 30, 255])
            .collect();
        let pasted = session.paste_image(3, 3, &rgba).expect("paste");
        assert_eq!((pasted.width, pasted.height), (4, 4));
        let layers = session.list_layers();
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[1].name, "Pasted");
        assert!(layers[1].active);
        assert_eq!(pixel_at(&pasted, 0, 0), [10, 20, 30, 255]);
        assert_eq!(pixel_at(&pasted, 2, 1), [15, 20, 30, 255]);
        assert_eq!(pixel_at(&pasted, 3, 0), [0, 0, 0, 0]);
        assert_eq!(pixel_at(&pasted, 3, 3), [0, 0, 0, 0]);

        let undone = session.undo();
        assert!(undone.changed);
        assert_eq!(session.layers_result(), before);
        let redone = session.redo();
        assert!(redone.changed);
        assert_eq!(redone.frame, pasted);
    }

    #[test]
    fn paste_rejects_invalid_input_without_side_effects() {
        let mut session = session();
        paint(&mut session, 0.0);
        let before = session.layers_result();
        for (width, height, len) in [(0, 1, 0), (1, 0, 0), (4097, 1, 4097 * 4), (2, 1, 7)] {
            assert!(session.paste_image(width, height, &vec![9; len]).is_err());
            assert_eq!(session.layers_result(), before);
        }
        assert!(session.undo().changed, "only the stroke is in history");
    }

    #[test]
    fn project_round_trip_preserves_document_pixels_and_selection() {
        let mut session = session();
        session
            .apply_stroke(
                vec![StrokePointInput {
                    x: 1.0,
                    y: 1.0,
                    pressure: 1.0,
                }],
                brush(),
            )
            .expect("stroke");
        session.select_rect(1.0, 1.0, 1.0, 1.0).expect("select");
        let project = session.snapshot_project();
        let bytes = save_project(&project).expect("save");
        let loaded = load_project(&bytes).expect("load");
        let mut restored = EngineSession::restore_project(loaded);
        assert_eq!(restored.info().width, 4);
        assert_eq!(restored.info().height, 4);
        assert_eq!(restored.frame(), session.frame());
        assert_eq!(restored.selection(), session.selection());
        assert!(restored.selection().is_some());

        // Playback after restore still has working history.
        let stroke = restored
            .apply_stroke(
                vec![StrokePointInput {
                    x: 2.0,
                    y: 2.0,
                    pressure: 1.0,
                }],
                brush(),
            )
            .expect("stroke after restore");
        assert!(stroke.pixels.iter().any(|byte| *byte > 0));
        assert!(restored.undo().changed);
    }

    #[test]
    fn bucket_fill_active_and_merged_scopes_sample_different_surfaces() {
        let mut session = session();
        // Bottom layer is white; top layer paints one green pixel at (1,1).
        let mut white = Surface::new(4, 4);
        white.clear(Color::WHITE);
        session
            .pixels
            .set(mocraft_core::LayerId(session.info().active_layer_id), white);
        let bottom = session.info().active_layer_id;
        let top = session.add_layer("top".to_owned()).expect("add").layers[1].id;
        let mut green = Surface::new(4, 4);
        green.set(1, 1, Color::rgb(0, 200, 0));
        session.pixels.set(mocraft_core::LayerId(top), green);
        assert_eq!(pixel_at(&session.frame(), 1, 1), [0, 200, 0, 255]);

        // Set the bottom layer active, so filling must land there, not on top.
        session.set_active_layer(bottom).expect("activate bottom");
        let before_merged = session.layers_result();
        let filled = session
            .bucket_fill(0.0, 0.0, [255, 0, 0, 255], 0, "merged")
            .expect("merged fill");
        // Merged view differs from the white bottom layer at (1,1), so that pixel is excluded.
        assert_eq!(pixel_at(&filled, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel_at(&filled, 1, 1), [0, 200, 0, 255]);
        assert_eq!(pixel_at(&filled, 1, 0), [255, 0, 0, 255]);
        assert!(
            session
                .pixels
                .get(mocraft_core::LayerId(top))
                .and_then(|surface| surface.get(1, 1))
                .is_some_and(|color| color == Color::rgb(0, 200, 0)),
            "top layer is untouched"
        );
        assert_eq!(
            session
                .pixels
                .get(mocraft_core::LayerId(bottom))
                .and_then(|surface| surface.get(1, 1)),
            Some(Color::WHITE),
            "merged scope excludes the green pixel"
        );
        let undone = session.undo();
        assert!(undone.changed);
        assert_eq!(undone.frame, before_merged.frame);
        assert_eq!(session.layers_result(), before_merged);
        let redone = session.redo();
        assert!(redone.changed);
        assert_eq!(redone.frame, filled);

        // Active scope samples the bottom layer alone, seeing white at (1,1) under the green.
        let before_active = session.layers_result();
        let active = session
            .bucket_fill(1.0, 1.0, [0, 0, 255, 255], 0, "active")
            .expect("active fill");
        assert_eq!(
            pixel_at(&active, 1, 1),
            [0, 200, 0, 255],
            "top green layer still covers bottom blue"
        );
        assert_eq!(
            session
                .pixels
                .get(mocraft_core::LayerId(bottom))
                .and_then(|surface| surface.get(1, 1)),
            Some(Color::rgb(0, 0, 255)),
            "active scope filled the bottom layer under the green pixel"
        );
        assert_eq!(session.undo().frame, before_active.frame);
        assert_eq!(session.redo().frame, active);
    }

    #[test]
    fn bucket_fill_respects_selection_and_records_one_history_entry() {
        let mut session = session();
        session.select_rect(0.0, 0.0, 1.0, 3.0).expect("select");
        let before = session.layers_result();
        let filled = session
            .bucket_fill(0.0, 0.0, [10, 20, 30, 255], 0, "active")
            .expect("fill");
        assert_eq!(pixel_at(&filled, 0, 0), [10, 20, 30, 255]);
        assert_eq!(pixel_at(&filled, 0, 1), [10, 20, 30, 255]);
        assert_eq!(alpha_at(&filled, 3, 3), 0, "outside selection untouched");
        assert_eq!(session.undo().frame, before.frame);
        assert_eq!(session.redo().frame, filled);
    }

    #[test]
    fn bucket_fill_rejects_bad_inputs_without_history() {
        let mut session = session();
        paint(&mut session, 1.0);
        let before = session.layers_result();
        let undo_depth = session.undo_pixels.len();
        let redo_depth = session.redo_pixels.len();
        for (x, y, scope) in [
            (0.0, 0.0, "bogus"),
            (f32::NAN, 0.0, "active"),
            (f32::INFINITY, 0.0, "merged"),
            (-1.0, 0.0, "active"),
            (4.0, 0.0, "merged"),
            (0.0, 4.0, "active"),
        ] {
            assert!(session.bucket_fill(x, y, [1, 2, 3, 255], 0, scope).is_err());
        }
        assert_eq!(session.layers_result(), before);
        assert_eq!(session.undo_pixels.len(), undo_depth);
        assert_eq!(session.redo_pixels.len(), redo_depth);

        // A no-op fill on an already matching pixel leaves history alone too.
        assert_eq!(
            session
                .bucket_fill(1.0, 1.0, [255, 255, 255, 255], 0, "active")
                .expect("fill"),
            before.frame
        );
        assert_eq!(session.undo_pixels.len(), undo_depth);
        assert_eq!(session.redo_pixels.len(), redo_depth);
    }

    #[test]
    fn software_mode_is_explicit_and_switch_preserves_pixels() {
        let mut session = EngineSession::new_with_graphics(4, 4, "test", GraphicsMode::Software);
        let initial = session.frame();
        assert_eq!(initial.graphics.mode, GraphicsMode::Software);
        assert_eq!(initial.graphics.backend, GraphicsBackend::Software);
        assert_eq!(initial.graphics.reason, None);
        assert_eq!(session.info().graphics, initial.graphics);
        paint(&mut session, 1.0);
        let painted = session.frame();
        let switched = session.set_graphics_mode(GraphicsMode::Software);
        assert_eq!(switched, painted);
    }

    struct FailingCompositor;

    impl Compositor for FailingCompositor {
        fn compose(
            &self,
            _document: &mocraft_core::Document,
            _pixels: &LayerPixels,
        ) -> Result<Surface, mocraft_render::RenderError> {
            Err(mocraft_render::RenderError::DeviceLost(
                "test adapter removed".to_owned(),
            ))
        }
    }

    #[test]
    fn composer_failure_falls_back_to_software_without_data_loss() {
        let mut session = EngineSession::new_with_graphics(4, 4, "test", GraphicsMode::Software);
        paint(&mut session, 1.0);
        let expected = session.frame();
        // Pretend the GPU renderer was active and then failed.
        session.graphics = RenderState {
            mode: GraphicsMode::Auto,
            backend: GraphicsBackend::Gpu,
            reason: None,
            compositor: Box::new(FailingCompositor),
        };
        let fallback = session.frame();
        assert_eq!(fallback.graphics.mode, GraphicsMode::Auto);
        assert_eq!(fallback.graphics.backend, GraphicsBackend::Software);
        assert!(
            fallback
                .graphics
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("adapter removed"))
        );
        assert_eq!(fallback.pixels, expected.pixels);
        // Later frames stay on software with the same visible reason.
        let next = session.frame();
        assert_eq!(next.graphics.reason, fallback.graphics.reason);
        assert_eq!(next.pixels, expected.pixels);
    }

    #[test]
    fn brush_set_and_get_validate_ranges() {
        let mut session = session();
        let updated = session
            .set_brush(BrushInput {
                radius: 12.0,
                hardness: 0.4,
                color: [10, 20, 30, 255],
                opacity: 0.5,
                blend: BlendModeInput::Multiply,
            })
            .expect("valid brush");
        assert_eq!(session.get_brush(), updated);
        assert!(
            session
                .set_brush(BrushInput {
                    radius: 0.0,
                    ..updated
                })
                .is_err()
        );
        assert!(
            session
                .set_brush(BrushInput {
                    hardness: 1.5,
                    ..updated
                })
                .is_err()
        );
        assert_eq!(session.get_brush(), updated);
    }

    #[test]
    fn update_layer_props_validates_and_keeps_undo_aligned() {
        let mut session = session();
        let first_id = session.list_layers()[0].id;
        assert!(
            session
                .update_layer_props(first_id, "   ".to_owned(), 0.5, "multiply")
                .is_err()
        );
        assert!(
            session
                .update_layer_props(first_id, "Ink".to_owned(), 2.0, "normal")
                .is_err()
        );
        let result = session
            .update_layer_props(first_id, "  Ink  ".to_owned(), 0.5, "multiply")
            .expect("update props");
        let layer = &result.layers[0];
        assert_eq!(layer.name, "Ink");
        assert!((layer.opacity - 0.5).abs() < f32::EPSILON);
        assert_eq!(layer.blend, "multiply");

        // No-op update does not push an extra history entry.
        session
            .update_layer_props(first_id, "Ink".to_owned(), 0.5, "multiply")
            .expect("noop update");
        assert!(session.undo().changed);
        assert_eq!(session.list_layers()[0].blend, "normal");
        assert!(session.undo().changed);
        assert!((session.list_layers()[0].opacity - 1.0).abs() < f32::EPSILON);
        assert!(session.undo().changed);
        assert_ne!(session.list_layers()[0].name, "Ink");
        assert!(!session.undo().changed);
    }
}
