use mocraft_core::{BlendMode, Color, CoreError, Document, LayerId, Size};
use mocraft_io::IoError;
use mocraft_io::container::ContainerWriter;
use mocraft_raster::{SelectionMask, Surface};
use mocraft_render::LayerPixels;

use super::*;

fn filled(width: u32, height: u32, color: Color) -> Surface {
    let mut surface = Surface::new(width, height);
    surface.clear(color);
    surface
}

fn assert_project_eq(a: &Project, b: &Project) {
    // Reassigned ids are sequential from 1; compare by index, not by raw id.
    assert_eq!(a.document.name(), b.document.name(), "name");
    assert_eq!(a.document.size(), b.document.size(), "size");
    assert_eq!(
        a.document.layers().len(),
        b.document.layers().len(),
        "layer count"
    );
    assert_eq!(
        a.document.active_layer_id().map(|id| id.0),
        b.document.active_layer_id().map(|id| id.0),
        "active layer"
    );
    for (i, (x, y)) in a
        .document
        .layers()
        .iter()
        .zip(b.document.layers())
        .enumerate()
    {
        assert_eq!(x.id().0, (i + 1) as u64, "layer {i} id");
        assert_eq!(x.name(), y.name(), "layer {i} name");
        assert_eq!(x.visible(), y.visible(), "layer {i} visible");
        assert_eq!(
            x.opacity().to_bits(),
            y.opacity().to_bits(),
            "layer {i} opacity bits"
        );
        assert_eq!(x.blend_mode(), y.blend_mode(), "layer {i} blend mode");
        assert_eq!(
            a.pixels.get(x.id()),
            b.pixels.get(y.id()),
            "layer {i} pixels"
        );
    }
    assert_eq!(a.selection, b.selection, "selection");
}

fn two_layer_project() -> Project {
    let mut document = Document::new("two layers", Size::new(2, 1));
    let bottom = document.active_layer_id().expect("default layer");
    let top = document.add_layer("top").expect("add layer");
    document.rename_layer(bottom, "bottom").unwrap();
    document.set_layer_visible(bottom, false).unwrap();
    document.set_layer_opacity(bottom, 0.25).unwrap();
    document
        .set_blend_mode(bottom, BlendMode::Multiply)
        .unwrap();
    document.set_blend_mode(top, BlendMode::Screen).unwrap();
    document.set_layer_opacity(top, 0.75).unwrap();
    document.set_active_layer(bottom).unwrap();

    let mut pixels = LayerPixels::new();
    pixels.set(bottom, filled(2, 1, Color::rgba(255, 0, 0, 255)));
    pixels.set(top, filled(2, 1, Color::rgba(0, 0, 255, 128)));

    Project {
        document,
        pixels,
        selection: None,
    }
}

#[test]
fn save_load_round_trips_two_layers() {
    let project = two_layer_project();
    let bytes = save_project(&project).expect("save");
    let loaded = load_project(&bytes).expect("load");
    assert_project_eq(&project, &loaded);
    assert_eq!(
        save_project(&loaded).expect("resave"),
        bytes,
        "re-save is byte-identical"
    );
}

#[test]
fn saved_ids_are_remapped_to_sequential_ids_from_one() {
    let bytes = save_project(&two_layer_project()).expect("save");
    let loaded = load_project(&bytes).expect("load");
    let ids: Vec<u64> = loaded.document.layers().iter().map(|l| l.id().0).collect();
    assert_eq!(ids, vec![1, 2]);
    assert_eq!(loaded.document.find_layer(LayerId(99)), None);
}

#[test]
fn selection_round_trips_exactly() {
    let mut project = two_layer_project();
    let mut mask = SelectionMask::new(2, 2);
    mask.set(0, 0, 255);
    mask.set(1, 0, 64);
    mask.set(1, 1, 200);
    project.selection = Some(mask);

    let loaded = load_project(&save_project(&project).expect("save")).expect("load");
    assert_eq!(loaded.selection, project.selection);
}

#[test]
fn export_png_decodes_to_composed_pixels() {
    let project = two_layer_project();
    let bytes = export_png(&project).expect("export");
    let decoded = mocraft_io::png_image::decode_png(&bytes).expect("decode export");
    assert_eq!((decoded.width(), decoded.height()), (2, 1));
    let expected = mocraft_render::compose(&project.document, &project.pixels);
    for y in 0..1 {
        for x in 0..2 {
            assert_eq!(decoded.get(x, y), expected.get(x, y));
        }
    }
}

#[test]
fn corrupt_chunk_checksum_is_rejected() {
    let mut bytes = save_project(&two_layer_project()).expect("save");
    let header = 10;
    let chunk_len = 12 + 8;
    bytes[header + chunk_len - 1] ^= 1;
    assert!(matches!(
        load_project(&bytes),
        Err(ProjectError::Io(IoError::BadChecksum))
    ));
}

#[test]
fn truncated_input_is_rejected() {
    let bytes = save_project(&two_layer_project()).expect("save");
    for len in [0, 9, 10, 21, bytes.len() - 1] {
        assert!(load_project(&bytes[..len]).is_err(), "len {len}");
    }
}

#[test]
fn unknown_document_version_is_rejected() {
    let mut writer = mocraft_io::container::ContainerWriter::new();
    writer.push(*b"DOC ", &[2, 0]).unwrap();
    assert!(matches!(
        load_project(&writer.finish()),
        Err(ProjectError::UnsupportedVersion(2))
    ));
}

fn doc_chunk(payload: &[u8], with_layer: bool) -> Vec<u8> {
    let mut writer = ContainerWriter::new();
    writer.push(*b"DOC ", payload).unwrap();
    if with_layer {
        writer.push(*b"LYR ", &1u64.to_le_bytes()).unwrap();
    }
    writer.finish()
}

