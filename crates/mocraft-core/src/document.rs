//! Document and layer model. Layers are ordered bottom→top.

use crate::Size;

/// Stable identifier for a layer within one document. Never reused after removal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LayerId(pub u64);

/// How a layer is combined with the layers below it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Erase,
}

/// Errors from layer mutations. Invalid user input never panics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreError {
    UnknownLayer,
    LastLayer,
    InvalidPosition,
}

/// A single layer. Opacity is private so it stays within `0.0..=1.0`.
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    id: LayerId,
    name: String,
    visible: bool,
    opacity: f32,
    blend_mode: BlendMode,
}

impl Layer {
    #[must_use]
    pub fn id(&self) -> LayerId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn visible(&self) -> bool {
        self.visible
    }

    #[must_use]
    pub fn opacity(&self) -> f32 {
        self.opacity
    }

    #[must_use]
    pub fn blend_mode(&self) -> BlendMode {
        self.blend_mode
    }

    /// A visible, fully opaque layer.
    #[must_use]
    fn new(id: LayerId, name: String) -> Self {
        Self {
            id,
            name,
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
        }
    }
}

/// Document state. Created with one default layer so active/last-layer rules are simple.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    name: String,
    size: Size,
    layers: Vec<Layer>,
    active: LayerId,
    next_id: u64,
}

impl Document {
    #[must_use]
    pub fn new(name: impl Into<String>, size: Size) -> Self {
        let id = LayerId(1);
        Self {
            name: name.into(),
            size,
            layers: vec![Layer::new(id, "Layer 1".to_owned())],
            active: id,
            next_id: 2,
        }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    /// Layers from bottom to top.
    #[must_use]
    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    #[must_use]
    pub fn find_layer(&self, id: LayerId) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.id == id)
    }

    #[must_use]
    pub fn active_layer_id(&self) -> Option<LayerId> {
        self.find_layer(self.active).map(Layer::id)
    }

    #[must_use]
    pub fn active_layer(&self) -> Option<&Layer> {
        self.find_layer(self.active)
    }

    fn layer_index(&self, id: LayerId) -> Result<usize, CoreError> {
        self.layers
            .iter()
            .position(|layer| layer.id == id)
            .ok_or(CoreError::UnknownLayer)
    }

    fn layer_mut(&mut self, id: LayerId) -> Result<&mut Layer, CoreError> {
        let index = self.layer_index(id)?;
        Ok(&mut self.layers[index])
    }

    fn next_id(&mut self) -> LayerId {
        let id = LayerId(self.next_id);
        self.next_id += 1;
        id
    }

    /// Adds a layer at the top and makes it active.
    pub fn add_layer(&mut self, name: impl Into<String>) -> Result<LayerId, CoreError> {
        let id = self.next_id();
        self.layers.push(Layer::new(id, name.into()));
        self.active = id;
        Ok(id)
    }

    /// Removes a layer; the last remaining layer cannot be removed.
    /// If the active layer is removed, the new top layer becomes active.
    pub fn remove_layer(&mut self, id: LayerId) -> Result<(), CoreError> {
        if self.layers.len() == 1 {
            return Err(CoreError::LastLayer);
        }
        let index = self.layer_index(id)?;
        self.layers.remove(index);
        if self.active == id {
            self.active = self.layers.last().map_or(id, Layer::id);
        }
        Ok(())
    }

    /// Moves a layer to `position` in the bottom→top ordering.
    pub fn reorder_layer(&mut self, id: LayerId, position: usize) -> Result<(), CoreError> {
        let from = self.layer_index(id)?;
        if position >= self.layers.len() {
            return Err(CoreError::InvalidPosition);
        }
        let layer = self.layers.remove(from);
        self.layers.insert(position, layer);
        Ok(())
    }

    pub fn rename_layer(&mut self, id: LayerId, name: impl Into<String>) -> Result<(), CoreError> {
        self.layer_mut(id)?.name = name.into();
        Ok(())
    }

    pub fn set_layer_visible(&mut self, id: LayerId, visible: bool) -> Result<(), CoreError> {
        self.layer_mut(id)?.visible = visible;
        Ok(())
    }

    /// Clamps to `0.0..=1.0`; NaN becomes `0.0`.
    pub fn set_layer_opacity(&mut self, id: LayerId, opacity: f32) -> Result<(), CoreError> {
        let opacity = if opacity.is_nan() {
            0.0
        } else {
            opacity.clamp(0.0, 1.0)
        };
        self.layer_mut(id)?.opacity = opacity;
        Ok(())
    }

    pub fn set_blend_mode(&mut self, id: LayerId, mode: BlendMode) -> Result<(), CoreError> {
        self.layer_mut(id)?.blend_mode = mode;
        Ok(())
    }

    pub fn set_active_layer(&mut self, id: LayerId) -> Result<(), CoreError> {
        self.layer_index(id)?;
        self.active = id;
        Ok(())
    }
}
