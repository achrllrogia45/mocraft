//! Source-over compositing with deterministic rounding.

use mocraft_core::Color;

pub use mocraft_core::BlendMode;

/// Blend `src` over `dst` with `mode` and an opacity multiplier clamped to `0..=1`.
#[must_use]
pub fn blend_pixel(mode: BlendMode, dst: Color, src: Color, opacity: f32) -> Color {
    // Round once for deterministic alpha; NaN saturates to zero on cast.
    let sa = (f32::from(src.a) * opacity.clamp(0.0, 1.0))
        .round()
        .clamp(0.0, 255.0) as u16;
    let da = u16::from(dst.a);
    match mode {
        BlendMode::Normal => source_over(dst, src, sa, da),
        BlendMode::Multiply | BlendMode::Screen => blended_over(mode, dst, src, sa, da),
        BlendMode::Erase => {
            let oa = (da * (255 - sa) + 127) / 255;
            if oa == 0 {
                return Color::TRANSPARENT;
            }
            Color::rgba(dst.r, dst.g, dst.b, oa as u8)
        }
    }
}

fn source_over(dst: Color, src: Color, sa: u16, da: u16) -> Color {
    let ia = 255 - sa;
    let oa = sa + (da * ia + 127) / 255;
    if oa == 0 {
        return Color::TRANSPARENT;
    }
    let r = channel(src.r, sa, dst.r, da, ia, oa);
    let g = channel(src.g, sa, dst.g, da, ia, oa);
    let b = channel(src.b, sa, dst.b, da, ia, oa);
    Color::rgba(r, g, b, oa as u8)
}

// Separable blend (W3C compositing): source-over coverage with blend applied
// only where source and destination overlap; alpha computed once.
fn blended_over(mode: BlendMode, dst: Color, src: Color, sa: u16, da: u16) -> Color {
    let ia = 255 - sa;
    let oa = sa + (da * ia + 127) / 255;
    if oa == 0 {
        return Color::TRANSPARENT;
    }
    let blend = |s: u8, d: u8| match mode {
        BlendMode::Multiply => mul_channel(s, d),
        BlendMode::Screen => screen_channel(s, d),
        _ => s,
    };
    let r = blended_channel(src.r, dst.r, sa, da, ia, blend(src.r, dst.r), oa);
    let g = blended_channel(src.g, dst.g, sa, da, ia, blend(src.g, dst.g), oa);
    let b = blended_channel(src.b, dst.b, sa, da, ia, blend(src.b, dst.b), oa);
    Color::rgba(r, g, b, oa as u8)
}

fn blended_channel(s: u8, d: u8, sa: u16, da: u16, ia: u16, blended: u8, oa: u16) -> u8 {
    let num = u32::from(s) * u32::from(sa) * u32::from(255 - da)
        + u32::from(blended) * u32::from(sa) * u32::from(da)
        + u32::from(d) * u32::from(da) * u32::from(ia);
    let den = 255 * u32::from(oa);
    ((num + den / 2) / den).min(255) as u8
}

fn mul_channel(s: u8, d: u8) -> u8 {
    ((u16::from(s) * u16::from(d) + 127) / 255) as u8
}

fn screen_channel(s: u8, d: u8) -> u8 {
    let inv = u16::from(255 - s) * u16::from(255 - d);
    (255 - (inv + 127) / 255) as u8
}

// Straight-alpha source-over: (sRGB * a_s + dRGB * a_d * (1 - a_s)) / a_out.
// Both inputs are scaled by their coverage before adding; the result is unpremultiplied.
fn channel(s: u8, sa: u16, d: u8, da: u16, ia: u16, oa: u16) -> u8 {
    let premultiplied =
        u32::from(s) * u32::from(sa) + u32::from(d) * u32::from(da) * u32::from(ia) / 255;
    ((premultiplied + oa as u32 / 2) / oa as u32).min(255) as u8
}

#[cfg(test)]
mod tests {
    use super::{BlendMode, blend_pixel, screen_channel};
    use mocraft_core::Color;

    #[test]
    fn normal_preserves_opaque_source_color() {
        let red = Color::rgb(255, 0, 0);
        assert_eq!(blend_pixel(BlendMode::Normal, Color::WHITE, red, 1.0), red);
    }

    #[test]
    fn normal_leaves_destination_unchanged_for_transparent_source() {
        let blue = Color::rgb(0, 0, 255);
        assert_eq!(
            blend_pixel(BlendMode::Normal, blue, Color::TRANSPARENT, 1.0),
            blue
        );
    }

    #[test]
    fn normal_composites_half_transparent_red_over_blue() {
        let got = blend_pixel(
            BlendMode::Normal,
            Color::rgb(0, 0, 255),
            Color::rgba(255, 0, 0, 128),
            1.0,
        );
        assert_eq!(got, Color::rgba(128, 0, 127, 255));
    }