#[test]
fn crc_valid_malformed_document_payloads_are_rejected() {
    struct Case {
        bytes: Vec<u8>,
        with_layer: bool,
        what: &'static str,
    }
    let layer = [1, 0, 0, 0, 0, 0, 0, 0, 1, 0, b'x', 1, 0, 0, 0, 0];
    let mut visible = layer.to_vec();
    visible.push(2);
    let mut blend = layer.to_vec();
    blend.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 4]);
    let mut trailing = layer.to_vec();
    trailing.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 7]);
    for case in [
        Case {
            bytes: vec![1, 0, 0xff],
            with_layer: false,
            what: "truncated name length",
        },
        Case {
            bytes: vec![1, 0, 2, 0, 0xff, 0xfe],
            with_layer: false,
            what: "invalid UTF-8",
        },
        Case {
            bytes: vec![1, 0, 1, 0, b'x'],
            with_layer: false,
            what: "truncated size",
        },
        Case {
            bytes: vec![1, 0, 1, 0, b'x', 0, 0, 0, 0, 0, 2, 0],
            with_layer: true,
            what: "truncated layer",
        },
        Case {
            bytes: visible,
            with_layer: true,
            what: "invalid visible",
        },
        Case {
            bytes: blend,
            with_layer: true,
            what: "invalid blend mode",
        },
        Case {
            bytes: trailing,
            with_layer: true,
            what: "trailing payload byte",
        },
        Case {
            bytes: vec![1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0],
            with_layer: false,
            what: "zero canvas size",
        },
        Case {
            bytes: vec![1, 0, 1, 0, b'x', 0, 0, 0, 0, 0],
            with_layer: false,
            what: "zero layers",
        },
    ] {
        let bytes = doc_chunk(&case.bytes, case.with_layer);
        assert!(load_project(&bytes).is_err(), "{}", case.what);
    }
}

#[test]
fn oversized_canvas_dimensions_are_rejected_on_load() {
    let mut writer = ContainerWriter::new();
    let mut doc = vec![1, 0];
    push_string(&mut doc, "x").unwrap();
    doc.extend_from_slice(&100_000u32.to_le_bytes());
    doc.extend_from_slice(&100_000u32.to_le_bytes());
    doc.extend_from_slice(&1u64.to_le_bytes());
    doc.extend_from_slice(&1u32.to_le_bytes());
    doc.extend_from_slice(&1u64.to_le_bytes());
    push_string(&mut doc, "layer").unwrap();
    doc.extend_from_slice(&[1, 0, 0, 0, 0, 0]);
    writer.push(*b"DOC ", &doc).unwrap();
    let png = encode_png(&filled(1, 1, Color::WHITE)).unwrap();
    let mut lyr = 1u64.to_le_bytes().to_vec();
    lyr.extend_from_slice(&png);
    writer.push(*b"LYR ", &lyr).unwrap();
    let bytes = writer.finish();
    assert!(load_project(&bytes).is_err());
}

#[test]
fn save_rejects_projects_that_cannot_be_loaded_back() {
    let mut document = Document::new("x", Size::new(1, 1));
    let id = document.active_layer_id().unwrap();
    document
        .rename_layer(id, "x".repeat(MAX_STRINGS + 1))
        .unwrap();
    let mut pixels = LayerPixels::new();
    pixels.set(id, filled(1, 1, Color::WHITE));
    assert!(matches!(
        save_project(&Project {
            document,
            pixels,
            selection: None
        }),
        Err(ProjectError::Malformed(_))
    ));

    let document = Document::new("x", Size::new(100_000, 100_000));
    let id = document.active_layer_id().unwrap();
    let mut pixels = LayerPixels::new();
    pixels.set(id, filled(1, 1, Color::WHITE));
    assert!(matches!(
        save_project(&Project {
            document,
            pixels,
            selection: None
        }),
        Err(ProjectError::Malformed(_))
    ));
}

#[test]
fn unknown_and_missing_chunks_are_rejected() {
    let mut writer = mocraft_io::container::ContainerWriter::new();
    writer.push(*b"DOC ", &[1, 0]).unwrap();
    writer.push(*b"FUTR", b"future").unwrap();
    assert!(matches!(
        load_project(&writer.finish()),
        Err(ProjectError::UnknownChunk(_))
    ));
    assert!(matches!(
        load_project(&mocraft_io::container::ContainerWriter::new().finish()),
        Err(ProjectError::MissingDocument)
    ));
}

#[test]
fn error_source_forwards_wrapped_errors() {
    use std::error::Error;
    let err = ProjectError::from(IoError::Truncated);
    assert_eq!(
        err.source().map(ToString::to_string),
        Some("truncated input".to_owned())
    );
    // CoreError implements Debug but not Error, so only Io can be a source.
    assert!(
        ProjectError::from(CoreError::UnknownLayer)
            .source()
            .is_none()
    );
    assert!(ProjectError::MissingDocument.source().is_none());
}

#[test]
fn project_error_implements_std_error() {
    fn assert_error<E: std::error::Error>() {}
    assert_error::<ProjectError>();
    let msg = ProjectError::UnsupportedVersion(7).to_string();
    assert!(msg.contains('7'), "{msg}");

    #[test]
    fn aggregate_layer_pixel_budget_is_enforced() {
        let project = two_layer_project();
        let bytes = save_project(&project).unwrap();
        assert!(load_project_limited(&bytes, 3).is_err());
        assert!(load_project_limited(&bytes, 4).is_ok());
    }
}
