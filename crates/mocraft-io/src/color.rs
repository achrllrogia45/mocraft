//! ICC colour profiles, colour transforms, soft proofing, and profile discovery.
//!
//! sRGB is the default working space. Transforms use the pure-Rust `moxcms`
//! engine behind the [`mocraft_core::ColorTransform`] boundary so callers can
//! keep a profile-free pass-through path when no profile is in play.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use mocraft_core::{Color, ColorTransform, RenderingIntent, TransformError};
use mocraft_raster::Surface;
use moxcms::{
    ColorProfile, Layout, ProfileText, RenderingIntent as CmsIntent, Transform8BitExecutor,
    TransformOptions,
};

use crate::IoError;

/// Parsed ICC profile with its original bytes, for embedding in exports.
#[derive(Clone, Debug)]
pub struct IccProfile {
    bytes: Vec<u8>,
    profile: ColorProfile,
    name: String,
    description: Option<String>,
}

impl IccProfile {
    /// Parse an ICC profile from bytes; malformed profiles return a typed error.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, IoError> {
        let profile = ColorProfile::new_from_slice(&bytes)
            .map_err(|error| IoError::InvalidProfile(error.to_string()))?;
        let description = profile_text(profile.description.as_ref());
        let name = description
            .clone()
            .unwrap_or_else(|| "ICC profile".to_owned());
        Ok(Self {
            bytes,
            profile,
            name,
            description,
        })
    }

    /// Read an ICC profile from disk; the file stem becomes the profile name.
    pub fn from_file(path: &Path) -> Result<Self, IoError> {
        let bytes =
            fs::read(path).map_err(|error| IoError::Io(format!("{}: {error}", path.display())))?;
        let mut profile = Self::from_bytes(bytes)?;
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
            profile.name = stem.to_owned();
        }
        Ok(profile)
    }

    /// Built-in sRGB IEC61966-2.1 profile, the default working space.
    pub fn srgb() -> Result<Self, IoError> {
        static SRGB: OnceLock<Result<Vec<u8>, IoError>> = OnceLock::new();
        let bytes = SRGB
            .get_or_init(|| {
                ColorProfile::new_srgb()
                    .encode()
                    .map_err(|error| IoError::InvalidProfile(format!("sRGB profile: {error}")))
            })
            .clone()?;
        Self::from_bytes(bytes)
    }

    /// Original ICC bytes, suitable for embedding in exported files.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Display name of this profile.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Profile description tag when the profile carries one.
    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }
}

/// A compiled 8-bit RGB transform between two ICC profiles.
pub struct IccTransform {
    source: IccProfile,
    destination: IccProfile,
    intent: RenderingIntent,
    executor: Arc<Transform8BitExecutor>,
}

impl IccTransform {
    /// Compile a transform from `source` to `destination` with `intent`.
    pub fn new(
        source: &IccProfile,
        destination: &IccProfile,
        intent: RenderingIntent,
    ) -> Result<Self, IoError> {
        let options = TransformOptions {
            rendering_intent: cms_intent(intent),
            ..TransformOptions::default()
        };
        let executor = source
            .profile
            .create_transform_8bit(Layout::Rgb, &destination.profile, Layout::Rgb, options)
            .map_err(|error| IoError::InvalidProfile(format!("colour transform: {error}")))?;
        Ok(Self {
            source: source.clone(),
            destination: destination.clone(),
            intent,
            executor,
        })
    }

    #[must_use]
    pub fn source(&self) -> &IccProfile {
        &self.source
    }

    #[must_use]
    pub fn destination(&self) -> &IccProfile {
        &self.destination
    }

    #[must_use]
    pub fn intent(&self) -> RenderingIntent {
        self.intent
    }

    /// Transform every pixel of `surface`, returning a new surface.
    ///
    /// Alpha is preserved bit-for-bit; `surface` itself is never modified.
    pub fn transform_surface(&self, surface: &Surface) -> Result<Surface, IoError> {
        let (width, height) = (surface.width(), surface.height());
        let mut input = Vec::with_capacity(width as usize * height as usize);
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                input.push(surface.get(x, y).unwrap_or(Color::TRANSPARENT));
            }
        }
        let mut output = vec![Color::TRANSPARENT; input.len()];
        self.transform_pixels(&input, &mut output)
            .map_err(|error| IoError::InvalidProfile(error.to_string()))?;

        let mut result = Surface::new(width, height);
        let width_usize = width as usize;
        if width_usize > 0 {
            for (index, color) in output.into_iter().enumerate() {
                let x = (index % width_usize) as i32;
                let y = (index / width_usize) as i32;
                result.set(x, y, color);
            }
        }
        Ok(result)
    }
}

