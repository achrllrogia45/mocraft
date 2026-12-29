//! Deterministic print layout and PDF 1.4 sheet generation for [`mocraft_raster::Surface`].
//!
//! Layout uses 1 pixel = 1 point (72 dpi) so every sheet keeps the same physical
//! scale: an image that fits the printable area is centered on one page, otherwise
//! it is tiled left-to-right and top-to-bottom across pages. Each page gets its own
//! clipped content stream referencing one shared JPEG XObject (`/DCTDecode`); alpha
//! is flattened onto opaque white by [`crate::jpeg_image::encode_jpeg`].
//!
//! `shortcut: fixed 72 dpi with uniform margins and no crop marks or bleed; upgrade
//! when scaling, paper presets, or printer-specific imposition are needed.`

use std::fmt::Write as _;
use std::io::Write as _;

use mocraft_raster::Surface;

use crate::IoError;
use crate::jpeg_image::encode_jpeg;

/// Points per inch in PostScript/PDF user space.
const PT_PER_INCH: f32 = 72.0;
/// JPEG quality used for the embedded PDF image stream.
const PDF_JPEG_QUALITY: u8 = 92;
/// Upper bound on generated pages for a single document.
const MAX_PAGES: usize = 4096;

/// Standard paper sizes in points (portrait orientation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaperSize {
    /// ISO A4: 210 × 297 mm.
    A4,
    /// US Letter: 8.5 × 11 in.
    Letter,
    /// US Legal: 8.5 × 14 in.
    Legal,
}

impl PaperSize {
    /// Portrait page dimensions in points.
    #[must_use]
    pub const fn points(self) -> (f32, f32) {
        match self {
            Self::A4 => (210.0 / 25.4 * PT_PER_INCH, 297.0 / 25.4 * PT_PER_INCH),
            Self::Letter => (8.5 * PT_PER_INCH, 11.0 * PT_PER_INCH),
            Self::Legal => (8.5 * PT_PER_INCH, 14.0 * PT_PER_INCH),
        }
    }
}

/// Print settings applied to both layout and PDF generation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintOptions {
    pub paper: PaperSize,
    pub landscape: bool,
    /// Uniform margin on all four sides, in points.
    pub margin_pt: f32,
}

impl PrintOptions {
    /// Reject margins that are negative, NaN, infinite, or consume the page.
    fn validate(self) -> Result<(f32, f32), IoError> {
        let (width, height) = self.paper.points();
        let (page_w, page_h) = if self.landscape {
            (height, width)
        } else {
            (width, height)
        };
        if !self.margin_pt.is_finite() || self.margin_pt < 0.0 {
            return Err(IoError::InvalidImage(format!(
                "invalid print margin {} pt",
                self.margin_pt
            )));
        }
        if self.margin_pt >= page_w / 2.0 || self.margin_pt >= page_h / 2.0 {
            return Err(IoError::InvalidImage(format!(
                "print margin {} pt leaves no printable area",
                self.margin_pt
            )));
        }
        Ok((page_w, page_h))
    }
}

/// Placement of one page's tile within the source image and on the printed page.
///
/// `rect_*` and `page_*` are in points with PDF origin at bottom-left; the source
/// window `[src_x, src_y, src_w, src_h]` is in pixels from the top-left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PagePlacement {
    /// Zero-based column of tiles from the left of the source image.
    pub column: u32,
    /// Zero-based row of tiles from the top of the source image.
    pub row: u32,
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
    pub rect_x: f32,
    pub rect_y: f32,
    pub rect_w: f32,
    pub rect_h: f32,
    pub page_w: f32,
    pub page_h: f32,
}

/// Compute page count and per-page image rectangles for `image_w × image_h`.
///
/// At 1 pixel = 1 point, a source that fits the printable area is centered on one
/// page. Larger sources are split into `columns × rows` even tiles of at most
/// `printable_w × printable_h` points; each tile is centered on its own page and
/// partial edge tiles keep their smaller size rather than being stretched.
pub fn layout_pages(
    image_w: u32,
    image_h: u32,
    options: &PrintOptions,
) -> Result<Vec<PagePlacement>, IoError> {
    if image_w == 0 || image_h == 0 {
        return Err(IoError::InvalidDimensions(image_w, image_h));
    }
    let (page_w, page_h) = options.validate()?;
    let printable_w = page_w - 2.0 * options.margin_pt;
    let printable_h = page_h - 2.0 * options.margin_pt;

    let tile_max_w = (printable_w as u32).max(1);
    let tile_max_h = (printable_h as u32).max(1);
    let columns = image_w.div_ceil(tile_max_w);
    let rows = image_h.div_ceil(tile_max_h);
    if (columns as usize).saturating_mul(rows as usize) > MAX_PAGES {
        return Err(IoError::TooLarge {
            what: "print pages",
            limit: MAX_PAGES,
        });
    }

    let tile_w = image_w.div_ceil(columns);
    let tile_h = image_h.div_ceil(rows);
    let margin = options.margin_pt;
    let mut pages = Vec::with_capacity(columns as usize * rows as usize);
    for row in 0..rows {
        for column in 0..columns {
            let src_x = column * tile_w;
            let src_y = row * tile_h;
            let src_w = tile_w.min(image_w - src_x);
            let src_h = tile_h.min(image_h - src_y);
            pages.push(PagePlacement {
                column,
                row,
                src_x,
                src_y,
                src_w,
                src_h,
                rect_x: margin + (printable_w - src_w as f32) / 2.0,
                rect_y: margin + (printable_h - src_h as f32) / 2.0,
                rect_w: src_w as f32,
                rect_h: src_h as f32,
                page_w,
                page_h,
            });
        }
    }
    Ok(pages)
}

