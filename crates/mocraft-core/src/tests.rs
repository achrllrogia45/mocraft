//! Unit tests for the document model and its undo/redo history.

use super::{BlendMode, CoreError, Document, Editor, HISTORY_CAPACITY, Layer, LayerId, Size};

fn layer_names(doc: &Document) -> Vec<&str> {
    doc.layers().iter().map(Layer::name).collect()
}

fn new_editor() -> Editor {
    Editor::new("Sketch", Size::new(640, 480))
}

#[test]
fn creation_starts_with_one_active_default_layer() {
    let editor = new_editor();
    assert_eq!(editor.name(), "Sketch");
    assert_eq!(editor.size(), Size::new(640, 480));
    assert_eq!(editor.layers().len(), 1);
    assert_eq!(editor.active_layer().unwrap().name(), "Layer 1");
}

#[test]
fn layer_ids_are_unique_per_document() {
    let mut editor = new_editor();
    let first = editor.active_layer_id().unwrap();
    let second = editor.add_layer("Second").unwrap();
    assert_ne!(first, second);
}

#[test]
fn add_layer_appends_at_the_top() {
    let mut editor = new_editor();
    let id = editor.add_layer("Top").unwrap();
    assert_eq!(layer_names(editor.document()), vec!["Layer 1", "Top"]);
    assert_eq!(editor.active_layer_id(), Some(id));
}

#[test]
fn remove_layer_keeps_a_valid_active_selection() {
    let mut editor = new_editor();
    let second = editor.add_layer("Second").unwrap();
    editor.remove_layer(second).unwrap();
    assert_eq!(layer_names(editor.document()), vec!["Layer 1"]);
    assert!(editor.active_layer_id().is_some());
    assert!(editor.find_layer(second).is_none());
}

#[test]
fn removing_the_active_layer_falls_back_to_neighbor() {
    let mut editor = new_editor();
    let first = editor.active_layer_id().unwrap();
    let second = editor.add_layer("Second").unwrap();
    editor.set_active_layer(second).unwrap();
    editor.remove_layer(second).unwrap();
    assert_eq!(editor.active_layer_id(), Some(first));
}

#[test]
fn removing_the_last_layer_is_rejected() {
    let mut editor = new_editor();
    let only = editor.active_layer_id().unwrap();
    assert_eq!(editor.remove_layer(only), Err(CoreError::LastLayer));
    assert_eq!(editor.layers().len(), 1);
}

#[test]
fn unknown_layer_ids_are_rejected() {
    let mut editor = new_editor();
    let missing = LayerId(999);
    assert_eq!(
        editor.rename_layer(missing, "X"),
        Err(CoreError::UnknownLayer)
    );
    assert_eq!(
        editor.set_layer_visible(missing, false),
        Err(CoreError::UnknownLayer)
    );
    assert_eq!(
        editor.set_layer_opacity(missing, 1.0),
        Err(CoreError::UnknownLayer)
    );
    assert_eq!(
        editor.set_blend_mode(missing, BlendMode::Screen),
        Err(CoreError::UnknownLayer)
    );
    assert_eq!(
        editor.set_active_layer(missing),
        Err(CoreError::UnknownLayer)
    );
    assert_eq!(editor.remove_layer(missing), Err(CoreError::UnknownLayer));
    assert_eq!(
        editor.reorder_layer(missing, 0),
        Err(CoreError::UnknownLayer)
    );
}

#[test]
fn reorder_moves_a_layer_to_the_requested_position() {
    let mut editor = new_editor();
    let a = editor.add_layer("A").unwrap();
    let b = editor.add_layer("B").unwrap();
    editor.reorder_layer(a, 2).unwrap();
    assert_eq!(layer_names(editor.document()), vec!["Layer 1", "B", "A"]);
    editor.reorder_layer(b, 0).unwrap();
    assert_eq!(layer_names(editor.document()), vec!["B", "Layer 1", "A"]);
}

#[test]
fn reorder_rejects_an_out_of_range_position() {
    let mut editor = new_editor();
    let id = editor.active_layer_id().unwrap();
    assert_eq!(editor.reorder_layer(id, 1), Err(CoreError::InvalidPosition));
}

#[test]
fn opacity_is_clamped_to_unit_interval() {
    let mut editor = new_editor();
    let id = editor.active_layer_id().unwrap();
    editor.set_layer_opacity(id, -1.0).unwrap();
    assert_eq!(editor.find_layer(id).unwrap().opacity(), 0.0);
    editor.set_layer_opacity(id, 2.0).unwrap();
    assert_eq!(editor.find_layer(id).unwrap().opacity(), 1.0);
    editor.set_layer_opacity(id, f32::NAN).unwrap();
    assert_eq!(editor.find_layer(id).unwrap().opacity(), 0.0);
}

