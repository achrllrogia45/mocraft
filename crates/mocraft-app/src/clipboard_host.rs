//! Host clipboard bridge: PNG-first read/write via the official Tauri plugin.
//!
//! `tauri-plugin-clipboard-manager` uses `arboard` with `wayland-data-control`,
//! covering X11 and Wayland on Linux without extra system packages. Its
//! `read_image`/`write_image` commands need explicit capability permissions.
//!
//! shortcut: host clipboard round trips need a display server and cannot be
//! exercised in headless CI; the format and pixel logic is tested without a host.

use tauri::image::Image;
use tauri_plugin_clipboard_manager::{ClipboardExt, Error as ClipboardError};

use crate::clipboard;
use crate::engine::{EngineState, Frame};

/// Copy the selected or full composited image to the OS clipboard as PNG bytes.
pub fn copy_to_clipboard(state: &EngineState, app: &tauri::AppHandle) -> Result<Vec<u8>, String> {
    let (width, height, rgba) = state.0.lock().map_err(|e| e.to_string())?.copy_image()?;
    let png = clipboard::encode_image(width, height, &rgba)?;
    app.clipboard()
        .write_image(&Image::new(&png, width, height))
        .map_err(|error| format!("clipboard write failed: {error}"))?;
    Ok(png)
}

/// Read an image from the OS clipboard and paste it as a new layer.
///
/// PNG bytes are preferred on write; reads accept whatever image format the
/// host clipboard exposes as RGBA8, or explicit raw RGBA via [`paste_rgba`].
/// A non-image clipboard reports a clear error without changing the document.
pub fn paste_from_clipboard(state: &EngineState, app: &tauri::AppHandle) -> Result<Frame, String> {
    let image = app.clipboard().read_image().map_err(|error| match error {
        ClipboardError::Clipboard(message)
            if message.contains("not available in the requested format") =>
        {
            "clipboard has no image".to_owned()
        }
        other => format!("clipboard read failed: {other}"),
    })?;
    let (width, height) = (image.width(), image.height());
    let rgba = image.rgba();
    clipboard::validate_image(width, height, rgba)?;
    let mut session = state.0.lock().map_err(|e| e.to_string())?;
    session.paste_image(width, height, rgba)
}

/// Paste explicit PNG or raw RGBA8 clipboard data after format negotiation.
pub fn paste_bytes(state: &EngineState, bytes: &[u8]) -> Result<Frame, String> {
    let (width, height, rgba) = clipboard::decode_image(bytes)?;
    paste_rgba(state, width, height, &rgba)
}

/// Paste explicit raw RGBA8 clipboard data after validation.
pub fn paste_rgba(
    state: &EngineState,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<Frame, String> {
    let mut session = state.0.lock().map_err(|e| e.to_string())?;
    session.paste_image(width, height, rgba)
}