impl ColorTransform for IccTransform {
    fn transform_pixels(
        &self,
        input: &[Color],
        output: &mut [Color],
    ) -> Result<(), TransformError> {
        if input.len() != output.len() {
            return Err(TransformError::new("input and output lengths differ"));
        }
        if input.is_empty() {
            return Ok(());
        }
        let mut rgb = Vec::with_capacity(input.len() * 3);
        for color in input {
            rgb.extend_from_slice(&[color.r, color.g, color.b]);
        }
        let mut transformed = vec![0u8; rgb.len()];
        self.executor
            .transform(&rgb, &mut transformed)
            .map_err(|error| TransformError::new(format!("colour transform: {error}")))?;
        for (index, chunk) in transformed.as_chunks::<3>().0.iter().enumerate() {
            output[index] = Color::rgba(chunk[0], chunk[1], chunk[2], input[index].a);
        }
        Ok(())
    }

    fn rendering_intent(&self) -> RenderingIntent {
        self.intent
    }
}

/// Render a soft-proof preview through `proof` and back to `display`.
///
/// The source surface is borrowed and left untouched; the returned surface is
/// a separate preview. Pixels are never rewritten in place.
pub fn soft_proof_preview(
    surface: &Surface,
    working: &IccProfile,
    proof: &IccProfile,
    display: &IccProfile,
    intent: RenderingIntent,
) -> Result<Surface, IoError> {
    let to_proof = IccTransform::new(working, proof, intent)?;
    let proofed = to_proof.transform_surface(surface)?;
    let to_display = IccTransform::new(proof, display, intent)?;
    to_display.transform_surface(&proofed)
}

/// Discover installed ICC profiles in the Linux standard profile directories.
///
/// Missing or unreadable directories yield an empty list; unreadable or
/// corrupt files are skipped.
#[must_use]
pub fn discover_profiles() -> Vec<IccProfile> {
    let mut dirs = vec![PathBuf::from("/usr/share/color/icc")];
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        dirs.push(home.join(".local/share/icc"));
        dirs.push(home.join(".color/icc"));
    }
    discover_profiles_in(&dirs)
}

/// Discover installed proof-profile files across platform-standard directories.
///
/// Returns sorted `.icc`/`.icm` regular-file paths; missing or unreadable roots
/// are skipped, never an error.
#[must_use]
pub fn discover_proof_profiles() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(target_os = "linux")]
    {
        roots.push(PathBuf::from("/usr/share/color/icc"));
        roots.push(PathBuf::from("/usr/local/share/color/icc"));
        roots.push(PathBuf::from("/usr/share/color/icc/colord"));
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join(".local/share/icc"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        roots.push(PathBuf::from("/Library/ColorSync/Profiles"));
        roots.push(PathBuf::from("/System/Library/ColorSync/Profiles"));
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(windir) = std::env::var_os("WINDIR") {
            roots.push(PathBuf::from(windir).join("System32/spool/drivers/color"));
        }
    }
    discover_proof_profiles_in(&roots)
}

/// Discover sorted `.icc`/`.icm` regular files directly inside `roots`.
///
/// Duplicate roots are deduplicated; missing or unreadable directories yield no entries.
#[must_use]
pub fn discover_proof_profiles_in(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut visited = HashSet::new();
    for root in roots {
        let Ok(canonical) = fs::canonicalize(root) else {
            continue;
        };
        if !visited.insert(canonical) {
            continue;
        }
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && has_profile_extension(&path) {
                files.push(path);
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

fn discover_profiles_in(dirs: &[PathBuf]) -> Vec<IccProfile> {
    let mut files = Vec::new();
    let mut visited = HashSet::new();
    for dir in dirs {
        collect_profile_files(dir, &mut files, &mut visited);
    }
    files.sort();
    files.dedup();
    files
        .into_iter()
        .filter_map(|path| IccProfile::from_file(&path).ok())
        .collect()
}

fn collect_profile_files(dir: &Path, files: &mut Vec<PathBuf>, visited: &mut HashSet<PathBuf>) {
    let Ok(canonical) = fs::canonicalize(dir) else {
        return;
    };
    if !visited.insert(canonical) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_profile_files(&path, files, visited);
        } else if path.is_file() && has_profile_extension(&path) {
            files.push(fs::canonicalize(&path).unwrap_or(path));
        }
    }
}

fn has_profile_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("icc") || ext.eq_ignore_ascii_case("icm"))
}

