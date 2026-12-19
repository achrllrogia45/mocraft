//! Cross-crate compositing: core layer settings drive raster blending and render output.

use mocraft_core::{BlendMode, Color, Document, Size};
use mocraft_raster::{BlendMode as RasterBlendMode, Surface};
use mocraft_render::{LayerPixels, compose};

fn filled(width: u32, height: u32, color: Color) -> Surface {
    let mut surface = Surface::new(width, height);
    surface.clear(color);
    surface
}

fn two_layers(bottom: Color, top: Color, mode: BlendMode) -> (Document, LayerPixels) {
    let mut document = Document::new("blend", Size::new(1, 1));
    let bottom_id = document.active_layer_id().expect("default layer");
    let top_id = document.add_layer("top").expect("add layer");
    document.set_blend_mode(top_id, mode).unwrap();
    let mut pixels = LayerPixels::new();
    pixels.insert(bottom_id, filled(1, 1, bottom));
    pixels.insert(top_id, filled(1, 1, top));
    (document, pixels)
}

fn top_id(document: &Document) -> mocraft_core::LayerId {
    document.layers().last().expect("top layer").id()
}

#[test]
fn multiply_and_screen_match_a_single_raster_blend_step() {
    let dst = Color::rgb(200, 100, 0);
    let src = Color::rgb(100, 200, 255);
    for (core_mode, raster_mode) in [
        (BlendMode::Multiply, RasterBlendMode::Multiply),
        (BlendMode::Screen, RasterBlendMode::Screen),
    ] {
        let mut expected = Surface::new(1, 1);
        expected.set(0, 0, dst);
        expected.blend(0, 0, src, raster_mode, 1.0);
        let (document, pixels) = two_layers(dst, src, core_mode);
        assert_eq!(compose(&document, &pixels).get(0, 0), expected.get(0, 0));
    }
}

#[test]
fn erase_and_visibility_control_coverage() {
    let (mut document, pixels) = two_layers(Color::WHITE, Color::WHITE, BlendMode::Erase);
    assert_eq!(
        compose(&document, &pixels).get(0, 0),
        Some(Color::TRANSPARENT)
    );

    let top = top_id(&document);
    document.set_layer_visible(top, false).unwrap();
    assert_eq!(compose(&document, &pixels).get(0, 0), Some(Color::WHITE));
}

#[test]
fn opacity_pins_partial_alpha_compositing() {
    let (mut document, _) =
        two_layers(Color::TRANSPARENT, Color::rgb(255, 0, 0), BlendMode::Normal);
    let top = top_id(&document);
    document.set_layer_opacity(top, 0.5).unwrap();
    let mut pixels = LayerPixels::new();
    let bottom = document.layers().first().expect("bottom layer").id();
    pixels.insert(bottom, filled(1, 1, Color::rgb(0, 0, 255)));
    pixels.insert(top, filled(1, 1, Color::rgb(255, 0, 0)));

    let got = compose(&document, &pixels).get(0, 0);
    // 0.5 * 255 rounds to 128; red over blue gives (128, 0, 127) at alpha 255.
    assert_eq!(got, Some(Color::rgba(128, 0, 127, 255)));

    let mut expected = Surface::new(1, 1);
    expected.set(0, 0, Color::rgb(0, 0, 255));
    expected.blend(0, 0, Color::rgb(255, 0, 0), RasterBlendMode::Normal, 0.5);
    assert_eq!(got, expected.get(0, 0));
}

#[test]
fn mismatched_surface_sizes_crop_to_the_document() {
    let document = Document::new("crop", Size::new(2, 2));
    let id = document.active_layer_id().expect("default layer");
    let mut source = filled(4, 4, Color::WHITE);
    source.set(3, 3, Color::rgb(255, 0, 0));
    let mut pixels = LayerPixels::new();
    pixels.insert(id, source);

    let composed = compose(&document, &pixels);
    assert_eq!((composed.width(), composed.height()), (2, 2));
    for y in 0..2 {
        for x in 0..2 {
            assert_eq!(composed.get(x, y), Some(Color::WHITE), "at ({x}, {y})");
        }
    }
}
