//! Clean-room domain primitives and document model for mocraft.
//!
//! `Color`, `Point`, `Size`, and `Rect` are the shared raster vocabulary.
//! [`Document`] holds ordered layers; [`Editor`] mutates it with bounded
//! undo/redo history.

pub mod color;
pub mod document;
pub mod geometry;
pub mod history;
pub mod scratch;

pub use color::{Color, ColorTransform, PassThroughTransform, RenderingIntent, TransformError};
pub use document::{BlendMode, CoreError, Document, Layer, LayerId};
pub use geometry::{Point, Rect, Size};
pub use history::{Editor, HISTORY_CAPACITY};
pub use scratch::{Checksum, Latest, ScratchError, ScratchStore, Snapshot};

#[cfg(test)]
mod tests;
