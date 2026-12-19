//! Round brush dabs and spaced strokes.

use crate::{BlendMode, Surface};
use mocraft_core::{Color, Point};

/// Round brush settings. `hardness` is `0..=1` (0 = full falloff, 1 = hard edge).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Brush {
    /// Dab radius in pixels.
    pub radius: f32,
    /// Falloff sharpness: 0 fades from center, 1 is a hard-edged disc.
    pub hardness: f32,
    pub color: Color,
    pub opacity: f32,
    pub blend_mode: BlendMode,
}

/// A stroke sample with optional pressure in `0..=1`; `None` means full pressure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrokePoint {
    pub position: Point,
    pub pressure: Option<f32>,
}

impl StrokePoint {
    /// Create a sample with no pressure.
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self {
            position: Point::new(x, y),
            pressure: None,
        }
    }

    /// Create a sample with pressure (clamped to `0..=1` when used).
    #[must_use]
    pub const fn with_pressure(x: f32, y: f32, pressure: f32) -> Self {
        Self {
            position: Point::new(x, y),
            pressure: Some(pressure),
        }
    }
}

/// Fraction of a pixel square covered by a round dab centered at `center`.
///
/// Samples a 4×4 grid of subpixel positions, clipped to the disc of radius `radius`.
fn dab_coverage(center: Point, radius: f32, pixel_x: i32, pixel_y: i32) -> f32 {
    let mut inside = 0.0;
    for sy in 0..4 {
        for sx in 0..4 {
            let px = pixel_x as f32 + (sx as f32 + 0.5) / 4.0 - center.x;
            let py = pixel_y as f32 + (sy as f32 + 0.5) / 4.0 - center.y;
            let d = (px * px + py * py).sqrt() / radius;
            if d <= 1.0 {
                inside += 1.0;
            }
        }
    }
    inside / 16.0
}

/// Paint one dab at `center`, scaling radius by `pressure` in `0..=1`.
pub fn stamp_dab(surface: &mut Surface, brush: &Brush, center: Point, pressure: f32) {
    // shortcut: zero-size/invisible dab has no pixels to visit; upgrade if coverage grows.
    if brush.radius <= 0.0 || brush.opacity <= 0.0 || pressure <= 0.0 {
        return;
    }
    let radius = brush.radius * pressure.clamp(0.0, 1.0);
    if radius <= 0.0 {
        return;
    }
    let hardness = brush.hardness.clamp(0.0, 1.0);
    let min_x = (center.x - radius - 0.5).floor() as i32;
    let max_x = (center.x + radius + 0.5).ceil() as i32;
    let min_y = (center.y - radius - 0.5).floor() as i32;
    let max_y = (center.y + radius + 0.5).ceil() as i32;
    // Signed bounds plus clipped reads handle canvases whose edge is at coordinate zero.
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            if surface.get(x, y).is_none() {
                continue;
            }
            let cov = dab_coverage(center, radius, x, y);
            // Coverage always scales alpha; hardness only adds a soft edge falloff.
            let soft = if hardness == 1.0 {
                cov
            } else {
                let edge = (((cov.sqrt() - hardness) / (1.0 - hardness)).clamp(0.0, 1.0)).sqrt();
                cov * edge
            };
            let alpha = soft * brush.opacity;
            if alpha <= 0.0 {
                continue;
            }
            let src = Color::rgba(
                brush.color.r,
                brush.color.g,
                brush.color.b,
                (alpha * 255.0) as u8,
            );
            surface.blend(x, y, src, brush.blend_mode, 1.0);
        }
    }
}

