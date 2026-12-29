//! Layer compositor: combines per-layer pixel surfaces into one document surface.

use std::collections::HashMap;
use std::fmt;

use mocraft_core::{Document, LayerId, Size};
use mocraft_raster::Surface;

mod gpu;

pub use gpu::GpuCompositor;

/// Why a compositor could not produce a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenderError {
    /// No usable graphics adapter was found.
    NoAdapter,
    /// The adapter was removed or the device was lost; the cause is shown to the user.
    DeviceLost(String),
    /// The document or layer pixels exceed the compositor's documented budget.
    OverBudget(String),
    /// Any other backend failure.
    Backend(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter => f.write_str("no GPU adapter available"),
            Self::DeviceLost(reason) => write!(f, "GPU device lost: {reason}"),
            Self::OverBudget(reason) => write!(f, "GPU memory budget exceeded: {reason}"),
            Self::Backend(reason) => write!(f, "GPU backend error: {reason}"),
        }
    }
}

impl std::error::Error for RenderError {}

/// A compositor implementation that turns document layers into a frame.
pub trait Compositor: Send {
    fn compose(&self, document: &Document, pixels: &LayerPixels) -> Result<Surface, RenderError>;
}

/// CPU compositor: the reference implementation, always available.
#[derive(Clone, Copy, Debug, Default)]
pub struct SoftwareCompositor;

impl Compositor for SoftwareCompositor {
    fn compose(&self, document: &Document, pixels: &LayerPixels) -> Result<Surface, RenderError> {
        Ok(compose(document, pixels))
    }
}

/// Pixel surfaces keyed by layer id.
#[derive(Clone, Debug, Default)]
pub struct LayerPixels {
    layers: HashMap<LayerId, Surface>,
}

impl LayerPixels {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, id: LayerId, surface: Surface) -> Option<Surface> {
        self.layers.insert(id, surface)
    }

    pub fn remove(&mut self, id: LayerId) -> Option<Surface> {
        self.layers.remove(&id)
    }

    #[must_use]
    pub fn get(&self, id: LayerId) -> Option<&Surface> {
        self.layers.get(&id)
    }

    #[must_use]
    pub fn contains(&self, id: LayerId) -> bool {
        self.layers.contains_key(&id)
    }

    pub fn set(&mut self, id: LayerId, surface: Surface) -> Option<Surface> {
        self.insert(id, surface)
    }
}

