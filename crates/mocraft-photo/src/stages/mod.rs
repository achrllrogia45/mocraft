//! Develop stages in pipeline order.
//!
//! Lane 16a ships calibration, Bayer demosaic, and tone/HSL/grading; lens,
//! geometry, and local stages are identity or deferred to later lanes.

pub mod calibrate;
pub mod demosaic;
pub mod tone;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageId {
    Calibrate = 0,
    Demosaic = 1,
    Lens = 2,
    Geometry = 3,
    Tone = 4,
    Local = 5,
}

pub const STAGE_COUNT: u32 = 6;
