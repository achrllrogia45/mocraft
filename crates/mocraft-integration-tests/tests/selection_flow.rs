//! Selection masks, masked clearing, and editor undo semantics working together.

use mocraft_core::{Color, Editor, Size};
use mocraft_raster::{SelectionMask, Surface};

fn painted(size: Size, color: Color) -> Surface {
    let mut surface = Surface::new(size.width, size.height);
    surface.clear(color);
    surface
}

fn clear_masked(surface: &mut Surface, mask: &SelectionMask) {
    for y in 0..surface.height() as i32 {
        for x in 0..surface.width() as i32 {
            if mask.get(x, y).unwrap_or(0) > 0 {
                surface.set(x, y, Color::TRANSPARENT);
            }
        }
    }
}

#[test]
fn rect_and_ellipse_selection_clears_only_masked_pixels() {
    let size = Size::new(7, 5);
    let expected_clear = |x: i32, y: i32| {
        ((1..=3).contains(&x) && (1..=3).contains(&y)) || {
            let dx = (x as f32 - 5.0) / 2.5;
            let dy = (y as f32 - 2.0) / 1.5;
            dx * dx + dy * dy <= 1.0
        }
    };

    let mut mask = SelectionMask::new(size.width, size.height);
    mask.select_rect(1, 1, 3, 3);
    mask.select_ellipse(5.0, 2.0, 2.5, 1.5);
    assert_eq!(mask.bounds(), Some((1, 1, 6, 3)));

    let expected_ellipse = [
        (4, 1),
        (5, 1),
        (6, 1),
        (3, 2),
        (4, 2),
        (5, 2),
        (6, 2),
        (4, 3),
        (5, 3),
        (6, 3),
    ];
    for (x, y) in expected_ellipse {
        assert_eq!(mask.get(x, y), Some(255), "ellipse at ({x}, {y})");
    }

    let mut surface = painted(size, Color::rgb(10, 20, 30));
    clear_masked(&mut surface, &mask);

    for y in 0..size.height as i32 {
        for x in 0..size.width as i32 {
            let expected = if expected_clear(x, y) {
                Color::TRANSPARENT
            } else {
                Color::rgb(10, 20, 30)
            };
            assert_eq!(surface.get(x, y), Some(expected), "at ({x}, {y})");
        }
    }
}

#[test]
fn boolean_ops_change_the_pixels_that_get_cleared() {
    let size = Size::new(5, 3);
    let in_wide = |x: i32, y: i32| (0..=3).contains(&x) && (0..=1).contains(&y);
    let in_cutout = |x: i32, y: i32| (2..=3).contains(&x) && y == 1;

    let mut wide = SelectionMask::new(size.width, size.height);
    wide.select_rect(0, 0, 3, 1);
    let mut cutout = SelectionMask::new(size.width, size.height);
    cutout.select_rect(2, 1, 3, 1);

    let mut subtract = wide.clone();
    subtract.subtract(&cutout);
    let mut got = painted(size, Color::WHITE);
    clear_masked(&mut got, &subtract);
    let mut expected = painted(size, Color::WHITE);
    for y in 0..size.height as i32 {
        for x in 0..size.width as i32 {
            let expected_mask = in_wide(x, y) && !in_cutout(x, y);
            if expected_mask {
                expected.set(x, y, Color::TRANSPARENT);
            }
            assert_eq!(
                subtract.get(x, y).unwrap_or(0) > 0,
                expected_mask,
                "subtract at ({x}, {y})"
            );
        }
    }
    assert_eq!(got, expected);

    let mut union = cutout.clone();
    union.union(&wide);
    let mut intersect = cutout.clone();
    intersect.intersect(&wide);
    for y in 0..size.height as i32 {
        for x in 0..size.width as i32 {
            assert_eq!(
                union.get(x, y).unwrap_or(0) > 0,
                in_wide(x, y),
                "union at ({x}, {y})"
            );
            assert_eq!(
                intersect.get(x, y).unwrap_or(0) > 0,
                in_cutout(x, y),
                "intersect at ({x}, {y})"
            );
        }
    }
}

#[test]
fn editor_snapshot_undo_restores_document_state() {
    let size = Size::new(2, 2);
    let mut editor = Editor::new("selection", size);
    let before = editor.document().clone();
    let id = editor.active_layer_id().expect("default layer");

    editor.set_layer_visible(id, false).unwrap();
    assert_ne!(editor.document(), &before);
    assert!(editor.undo());
    assert_eq!(editor.document(), &before);
    assert!(editor.redo());
    assert!(!editor.find_layer(id).expect("layer").visible());
    assert!(editor.undo());
    assert!(!editor.undo());
}
