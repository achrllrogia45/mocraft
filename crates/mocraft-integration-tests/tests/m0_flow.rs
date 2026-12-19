//! End-to-end M0 flow: stroke painting, compositing, project round-trip, and PNG export.

use mocraft_core::{BlendMode, Color, Document, Layer, Size};
use mocraft_io::png_image::decode_png;
use mocraft_project::{Project, export_png, load_project, save_project};
use mocraft_raster::{Brush, SelectionMask, StrokePoint, Surface, draw_stroke};
use mocraft_render::{LayerPixels, compose};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

fn ink_brush() -> Brush {
    Brush {
        radius: 2.5,
        hardness: 0.6,
        color: Color::rgba(210, 70, 35, 255),
        opacity: 0.8,
        blend_mode: BlendMode::Normal,
    }
}

fn first_stroke() -> [StrokePoint; 3] {
    [
        StrokePoint::new(6.0, 10.0),
        StrokePoint::with_pressure(20.0, 14.0, 0.7),
        StrokePoint::new(30.0, 9.0),
    ]
}

fn second_stroke() -> [StrokePoint; 3] {
    [
        StrokePoint::new(38.0, 12.0),
        StrokePoint::with_pressure(48.0, 22.0, 0.6),
        StrokePoint::with_pressure(58.0, 28.0, 0.4),
    ]
}

fn selection() -> SelectionMask {
    let mut mask = SelectionMask::new(WIDTH, HEIGHT);
    mask.select_rect(4, 6, 28, 20);
    mask.select_ellipse(48.0, 20.0, 10.0, 7.0);
    mask
}

fn build_scene() -> Project {
    let mut document = Document::new("M0 Flow", Size::new(WIDTH, HEIGHT));
    let bottom = document.active_layer_id().expect("default layer");
    document.rename_layer(bottom, "Background").unwrap();
    let top = document.add_layer("Brushwork").unwrap();
    document.set_layer_opacity(top, 0.9).unwrap();
    document.set_blend_mode(bottom, BlendMode::Normal).unwrap();
    document.set_active_layer(bottom).unwrap();

    let mut background = Surface::new(WIDTH, HEIGHT);
    background.clear(Color::rgb(18, 26, 38));
    let mut brushwork = Surface::new(WIDTH, HEIGHT);
    let brush = ink_brush();
    draw_stroke(&mut brushwork, &brush, &first_stroke(), 0.5);
    draw_stroke(&mut brushwork, &brush, &second_stroke(), 0.5);

    let mut pixels = LayerPixels::new();
    pixels.insert(bottom, background);
    pixels.insert(top, brushwork);

    Project {
        document,
        pixels,
        selection: Some(selection()),
    }
}

fn assert_layer_eq(expected: &Layer, actual: &Layer) {
    assert_eq!(expected.name(), actual.name(), "layer name");
    assert_eq!(expected.visible(), actual.visible(), "layer visibility");
    assert_eq!(
        expected.opacity().to_bits(),
        actual.opacity().to_bits(),
        "layer opacity bits"
    );
    assert_eq!(expected.blend_mode(), actual.blend_mode(), "blend mode");
}

fn assert_project_eq(expected: &Project, actual: &Project) {
    assert_eq!(expected.document.name(), actual.document.name(), "name");
    assert_eq!(expected.document.size(), actual.document.size(), "size");
    assert_eq!(
        expected.document.layers().len(),
        actual.document.layers().len(),
        "layer count"
    );

    // Load reassigns ids sequentially from 1; compare layers by saved order.
    for (i, (before, after)) in expected
        .document
        .layers()
        .iter()
        .zip(actual.document.layers())
        .enumerate()
    {
        assert_eq!(after.id().0, (i + 1) as u64, "layer {i} id");
        assert_layer_eq(before, after);
        assert_eq!(
            expected.pixels.get(before.id()),
            actual.pixels.get(after.id()),
            "layer {i} pixels"
        );
    }

    let active_index = expected
        .document
        .layers()
        .iter()
        .position(|layer| Some(layer.id()) == expected.document.active_layer_id())
        .expect("active layer present");
    assert_eq!(
        actual.document.active_layer(),
        actual.document.layers().get(active_index),
        "active layer"
    );
    assert_eq!(expected.selection, actual.selection, "selection");
}

fn assert_every_pixel_eq(expected: &Surface, actual: &Surface) {
    assert_eq!(
        (expected.width(), expected.height()),
        (actual.width(), actual.height())
    );
    for y in 0..expected.height() as i32 {
        for x in 0..expected.width() as i32 {
            assert_eq!(expected.get(x, y), actual.get(x, y), "pixel at ({x}, {y})");
        }
    }
}

#[test]
fn full_m0_flow_round_trips_and_exports() {
    let project = build_scene();
    let composed = compose(&project.document, &project.pixels);
    assert_eq!((composed.width(), composed.height()), (WIDTH, HEIGHT));
    assert_eq!(composed.get(0, 0), Some(Color::rgb(18, 26, 38)));

    let bytes = save_project(&project).expect("save");
    let loaded = load_project(&bytes).expect("load");
    assert_project_eq(&project, &loaded);

    let png = export_png(&project).expect("export");
    let decoded = decode_png(&png).expect("decode export");
    assert_every_pixel_eq(&composed, &decoded);
}

#[test]
fn scene_construction_composition_and_save_are_deterministic() {
    let first = build_scene();
    let second = build_scene();
    assert_project_eq(&first, &second);
    assert_every_pixel_eq(
        &compose(&first.document, &first.pixels),
        &compose(&second.document, &second.pixels),
    );
    let first_bytes = save_project(&first).expect("save first");
    assert_eq!(first_bytes, save_project(&second).expect("save second"));

    let loaded = load_project(&first_bytes).expect("load");
    assert_eq!(
        save_project(&loaded).expect("resave"),
        first_bytes,
        "resave is byte-identical"
    );
    assert_eq!(
        export_png(&loaded).expect("reexport"),
        export_png(&first).expect("export"),
        "reexport is byte-identical"
    );
}
