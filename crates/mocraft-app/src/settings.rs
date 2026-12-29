//! Persisted user settings and their trusted host commands.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tauri::{Manager, command};

use crate::engine::GraphicsMode;

/// Unknown JSON keys are ignored on load (serde's default behavior).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(rename = "title")]
    pub last_document_title: String,
    #[serde(rename = "size")]
    pub brush_size: f64,
    #[serde(rename = "opacity")]
    pub opacity: f64,
    pub color: String,
    pub tool: String,
    #[serde(rename = "windowWidth")]
    pub window_width: u32,
    #[serde(rename = "windowHeight")]
    pub window_height: u32,
    /// Older settings files omit this field and load as `auto`.
    #[serde(default)]
    pub graphics: GraphicsMode,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            last_document_title: String::new(),
            brush_size: 8.0,
            opacity: 1.0,
            color: "#22201e".into(),
            tool: "brush".into(),
            window_width: 1280,
            window_height: 800,
            graphics: GraphicsMode::Auto,
        }
    }
}

fn settings_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_config_dir()
        .map(|dir| dir.join("settings.json"))
        .map_err(|e| format!("cannot resolve config directory: {e}"))
}

#[command]
pub fn get_settings(app: tauri::AppHandle) -> Result<Settings, String> {
    let path = settings_path(&app)?;
    match fs::read(&path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(format!("cannot read settings: {e}")),
    }
}

#[command]
pub fn set_settings(app: tauri::AppHandle, settings: Settings) -> Result<(), String> {
    let path = settings_path(&app)?;
    let bytes = serde_json::to_vec_pretty(&settings)
        .map_err(|e| format!("cannot serialize settings: {e}"))?;
    crate::persist::write_atomic(&path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_ignores_unknown_keys_and_uses_client_field_names() {
        let json = r##"{"title":"Sketch","size":12,"opacity":0.6,"color":"#22201e","tool":"eraser","windowWidth":1024,"windowHeight":768,"futureKey":true}"##;
        let parsed: Settings = serde_json::from_slice(json.as_bytes()).unwrap();
        assert_eq!(parsed.last_document_title, "Sketch");
        assert_eq!(parsed.brush_size, 12.0);
        assert_eq!(parsed.opacity, 0.6);
        assert_eq!(parsed.tool, "eraser");
        assert_eq!(parsed.window_width, 1024);
        assert_eq!(parsed.window_height, 768);
        assert_eq!(parsed.graphics, GraphicsMode::Auto);
        let round = serde_json::to_value(&parsed).unwrap();
        assert_eq!(round["title"], "Sketch");
        assert_eq!(round["windowWidth"], 1024);
        assert_eq!(round["windowHeight"], 768);
        assert_eq!(round["graphics"], "auto");
        assert!(round.get("futureKey").is_none());

        let mut software = parsed;
        software.graphics = GraphicsMode::Software;
        let bytes = serde_json::to_vec(&software).unwrap();
        let back: Settings = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(back.graphics, GraphicsMode::Software);
    }
}