    #[test]
    fn normal_builds_alpha_from_partial_source_and_destination() {
        let got = blend_pixel(
            BlendMode::Normal,
            Color::rgba(0, 0, 255, 64),
            Color::rgba(255, 0, 0, 128),
            1.0,
        );
        // 128/255 over 64/255 => 160/255; red and blue share the output proportionally.
        assert_eq!(got, Color::rgba(204, 0, 51, 160));
    }

    #[test]
    fn opacity_scales_source_alpha_and_is_clamped() {
        let src = Color::rgba(255, 0, 0, 201);
        let got = blend_pixel(BlendMode::Normal, Color::TRANSPARENT, src, 0.5);
        assert_eq!(got, Color::rgba(255, 0, 0, 101));
        assert_eq!(
            blend_pixel(BlendMode::Normal, Color::WHITE, src, 2.0),
            blend_pixel(BlendMode::Normal, Color::WHITE, src, 1.0)
        );
        assert_eq!(
            blend_pixel(BlendMode::Normal, Color::WHITE, src, -1.0),
            Color::WHITE
        );
        assert_eq!(
            blend_pixel(BlendMode::Normal, Color::WHITE, src, f32::NAN),
            Color::WHITE
        );
    }

    #[test]
    fn erase_removes_half_the_destination_coverage() {
        let got = blend_pixel(
            BlendMode::Erase,
            Color::rgba(255, 0, 0, 255),
            Color::WHITE,
            0.5,
        );
        assert_eq!(got, Color::rgba(255, 0, 0, 127));
    }

    #[test]
    fn erase_with_opaque_source_clears_destination() {
        assert_eq!(
            blend_pixel(
                BlendMode::Erase,
                Color::rgba(1, 2, 3, 200),
                Color::WHITE,
                1.0
            ),
            Color::TRANSPARENT
        );
    }

    #[test]
    fn erase_with_transparent_source_keeps_destination() {
        let dst = Color::rgba(10, 20, 30, 40);
        assert_eq!(
            blend_pixel(BlendMode::Erase, dst, Color::TRANSPARENT, 1.0),
            dst
        );
    }

    #[test]
    fn multiply_darkens_and_screen_lightens() {
        let dst = Color::rgb(200, 100, 0);
        let src = Color::rgb(100, 200, 255);
        assert_eq!(
            blend_pixel(BlendMode::Multiply, dst, src, 1.0),
            Color::rgb(78, 78, 0)
        );
        assert_eq!(
            blend_pixel(BlendMode::Screen, dst, src, 1.0),
            Color::rgb(222, 222, 255)
        );
    }

    #[test]
    fn blend_is_deterministic() {
        let dst = Color::rgba(40, 90, 200, 130);
        let src = Color::rgba(220, 10, 30, 100);
        let first = blend_pixel(BlendMode::Normal, dst, src, 0.7);
        assert_eq!(first, blend_pixel(BlendMode::Normal, dst, src, 0.7));
    }

    #[test]
    fn multiply_over_transparent_keeps_source_color() {
        let red = Color::rgb(200, 10, 30);
        assert_eq!(
            blend_pixel(BlendMode::Multiply, Color::TRANSPARENT, red, 1.0),
            red
        );
        assert_eq!(
            blend_pixel(BlendMode::Screen, Color::TRANSPARENT, red, 1.0),
            red
        );
    }

    #[test]
    fn multiply_over_partial_destination_stays_in_range() {
        let got = blend_pixel(
            BlendMode::Multiply,
            Color::rgba(100, 150, 200, 64),
            Color::rgba(200, 10, 30, 128),
            1.0,
        );
        assert!(got.a > 64 && got.a <= 160, "got {got:?}");
        assert!(got.r <= 200 && got.g <= 150 && got.b <= 200);
    }

    #[test]
    fn screen_alpha_matches_source_over_on_partial_destination() {
        let got = blend_pixel(
            BlendMode::Screen,
            Color::rgba(0, 0, 0, 64),
            Color::rgba(255, 255, 255, 200),
            1.0,
        );
        assert_eq!(got.a, 214);
    }

    #[test]
    fn multiply_and_screen_keep_exact_source_over_alpha() {
        let dst = Color::rgba(10, 20, 30, 64);
        let src = Color::rgba(200, 100, 50, 128);
        for mode in [BlendMode::Multiply, BlendMode::Screen] {
            let got = blend_pixel(mode, dst, src, 1.0);
            let expected = blend_pixel(BlendMode::Normal, dst, src, 1.0).a;
            assert_eq!(got.a, expected);
        }
    }

    #[test]
    fn erase_and_screen_round_partial_coverage() {
        assert_eq!(
            blend_pixel(
                BlendMode::Erase,
                Color::rgba(0, 0, 0, 1),
                Color::rgba(0, 0, 0, 1),
                1.0
            )
            .a,
            1
        );
        let white = Color::rgb(255, 255, 255);
        assert_eq!(screen_channel(1, 255), 255);
        assert_eq!(screen_channel(0, 0), 0);
        let got = blend_pixel(BlendMode::Screen, Color::rgb(0, 0, 0), white, 1.0);
        assert_eq!(got, white);
    }
}
