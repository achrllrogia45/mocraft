//! Clean-room raster canvas and brush engine.
//!
//! Canvases use straight (non-premultiplied) RGBA8: each pixel stores the color as `Color`
//! returns it, and alpha is applied only when compositing. Coordinates are continuous with
//! the origin at the top-left: `(0.0, 0.0)` is the center of the top-left pixel, integer
//! coordinates land on pixel centers, and a pixel's area is `[x - 0.5, x + 0.5) × [y - 0.5, y + 0.5)`.

pub mod blend;
pub mod brush;
pub mod fill;
pub mod selection;
pub mod surface;

pub use blend::BlendMode;
pub use brush::{Brush, StrokePoint, draw_stroke, stamp_dab};
pub use fill::{flood_fill, flood_fill_from};
pub use selection::SelectionMask;
pub use surface::Surface;