/// Paint a stroke through `points`, interpolating dabs at most `spacing` radii apart.
pub fn draw_stroke(surface: &mut Surface, brush: &Brush, points: &[StrokePoint], spacing: f32) {
    // shortcut: non-positive/non-finite spacing means one radius; upgrade for sub-radius gaps.
    let spacing = if spacing.is_finite() && spacing > 0.0 {
        spacing
    } else {
        1.0
    };
    let mut previous: Option<(Point, f32)> = None;
    for point in points {
        let pressure = point.pressure.unwrap_or(1.0).clamp(0.0, 1.0);
        let Some((start, start_pressure)) = previous else {
            stamp_dab(surface, brush, point.position, pressure);
            previous = Some((point.position, pressure));
            continue;
        };
        // Negligible pressure carries no visible paint; skip instead of
        // scheduling a near-infinite number of no-op dabs.
        let peak = pressure.max(start_pressure);
        if peak < 1e-3 {
            previous = Some((point.position, pressure));
            continue;
        }
        let dx = point.position.x - start.x;
        let dy = point.position.y - start.y;
        let distance = (dx * dx + dy * dy).sqrt();
        let step = (brush.radius * peak * spacing)
            .max(brush.radius * spacing * 1e-3)
            .max(f32::EPSILON);
        let steps = (distance / step).ceil() as usize;
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let p = Point::new(start.x + dx * t, start.y + dy * t);
            let interp = start_pressure + (pressure - start_pressure) * t;
            stamp_dab(surface, brush, p, interp);
        }
        previous = Some((point.position, pressure));
    }
}

#[cfg(test)]
mod tests {
    use super::{Brush, StrokePoint, draw_stroke, stamp_dab};
    use crate::{BlendMode, Surface};
    use mocraft_core::{Color, Point};

    fn hard_brush() -> Brush {
        Brush {
            radius: 1.0,
            hardness: 1.0,
            color: Color::WHITE,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
        }
    }

    #[test]
    fn hard_dab_covers_center_pixel_and_falls_off_at_edge() {
        let mut surface = Surface::new(3, 3);
        stamp_dab(&mut surface, &hard_brush(), Point::new(1.0, 1.0), 1.0);
        assert_eq!(surface.get(1, 1).unwrap().a, 207); // 13/16 sub-samples inside the disc
    }

    #[test]
    fn hard_dab_leaves_far_pixels_untouched() {
        let mut surface = Surface::new(3, 3);
        stamp_dab(&mut surface, &hard_brush(), Point::new(1.0, 1.0), 1.0);
        assert_eq!(surface.get(2, 1), Some(Color::TRANSPARENT));
        assert_eq!(surface.get(1, 2), Some(Color::TRANSPARENT));
    }

    #[test]
    fn soft_dab_falls_off_from_center() {
        let mut surface = Surface::new(5, 5);
        let brush = Brush {
            radius: 2.0,
            hardness: 0.0,
            ..hard_brush()
        };
        stamp_dab(&mut surface, &brush, Point::new(2.0, 2.0), 1.0);
        let center = surface.get(2, 2).unwrap().a;
        let edge = surface.get(3, 2).unwrap().a;
        assert_eq!(center, 255);
        assert!(edge > 0 && edge < center);
    }

    #[test]
    fn dab_is_clipped_at_surface_bounds() {
        let mut surface = Surface::new(2, 2);
        stamp_dab(&mut surface, &hard_brush(), Point::new(-0.5, 1.0), 1.0);
        assert_eq!(surface.get(0, 1).unwrap().a, 79); // 5/16 sub-samples inside
        assert_eq!(surface.get(1, 1), Some(Color::TRANSPARENT));
        assert!(surface.get(-1, 1).is_none());
    }

    #[test]
    fn zero_radius_and_zero_pressure_do_nothing() {
        let mut surface = Surface::new(1, 1);
        stamp_dab(
            &mut surface,
            &Brush {
                radius: 0.0,
                ..hard_brush()
            },
            Point::new(0.0, 0.0),
            1.0,
        );
        stamp_dab(&mut surface, &hard_brush(), Point::new(0.0, 0.0), 0.0);
        assert_eq!(surface.get(0, 0), Some(Color::TRANSPARENT));
    }

