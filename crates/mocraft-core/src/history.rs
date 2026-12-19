//! Bounded undo/redo history via document snapshots.
//! shortcut: full snapshots, upgrade when layers own pixel buffers.

use std::collections::VecDeque;

use crate::{BlendMode, CoreError, Document, Layer, LayerId, Size};

/// Number of edits kept for undo. Bounded to keep memory predictable.
pub const HISTORY_CAPACITY: usize = 100;

/// Mutation handle for a document. Every successful edit is undoable.
#[derive(Clone, Debug, PartialEq)]
pub struct Editor {
    document: Document,
    undo: VecDeque<Document>,
    redo: VecDeque<Document>,
}

impl Editor {
    #[must_use]
    pub fn new(name: impl Into<String>, size: Size) -> Self {
        Self {
            document: Document::new(name, size),
            undo: VecDeque::new(),
            redo: VecDeque::new(),
        }
    }

    #[must_use]
    pub fn document(&self) -> &Document {
        &self.document
    }

    /// Wrap an existing document with empty history, preserving layer state and order.
    #[must_use]
    pub fn from_document(document: Document) -> Self {
        Self {
            document,
            undo: VecDeque::new(),
            redo: VecDeque::new(),
        }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.document.name()
    }

    #[must_use]
    pub fn size(&self) -> Size {
        self.document.size()
    }

    #[must_use]
    pub fn layers(&self) -> &[Layer] {
        self.document.layers()
    }

    #[must_use]
    pub fn find_layer(&self, id: LayerId) -> Option<&Layer> {
        self.document.find_layer(id)
    }

    #[must_use]
    pub fn active_layer(&self) -> Option<&Layer> {
        self.document.active_layer()
    }

    #[must_use]
    pub fn active_layer_id(&self) -> Option<LayerId> {
        self.document.active_layer_id()
    }

    fn record(&mut self, before: Document) {
        self.undo.push_back(before);
        if self.undo.len() > HISTORY_CAPACITY {
            self.undo.pop_front();
        }
        self.redo.clear();
    }

    /// Applies `edit` and records the pre-edit state only on success.
    fn apply(
        &mut self,
        edit: impl FnOnce(&mut Document) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        let before = self.document.clone();
        edit(&mut self.document)?;
        self.record(before);
        Ok(())
    }

    /// Adds a layer at the top and makes it active.
    pub fn add_layer(&mut self, name: impl Into<String>) -> Result<LayerId, CoreError> {
        let name = name.into();
        let before = self.document.clone();
        let id = self.document.add_layer(name)?;
        self.record(before);
        Ok(id)
    }

    pub fn remove_layer(&mut self, id: LayerId) -> Result<(), CoreError> {
        self.apply(|doc| doc.remove_layer(id))
    }

    pub fn reorder_layer(&mut self, id: LayerId, position: usize) -> Result<(), CoreError> {
        self.apply(|doc| doc.reorder_layer(id, position))
    }

    pub fn rename_layer(&mut self, id: LayerId, name: impl Into<String>) -> Result<(), CoreError> {
        let name = name.into();
        self.apply(|doc| doc.rename_layer(id, name.clone()))
    }

    pub fn set_layer_visible(&mut self, id: LayerId, visible: bool) -> Result<(), CoreError> {
        self.apply(|doc| doc.set_layer_visible(id, visible))
    }

    pub fn set_layer_opacity(&mut self, id: LayerId, opacity: f32) -> Result<(), CoreError> {
        self.apply(|doc| doc.set_layer_opacity(id, opacity))
    }

    pub fn set_blend_mode(&mut self, id: LayerId, mode: BlendMode) -> Result<(), CoreError> {
        self.apply(|doc| doc.set_blend_mode(id, mode))
    }

    pub fn set_active_layer(&mut self, id: LayerId) -> Result<(), CoreError> {
        self.apply(|doc| doc.set_active_layer(id))
    }

    /// Restores the state before the most recent edit. Returns false if nothing to undo.
    pub fn undo(&mut self) -> bool {
        let Some(before) = self.undo.pop_back() else {
            return false;
        };
        self.redo.push_back(self.document.clone());
        self.document = before;
        true
    }

    /// Reapplies the most recently undone edit. Returns false if nothing to redo.
    pub fn redo(&mut self) -> bool {
        let Some(after) = self.redo.pop_back() else {
            return false;
        };
        self.undo.push_back(self.document.clone());
        self.document = after;
        true
    }
}
