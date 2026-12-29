//! Typed errors for raw inspection, recipe handling, and development.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhotoError {
    RecipeTooLarge { bytes: usize, limit: usize },
    RecipeSyntax(String),
    RecipeVersion { found: u64 },
    RecipeHashMismatch { stored: u64, computed: u64 },
    RecipeInvalid { field: &'static str, reason: String },
    RawUnsupported(String),
    RawMalformed(String),
    RawTruncated,
    RawTooLarge { what: &'static str, limit: u64 },
    Cancelled,
    MemoryBudget { required: usize, budget: usize },
    OutputTooLarge { width: u32, height: u32, limit: u64 },
}

impl fmt::Display for PhotoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RecipeTooLarge { bytes, limit } => {
                write!(f, "recipe is {bytes} bytes, limit is {limit}")
            }
            Self::RecipeSyntax(message) => write!(f, "recipe syntax error: {message}"),
            Self::RecipeVersion { found } => write!(f, "unsupported recipe version {found}"),
            Self::RecipeHashMismatch { stored, computed } => {
                write!(
                    f,
                    "recipe hash mismatch: stored {stored}, computed {computed}"
                )
            }
            Self::RecipeInvalid { field, reason } => {
                write!(f, "invalid recipe field {field}: {reason}")
            }
            Self::RawUnsupported(message) => write!(f, "unsupported raw: {message}"),
            Self::RawMalformed(message) => write!(f, "malformed raw: {message}"),
            Self::RawTruncated => f.write_str("raw data is truncated"),
            Self::RawTooLarge { what, limit } => {
                write!(f, "{what} exceeds limit {limit}")
            }
            Self::Cancelled => f.write_str("develop cancelled"),
            Self::MemoryBudget { required, budget } => {
                write!(f, "develop needs {required} bytes, budget is {budget}")
            }
            Self::OutputTooLarge {
                width,
                height,
                limit,
            } => write!(f, "output {width}x{height} exceeds limit {limit}"),
        }
    }
}

impl std::error::Error for PhotoError {}