    #[test]
    fn pressure_scales_dab_size() {
        let mut small = Surface::new(5, 5);
        let mut large = Surface::new(5, 5);
        let brush = Brush {
            radius: 2.0,
            ..hard_brush()
        };
        stamp_dab(&mut small, &brush, Point::new(2.0, 2.0), 0.25);
        stamp_dab(&mut large, &brush, Point::new(2.0, 2.0), 1.0);
        assert_eq!(small.get(2, 2).unwrap().a, 47);
        assert_eq!(small.get(3, 2), Some(Color::TRANSPARENT));
        assert_eq!(large.get(3, 2).unwrap().a, 239); // 15/16 sub-samples
    }

    #[test]
    fn sparse_stroke_leaves_no_gaps() {
        let mut surface = Surface::new(10, 3);
        let brush = Brush {
            radius: 1.0,
            ..hard_brush()
        };
        let points = [StrokePoint::new(1.0, 1.0), StrokePoint::new(8.0, 1.0)];
        draw_stroke(&mut surface, &brush, &points, 0.5);
        for x in 1..=8 {
            assert!(surface.get(x, 1).unwrap().a > 0, "gap at x={x}");
        }
    }

    #[test]
    fn single_point_stroke_stamps_once() {
        let mut surface = Surface::new(1, 1);
        draw_stroke(
            &mut surface,
            &hard_brush(),
            &[StrokePoint::new(0.0, 0.0)],
            0.5,
        );
        assert_eq!(surface.get(0, 0).unwrap().a, 207);
    }

    #[test]
    fn stroke_with_no_points_does_nothing() {
        let mut surface = Surface::new(1, 1);
        draw_stroke(&mut surface, &hard_brush(), &[], 0.5);
        assert_eq!(surface.get(0, 0), Some(Color::TRANSPARENT));
    }

    #[test]
    fn stroke_pressure_interpolates_between_samples() {
        let mut surface = Surface::new(11, 1);
        let brush = Brush {
            radius: 1.0,
            ..hard_brush()
        };
        let points = [
            StrokePoint::with_pressure(1.0, 0.0, 1.0),
            StrokePoint::with_pressure(9.0, 0.0, 0.0),
        ];
        draw_stroke(&mut surface, &brush, &points, 0.5);
        assert!(surface.get(1, 0).unwrap().a > 200);
        assert_eq!(surface.get(9, 0), Some(Color::TRANSPARENT));
    }

    #[test]
    fn repeated_strokes_are_deterministic() {
        let brush = hard_brush();
        let points = [StrokePoint::new(0.0, 0.0), StrokePoint::new(4.0, 3.0)];
        let mut first = Surface::new(6, 5);
        let mut second = Surface::new(6, 5);
        draw_stroke(&mut first, &brush, &points, 0.5);
        draw_stroke(&mut second, &brush, &points, 0.5);
        assert_eq!(first, second);
    }

    #[test]
    fn erase_brush_removes_destination_alpha() {
        let mut surface = Surface::new(1, 1);
        surface.set(0, 0, Color::WHITE);
        let brush = Brush {
            blend_mode: BlendMode::Erase,
            ..hard_brush()
        };
        stamp_dab(&mut surface, &brush, Point::new(0.0, 0.0), 1.0);
        assert_eq!(surface.get(0, 0).unwrap().a, 48);
    }

    #[test]
    fn zero_pressure_stroke_terminates() {
        let mut surface = Surface::new(32, 8);
        let brush = hard_brush();
        let points = [
            StrokePoint::with_pressure(2.0, 4.0, 0.0),
            StrokePoint::with_pressure(28.0, 4.0, 0.0),
        ];
        draw_stroke(&mut surface, &brush, &points, 1.0);
        assert_eq!(surface.get(16, 4).unwrap().a, 0);
    }

    #[test]
    fn tiny_pressure_segment_does_not_spray() {
        let mut surface = Surface::new(32, 8);
        let points = [
            StrokePoint::with_pressure(2.0, 4.0, 1e-7),
            StrokePoint::with_pressure(28.0, 4.0, 0.0),
        ];
        draw_stroke(&mut surface, &hard_brush(), &points, 1.0);
        assert_eq!(surface.get(16, 4).unwrap().a, 0);
    }
}
