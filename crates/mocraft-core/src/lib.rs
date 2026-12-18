//! Clean-room domain primitives and document model for mocraft.
//!
//! `Color`, `Point`, `Size`, and `Rect` are the shared raster vocabulary.
//! [`Document`] holds ordered layers; [`Editor`] mutates it with bounded
//! undo/redo history.

pub mod color;
pub mod document;
pub mod geometry;
pub mod history;

pub use color::Color;
pub use document::{BlendMode, CoreError, Document, Layer, LayerId};
pub use geometry::{Point, Rect, Size};
pub use history::{Editor, HISTORY_CAPACITY};

#[cfg(test)]
mod tests;
