//! Clean-room image codecs, PSD import, and chunked container primitives.

pub mod abr;
pub mod color;
pub mod container;
pub mod jpeg_image;
pub mod png_image;
pub mod print;
pub mod psd_export;
pub mod psd_image;
pub mod tiff_image;

use std::fmt;

/// Errors from decoding, encoding, or container parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IoError {
    /// Image dimensions are zero or exceed the pixel budget.
    InvalidDimensions(u32, u32),
    /// Malformed or unsupported image data.
    InvalidImage(String),
    /// The image uses a colorspace this decoder cannot convert reliably.
    UnsupportedColorSpace(String),
    /// A container chunk or file exceeds its configured bound.
    TooLarge { what: &'static str, limit: usize },
    /// Truncated input or trailing bytes where none are allowed.
    Truncated,
    /// A version, checksum, or magic value did not match.
    BadHeader,
    /// A chunk checksum did not match its payload.
    BadChecksum,
    /// An ICC profile could not be parsed or used for a transform.
    InvalidProfile(String),
    /// A profile file could not be read.
    Io(String),
}

impl fmt::Display for IoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions(w, h) => write!(f, "invalid image dimensions {w}x{h}"),
            Self::InvalidImage(msg) => write!(f, "invalid image: {msg}"),
            Self::UnsupportedColorSpace(name) => {
                write!(
                    f,
                    "unsupported JPEG colorspace {name}; convert the image to RGB first"
                )
            }
            Self::TooLarge { what, limit } => write!(f, "{what} exceeds limit {limit}"),
            Self::Truncated => f.write_str("truncated input"),
            Self::BadHeader => f.write_str("invalid file header"),
            Self::BadChecksum => f.write_str("checksum mismatch"),
            Self::InvalidProfile(msg) => write!(f, "invalid ICC profile: {msg}"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for IoError {}