/// Composite visible layer pixels bottom→top into a fresh document-sized surface.
#[must_use]
pub fn compose(document: &Document, pixels: &LayerPixels) -> Surface {
    let size: Size = document.size();
    let mut result = Surface::new(size.width, size.height);

    for layer in document.layers() {
        let Some(source) = pixels.get(layer.id()) else {
            continue;
        };
        if !layer.visible() {
            continue;
        }

        let mode = layer.blend_mode();
        let opacity = layer.opacity();
        let width = source.width().min(size.width);
        let height = source.height().min(size.height);
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                // `Surface::blend` ignores out-of-bounds pixels, so mismatched sizes crop/intersect.
                if let Some(color) = source.get(x, y) {
                    result.blend(x, y, color, mode, opacity);
                }
            }
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use mocraft_core::{BlendMode, Color, Document, LayerId, Size};
    use mocraft_raster::Surface;

    use crate::{LayerPixels, compose};

    fn surface_filled(width: u32, height: u32, color: Color) -> Surface {
        let mut surface = Surface::new(width, height);
        surface.clear(color);
        surface
    }

    #[test]
    fn hidden_layer_is_skipped() {
        let mut doc = Document::new("doc", Size::new(1, 1));
        let id = doc.active_layer_id().unwrap();
        doc.set_layer_visible(id, false).unwrap();
        let mut pixels = LayerPixels::new();
        pixels.set(id, surface_filled(1, 1, Color::WHITE));

        assert_eq!(compose(&doc, &pixels).get(0, 0), Some(Color::TRANSPARENT));
    }

    #[test]
    fn opacity_scales_source_coverage() {
        let mut doc = Document::new("doc", Size::new(1, 1));
        let id = doc.active_layer_id().unwrap();
        doc.set_layer_opacity(id, 0.5).unwrap();
        let mut pixels = LayerPixels::new();
        pixels.set(id, surface_filled(1, 1, Color::WHITE));

        assert_eq!(
            compose(&doc, &pixels).get(0, 0),
            Some(Color::rgba(255, 255, 255, 128))
        );
    }

    #[test]
    fn layers_compose_bottom_to_top_in_document_order() {
        let mut doc = Document::new("doc", Size::new(1, 1));
        let bottom = doc.active_layer_id().unwrap();
        let top = doc.add_layer("top").unwrap();
        let mut pixels = LayerPixels::new();
        pixels.set(bottom, surface_filled(1, 1, Color::rgb(0, 0, 255)));
        pixels.set(top, surface_filled(1, 1, Color::rgb(255, 0, 0)));

        let composed = compose(&doc, &pixels);
        assert_eq!(composed.get(0, 0), Some(Color::rgb(255, 0, 0)));

        doc.reorder_layer(top, 0).unwrap();
        let reordered = compose(&doc, &pixels);
        assert_eq!(reordered.get(0, 0), Some(Color::rgb(0, 0, 255)));
    }

    #[test]
    fn multiply_and_screen_use_raster_blending() {
        let dst = Color::rgb(200, 100, 0);
        let src = Color::rgb(100, 200, 255);
        let mut expected = Surface::new(1, 1);
        expected.set(0, 0, dst);
        expected.blend(0, 0, src, BlendMode::Multiply, 1.0);
        let multiply_expected = expected.get(0, 0).unwrap();
        expected.set(0, 0, dst);
        expected.blend(0, 0, src, BlendMode::Screen, 1.0);
        let screen_expected = expected.get(0, 0).unwrap();

        for (core_mode, expected_color) in [
            (BlendMode::Multiply, multiply_expected),
            (BlendMode::Screen, screen_expected),
        ] {
            let mut doc = Document::new("doc", Size::new(1, 1));
            let bottom = doc.active_layer_id().unwrap();
            let top = doc.add_layer("top").unwrap();
            doc.set_blend_mode(top, core_mode).unwrap();
            let mut pixels = LayerPixels::new();
            pixels.set(bottom, surface_filled(1, 1, dst));
            pixels.set(top, surface_filled(1, 1, src));

            assert_eq!(compose(&doc, &pixels).get(0, 0), Some(expected_color));
        }
    }

    #[test]
    fn erase_removes_coverage_from_layers_below() {
        let mut doc = Document::new("doc", Size::new(1, 1));
        let bottom = doc.active_layer_id().unwrap();
        let top = doc.add_layer("top").unwrap();
        doc.set_blend_mode(top, BlendMode::Erase).unwrap();
        let mut pixels = LayerPixels::new();
        pixels.set(bottom, surface_filled(1, 1, Color::WHITE));
        pixels.set(top, surface_filled(1, 1, Color::WHITE));

        assert_eq!(compose(&doc, &pixels).get(0, 0), Some(Color::TRANSPARENT));
    }

    #[test]
    fn layer_without_pixels_is_skipped() {
        let mut doc = Document::new("doc", Size::new(1, 1));
        let bottom = doc.active_layer_id().unwrap();
        let top = doc.add_layer("top").unwrap();
        let mut pixels = LayerPixels::new();
        pixels.set(bottom, surface_filled(1, 1, Color::rgb(0, 0, 255)));

        let composed = compose(&doc, &pixels);
        assert_eq!(composed.get(0, 0), Some(Color::rgb(0, 0, 255)));
        assert!(!pixels.contains(top));
    }

    #[test]
    fn oversized_source_is_cropped_to_document_bounds() {
        let doc = Document::new("doc", Size::new(2, 1));
        let id = doc.active_layer_id().unwrap();
        let mut pixel_surface = surface_filled(3, 1, Color::WHITE);
        pixel_surface.set(2, 0, Color::rgb(255, 0, 0));
        let mut pixels = LayerPixels::new();
        pixels.set(id, pixel_surface.clone());

        let composed = compose(&doc, &pixels);
        assert_eq!((composed.width(), composed.height()), (2, 1));
        assert_eq!(composed.get(0, 0), Some(Color::WHITE));
        assert_eq!(composed.get(1, 0), Some(Color::WHITE));
        assert_eq!(composed.get(2, 0), None);
        assert_ne!(pixel_surface.get(2, 0), composed.get(1, 0));
    }

    #[test]
    fn undersized_source_covers_only_its_area() {
        let doc = Document::new("doc", Size::new(2, 2));
        let id = doc.active_layer_id().unwrap();
        let mut pixels = LayerPixels::new();
        pixels.set(id, surface_filled(1, 1, Color::WHITE));

        let composed = compose(&doc, &pixels);
        assert_eq!(composed.get(0, 0), Some(Color::WHITE));
        assert_eq!(composed.get(1, 0), Some(Color::TRANSPARENT));
        assert_eq!(composed.get(0, 1), Some(Color::TRANSPARENT));
    }

    #[test]
    fn document_with_no_pixels_is_fully_transparent() {
        let doc = Document::new("doc", Size::new(2, 2));
        let composed = compose(&doc, &LayerPixels::new());
        assert_eq!((composed.width(), composed.height()), (2, 2));
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(composed.get(x, y), Some(Color::TRANSPARENT));
            }
        }
    }

    #[test]
    fn compose_is_deterministic() {
        let mut doc = Document::new("doc", Size::new(1, 1));
        let id = doc.active_layer_id().unwrap();
        let mut pixels = LayerPixels::new();
        pixels.set(id, surface_filled(1, 1, Color::rgba(10, 20, 30, 200)));
        doc.set_blend_mode(id, BlendMode::Screen).unwrap();
        doc.set_layer_opacity(id, 0.7).unwrap();

        assert_eq!(compose(&doc, &pixels), compose(&doc, &pixels));
    }

    #[test]
    fn pixels_map_supports_insert_remove_get_and_set() {
        let id = LayerId(42);
        let mut pixels = LayerPixels::new();
        assert!(!pixels.contains(id));
        assert!(pixels.get(id).is_none());

        pixels.insert(id, Surface::new(1, 1));
        assert!(pixels.contains(id));
        assert_eq!(pixels.get(id).map(Surface::width), Some(1));

        pixels.set(id, Surface::new(2, 2));
        assert_eq!(pixels.get(id).map(Surface::width), Some(2));

        assert!(pixels.remove(id).is_some());
        assert!(!pixels.contains(id));
        assert!(pixels.get(id).is_none());
    }
}
