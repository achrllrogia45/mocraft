//! Non-premultiplied 8-bit RGBA color and the colour-transform boundary.
//!
//! ICC profile handling lives in `mocraft-io`; core only fixes the shared
//! vocabulary so the profile-free default path stays transform-identical.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);
    pub const BLACK: Self = Self::rgba(0, 0, 0, 255);
    pub const WHITE: Self = Self::rgba(255, 255, 255, 255);

    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }
}

/// ICC rendering intent used when mapping colours between profiles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RenderingIntent {
    #[default]
    Perceptual,
    RelativeColorimetric,
    Saturation,
    AbsoluteColorimetric,
}

/// Error returned by a [`ColorTransform`] when pixels cannot be mapped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransformError(String);

impl TransformError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for TransformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TransformError {}

/// Pixel-wise colour transform boundary.
///
/// Implementations map straight-alpha RGBA pixels between colour spaces and
/// must preserve alpha and pixel order. The profile-free default is
/// [`PassThroughTransform`].
pub trait ColorTransform {
    /// Transform one straight-alpha colour, preserving alpha.
    fn transform_color(&self, color: Color) -> Result<Color, TransformError> {
        let mut output = [color];
        self.transform_pixels(std::slice::from_ref(&color), &mut output)?;
        Ok(output[0])
    }

    /// Transform a batch of straight-alpha colours, preserving alpha and order.
    fn transform_pixels(&self, input: &[Color], output: &mut [Color])
    -> Result<(), TransformError>;

    /// Rendering intent declared by this transform.
    fn rendering_intent(&self) -> RenderingIntent;
}

/// Profile-free pass-through: sRGB working space to itself, pixels unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassThroughTransform;

impl ColorTransform for PassThroughTransform {
    fn transform_pixels(
        &self,
        input: &[Color],
        output: &mut [Color],
    ) -> Result<(), TransformError> {
        if input.len() != output.len() {
            return Err(TransformError::new("input and output lengths differ"));
        }
        output.copy_from_slice(input);
        Ok(())
    }

    fn rendering_intent(&self) -> RenderingIntent {
        RenderingIntent::RelativeColorimetric
    }
}

#[cfg(test)]
mod tests {
    use super::{Color, ColorTransform, PassThroughTransform, RenderingIntent, TransformError};

    #[test]
    fn constants_and_constructors_are_rgba() {
        assert_eq!(Color::BLACK, Color::rgba(0, 0, 0, 255));
        assert_eq!(Color::WHITE, Color::rgb(255, 255, 255));
        assert_eq!(Color::TRANSPARENT.a, 0);
    }

    #[test]
    fn pass_through_preserves_pixels_and_alpha() {
        let transform = PassThroughTransform;
        let colors = [
            Color::rgba(12, 34, 56, 78),
            Color::rgba(255, 0, 0, 0),
            Color::WHITE,
        ];
        let mut output = [Color::TRANSPARENT; 3];
        transform
            .transform_pixels(&colors, &mut output)
            .expect("pass through");
        assert_eq!(output, colors);
        assert_eq!(
            transform.transform_color(colors[0]).expect("single"),
            colors[0]
        );
        assert_eq!(
            transform.rendering_intent(),
            RenderingIntent::RelativeColorimetric
        );
    }

    #[test]
    fn pass_through_rejects_mismatched_lengths() {
        let transform = PassThroughTransform;
        let mut output = [Color::TRANSPARENT; 1];
        assert_eq!(
            transform.transform_pixels(&[Color::WHITE; 2], &mut output),
            Err(TransformError::new("input and output lengths differ"))
        );
    }
}