/// Render `surface` as a PDF 1.4 byte stream with one page per [`PagePlacement`].
pub fn render_print_pdf(surface: &Surface, options: &PrintOptions) -> Result<Vec<u8>, IoError> {
    let (image_w, image_h) = (surface.width(), surface.height());
    let pages = layout_pages(image_w, image_h, options)?;
    let jpeg = encode_jpeg(surface, PDF_JPEG_QUALITY)?;

    // Object numbering: 1 = Catalog, 2 = Pages, 3 = Image XObject,
    // 4..4+n = per-page content streams, 4+n..4+2n = Page objects, last = ProcSet.
    let page_count = pages.len();
    let page_ids_start = 4 + page_count;
    let proc_set_id = 4 + 2 * page_count;
    let mut objects: Vec<Vec<u8>> = Vec::with_capacity(5 + 2 * page_count);

    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let mut kids = String::from("[");
    for page in 0..page_count {
        if page > 0 {
            kids.push(' ');
        }
        let _ = write!(kids, "{} 0 R", page_ids_start + page);
    }
    kids.push(']');
    objects.push(format!("<< /Type /Pages /Kids {kids} /Count {page_count} >>").into_bytes());

    let mut image = format!(
        "<< /Type /XObject /Subtype /Image /Width {image_w} /Height {image_h} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        jpeg.len()
    )
    .into_bytes();
    image.extend_from_slice(&jpeg);
    image.extend_from_slice(b"\nendstream");
    objects.push(image);

    for placement in &pages {
        // PDF image space has origin at bottom-left and unit pixels; clip to this
        // page's tile rectangle before moving/creating the image space so no other
        // tile can bleed into the margins.
        let e = placement.rect_x - placement.src_x as f32;
        let f = placement.rect_y - (image_h as f32 - placement.src_y as f32 - placement.rect_h);
        let content = format!(
            "q {} {} {} {} re W n 1 0 0 1 {} {} cm /Im1 Do Q\n",
            fmt_num(placement.rect_x),
            fmt_num(placement.rect_y),
            fmt_num(placement.rect_w),
            fmt_num(placement.rect_h),
            fmt_num(e),
            fmt_num(f)
        );
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content.as_bytes());
        stream.extend_from_slice(b"endstream");
        objects.push(stream);
    }

    for (index, placement) in pages.iter().enumerate() {
        let page = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] \
             /Resources << /ProcSet [{proc_set_id} 0 R] \
             /XObject << /Im1 3 0 R >> >> /Contents {} 0 R >>",
            fmt_num(placement.page_w),
            fmt_num(placement.page_h),
            4 + index
        );
        objects.push(page.into_bytes());
    }
    objects.push(b"[/PDF /ImageC]".to_vec());

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        let _ = writeln!(pdf, "{} 0 obj", index + 1);
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    let _ = writeln!(pdf, "xref\n0 {}", objects.len() + 1);
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        let _ = writeln!(pdf, "{offset:010} 00000 n ");
    }
    let _ = write!(
        pdf,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    Ok(pdf)
}