#[test]
fn layer_properties_and_blend_mode_are_observable() {
    let mut editor = new_editor();
    let id = editor.active_layer_id().unwrap();
    editor.rename_layer(id, "Ink").unwrap();
    editor.set_layer_visible(id, false).unwrap();
    editor.set_layer_opacity(id, 0.5).unwrap();
    editor.set_blend_mode(id, BlendMode::Multiply).unwrap();
    let layer = editor.find_layer(id).unwrap();
    assert_eq!(layer.name(), "Ink");
    assert!(!layer.visible());
    assert_eq!(layer.opacity(), 0.5);
    assert_eq!(layer.blend_mode(), BlendMode::Multiply);
}

#[test]
fn undo_restores_state_after_a_mutation() {
    let mut editor = new_editor();
    let id = editor.active_layer_id().unwrap();
    let before = editor.document().clone();
    editor.rename_layer(id, "Renamed").unwrap();
    assert_eq!(editor.find_layer(id).unwrap().name(), "Renamed");
    assert!(editor.undo());
    assert_eq!(editor.document(), &before);
}

#[test]
fn redo_reapplies_the_undone_mutation() {
    let mut editor = new_editor();
    let id = editor.active_layer_id().unwrap();
    editor.set_layer_opacity(id, 0.25).unwrap();
    let edited = editor.document().clone();
    editor.undo();
    assert!(editor.redo());
    assert_eq!(editor.document(), &edited);
}

#[test]
fn a_new_edit_invalidates_the_redo_stack() {
    let mut editor = new_editor();
    let id = editor.active_layer_id().unwrap();
    editor.rename_layer(id, "First").unwrap();
    editor.undo();
    editor.rename_layer(id, "Second").unwrap();
    assert!(!editor.redo());
    assert_eq!(editor.find_layer(id).unwrap().name(), "Second");
}

#[test]
fn undo_and_redo_restore_full_observable_state() {
    let mut editor = new_editor();
    let first = editor.active_layer_id().unwrap();
    editor.rename_layer(first, "Base").unwrap();
    let second = editor.add_layer("Overlay").unwrap();
    editor.set_layer_visible(second, false).unwrap();
    editor.set_layer_opacity(second, 0.4).unwrap();
    editor.set_blend_mode(second, BlendMode::Screen).unwrap();
    editor.reorder_layer(second, 0).unwrap();
    let edited = editor.document().clone();

    let initial = new_editor();
    for _ in 0..6 {
        assert!(editor.undo());
    }
    assert!(!editor.undo());
    assert_eq!(editor.document(), initial.document());

    for _ in 0..6 {
        assert!(editor.redo());
    }
    assert!(!editor.redo());
    assert_eq!(editor.document(), &edited);
}

#[test]
fn history_capacity_drops_only_the_oldest_edits() {
    let mut editor = new_editor();
    let id = editor.active_layer_id().unwrap();
    for i in 0..HISTORY_CAPACITY {
        editor.rename_layer(id, format!("Name {i}")).unwrap();
    }
    let at_capacity = editor.document().clone();
    editor.rename_layer(id, "Overflow").unwrap();
    assert!(editor.undo());
    assert_eq!(editor.document(), &at_capacity);

    for _ in 1..HISTORY_CAPACITY {
        assert!(editor.undo());
    }
    assert!(!editor.undo());
    assert_eq!(editor.find_layer(id).unwrap().name(), "Name 0");
}

#[test]
fn failed_mutations_do_not_create_history_entries() {
    let mut editor = new_editor();
    let before = editor.document().clone();
    assert_eq!(
        editor.rename_layer(LayerId(999), "X"),
        Err(CoreError::UnknownLayer)
    );
    assert!(!editor.undo());
    assert_eq!(editor.document(), &before);
}

#[test]
fn from_document_preserves_layers_and_starts_with_empty_history() {
    let mut source = new_editor();
    let second = source.add_layer("Second").unwrap();
    source.set_active_layer(second).unwrap();
    source.rename_layer(second, "Ink").unwrap();
    source.set_layer_visible(second, false).unwrap();
    source.set_layer_opacity(second, 0.5).unwrap();
    source.set_blend_mode(second, BlendMode::Multiply).unwrap();
    let original = source.document().clone();

    let mut restored = Editor::from_document(original.clone());
    assert_eq!(restored.document(), &original);
    assert!(!restored.undo());
    assert!(!restored.redo());
}
