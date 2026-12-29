//! Persisted user settings and their trusted host commands.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tauri::{Manager, command};

use crate::engine::GraphicsMode;

/// Interface locales shipped with the app; the first entry is the fallback.
pub const SUPPORTED_LANGUAGES: [&str; 2] = ["en", "es"];
const DEFAULT_BACKGROUND: &str = "#f6f2e9";
const DEFAULT_BRUSH_SIZE: f64 = 8.0;
const MIN_BRUSH_SIZE: f64 = 1.0;
const MAX_BRUSH_SIZE: f64 = 64.0;
const MIN_OPACITY: f64 = 0.05;
const MAX_OPACITY: f64 = 1.0;
const MAX_SOFTNESS: f64 = 1.0;
const MIN_UI_SCALE: f64 = 0.75;
const MAX_UI_SCALE: f64 = 2.0;
const MAX_SHORTCUT_KEY_LEN: usize = 64;
const MAX_SHORTCUT_COMBO_LEN: usize = 32;

fn is_hex_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

fn clamp_finite(value: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CanvasPreferences {
    /// Default canvas background as `#rrggbb`.
    pub background: String,
}

impl Default for CanvasPreferences {
    fn default() -> Self {
        Self {
            background: DEFAULT_BACKGROUND.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BrushPreferences {
    pub size: f64,
    pub opacity: f64,
    pub softness: f64,
}

impl Default for BrushPreferences {
    fn default() -> Self {
        Self {
            size: DEFAULT_BRUSH_SIZE,
            opacity: 1.0,
            softness: 0.0,
        }
    }
}

/// User preferences block. Missing fields fall back to defaults; invalid values
/// are sanitized on load and before saving.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Preferences {
    pub canvas: CanvasPreferences,
    pub graphics: GraphicsMode,
    pub brush: BrushPreferences,
    /// Shortcut action id -> key combination, e.g. `"edit.undo": "Mod+Shift+U"`.
    pub shortcuts: BTreeMap<String, String>,
    /// Locale code from `SUPPORTED_LANGUAGES`.
    pub language: String,
    /// False until the first-launch language picker has been answered.
    pub language_chosen: bool,
    /// Interface zoom factor.
    pub ui_scale: f64,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            canvas: CanvasPreferences::default(),
            graphics: GraphicsMode::Auto,
            brush: BrushPreferences::default(),
            shortcuts: BTreeMap::new(),
            language: "en".into(),
            language_chosen: false,
            ui_scale: 1.0,
        }
    }
}

impl Preferences {
    pub fn sanitized(mut self) -> Self {
        if is_hex_color(&self.canvas.background) {
            self.canvas.background = self.canvas.background.to_ascii_lowercase();
        } else {
            self.canvas.background = DEFAULT_BACKGROUND.into();
        }
        self.brush.size = clamp_finite(
            self.brush.size,
            MIN_BRUSH_SIZE,
            MAX_BRUSH_SIZE,
            DEFAULT_BRUSH_SIZE,
        );
        self.brush.opacity = clamp_finite(self.brush.opacity, MIN_OPACITY, MAX_OPACITY, 1.0);
        self.brush.softness = clamp_finite(self.brush.softness, 0.0, MAX_SOFTNESS, 0.0);
        self.shortcuts = self
            .shortcuts
            .into_iter()
            .map(|(key, combo)| (key.trim().to_string(), combo.trim().to_string()))
            .filter(|(key, combo)| {
                !key.is_empty()
                    && !combo.is_empty()
                    && key.len() <= MAX_SHORTCUT_KEY_LEN
                    && combo.len() <= MAX_SHORTCUT_COMBO_LEN
            })
            .collect();
        let language = self.language.trim().to_ascii_lowercase();
        self.language = if SUPPORTED_LANGUAGES.contains(&language.as_str()) {
            language
        } else {
            "en".into()
        };
        self.ui_scale = clamp_finite(self.ui_scale, MIN_UI_SCALE, MAX_UI_SCALE, 1.0);
        self
    }
}

/// Unknown JSON keys are ignored on load (serde's default behavior); missing
/// fields fall back to defaults through the container-level `default`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
    #[serde(default)]
    pub preferences: Preferences,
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
            preferences: Preferences::default(),
        }
    }
}

impl Settings {
    /// Parse stored bytes tolerantly: malformed JSON and invalid values fall back
    /// instead of failing the load.
    pub fn from_json(bytes: &[u8]) -> Self {
        serde_json::from_slice::<Settings>(bytes)
            .unwrap_or_default()
            .sanitized()
    }

