//! Rust-backed drawing session: document state, per-layer pixels, and compositing.

use std::collections::VecDeque;
use std::sync::Mutex;

use mocraft_core::{BlendMode, Color, Editor, HISTORY_CAPACITY, Point, Size};
use mocraft_io::png_image::encode_png;
use mocraft_raster::{Brush, StrokePoint, Surface, draw_stroke};
use mocraft_render::{LayerPixels, compose};
use serde::{Deserialize, Serialize};

pub const DEFAULT_WIDTH: u32 = 1280;
pub const DEFAULT_HEIGHT: u32 = 800;
pub const MAX_DIMENSION: u32 = 4096;
const MAX_POINTS: usize = 100_000;
const SPACING: f32 = 0.5;

/// Managed session. Every command holds this lock only for the duration of its own edit.
pub struct EngineState(pub Mutex<EngineSession>);

/// One document with a pixel surface for its active layer.
#[derive(Clone, Debug)]
pub struct EngineSession {
    editor: Editor,
    pixels: LayerPixels,
    brush: Brush,
    /// Pixel snapshots mirroring the core undo/redo history (same capacity).
    undo_pixels: VecDeque<LayerPixels>,
    redo_pixels: VecDeque<LayerPixels>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DocumentInfo {
    pub width: u32,
    pub height: u32,
    pub active_layer_id: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StrokePointInput {
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BrushInput {
    pub radius: f32,
    pub hardness: f32,
    pub color: [u8; 4],
    pub opacity: f32,
    pub blend: BlendModeInput,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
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
        let editor = Editor::new(title, Size::new(width, height));
        let mut pixels = LayerPixels::new();
        let id = editor.active_layer_id().expect("document has one layer");
        pixels.set(id, Surface::new(width, height));
        Self {
            editor,
            pixels,
            undo_pixels: VecDeque::new(),
            redo_pixels: VecDeque::new(),
            brush: Brush {
                radius: 4.0,
                hardness: 1.0,
                color: Color::rgb(34, 32, 30),
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
            },
        }
    }

    pub fn info(&self) -> DocumentInfo {
        let size = self.editor.size();
        DocumentInfo {
            width: size.width,
            height: size.height,
            active_layer_id: self.editor.active_layer_id().map_or(0, |id| id.0),
        }
    }

    pub fn frame(&self) -> Frame {
        let surface = compose(self.editor.document(), &self.pixels);
        let (width, height) = (surface.width(), surface.height());
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                let color = surface.get(x, y).unwrap_or(Color::TRANSPARENT);
                pixels.extend_from_slice(&[color.r, color.g, color.b, color.a]);
            }
        }
        Frame {
            width,
            height,
            pixels,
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

    /// Restores the pixel surface recorded with the document snapshot.
    pub fn undo(&mut self) -> HistoryFrame {
        let changed = self.editor.undo();
        if changed && let Some(previous) = self.undo_pixels.pop_back() {
            self.redo_pixels.push_back(self.pixels.clone());
            self.pixels = previous;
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
        HistoryFrame {
            frame: self.frame(),
            changed,
        }
    }

    pub fn clear_active_layer(&mut self) -> Frame {
        let before = self.pixels.clone();
        if let Some(id) = self.editor.active_layer_id()
            && let Some(surface) = self.pixels.get(id).cloned()
        {
            let mut surface = surface;
            surface.clear(Color::TRANSPARENT);
            self.pixels.set(id, surface);
            self.record_stroke(before);
        }
        self.frame()
    }

    pub fn export_png(&self) -> Result<Vec<u8>, String> {
        let surface = compose(self.editor.document(), &self.pixels);
        encode_png(&surface).map_err(|error| error.to_string())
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

    #[test]
    fn new_document_defaults_and_bounds() {
        assert_eq!(validate_dimension(0), Ok(0));
        assert!(validate_dimension(4097).is_err());
        let session = EngineSession::new(DEFAULT_WIDTH, DEFAULT_HEIGHT, "x");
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
        let session = session();
        let bytes = session.export_png().expect("png");
        assert_eq!(&bytes[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }
}
