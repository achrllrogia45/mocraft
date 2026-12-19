//! Persisted user settings and their trusted host commands.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{Manager, command};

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
        }
    }
}

fn settings_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_config_dir()
        .map(|dir| dir.join("settings.json"))
        .map_err(|e| format!("cannot resolve config directory: {e}"))
}

/// Writes via a temp file in the same directory then renames, so a crash cannot
/// leave a half-written settings file.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| "no settings directory".to_string())?;
    fs::create_dir_all(dir).map_err(|e| format!("cannot create config directory: {e}"))?;
    static NEXT_TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = dir.join(format!(
        "settings.json.tmp.{}.{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    {
        let mut file =
            fs::File::create(&tmp).map_err(|e| format!("cannot create temp settings file: {e}"))?;
        file.write_all(bytes)
            .and_then(|()| file.flush())
            .map_err(|e| format!("cannot write temp settings file: {e}"))?;
    }
    fs::rename(&tmp, path).map_err(|e| format!("cannot commit settings file: {e}"))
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
    write_atomic(&path, &bytes)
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
        let round = serde_json::to_value(&parsed).unwrap();
        assert_eq!(round["title"], "Sketch");
        assert_eq!(round["windowWidth"], 1024);
        assert_eq!(round["windowHeight"], 768);
        assert!(round.get("futureKey").is_none());
    }
}