    pub fn sanitized(mut self) -> Self {
        // Legacy files only have the top-level `graphics` field; either field
        // requesting software wins until both are written in sync.
        if self.graphics == GraphicsMode::Software
            || self.preferences.graphics == GraphicsMode::Software
        {
            self.preferences.graphics = GraphicsMode::Software;
        }
        self.graphics = self.preferences.graphics;
        self.preferences = self.preferences.sanitized();
        self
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
        Ok(bytes) => Ok(Settings::from_json(&bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(format!("cannot read settings: {e}")),
    }
}

#[command]
pub fn set_settings(app: tauri::AppHandle, settings: Settings) -> Result<(), String> {
    let path = settings_path(&app)?;
    let settings = settings.sanitized();
    let bytes = serde_json::to_vec_pretty(&settings)
        .map_err(|e| format!("cannot serialize settings: {e}"))?;
    crate::persist::write_atomic(&path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_cover_legacy_fields_and_preferences() {
        let settings = Settings::default();
        assert_eq!(settings.brush_size, 8.0);
        assert_eq!(settings.graphics, GraphicsMode::Auto);
        let prefs = &settings.preferences;
        assert_eq!(prefs.canvas.background, "#f6f2e9");
        assert_eq!(prefs.graphics, GraphicsMode::Auto);
        assert_eq!(prefs.brush, BrushPreferences::default());
        assert!(prefs.shortcuts.is_empty());
        assert_eq!(prefs.language, "en");
        assert!(!prefs.language_chosen);
        assert_eq!(prefs.ui_scale, 1.0);
    }

    #[test]
    fn load_ignores_unknown_keys_and_uses_client_field_names() {
        let json = r##"{"title":"Sketch","size":12,"opacity":0.6,"color":"#22201e","tool":"eraser","windowWidth":1024,"windowHeight":768,"futureKey":true,"preferences":{"language":"es","languageChosen":true,"uiScale":1.25,"futurePref":1}}"##;
        let parsed = Settings::from_json(json.as_bytes());
        assert_eq!(parsed.last_document_title, "Sketch");
        assert_eq!(parsed.brush_size, 12.0);
        assert_eq!(parsed.opacity, 0.6);
        assert_eq!(parsed.tool, "eraser");
        assert_eq!(parsed.window_width, 1024);
        assert_eq!(parsed.window_height, 768);
        assert_eq!(parsed.graphics, GraphicsMode::Auto);
        assert_eq!(parsed.preferences.language, "es");
        assert!(parsed.preferences.language_chosen);
        assert_eq!(parsed.preferences.ui_scale, 1.25);
        let round = serde_json::to_value(&parsed).unwrap();
        assert_eq!(round["title"], "Sketch");
        assert_eq!(round["windowWidth"], 1024);
        assert_eq!(round["graphics"], "auto");
        assert!(round["preferences"]["languageChosen"].as_bool().unwrap());
        assert_eq!(round["preferences"]["uiScale"], 1.25);
        assert!(round.get("futureKey").is_none());
        assert!(round["preferences"].get("futurePref").is_none());
    }

    #[test]
    fn preferences_round_trip() {
        let settings = Settings {
            graphics: GraphicsMode::Software,
            preferences: Preferences {
                canvas: CanvasPreferences {
                    background: "#102030".into(),
                },
                graphics: GraphicsMode::Software,
                brush: BrushPreferences {
                    size: 24.0,
                    opacity: 0.5,
                    softness: 0.3,
                },
                shortcuts: BTreeMap::from([("edit.undo".into(), "Mod+Shift+U".into())]),
                language: "es".into(),
                language_chosen: true,
                ui_scale: 1.25,
            },
            ..Settings::default()
        };
        let bytes = serde_json::to_vec(&settings).unwrap();
        let back = Settings::from_json(&bytes);
        assert_eq!(back, settings);
        assert_eq!(back.preferences.shortcuts["edit.undo"], "Mod+Shift+U");
        assert_eq!(back.graphics, GraphicsMode::Software);
    }

    #[test]
    fn invalid_values_are_sanitized_or_clamped() {
        let json = r##"{"preferences":{"canvas":{"background":"red"},"brush":{"size":999,"opacity":-2,"softness":7},"language":"xx","languageChosen":true,"uiScale":10,"shortcuts":{" ":"Mod+Z","edit.undo":"","edit.redo":"Mod+Y"}}}"##;
        let parsed = Settings::from_json(json.as_bytes());
        let prefs = parsed.preferences;
        assert_eq!(prefs.canvas.background, "#f6f2e9");
        assert_eq!(prefs.brush.size, 64.0);
        assert_eq!(prefs.brush.opacity, 0.05);
        assert_eq!(prefs.brush.softness, 1.0);
        assert_eq!(prefs.language, "en");
        assert_eq!(prefs.ui_scale, 2.0);
        assert_eq!(prefs.shortcuts.len(), 1);
        assert_eq!(prefs.shortcuts["edit.redo"], "Mod+Y");

        let non_finite = Preferences {
            brush: BrushPreferences {
                size: f64::NAN,
                opacity: f64::INFINITY,
                softness: f64::NEG_INFINITY,
            },
            ui_scale: f64::NAN,
            canvas: CanvasPreferences {
                background: "#ABCDEF".into(),
            },
            language: "ES".into(),
            ..Preferences::default()
        };
        let clean = non_finite.sanitized();
        assert_eq!(clean.brush.size, DEFAULT_BRUSH_SIZE);
        assert_eq!(clean.brush.opacity, 1.0);
        assert_eq!(clean.brush.softness, 0.0);
        assert_eq!(clean.ui_scale, 1.0);
        assert_eq!(clean.canvas.background, "#abcdef");
        assert_eq!(clean.language, "es");
    }

    #[test]
    fn malformed_json_and_missing_preferences_fall_back_to_defaults() {
        assert_eq!(Settings::from_json(b"{not json"), Settings::default());
        let legacy = Settings::from_json(br##"{"title":"Old","graphics":"software"}"##);
        assert_eq!(legacy.last_document_title, "Old");
        assert_eq!(legacy.graphics, GraphicsMode::Software);
        assert_eq!(legacy.preferences.graphics, GraphicsMode::Software);
        assert_eq!(legacy.preferences.brush, BrushPreferences::default());
        assert_eq!(legacy.preferences.language, "en");
        assert!(!legacy.preferences.language_chosen);
    }

    #[test]
    fn preferences_graphics_wins_when_top_level_is_default() {
        let json = r##"{"preferences":{"graphics":"software"}}"##;
        let parsed = Settings::from_json(json.as_bytes());
        assert_eq!(parsed.graphics, GraphicsMode::Software);
        assert_eq!(parsed.preferences.graphics, GraphicsMode::Software);
    }
}
