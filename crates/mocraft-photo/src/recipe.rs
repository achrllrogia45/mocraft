//! Develop recipe schema, canonical hash, and validation (P-01).
//!
//! The recipe is a bounded, human-diffable JSON document. Its content hash is
//! FNV-1a 64 over a canonical serialisation of the body (keys sorted, no
//! whitespace) and is an identity/consistency check, not an authentication
//! tag; validation always runs after the hash check.

use std::collections::BTreeMap;

use mocraft_core::scratch::content_checksum;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::PhotoError;
use crate::raw::MAX_RAW_SIDE;

pub const RECIPE_VERSION: u16 = 1;
pub const RECIPE_MAX_BYTES: usize = 64 * 1024;
pub const MAX_LOCAL_ADJUSTMENTS: usize = 64;
pub const MAX_BAD_PIXELS: usize = 4096;
pub const MAX_BRUSH_POINTS: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WhiteBalanceMode {
    #[default]
    AsShot,
    Custom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WhiteBalance {
    pub mode: WhiteBalanceMode,
    pub multipliers: [f32; 3],
}

impl Default for WhiteBalance {
    fn default() -> Self {
        Self {
            mode: WhiteBalanceMode::AsShot,
            multipliers: [1.0, 1.0, 1.0],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BadPixel {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LensParams {
    pub distortion: [f32; 3],
    pub tca_red: f32,
    pub tca_blue: f32,
    pub vignette: [f32; 3],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrientationMode {
    #[default]
    Auto,
    Ignore,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GeometryParams {
    pub crop: [f32; 4],
    pub rotation_deg: u16,
    pub flip_h: bool,
    pub flip_v: bool,
    pub orientation: OrientationMode,
}

impl Default for GeometryParams {
    fn default() -> Self {
        Self {
            crop: [0.0, 0.0, 1.0, 1.0],
            rotation_deg: 0,
            flip_h: false,
            flip_v: false,
            orientation: OrientationMode::Auto,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToneParams {
    pub exposure_ev: f32,
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HslParams {
    pub hue_shift_deg: f32,
    pub saturation: f32,
    pub lightness: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GradingParams {
    pub shadows_tint: [f32; 3],
    pub highlights_tint: [f32; 3],
    pub balance: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MaskSpec {
    Linear {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        invert: bool,
    },
    Radial {
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        feather: f32,
        invert: bool,
    },
    Brush {
        points: Vec<[f32; 2]>,
        radius: f32,
        feather: f32,
        invert: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAdjustment {
    pub mask: MaskSpec,
    #[serde(default)]
    pub exposure_ev: f32,
    #[serde(default)]
    pub contrast: f32,
    #[serde(default)]
    pub saturation: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recipe {
    pub hash: u64,
    pub white_balance: WhiteBalance,
    pub bad_pixels: Vec<BadPixel>,
    pub lens: LensParams,
    pub geometry: GeometryParams,
    pub tone: ToneParams,
    pub hsl: HslParams,
    pub grading: GradingParams,
    pub local: Vec<LocalAdjustment>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecipeBody {
    #[serde(default)]
    white_balance: WhiteBalance,
    #[serde(default)]
    bad_pixels: Vec<BadPixel>,
    #[serde(default)]
    lens: LensParams,
    #[serde(default)]
    geometry: GeometryParams,
    #[serde(default)]
    tone: ToneParams,
    #[serde(default)]
    hsl: HslParams,
    #[serde(default)]
    grading: GradingParams,
    #[serde(default)]
    local: Vec<LocalAdjustment>,
}

impl RecipeBody {
    fn from_recipe(recipe: &Recipe) -> Self {
        Self {
            white_balance: recipe.white_balance.clone(),
            bad_pixels: recipe.bad_pixels.clone(),
            lens: recipe.lens.clone(),
            geometry: recipe.geometry.clone(),
            tone: recipe.tone.clone(),
            hsl: recipe.hsl.clone(),
            grading: recipe.grading.clone(),
            local: recipe.local.clone(),
        }
    }
}

fn body_value(recipe: &Recipe) -> Result<Value, PhotoError> {
    let mut value = serde_json::to_value(RecipeBody::from_recipe(recipe))
        .map_err(|e| PhotoError::RecipeSyntax(e.to_string()))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| PhotoError::RecipeSyntax("recipe body is not an object".into()))?;
    object.insert("version".to_owned(), Value::from(RECIPE_VERSION));
    Ok(value)
}

fn canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> =
                map.iter().map(|(key, val)| (key.as_str(), val)).collect();
            out.push('{');
            for (index, (key, val)) in sorted.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).expect("string key serialises"));
                out.push(':');
                canonical_json(val, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                canonical_json(item, out);
            }
            out.push(']');
        }
        leaf => out.push_str(&serde_json::to_string(leaf).expect("json leaf serialises")),
    }
}

fn canonical_hash(body: &Value) -> u64 {
    let mut canonical = String::new();
    canonical_json(body, &mut canonical);
    content_checksum(canonical.as_bytes())
}

pub fn parse_recipe(bytes: &[u8]) -> Result<Recipe, PhotoError> {
    if bytes.len() > RECIPE_MAX_BYTES {
        return Err(PhotoError::RecipeTooLarge {
            bytes: bytes.len(),
            limit: RECIPE_MAX_BYTES,
        });
    }
    let value: Value =
        serde_json::from_slice(bytes).map_err(|e| PhotoError::RecipeSyntax(e.to_string()))?;
    let mut object = match value {
        Value::Object(object) => object,
        _ => return Err(PhotoError::RecipeSyntax("recipe must be an object".into())),
    };
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| PhotoError::RecipeSyntax("missing version".into()))?;
    if version != u64::from(RECIPE_VERSION) {
        return Err(PhotoError::RecipeVersion { found: version });
    }
    let stored = object
        .remove("hash")
        .and_then(|value| value.as_u64())
        .ok_or_else(|| PhotoError::RecipeSyntax("missing hash".into()))?;
    let body = Value::Object(object);
    let computed = canonical_hash(&body);
    if computed != stored {
        return Err(PhotoError::RecipeHashMismatch { stored, computed });
    }
    let parsed: RecipeBody =
        serde_json::from_value(body).map_err(|e| PhotoError::RecipeSyntax(e.to_string()))?;
    let recipe = Recipe {
        hash: stored,
        white_balance: parsed.white_balance,
        bad_pixels: parsed.bad_pixels,
        lens: parsed.lens,
        geometry: parsed.geometry,
        tone: parsed.tone,
        hsl: parsed.hsl,
        grading: parsed.grading,
        local: parsed.local,
    };
    validate_recipe(&recipe)?;
    Ok(recipe)
}

pub fn encode_recipe(recipe: &Recipe) -> Result<Vec<u8>, PhotoError> {
    validate_recipe(recipe)?;
    let mut body = body_value(recipe)?;
    let hash = canonical_hash(&body);
    let object = body
        .as_object_mut()
        .ok_or_else(|| PhotoError::RecipeSyntax("recipe body is not an object".into()))?;
    object.insert("hash".to_owned(), Value::from(hash));
    let bytes =
        serde_json::to_vec_pretty(&body).map_err(|e| PhotoError::RecipeSyntax(e.to_string()))?;
    if bytes.len() > RECIPE_MAX_BYTES {
        return Err(PhotoError::RecipeTooLarge {
            bytes: bytes.len(),
            limit: RECIPE_MAX_BYTES,
        });
    }
    Ok(bytes)
}

pub fn recipe_hash(recipe: &Recipe) -> Result<u64, PhotoError> {
    validate_recipe(recipe)?;
    let body = body_value(recipe)?;
    Ok(canonical_hash(&body))
}

fn non_finite(field: &'static str) -> PhotoError {
    PhotoError::RecipeInvalid {
        field,
        reason: "non-finite".into(),
    }
}

fn out_of_range(field: &'static str, reason: impl Into<String>) -> PhotoError {
    PhotoError::RecipeInvalid {
        field,
        reason: reason.into(),
    }
}

fn check_finite(value: f32, field: &'static str) -> Result<(), PhotoError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(non_finite(field))
    }
}

fn check_range(value: f32, lo: f32, hi: f32, field: &'static str) -> Result<(), PhotoError> {
    check_finite(value, field)?;
    if (lo..=hi).contains(&value) {
        Ok(())
    } else {
        Err(out_of_range(field, format!("outside [{lo}, {hi}]")))
    }
}

fn check_array_range(
    values: &[f32],
    lo: f32,
    hi: f32,
    field: &'static str,
) -> Result<(), PhotoError> {
    for &value in values {
        check_range(value, lo, hi, field)?;
    }
    Ok(())
}

fn validate_white_balance(wb: &WhiteBalance) -> Result<(), PhotoError> {
    for &value in &wb.multipliers {
        check_finite(value, "whiteBalance.multipliers")?;
    }
    if wb.mode == WhiteBalanceMode::Custom {
        for &value in &wb.multipliers {
            check_range(value, 0.05, 16.0, "whiteBalance.multipliers")?;
        }
    }
    Ok(())
}

fn validate_bad_pixels(bad: &[BadPixel]) -> Result<(), PhotoError> {
    if bad.len() > MAX_BAD_PIXELS {
        return Err(out_of_range(
            "badPixels",
            format!("more than {MAX_BAD_PIXELS} entries"),
        ));
    }
    for pixel in bad {
        if pixel.x >= MAX_RAW_SIDE || pixel.y >= MAX_RAW_SIDE {
            return Err(out_of_range(
                "badPixels",
                "coordinate outside raw side limit",
            ));
        }
    }
    Ok(())
}

fn validate_lens(lens: &LensParams) -> Result<(), PhotoError> {
    for &value in &lens.distortion {
        check_finite(value, "lens.distortion")?;
    }
    let [k1, k2, k3] = lens.distortion;
    check_range(k1, -0.5, 0.5, "lens.distortion")?;
    check_range(k2, -0.25, 0.25, "lens.distortion")?;
    check_range(k3, -0.25, 0.25, "lens.distortion")?;
    for step in 0..=32 {
        let r = step as f32 / 32.0;
        let r2 = r * r;
        let r3 = r * r2;
        let r5 = r3 * r2;
        let s = 1.0 + k1 * r2 + k2 * r2 * r2 + k3 * r2 * r2 * r2;
        let ds = 2.0 * k1 * r + 4.0 * k2 * r3 + 6.0 * k3 * r5;
        if s <= 0.05 || s + 2.0 * r * ds < 0.05 {
            return Err(out_of_range("lens.distortion", "radial map folds over"));
        }
    }
    check_range(lens.tca_red, -0.05, 0.05, "lens.tcaRed")?;
    check_range(lens.tca_blue, -0.05, 0.05, "lens.tcaBlue")?;

    for &value in &lens.vignette {
        check_range(value, -0.75, 1.5, "lens.vignette")?;
    }
    let [v1, v2, v3] = lens.vignette;
    let g = |t: f32| 1.0 + v1 * t + v2 * t * t + v3 * t * t * t;
    let mut samples = vec![0.0f32, 1.0];
    if v3 != 0.0 {
        let disc = 4.0 * v2 * v2 - 12.0 * v1 * v3;
        if disc >= 0.0 {
            let root = disc.sqrt();
            for t in [
                (-2.0 * v2 - root) / (6.0 * v3),
                (-2.0 * v2 + root) / (6.0 * v3),
            ] {
                if t > 0.0 && t < 1.0 {
                    samples.push(t);
                }
            }
        }
    } else if v2 != 0.0 {
        let t = -v1 / (2.0 * v2);
        if t > 0.0 && t < 1.0 {
            samples.push(t);
        }
    }
    for t in samples {
        let value = g(t);
        if !(0.25..=4.0).contains(&value) {
            return Err(out_of_range("lens.vignette", "gain outside [0.25, 4.0]"));
        }
    }
    Ok(())
}

fn validate_geometry(geometry: &GeometryParams) -> Result<(), PhotoError> {
    for &value in &geometry.crop {
        check_finite(value, "geometry.crop")?;
    }
    let [x, y, w, h] = geometry.crop;
    if x < 0.0 || y < 0.0 || w < 0.001 || h < 0.001 || x + w > 1.0 || y + h > 1.0 {
        return Err(out_of_range("geometry.crop", "crop outside [0, 1]"));
    }
    if !matches!(geometry.rotation_deg, 0 | 90 | 180 | 270) {
        return Err(out_of_range(
            "geometry.rotationDeg",
            "must be 0, 90, 180, or 270",
        ));
    }
    Ok(())
}

fn validate_tone(tone: &ToneParams) -> Result<(), PhotoError> {
    check_range(tone.exposure_ev, -4.0, 4.0, "tone.exposureEv")?;
    check_range(tone.contrast, -1.0, 1.0, "tone.contrast")?;
    check_range(tone.highlights, -1.0, 1.0, "tone.highlights")?;
    check_range(tone.shadows, -1.0, 1.0, "tone.shadows")?;
    Ok(())
}

fn validate_hsl(hsl: &HslParams) -> Result<(), PhotoError> {
    check_range(hsl.hue_shift_deg, -180.0, 180.0, "hsl.hueShiftDeg")?;
    check_range(hsl.saturation, -1.0, 1.0, "hsl.saturation")?;
    check_range(hsl.lightness, -1.0, 1.0, "hsl.lightness")?;
    Ok(())
}

fn validate_grading(grading: &GradingParams) -> Result<(), PhotoError> {
    check_array_range(&grading.shadows_tint, -1.0, 1.0, "grading.shadowsTint")?;
    check_array_range(
        &grading.highlights_tint,
        -1.0,
        1.0,
        "grading.highlightsTint",
    )?;
    check_range(grading.balance, -1.0, 1.0, "grading.balance")?;
    Ok(())
}

fn validate_mask(mask: &MaskSpec) -> Result<(), PhotoError> {
    const FIELD: &str = "local.mask";
    match mask {
        MaskSpec::Linear { x0, y0, x1, y1, .. } => {
            for &value in &[*x0, *y0, *x1, *y1] {
                check_range(value, 0.0, 1.0, FIELD)?;
            }
            let dx = *x1 - *x0;
            let dy = *y1 - *y0;
            if dx * dx + dy * dy < 1e-8 {
                return Err(out_of_range(FIELD, "linear endpoints coincide"));
            }
        }
        MaskSpec::Radial {
            cx,
            cy,
            rx,
            ry,
            feather,
            ..
        } => {
            check_range(*cx, 0.0, 1.0, FIELD)?;
            check_range(*cy, 0.0, 1.0, FIELD)?;
            check_range(*rx, 0.001, 1.0, FIELD)?;
            check_range(*ry, 0.001, 1.0, FIELD)?;
            check_range(*feather, 0.001, 1.0, FIELD)?;
        }
        MaskSpec::Brush {
            points,
            radius,
            feather,
            ..
        } => {
            if points.is_empty() || points.len() > MAX_BRUSH_POINTS {
                return Err(out_of_range(
                    FIELD,
                    format!("brush needs 1..={MAX_BRUSH_POINTS} points"),
                ));
            }
            for point in points {
                check_range(point[0], 0.0, 1.0, FIELD)?;
                check_range(point[1], 0.0, 1.0, FIELD)?;
            }
            check_range(*radius, 0.001, 0.5, FIELD)?;
            check_range(*feather, 0.001, 1.0, FIELD)?;
        }
    }
    Ok(())
}

fn validate_local(local: &[LocalAdjustment]) -> Result<(), PhotoError> {
    if local.len() > MAX_LOCAL_ADJUSTMENTS {
        return Err(out_of_range(
            "local",
            format!("more than {MAX_LOCAL_ADJUSTMENTS} adjustments"),
        ));
    }
    for adjustment in local {
        check_range(adjustment.exposure_ev, -4.0, 4.0, "local")?;
        check_range(adjustment.contrast, -1.0, 1.0, "local")?;
        check_range(adjustment.saturation, -1.0, 1.0, "local")?;
        validate_mask(&adjustment.mask)?;
    }
    Ok(())
}

pub fn validate_recipe(recipe: &Recipe) -> Result<(), PhotoError> {
    validate_white_balance(&recipe.white_balance)?;
    validate_bad_pixels(&recipe.bad_pixels)?;
    validate_lens(&recipe.lens)?;
    validate_geometry(&recipe.geometry)?;
    validate_tone(&recipe.tone)?;
    validate_hsl(&recipe.hsl)?;
    validate_grading(&recipe.grading)?;
    validate_local(&recipe.local)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE_RECIPE: &str = r#"{
  "version": 1,
  "hash": 0,
  "whiteBalance": { "mode": "asShot", "multipliers": [1.0, 1.0, 1.0] },
  "badPixels": [{ "x": 0, "y": 0 }],
  "lens": {
    "distortion": [0.08, -0.02, 0.0],
    "tcaRed": 0.002,
    "tcaBlue": -0.002,
    "vignette": [0.25, 0.1, 0.0]
  },
  "geometry": {
    "crop": [0.0, 0.0, 1.0, 1.0],
    "rotationDeg": 0,
    "flipH": false,
    "flipV": false,
    "orientation": "auto"
  },
  "tone": { "exposureEv": 0.5, "contrast": 0.2, "highlights": -0.3, "shadows": 0.25 },
  "hsl": { "hueShiftDeg": 0.0, "saturation": 0.1, "lightness": 0.0 },
  "grading": {
    "shadowsTint": [0.0, 0.05, 0.1],
    "highlightsTint": [0.1, 0.05, 0.0],
    "balance": 0.0
  },
  "local": [
    {
      "mask": { "kind": "radial", "cx": 0.5, "cy": 0.4, "rx": 0.25, "ry": 0.3, "feather": 0.5, "invert": false },
      "exposureEv": -0.7,
      "contrast": 0.0,
      "saturation": -0.2
    }
  ]
}"#;

    fn reseal(mut value: Value) -> Vec<u8> {
        {
            let object = value.as_object_mut().expect("object");
            let _ = object.remove("hash");
        }
        let hash = canonical_hash(&value);
        value
            .as_object_mut()
            .expect("object")
            .insert("hash".to_owned(), Value::from(hash));
        serde_json::to_vec(&value).expect("serialize")
    }

    fn radial_mask() -> MaskSpec {
        MaskSpec::Radial {
            cx: 0.5,
            cy: 0.5,
            rx: 0.25,
            ry: 0.25,
            feather: 0.5,
            invert: false,
        }
    }

    fn valid_local() -> LocalAdjustment {
        LocalAdjustment {
            mask: radial_mask(),
            exposure_ev: 0.0,
            contrast: 0.0,
            saturation: 0.0,
        }
    }

    fn assert_invalid(recipe: &Recipe, field: &'static str) {
        match validate_recipe(recipe) {
            Err(PhotoError::RecipeInvalid { field: got, .. }) => assert_eq!(got, field),
            other => panic!("expected RecipeInvalid for {field}, got {other:?}"),
        }
    }

    fn with(edit: impl FnOnce(&mut Recipe)) -> Recipe {
        let mut recipe = Recipe::default();
        edit(&mut recipe);
        recipe
    }

    #[test]
    fn default_recipe_round_trips_and_hash_is_stable() {
        let recipe = Recipe::default();
        let bytes = encode_recipe(&recipe).expect("encode");
        let parsed = parse_recipe(&bytes).expect("parse");
        assert_eq!(
            parsed,
            Recipe {
                hash: parsed.hash,
                ..recipe.clone()
            }
        );
        assert_eq!(parsed.hash, recipe_hash(&recipe).expect("hash"));
        let second = encode_recipe(&parsed).expect("re-encode");
        assert_eq!(bytes, second);
    }

    #[test]
    fn hash_is_key_order_and_whitespace_independent_but_content_sensitive() {
        let original: Value = serde_json::from_str(EXAMPLE_RECIPE).expect("json");
        let sealed = reseal(original);
        let parsed = parse_recipe(&sealed).expect("valid example");
        assert_eq!(parsed.tone.exposure_ev, 0.5);

        let reordered = r#"{"local":[],"tone":{"shadows":0.0,"highlights":0.0,"contrast":0.0,"exposureEv":0.0},"version":1,"hash":0}"#;
        let value: Value = serde_json::from_str(reordered).expect("json");
        let sealed_reordered = reseal(value);
        let parsed_reordered = parse_recipe(&sealed_reordered).expect("reordered");
        assert_eq!(
            parsed_reordered,
            Recipe {
                hash: parsed_reordered.hash,
                ..Recipe::default()
            }
        );

        let mut stale: Value = serde_json::from_slice(&sealed).expect("json");
        stale["tone"]["exposureEv"] = Value::from(0.75);
        match parse_recipe(&serde_json::to_vec(&stale).expect("bytes")) {
            Err(PhotoError::RecipeHashMismatch { stored, computed }) => {
                assert_eq!(stored, parsed.hash);
                assert_ne!(computed, stored);
            }
            other => panic!("expected hash mismatch, got {other:?}"),
        }
    }

    #[test]
    fn unknown_keys_are_ignored_but_hashed() {
        let mut value: Value = serde_json::from_str(EXAMPLE_RECIPE).expect("json");
        value["futureKey"] = Value::from(1);
        let sealed = reseal(value.clone());
        let parsed = parse_recipe(&sealed).expect("unknown key accepted");
        assert_eq!(parsed.tone.exposure_ev, 0.5);

        let reencoded = encode_recipe(&parsed).expect("re-encode");
        let canonical = parse_recipe(&reencoded).expect("canonical parses");
        assert_ne!(canonical.hash, parsed.hash);

        let mut stale = value;
        stale["hash"] = Value::from(123u64);
        assert!(matches!(
            parse_recipe(&serde_json::to_vec(&stale).expect("bytes")),
            Err(PhotoError::RecipeHashMismatch { .. })
        ));
    }

    #[test]
    fn oversized_and_missing_envelope_rejected() {
        let huge = vec![b' '; RECIPE_MAX_BYTES + 1];
        assert_eq!(
            parse_recipe(&huge),
            Err(PhotoError::RecipeTooLarge {
                bytes: RECIPE_MAX_BYTES + 1,
                limit: RECIPE_MAX_BYTES
            })
        );
        assert!(matches!(
            parse_recipe(br#"{"hash": 1}"#),
            Err(PhotoError::RecipeSyntax(message)) if message == "missing version"
        ));
        let mut value: Value = serde_json::from_str(r#"{"version": 1, "hash": 0}"#).expect("json");
        value["version"] = Value::from(2);
        let body = reseal(value);
        assert_eq!(
            parse_recipe(&body),
            Err(PhotoError::RecipeVersion { found: 2 })
        );
    }

    #[test]
    fn range_rules_reject_with_typed_field() {
        let recipe = with(|r| {
            r.white_balance.mode = WhiteBalanceMode::Custom;
            r.white_balance.multipliers = [0.01, 1.0, 1.0];
        });
        assert_invalid(&recipe, "whiteBalance.multipliers");

        let recipe = with(|r| {
            r.bad_pixels = vec![BadPixel {
                x: MAX_RAW_SIDE,
                y: 0,
            }];
        });
        assert_invalid(&recipe, "badPixels");
        let mut recipe = with(|r| {
            r.bad_pixels = vec![BadPixel { x: 0, y: 0 }; MAX_BAD_PIXELS + 1];
        });
        assert_invalid(&recipe, "badPixels");

        let mut recipe = with(|r| r.lens.distortion = [0.6, 0.0, 0.0]);
        assert_invalid(&recipe, "lens.distortion");
        recipe.lens.distortion = [-0.5, 0.25, -0.25];
        assert_invalid(&recipe, "lens.distortion");
        recipe.lens.distortion = [0.0; 3];
        recipe.lens.tca_red = 0.06;
        assert_invalid(&recipe, "lens.tcaRed");
        recipe.lens.tca_red = 0.0;
        recipe.lens.tca_blue = -0.06;
        assert_invalid(&recipe, "lens.tcaBlue");
        recipe.lens.tca_blue = 0.0;
        recipe.lens.vignette = [2.0, 0.0, 0.0];
        assert_invalid(&recipe, "lens.vignette");
        recipe.lens.vignette = [-0.75, -1.0, 0.0];
        assert_invalid(&recipe, "lens.vignette");

        let mut recipe = with(|r| r.geometry.crop = [-0.1, 0.0, 1.0, 1.0]);
        assert_invalid(&recipe, "geometry.crop");
        recipe.geometry.crop = [0.0, 0.0, 0.0005, 1.0];
        assert_invalid(&recipe, "geometry.crop");
        recipe.geometry.crop = [0.6, 0.0, 0.5, 1.0];
        assert_invalid(&recipe, "geometry.crop");
        recipe.geometry.crop = [0.0, 0.0, 1.0, 1.0];
        recipe.geometry.rotation_deg = 45;
        assert_invalid(&recipe, "geometry.rotationDeg");

        let mut recipe = with(|r| r.tone.exposure_ev = 5.0);
        assert_invalid(&recipe, "tone.exposureEv");
        recipe.tone.exposure_ev = 0.0;
        recipe.tone.contrast = 1.5;
        assert_invalid(&recipe, "tone.contrast");
        recipe.tone.contrast = 0.0;
        recipe.tone.highlights = -1.5;
        assert_invalid(&recipe, "tone.highlights");
        recipe.tone.highlights = 0.0;
        recipe.tone.shadows = 1.1;
        assert_invalid(&recipe, "tone.shadows");
        recipe.tone.shadows = f32::NAN;
        match validate_recipe(&recipe) {
            Err(PhotoError::RecipeInvalid { field, reason }) => {
                assert_eq!(field, "tone.shadows");
                assert_eq!(reason, "non-finite");
            }
            other => panic!("expected non-finite, got {other:?}"),
        }

        let mut recipe = with(|r| r.hsl.hue_shift_deg = 181.0);
        assert_invalid(&recipe, "hsl.hueShiftDeg");
        recipe.hsl.hue_shift_deg = 0.0;
        recipe.hsl.saturation = 1.1;
        assert_invalid(&recipe, "hsl.saturation");
        recipe.hsl.saturation = 0.0;
        recipe.hsl.lightness = -1.1;
        assert_invalid(&recipe, "hsl.lightness");

        let mut recipe = with(|r| r.grading.shadows_tint = [1.1, 0.0, 0.0]);
        assert_invalid(&recipe, "grading.shadowsTint");
        recipe.grading.shadows_tint = [0.0; 3];
        recipe.grading.highlights_tint = [0.0, 0.0, -1.1];
        assert_invalid(&recipe, "grading.highlightsTint");
        recipe.grading.highlights_tint = [0.0; 3];
        recipe.grading.balance = 1.2;
        assert_invalid(&recipe, "grading.balance");

        let mut recipe = with(|r| r.local = vec![valid_local(); MAX_LOCAL_ADJUSTMENTS + 1]);
        assert_invalid(&recipe, "local");
        recipe.local = vec![valid_local()];
        recipe.local[0].exposure_ev = 5.0;
        assert_invalid(&recipe, "local");
        recipe.local[0].exposure_ev = 0.0;
        recipe.local[0].contrast = 2.0;
        assert_invalid(&recipe, "local");
        recipe.local[0].contrast = 0.0;
        recipe.local[0].saturation = -2.0;
        assert_invalid(&recipe, "local");

        recipe.local = vec![LocalAdjustment {
            mask: MaskSpec::Linear {
                x0: 0.0,
                y0: 0.0,
                x1: 1.5,
                y1: 1.0,
                invert: false,
            },
            exposure_ev: 0.0,
            contrast: 0.0,
            saturation: 0.0,
        }];
        assert_invalid(&recipe, "local.mask");
        recipe.local[0].mask = MaskSpec::Linear {
            x0: 0.3,
            y0: 0.3,
            x1: 0.3,
            y1: 0.3,
            invert: false,
        };
        assert_invalid(&recipe, "local.mask");
        recipe.local[0].mask = MaskSpec::Radial {
            cx: 0.5,
            cy: 0.5,
            rx: 0.0005,
            ry: 0.25,
            feather: 0.5,
            invert: false,
        };
        assert_invalid(&recipe, "local.mask");
        recipe.local[0].mask = MaskSpec::Brush {
            points: Vec::new(),
            radius: 0.1,
            feather: 0.5,
            invert: false,
        };
        assert_invalid(&recipe, "local.mask");
        recipe.local[0].mask = MaskSpec::Brush {
            points: vec![[0.5, 0.5]; MAX_BRUSH_POINTS + 1],
            radius: 0.1,
            feather: 0.5,
            invert: false,
        };
        assert_invalid(&recipe, "local.mask");
        recipe.local[0].mask = MaskSpec::Brush {
            points: vec![[0.5, 0.5]],
            radius: 0.6,
            feather: 0.5,
            invert: false,
        };
        assert_invalid(&recipe, "local.mask");
    }

    #[test]
    fn example_recipe_in_docs_validates() {
        let value: Value = serde_json::from_str(EXAMPLE_RECIPE).expect("json");
        let sealed = reseal(value);
        let parsed = parse_recipe(&sealed).expect("example validates");
        assert_eq!(parsed.tone.exposure_ev, 0.5);
        assert_eq!(parsed.lens.distortion, [0.08, -0.02, 0.0]);
        assert_eq!(parsed.local.len(), 1);
        assert_eq!(parsed.bad_pixels, vec![BadPixel { x: 0, y: 0 }]);
    }
}
