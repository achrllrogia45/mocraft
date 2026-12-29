//! Raw photo development: validated recipes, calibrated Bayer demosaic, tone
//! mapping, and bounded-memory tile development into an RGBA surface.
//!
//! The output surface is opaque sRGB (`Color::rgb`). All limits are explicit
//! constants and every failure is a typed [`PhotoError`].

pub mod color;
pub mod develop;
pub mod error;
pub mod raw;
pub mod recipe;
pub mod stages;
pub mod tile;

pub use develop::{
    Cancellation, DevelopOptions, DevelopOutput, DevelopProgress, STAGE_COUNT, develop,
};
pub use error::PhotoError;
pub use raw::{
    BayerPattern, CfaColor, ColorFilter, DngSource, MAX_RAW_FILE_BYTES, MAX_RAW_PIXELS,
    MAX_RAW_SIDE, RawMetadata, RawSource, SyntheticRaw, XTRANS_PATTERN,
};
pub use recipe::{
    BadPixel, GeometryParams, GradingParams, HslParams, LensParams, LocalAdjustment,
    MAX_BAD_PIXELS, MAX_BRUSH_POINTS, MAX_LOCAL_ADJUSTMENTS, MaskSpec, OrientationMode,
    RECIPE_MAX_BYTES, RECIPE_VERSION, Recipe, ToneParams, WhiteBalance, WhiteBalanceMode,
    encode_recipe, parse_recipe, recipe_hash, validate_recipe,
};
pub use stages::StageId;
pub use tile::{
    BBOX_GRID, DEFAULT_MEMORY_BUDGET_BYTES, DEFAULT_TILE_SIZE, DEMOSAIC_HALO_BAYER,
    DEMOSAIC_HALO_XTRANS, MAX_OUTPUT_PIXELS, MAX_TILE_SIZE, MIN_TILE_SIZE, SAMPLE_HALO, TilePlan,
    plan_tiles,
};
