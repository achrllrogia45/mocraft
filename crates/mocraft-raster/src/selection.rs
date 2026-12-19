//! Raster selection masks with 8-bit coverage values.
//!
//! Coordinates follow the raster convention: the origin is the top-left pixel center and
//! integer coordinates land on pixel centers. Shape methods clip to the mask and keep any
//! coverage already selected; use [`SelectionMask::clear`] to start a fresh selection.
//!
//! Operations: [`SelectionMask::invert`] complements coverage, [`SelectionMask::grow`]
//! dilates it with a Chebyshev-square maximum, and [`SelectionMask::feather`] applies a
//! clipped box average. All three work in place over the full canvas.

/// A selection mask storing coverage in `0..=255` (0 = outside).
///
/// Bounds are the inclusive pixel-center rectangle `(left, top, right, bottom)`. Shapes
/// cover whole pixels: each selected pixel gets coverage 255.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionMask {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl SelectionMask {
    /// Create an empty mask. Zero width or height yields an empty mask.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = (width as usize, height as usize);
        Self {
            width,
            height,
            pixels: vec![0; width.saturating_mul(height)],
        }
    }

    /// Mask width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width as u32
    }

    /// Mask height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height as u32
    }

    /// Read coverage at `(x, y)`, or `None` outside the mask.
    #[must_use]
    pub fn get(&self, x: i32, y: i32) -> Option<u8> {
        self.index(x, y).map(|i| self.pixels[i])
    }

    /// Set coverage at `(x, y)`, ignoring out-of-bounds coordinates and clamping to `0..=255`.
    pub fn set(&mut self, x: i32, y: i32, value: u16) {
        if let Some(i) = self.index(x, y) {
            self.pixels[i] = value.min(255) as u8;
        }
    }

    /// Set every pixel to zero.
    pub fn clear(&mut self) {
        self.pixels.fill(0);
    }

    /// Whether no pixel has non-zero coverage.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pixels.iter().all(|&v| v == 0)
    }

    /// Inclusive pixel-center bounds of non-zero coverage, or `None` when empty.
    #[must_use]
    pub fn bounds(&self) -> Option<(i32, i32, i32, i32)> {
        let mut min_x = self.width as i32;
        let mut min_y = self.height as i32;
        let mut max_x = -1;
        let mut max_y = -1;
        for (i, &value) in self.pixels.iter().enumerate() {
            if value == 0 {
                continue;
            }
            let x = (i % self.width) as i32;
            let y = (i / self.width) as i32;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        (max_x >= 0).then_some((min_x, min_y, max_x, max_y))
    }

    /// Select the inclusive rectangle between two pixel-center corners.
    pub fn select_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        // Clip before iterating so extreme corners cannot wrap or spin over the whole i32 range.
        let left = x0.min(x1).max(0);
        let top = y0.min(y1).max(0);
        let right = x0
            .max(x1)
            .min((self.width as i64 - 1).min(i32::MAX as i64) as i32);
        let bottom = y0
            .max(y1)
            .min((self.height as i64 - 1).min(i32::MAX as i64) as i32);
        for y in top..=bottom {
            for x in left..=right {
                self.set(x, y, 255);
            }
        }
    }

    /// Select pixels whose centers lie in the ellipse with the given center and radii.
    ///
    /// Non-positive radii select nothing; a NaN center selects nothing by comparison.
    pub fn select_ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32) {
        if !(rx > 0.0 && ry > 0.0) {
            return;
        }
        for y in 0..self.height as i32 {
            for x in 0..self.width as i32 {
                let dx = (x as f32 - cx) / rx;
                let dy = (y as f32 - cy) / ry;
                if dx * dx + dy * dy <= 1.0 {
                    self.set(x, y, 255);
                }
            }
        }
    }

    /// Select pixels whose centers lie in the closed polygon, using even-odd fill.
    ///
    /// Fewer than three vertices selects nothing; repeated vertices are harmless.
    pub fn select_polygon(&mut self, vertices: &[(f32, f32)]) {
        if vertices.len() < 3 {
            return;
        }
        for y in 0..self.height as i32 {
            for x in 0..self.width as i32 {
                if point_in_polygon(x as f32, y as f32, vertices) {
                    self.set(x, y, 255);
                }
            }
        }
    }

    /// Complement every pixel's coverage (`255 - value`), keeping the canvas size.
    pub fn invert(&mut self) {
        for value in &mut self.pixels {
            *value = 255 - *value;
        }
    }

    /// Dilate coverage by `radius` within the canvas.
    ///
    /// Neighborhood is the Chebyshev square `±radius`: each output pixel takes the
    /// maximum source coverage in that square. Radius zero is a no-op, edges clip,
    /// and iteration is capped at `min(radius, max(width, height))` — that many
    /// single-pixel steps reach every in-canvas pixel within the radius.
    pub fn grow(&mut self, radius: u32) {
        if radius == 0 || self.width == 0 || self.height == 0 {
            return;
        }
        let steps = (radius as u64).min(self.width.max(self.height) as u64) as usize;
        let (width, height) = (self.width as i64, self.height as i64);
        for _ in 0..steps {
            let source = self.pixels.clone();
            for y in 0..self.height {
                for x in 0..self.width {
                    let (x, y) = (x as i64, y as i64);
                    let nx0 = (-1i64).max(-x);
                    let nx1 = 1i64.min(width - 1 - x);
                    let ny0 = (-1i64).max(-y);
                    let ny1 = 1i64.min(height - 1 - y);
                    let mut best = 0;
                    for ny in ny0..=ny1 {
                        for nx in nx0..=nx1 {
                            let i = ((y + ny) as usize) * self.width + (x + nx) as usize;
                            best = best.max(source[i]);
                        }
                    }
                    self.pixels[y as usize * self.width + x as usize] = best;
                }
            }
        }
    }

    /// Soften coverage with a clipped box average over the Chebyshev square `±radius`.
    ///
    /// Radius zero is a no-op; edges clip the neighborhood. Radius is capped at 64 so
    /// the straightforward `O(w*h*r²)` loop stays bounded. Each output is the rounded
    /// sum of source values divided by the count (`+ count/2`, halves round up); a
    /// temporary buffer prevents already-written values from chaining.
    pub fn feather(&mut self, radius: u32) {
        let radius = (radius.min(64) as usize) as i64;
        if radius == 0 || self.width == 0 || self.height == 0 {
            return;
        }
        let source = self.pixels.clone();
        let (width, height) = (self.width as i64, self.height as i64);
        for y in 0..self.height {
            for x in 0..self.width {
                let x = x as i64;
                let y = y as i64;
                let x0 = (-radius).max(-x);
                let x1 = radius.min(width - 1 - x);
                let y0 = (-radius).max(-y);
                let y1 = radius.min(height - 1 - y);
                let mut sum = 0u32;
                let mut count = 0u32;
                for ny in y + y0..=y + y1 {
                    for nx in x + x0..=x + x1 {
                        sum += source[ny as usize * self.width + nx as usize] as u32;
                        count += 1;
                    }
                }
                self.pixels[y as usize * self.width + x as usize] =
                    ((sum + count / 2) / count) as u8;
            }
        }
    }

    /// Union: keep the greater coverage of each pixel. Mismatched sizes clip to `self`.
    pub fn union(&mut self, other: &Self) {
        self.combine(other, |a, b| a.max(b));
    }

    /// Subtract: remove `other`'s coverage from `self`. Mismatched sizes clip to `self`.
    pub fn subtract(&mut self, other: &Self) {
        self.combine(other, |a, b| a.saturating_sub(b));
    }

    /// Intersect: keep the smaller coverage of each pixel. Mismatched sizes clip to `self`.
    pub fn intersect(&mut self, other: &Self) {
        self.combine(other, |a, b| a.min(b));
    }

    fn combine(&mut self, other: &Self, op: impl Fn(u8, u8) -> u8) {
        for y in 0..self.height.min(other.height) as i32 {
            for x in 0..self.width.min(other.width) as i32 {
                let i = y as usize * self.width + x as usize;
                let j = y as usize * other.width + x as usize;
                self.pixels[i] = op(self.pixels[i], other.pixels[j]);
            }
        }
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

/// Even-odd point-in-polygon test: count boundary crossings to the right of the point.
fn point_in_polygon(x: f32, y: f32, vertices: &[(f32, f32)]) -> bool {
    let mut inside = false;
    for (i, &(ax, ay)) in vertices.iter().enumerate() {
        let (bx, by) = vertices[(i + 1) % vertices.len()];
        // Cast a ray along +x, counting only edges that cross y at the pixel center.
        if (ay > y) != (by > y) && x < ax + (y - ay) * (bx - ax) / (by - ay) {
            inside = !inside;
        }
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::SelectionMask;

    fn grid(mask: &SelectionMask, w: i32, h: i32) -> Vec<Vec<u8>> {
        (0..h)
            .map(|y| (0..w).map(|x| mask.get(x, y).unwrap()).collect())
            .collect()
    }

    #[test]
    fn new_mask_has_dimensions_and_zero_coverage() {
        let mask = SelectionMask::new(3, 2);
        assert_eq!((mask.width(), mask.height()), (3, 2));
        assert_eq!(grid(&mask, 3, 2), vec![vec![0, 0, 0], vec![0, 0, 0]]);
    }

    #[test]
    fn rect_selects_inclusive_pixel_centers_and_clips_to_bounds() {
        let mut mask = SelectionMask::new(4, 4);
        mask.select_rect(-1, 1, 2, 2);
        assert_eq!(
            grid(&mask, 4, 4),
            vec![
                vec![0, 0, 0, 0],
                vec![255, 255, 255, 0],
                vec![255, 255, 255, 0],
                vec![0, 0, 0, 0],
            ]
        );
    }

    #[test]
    fn rect_corners_are_normalized() {
        let mut mask = SelectionMask::new(3, 2);
        mask.select_rect(1, 1, 0, 0);
        assert_eq!(
            grid(&mask, 3, 2),
            vec![vec![255, 255, 0], vec![255, 255, 0]]
        );
    }

    #[test]
    fn ellipse_selects_symmetric_pixel_centers() {
        let mut mask = SelectionMask::new(7, 5);
        mask.select_ellipse(3.0, 2.0, 2.5, 1.5);
        let expected = [
            [0, 0, 0, 0, 0, 0, 0],
            [0, 0, 255, 255, 255, 0, 0],
            [0, 255, 255, 255, 255, 255, 0],
            [0, 0, 255, 255, 255, 0, 0],
            [0, 0, 0, 0, 0, 0, 0],
        ];
        for (y, row) in expected.iter().enumerate() {
            for (x, value) in row.iter().enumerate() {
                assert_eq!(mask.get(x as i32, y as i32), Some(*value), "at ({x}, {y})");
            }
        }
    }

    #[test]
    fn triangle_lasso_fills_pixel_centers() {
        let mut mask = SelectionMask::new(5, 5);
        mask.select_polygon(&[(0.0, 0.0), (4.0, 0.0), (2.0, 4.0)]);
        let expected = [
            [255, 255, 255, 255, 0],
            [0, 255, 255, 255, 0],
            [0, 255, 255, 0, 0],
            [0, 0, 255, 0, 0],
            [0, 0, 0, 0, 0],
        ];
        for (y, row) in expected.iter().enumerate() {
            for (x, value) in row.iter().enumerate() {
                assert_eq!(mask.get(x as i32, y as i32), Some(*value), "at ({x}, {y})");
            }
        }
    }

    #[test]
    fn single_point_and_degenerate_lassos_select_nothing() {
        let mut mask = SelectionMask::new(3, 3);
        mask.select_polygon(&[(1.0, 1.0)]);
        mask.select_polygon(&[(0.0, 0.0), (0.0, 0.0)]);
        mask.select_polygon(&[(0.0, 0.0), (2.0, 2.0)]);
        assert_eq!(
            grid(&mask, 3, 3),
            vec![vec![0, 0, 0], vec![0, 0, 0], vec![0, 0, 0]]
        );
    }

    #[test]
    fn bounds_are_inclusive_canvas_coordinates() {
        let mut mask = SelectionMask::new(5, 5);
        mask.select_rect(4, 4, 4, 4);
        assert_eq!(mask.bounds(), Some((4, 4, 4, 4)));
    }

    #[test]
    fn set_and_get_clamp_coverage_and_ignore_out_of_bounds() {
        let mut mask = SelectionMask::new(2, 2);
        mask.set(0, 0, 300);
        mask.set(-1, 0, 255);
        mask.set(2, 0, 255);
        assert_eq!(mask.get(0, 0), Some(255));
        assert_eq!(mask.get(0, 1), Some(0));
        assert_eq!(mask.get(-1, 0), None);
        assert_eq!(mask.get(2, 0), None);
        assert_eq!(mask.get(i32::MAX, i32::MAX), None);
    }

    #[test]
    fn union_takes_maximum_coverage() {
        let mut a = SelectionMask::new(2, 1);
        a.set(0, 0, 100);
        a.set(1, 0, 40);
        let mut b = SelectionMask::new(2, 1);
        b.set(0, 0, 20);
        b.set(1, 0, 200);
        a.union(&b);
        assert_eq!(grid(&a, 2, 1), vec![vec![100, 200]]);
        assert_eq!(grid(&b, 2, 1), vec![vec![20, 200]]);
    }

    #[test]
    fn subtract_takes_coverage_left_after_erasing_other() {
        let mut a = SelectionMask::new(3, 1);
        a.set(0, 0, 100);
        a.set(1, 0, 200);
        a.set(2, 0, 40);
        let mut b = SelectionMask::new(3, 1);
        b.set(0, 0, 20);
        b.set(1, 0, 80);
        b.set(2, 0, 40);
        a.subtract(&b);
        assert_eq!(grid(&a, 3, 1), vec![vec![80, 120, 0]]);
    }

    #[test]
    fn intersect_takes_minimum_coverage() {
        let mut a = SelectionMask::new(2, 1);
        a.set(0, 0, 100);
        a.set(1, 0, 40);
        let mut b = SelectionMask::new(2, 1);
        b.set(0, 0, 20);
        b.set(1, 0, 200);
        a.intersect(&b);
        assert_eq!(grid(&a, 2, 1), vec![vec![20, 40]]);
    }

    #[test]
    fn invert_complements_every_coverage_value() {
        let mut mask = SelectionMask::new(3, 1);
        mask.set(0, 0, 0);
        mask.set(1, 0, 255);
        mask.set(2, 0, 100);
        mask.invert();
        assert_eq!(grid(&mask, 3, 1), vec![vec![255, 0, 155]]);
    }

    #[test]
    fn invert_twice_restores_original_coverage() {
        let mut mask = SelectionMask::new(2, 2);
        mask.select_rect(0, 0, 1, 1);
        mask.set(1, 0, 73);
        mask.set(0, 1, 1);
        let original = mask.clone();
        mask.invert();
        mask.invert();
        assert_eq!(mask, original);
    }

    #[test]
    fn grow_expands_a_rect_by_radius_and_keeps_max_coverage() {
        let mut mask = SelectionMask::new(5, 5);
        mask.set(2, 2, 100);
        mask.grow(1);
        let expected = [
            [0, 0, 0, 0, 0],
            [0, 100, 100, 100, 0],
            [0, 100, 100, 100, 0],
            [0, 100, 100, 100, 0],
            [0, 0, 0, 0, 0],
        ];
        for (y, row) in expected.iter().enumerate() {
            for (x, value) in row.iter().enumerate() {
                assert_eq!(mask.get(x as i32, y as i32), Some(*value), "at ({x}, {y})");
            }
        }
    }

    #[test]
    fn grow_clips_at_bounds_and_large_radius_fills_with_max_coverage() {
        let mut mask = SelectionMask::new(4, 3);
        mask.set(0, 0, 200);
        mask.set(1, 1, 90);
        mask.grow(100);
        assert_eq!(grid(&mask, 4, 3), vec![vec![200; 4]; 3]);
    }

    #[test]
    fn grow_with_zero_radius_is_a_no_op() {
        let mut mask = SelectionMask::new(2, 2);
        mask.set(0, 0, 50);
        mask.set(1, 1, 200);
        let original = mask.clone();
        mask.grow(0);
        assert_eq!(mask, original);
    }

    #[test]
    fn feather_on_a_hard_edge_spreads_symmetrically_with_hand_checked_values() {
        // Radius 1: a clipped 3x3 box average. The center cell averages three pixels
        // (255/3 = 85); each end averages two (255/2 = 127.5, rounded up to 128).
        let mut mask = SelectionMask::new(3, 1);
        mask.set(1, 0, 255);
        mask.feather(1);
        assert_eq!(grid(&mask, 3, 1), vec![vec![128, 85, 128]]);
    }

    #[test]
    fn feather_averages_all_neighbors_without_chaining() {
        // Two 255 pixels in a 2x2 mask: every clipped 3x3 box covers all four pixels
        // (510/4 = 127.5, rounded up to 128), so no pass may reuse written values.
        let mut mask = SelectionMask::new(2, 2);
        mask.set(0, 0, 255);
        mask.set(1, 1, 255);
        mask.feather(1);
        assert_eq!(grid(&mask, 2, 2), vec![vec![128, 128], vec![128, 128]]);
    }

    #[test]
    fn feather_with_zero_radius_is_a_no_op() {
        let mut mask = SelectionMask::new(2, 2);
        mask.set(0, 0, 50);
        mask.set(1, 1, 200);
        let original = mask.clone();
        mask.feather(0);
        assert_eq!(mask, original);
    }

    #[test]
    fn ops_on_zero_dimension_masks_are_inert() {
        for (w, h) in [(0, 3), (3, 0), (0, 0)] {
            let mut mask = SelectionMask::new(w, h);
            mask.invert();
            mask.grow(10);
            mask.feather(10);
            assert_eq!((mask.width(), mask.height()), (w, h));
            assert!(mask.is_empty());
            assert_eq!(mask.bounds(), None);
            assert_eq!(mask.get(0, 0), None);
        }
    }

    #[test]
    fn ops_at_u32_max_radius_terminate_without_overflow() {
        let mut mask = SelectionMask::new(2, 2);
        mask.set(1, 1, 128);
        mask.grow(u32::MAX);
        assert_eq!(grid(&mask, 2, 2), vec![vec![128; 2]; 2]);
        mask.feather(u32::MAX);
        assert_eq!(grid(&mask, 2, 2), vec![vec![128; 2]; 2]);
    }

    #[test]
    fn grow_uses_interior_neighborhood_not_canvas_origin() {
        let mut mask = SelectionMask::new(5, 5);
        mask.set(1, 1, 90);
        mask.set(3, 3, 200);
        mask.grow(1);
        assert_eq!(mask.get(2, 2), Some(200));
    }

    #[test]
    fn feather_is_symmetric_on_a_uniform_interior() {
        let mut mask = SelectionMask::new(5, 3);
        mask.select_rect(0, 0, 4, 2);
        mask.feather(1);
        assert_eq!(grid(&mask, 5, 3), vec![vec![255; 5]; 3]);
    }

    #[test]
    fn boolean_ops_ignore_pixels_outside_both_masks() {
        let mut a = SelectionMask::new(1, 1);
        a.set(0, 0, 255);
        let b = SelectionMask::new(2, 2);
        a.union(&b);
        a.subtract(&b);
        a.intersect(&b);
        assert_eq!(a.get(0, 0), Some(0));
    }

    #[test]
    fn zero_dimension_masks_are_inert() {
        for (w, h) in [(0, 3), (3, 0), (0, 0)] {
            let mut a = SelectionMask::new(w, h);
            assert_eq!((a.width(), a.height()), (w, h));
            assert!(a.is_empty());
            assert_eq!(a.bounds(), None);
            assert_eq!(a.get(0, 0), None);
            a.set(0, 0, 255);
            a.select_rect(i32::MIN, i32::MIN, i32::MAX, i32::MAX);
            a.select_rect(0, 0, 2, 2);
            a.select_ellipse(0.0, 0.0, 2.0, 2.0);
            a.select_polygon(&[(0.0, 0.0), (2.0, 0.0), (0.0, 2.0)]);
            let mut b = SelectionMask::new(w, h);
            b.set(0, 0, 128);
            let mut wide = SelectionMask::new(1, 1);
            wide.set(0, 0, 128);
            a.union(&b);
            a.subtract(&b);
            a.intersect(&b);
            a.union(&wide);
            a.intersect(&wide);
            a.subtract(&wide);
            assert_eq!(a.get(0, 0), None);
            a.set(0, 0, 255);
            a.clear();
            assert!(a.is_empty());
        }
    }

    #[test]
    fn degenerate_shapes_select_nothing_and_are_bounds_safe() {
        let mut mask = SelectionMask::new(3, 3);
        mask.select_ellipse(1.0, 1.0, 0.0, 2.0);
        mask.select_ellipse(1.0, 1.0, 2.0, 0.0);
        mask.select_polygon(&[(0.0, 0.0), (0.0, 1.0), (0.0, 2.0)]);
        assert_eq!(
            grid(&mask, 3, 3),
            vec![vec![0, 0, 0], vec![0, 0, 0], vec![0, 0, 0]]
        );
        mask.select_rect(i32::MIN, i32::MIN, i32::MAX, i32::MAX);
        assert_eq!(
            grid(&mask, 3, 3),
            vec![vec![255; 3], vec![255; 3], vec![255; 3]]
        );
    }

    #[test]
    fn clipped_polygon_fills_only_pixels_inside_canvas() {
        let mut mask = SelectionMask::new(3, 3);
        mask.select_polygon(&[(-2.0, 1.0), (4.0, 1.0), (1.0, 4.0)]);
        assert_eq!(
            grid(&mask, 3, 3),
            vec![vec![0, 0, 0], vec![255, 255, 255], vec![255, 255, 255]]
        );
    }

    #[test]
    fn unfilled_mask_has_no_bounds_and_clear_removes_selection() {
        let mut mask = SelectionMask::new(3, 3);
        assert!(mask.is_empty());
        assert_eq!(mask.bounds(), None);
        mask.select_rect(1, 1, 2, 2);
        assert_eq!(mask.bounds(), Some((1, 1, 2, 2)));
        mask.clear();
        assert!(mask.is_empty());
        assert_eq!(mask.bounds(), None);
    }
}
