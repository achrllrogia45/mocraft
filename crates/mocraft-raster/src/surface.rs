//! Straight-alpha RGBA8 canvas.

use crate::BlendMode;
use mocraft_core::Color;

/// RGBA8 canvas with straight (unpremultiplied) alpha and top-left origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Surface {
    width: usize,
    height: usize,
    pixels: Vec<Color>,
}

impl Surface {
    /// Create an empty canvas. Zero width or height yields an empty surface.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = (width as usize, height as usize);
        Self {
            width,
            height,
            pixels: vec![Color::TRANSPARENT; width.saturating_mul(height)],
        }
    }

    /// Canvas width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width as u32
    }

    /// Canvas height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height as u32
    }

    /// Set every pixel to `color`.
    pub fn clear(&mut self, color: Color) {
        self.pixels.fill(color);
    }

    /// Read a pixel, or `None` outside the canvas.
    #[must_use]
    pub fn get(&self, x: i32, y: i32) -> Option<Color> {
        self.index(x, y).map(|i| self.pixels[i])
    }

    /// Set a pixel, ignoring out-of-bounds coordinates.
    pub fn set(&mut self, x: i32, y: i32, color: Color) {
        if let Some(i) = self.index(x, y) {
            self.pixels[i] = color;
        }
    }

    /// Composite `src` at `(x, y)` with an opacity multiplier clamped to `0..=1`.
    pub fn blend(&mut self, x: i32, y: i32, src: Color, mode: BlendMode, opacity: f32) {
        let Some(i) = self.index(x, y) else { return };
        self.pixels[i] = crate::blend::blend_pixel(mode, self.pixels[i], src, opacity);
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        if x < 0 || y < 0 {
            return None;
        }
        let (x, y) = (x as usize, y as usize);
        if x >= self.width || y >= self.height {
            return None;
        }
        Some(y * self.width + x)
    }
}

#[cfg(test)]
mod tests {
    use super::Surface;
    use crate::BlendMode;
    use mocraft_core::Color;

    #[test]
    fn new_surface_is_transparent_at_every_pixel() {
        let surface = Surface::new(3, 2);
        assert_eq!((surface.width(), surface.height()), (3, 2));
        for y in 0..2 {
            for x in 0..3 {
                assert_eq!(surface.get(x, y), Some(Color::TRANSPARENT));
            }
        }
    }

    #[test]
    fn zero_dimension_surfaces_are_empty_and_bounds_safe() {
        for (w, h) in [(0, 5), (5, 0), (0, 0)] {
            let mut surface = Surface::new(w, h);
            assert_eq!(surface.get(0, 0), None);
            surface.set(0, 0, Color::WHITE);
            surface.clear(Color::WHITE);
            assert_eq!(surface.get(0, 0), None);
        }
    }

    #[test]
    fn set_and_get_round_trip_color() {
        let mut surface = Surface::new(2, 2);
        let color = Color::rgba(12, 34, 56, 78);
        surface.set(1, 1, color);
        assert_eq!(surface.get(1, 1), Some(color));
        assert_eq!(surface.get(0, 1), Some(Color::TRANSPARENT));
    }

    #[test]
    fn clear_overwrites_all_pixels() {
        let mut surface = Surface::new(2, 2);
        surface.set(0, 0, Color::WHITE);
        surface.clear(Color::rgb(1, 2, 3));
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(surface.get(x, y), Some(Color::rgb(1, 2, 3)));
            }
        }
    }

    #[test]
    fn set_ignores_negative_and_out_of_bounds_coordinates() {
        let mut surface = Surface::new(2, 2);
        for (x, y) in [(-1, 0), (0, -1), (2, 0), (0, 2), (i32::MAX, i32::MAX)] {
            surface.set(x, y, Color::WHITE);
        }
        assert_eq!(surface.get(-1, 0), None);
        assert_eq!(surface.get(2, 0), None);
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(surface.get(x, y), Some(Color::TRANSPARENT));
            }
        }
    }

    #[test]
    fn blend_composites_over_existing_pixel() {
        let mut surface = Surface::new(1, 1);
        surface.set(0, 0, Color::rgb(0, 0, 255));
        surface.blend(0, 0, Color::rgba(255, 0, 0, 128), BlendMode::Normal, 1.0);
        assert_eq!(surface.get(0, 0), Some(Color::rgba(128, 0, 127, 255)));
    }

    #[test]
    fn blend_erase_increasingly_clears_pixel_and_clips_bounds() {
        let mut surface = Surface::new(1, 1);
        surface.set(0, 0, Color::WHITE);
        surface.blend(0, 0, Color::WHITE, BlendMode::Erase, 0.5);
        assert_eq!(surface.get(0, 0), Some(Color::rgba(255, 255, 255, 127)));
        surface.blend(1, 0, Color::WHITE, BlendMode::Erase, 1.0);
        assert_eq!(surface.get(0, 0), Some(Color::rgba(255, 255, 255, 127)));
    }
}