/// Format a finite coordinate without trailing noise for PDF content streams.
fn fmt_num(value: f32) -> String {
    let rounded = (value * 1000.0).round() / 1000.0;
    if rounded == 0.0 {
        "0".to_owned()
    } else {
        format!("{rounded}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mocraft_core::Color;

    fn options(paper: PaperSize, landscape: bool, margin_pt: f32) -> PrintOptions {
        PrintOptions {
            paper,
            landscape,
            margin_pt,
        }
    }

    fn surface(width: u32, height: u32) -> Surface {
        let mut surface = Surface::new(width, height);
        surface.clear(Color::rgb(40, 90, 160));
        surface
    }

    fn count_marker(pdf: &[u8], marker: &[u8]) -> usize {
        pdf.windows(marker.len())
            .filter(|window| *window == marker)
            .count()
    }

    #[test]
    fn layout_fits_small_image_on_one_page() {
        let opts = options(PaperSize::A4, false, 36.0);
        let pages = layout_pages(200, 150, &opts).expect("layout");
        assert_eq!(pages.len(), 1);
        let page = pages[0];
        assert_eq!((page.column, page.row), (0, 0));
        assert_eq!(
            (page.src_x, page.src_y, page.src_w, page.src_h),
            (0, 0, 200, 150)
        );
        assert_eq!((page.rect_w, page.rect_h), (200.0, 150.0));
        assert_eq!(page.page_w, PaperSize::A4.points().0);
        assert_eq!(page.page_h, PaperSize::A4.points().1);
        assert!(page.rect_x >= opts.margin_pt && page.rect_y >= opts.margin_pt);
        assert!(page.rect_x + page.rect_w <= page.page_w - opts.margin_pt + 0.01);
        assert!(page.rect_y + page.rect_h <= page.page_h - opts.margin_pt + 0.01);
    }

    #[test]
    fn layout_tiles_oversized_image_across_pages() {
        let opts = options(PaperSize::Letter, false, 20.0);
        let pages = layout_pages(4000, 3000, &opts).expect("layout");
        let printable_w = PaperSize::Letter.points().0 - 40.0;
        let printable_h = PaperSize::Letter.points().1 - 40.0;
        assert_eq!(
            pages.len(),
            4000u32.div_ceil(printable_w as u32) as usize * 4
        );
        assert_eq!(pages[0].src_x, 0);
        assert_eq!(pages[0].src_y, 0);
        assert_eq!(pages[1].src_x, pages[0].src_w);
        assert!(pages.iter().all(|p| p.src_w > 0 && p.src_h > 0));
        assert!(pages.iter().all(|p| p.rect_w <= printable_w + 0.01));
        assert!(pages.iter().all(|p| p.rect_h <= printable_h + 0.01));
        assert!(pages.iter().all(|p| p.src_x + p.src_w <= 4000));
        assert!(pages.iter().all(|p| p.src_y + p.src_h <= 3000));
    }

    #[test]
    fn landscape_swaps_page_dimensions() {
        let (w, h) = PaperSize::Letter.points();
        let portrait =
            layout_pages(900, 600, &options(PaperSize::Letter, false, 20.0)).expect("portrait");
        let landscape =
            layout_pages(900, 600, &options(PaperSize::Letter, true, 20.0)).expect("landscape");
        assert_eq!(portrait[0].page_w, w);
        assert_eq!(portrait[0].page_h, h);
        assert_eq!(landscape[0].page_w, h);
        assert_eq!(landscape[0].page_h, w);
        assert!(portrait.len() < landscape.len());
    }

    #[test]
    fn invalid_options_are_rejected() {
        for margin in [-1.0, f32::NAN, f32::INFINITY, 400.0] {
            assert!(layout_pages(10, 10, &options(PaperSize::A4, false, margin)).is_err());
        }
        assert_eq!(
            layout_pages(0, 10, &options(PaperSize::A4, false, 10.0)),
            Err(IoError::InvalidDimensions(0, 10))
        );
    }

    #[test]
    fn pdf_has_valid_structure_and_deterministic_bytes() {
        let opts = options(PaperSize::Legal, true, 24.0);
        let canvas = surface(300, 200);
        let pdf = render_print_pdf(&canvas, &opts).expect("pdf");
        let expected_pages = layout_pages(300, 200, &opts).expect("layout").len();
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert_eq!(count_marker(&pdf, b"/Type /Page "), expected_pages);
        assert!(pdf.ends_with(b"%%EOF\n"));
        let (w, h) = PaperSize::Legal.points();
        let media_box = format!("/MediaBox [0 0 {} {}]", fmt_num(h), fmt_num(w));
        assert!(
            pdf.windows(media_box.len())
                .any(|w| w == media_box.as_bytes())
        );
        assert!(
            pdf.windows(b"/Filter /DCTDecode".len())
                .any(|w| w == b"/Filter /DCTDecode")
        );
        assert!(pdf.windows(b"startxref".len()).any(|w| w == b"startxref"));
        assert_eq!(render_print_pdf(&canvas, &opts).expect("pdf again"), pdf);
    }

    #[test]
    fn tiled_pdf_emits_matching_page_count() {
        let opts = options(PaperSize::A4, false, 10.0);
        let pdf = render_print_pdf(&surface(1200, 900), &opts).expect("pdf");
        let expected = layout_pages(1200, 900, &opts).expect("layout").len();
        assert!(expected > 1);
        assert_eq!(count_marker(&pdf, b"/Type /Page "), expected);
        assert_eq!(count_marker(&pdf, b"re W n"), expected);
        assert!(pdf.ends_with(b"%%EOF\n"));
    }
}