fn profile_text(text: Option<&ProfileText>) -> Option<String> {
    match text? {
        ProfileText::PlainString(value) => (!value.is_empty()).then(|| value.clone()),
        ProfileText::Localizable(items) => items
            .iter()
            .find(|item| !item.value.is_empty())
            .map(|item| item.value.clone()),
        ProfileText::Description(description) => [
            &description.unicode_string,
            &description.ascii_string,
            &description.mac_string,
        ]
        .into_iter()
        .find(|value| !value.is_empty())
        .cloned(),
    }
}

const fn cms_intent(intent: RenderingIntent) -> CmsIntent {
    match intent {
        RenderingIntent::Perceptual => CmsIntent::Perceptual,
        RenderingIntent::RelativeColorimetric => CmsIntent::RelativeColorimetric,
        RenderingIntent::Saturation => CmsIntent::Saturation,
        RenderingIntent::AbsoluteColorimetric => CmsIntent::AbsoluteColorimetric,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moxcms::{DataColorSpace, LutDataType, LutStore, LutType, LutWarehouse, Matrix3d};

    fn from_cms(profile: ColorProfile) -> IccProfile {
        let bytes = profile.encode().expect("encode ICC profile");
        IccProfile::from_bytes(bytes).expect("parse ICC profile")
    }

    fn solid(color: Color) -> Surface {
        let mut surface = Surface::new(1, 1);
        surface.set(0, 0, color);
        surface
    }

    fn max_diff(got: Color, expected: Color) -> u8 {
        got.r
            .abs_diff(expected.r)
            .max(got.g.abs_diff(expected.g))
            .max(got.b.abs_diff(expected.b))
    }

    #[test]
    fn srgb_profile_has_description_and_bytes() {
        let srgb = IccProfile::srgb().expect("sRGB profile");
        assert_eq!(srgb.name(), "sRGB IEC61966-2.1");
        assert_eq!(srgb.description(), Some("sRGB IEC61966-2.1"));
        assert!(!srgb.bytes().is_empty());
    }

    #[test]
    fn srgb_red_to_display_p3_matches_expected() {
        let srgb = IccProfile::srgb().expect("sRGB profile");
        let p3 = from_cms(ColorProfile::new_display_p3());
        let transform = IccTransform::new(&srgb, &p3, RenderingIntent::RelativeColorimetric)
            .expect("transform");
        assert_eq!(transform.intent(), RenderingIntent::RelativeColorimetric);
        assert_eq!(
            transform.rendering_intent(),
            RenderingIntent::RelativeColorimetric
        );

        let output = transform
            .transform_surface(&solid(Color::rgb(255, 0, 0)))
            .expect("transform surface");
        let got = output.get(0, 0).expect("pixel");
        let expected = Color::rgb(234, 51, 35);
        assert!(
            max_diff(got, expected) <= 3,
            "expected {expected:?}, got {got:?}"
        );
        assert_eq!(got.a, 255);
        assert_eq!(
            transform
                .transform_color(Color::rgb(255, 0, 0))
                .expect("single pixel"),
            got
        );

        let white = transform
            .transform_surface(&solid(Color::WHITE))
            .expect("white");
        assert!(max_diff(white.get(0, 0).expect("pixel"), Color::WHITE) <= 1);
    }

    #[test]
    fn srgb_primaries_to_adobe_rgb_match_expected() {
        let srgb = IccProfile::srgb().expect("sRGB profile");
        let adobe = from_cms(ColorProfile::new_adobe_rgb());
        let transform = IccTransform::new(&srgb, &adobe, RenderingIntent::RelativeColorimetric)
            .expect("transform");

        for (source, expected) in [
            (Color::rgb(255, 0, 0), Color::rgb(219, 0, 0)),
            (Color::rgb(0, 255, 0), Color::rgb(144, 255, 60)),
            (Color::rgb(0, 0, 255), Color::rgb(0, 0, 250)),
        ] {
            let output = transform
                .transform_surface(&solid(source))
                .expect("surface");
            let got = output.get(0, 0).expect("pixel");
            assert!(
                max_diff(got, expected) <= 3,
                "{source:?}: expected {expected:?}, got {got:?}"
            );
        }
    }

    fn lut_profile(perceptual_luma: u8, colorimetric_luma: u8) -> IccProfile {
        let identity: Vec<u8> = (0..=255).collect();
        let make_lut = |luma: u8| {
            LutWarehouse::Lut(LutDataType {
                num_input_channels: 3,
                num_output_channels: 3,
                num_clut_grid_points: 2,
                matrix: Matrix3d::IDENTITY,
                num_input_table_entries: 256,
                num_output_table_entries: 256,
                input_table: LutStore::Store8(identity.repeat(3)),
                clut_table: LutStore::Store8([luma, 128, 128].repeat(8)),
                output_table: LutStore::Store8(identity.repeat(3)),
                lut_type: LutType::Lut8,
            })
        };
        let mut cms = ColorProfile::default();
        cms.color_space = DataColorSpace::Rgb;
        cms.pcs = DataColorSpace::Lab;
        cms.lut_a_to_b_perceptual = Some(make_lut(perceptual_luma));
        cms.lut_a_to_b_colorimetric = Some(make_lut(colorimetric_luma));
        from_cms(cms)
    }

    #[test]
    fn rendering_intent_changes_transform_values() {
        let source = lut_profile(200, 128);
        let destination = IccProfile::srgb().expect("sRGB profile");
        let surface = solid(Color::rgb(128, 128, 128));

        let perceptual = IccTransform::new(&source, &destination, RenderingIntent::Perceptual)
            .expect("perceptual transform")
            .transform_surface(&surface)
            .expect("perceptual surface")
            .get(0, 0)
            .expect("pixel");
        let colorimetric =
            IccTransform::new(&source, &destination, RenderingIntent::RelativeColorimetric)
                .expect("colorimetric transform")
                .transform_surface(&surface)
                .expect("colorimetric surface")
                .get(0, 0)
                .expect("pixel");

        assert_ne!(perceptual, colorimetric);
        assert!(
            perceptual.r > colorimetric.r,
            "perceptual {perceptual:?} should be brighter than colorimetric {colorimetric:?}"
        );
        assert_eq!(perceptual.a, 255);
        assert_eq!(colorimetric.a, 255);
    }

    #[test]
    fn corrupt_icc_bytes_return_typed_error() {
        assert!(matches!(
            IccProfile::from_bytes(b"not an ICC profile".to_vec()),
            Err(IoError::InvalidProfile(_))
        ));
        assert!(matches!(
            IccProfile::from_bytes(Vec::new()),
            Err(IoError::InvalidProfile(_))
        ));
        let mut truncated = IccProfile::srgb().expect("sRGB").bytes().to_vec();
        truncated.truncate(32);
        assert!(matches!(
            IccProfile::from_bytes(truncated),
            Err(IoError::InvalidProfile(_))
        ));
    }

    #[test]
    fn soft_proof_preview_leaves_source_pixels_unchanged() {
        let working = IccProfile::srgb().expect("sRGB profile");
        let proof = from_cms(ColorProfile::new_display_p3());
        let display = IccProfile::srgb().expect("sRGB profile");
        let mut surface = Surface::new(2, 1);
        surface.set(0, 0, Color::rgba(255, 0, 0, 255));
        surface.set(1, 0, Color::rgba(40, 150, 220, 96));
        let before = surface.clone();

        let preview = soft_proof_preview(
            &surface,
            &working,
            &proof,
            &display,
            RenderingIntent::RelativeColorimetric,
        )
        .expect("soft proof");

        assert_eq!(surface, before);
        assert_eq!((preview.width(), preview.height()), (2, 1));
        assert_eq!(preview.get(1, 0).expect("pixel").a, 96);
        let red = preview.get(0, 0).expect("pixel");
        assert_eq!(red.a, 255);
        assert!(
            max_diff(red, Color::rgb(255, 0, 0)) <= 5,
            "round trip drifted: {red:?}"
        );
    }

    #[test]
    fn transform_surface_preserves_alpha_without_touching_source() {
        let source = IccProfile::srgb().expect("sRGB profile");
        let destination = from_cms(ColorProfile::new_display_p3());
        let transform = IccTransform::new(&source, &destination, RenderingIntent::Perceptual)
            .expect("transform");
        let mut surface = Surface::new(2, 1);
        surface.set(0, 0, Color::rgba(255, 0, 0, 0));
        surface.set(1, 0, Color::rgba(0, 255, 0, 64));
        let before = surface.clone();
        let output = transform.transform_surface(&surface).expect("surface");
        assert_eq!(surface, before);
        assert_eq!(output.get(0, 0).expect("pixel").a, 0);
        assert_eq!(output.get(1, 0).expect("pixel").a, 64);

        let mut pixels = [Color::rgba(255, 0, 0, 12), Color::rgba(0, 0, 255, 200)];
        let input = pixels;
        transform
            .transform_pixels(&input, &mut pixels)
            .expect("batch");
        assert_eq!(pixels[0].a, 12);
        assert_eq!(pixels[1].a, 200);
        let mut one = [Color::TRANSPARENT];
        assert!(transform.transform_pixels(&input, &mut one).is_err());
    }

    #[test]
    fn proof_profile_discovery_returns_sorted_files_and_skips_junk_and_missing_roots() {
        let base = std::env::temp_dir().join(format!(
            "mocraft-proof-profiles-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("profiles");
        fs::create_dir_all(root.join("nested")).expect("create temp dir");
        for name in ["b.icm", "a.icc", "notes.txt", "c.ICC"] {
            fs::write(root.join(name), b"fake profile").expect("write fixture");
        }
        fs::write(root.join("nested/d.icc"), b"fake nested").expect("write nested fixture");

        let missing = base.join("missing");
        let found = discover_proof_profiles_in(&[root.clone(), missing, root.clone()]);
        let _ = fs::remove_dir_all(&base);

        assert_eq!(
            found,
            vec![root.join("a.icc"), root.join("b.icm"), root.join("c.ICC")]
        );
        assert!(discover_proof_profiles_in(&[base.join("missing")]).is_empty());
    }

    #[test]
    fn discovery_skips_missing_dirs_and_returns_empty_list() {
        let dirs = vec![
            PathBuf::from("/nonexistent/mocraft-icc-dir-a"),
            PathBuf::from("/nonexistent/mocraft-icc-dir-b"),
        ];
        assert!(discover_profiles_in(&dirs).is_empty());
    }

    #[test]
    fn discovery_finds_valid_profiles_and_skips_bad_files() {
        let dir = std::env::temp_dir().join(format!(
            "mocraft-icc-discovery-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let _ = fs::remove_dir_all(&dir);
        let nested = dir.join("nested");
        fs::create_dir_all(&nested).expect("create temp dir");
        let srgb = IccProfile::srgb().expect("sRGB profile");
        fs::write(nested.join("srgb.icc"), srgb.bytes()).expect("write valid profile");
        fs::write(dir.join("broken.icc"), b"broken").expect("write corrupt profile");
        fs::write(dir.join("notes.txt"), b"x").expect("write unrelated file");

        let found = discover_profiles_in(&[dir.clone(), dir.clone()]);
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name(), "srgb");
        assert_eq!(found[0].description(), Some("sRGB IEC61966-2.1"));
    }

    #[cfg(unix)]
    #[test]
    fn discovery_follows_symlinked_subfolders() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!(
            "mocraft-icc-symlink-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let _ = fs::remove_dir_all(&base);
        let target = base.join("target");
        let root = base.join("root");
        fs::create_dir_all(&target).expect("create target dir");
        fs::create_dir_all(&root).expect("create root dir");
        let srgb = IccProfile::srgb().expect("sRGB profile");
        fs::write(target.join("srgb.icc"), srgb.bytes()).expect("write valid profile");
        symlink(&target, root.join("linked")).expect("create symlink");

        let found = discover_profiles_in(std::slice::from_ref(&root));
        let _ = fs::remove_dir_all(&base);

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name(), "srgb");
    }
}
