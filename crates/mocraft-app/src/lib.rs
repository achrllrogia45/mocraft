mod engine;
mod host;
mod settings;

use crate::engine::{
    BrushInput, DEFAULT_HEIGHT, DEFAULT_WIDTH, DocumentInfo, EngineState, Frame, HistoryFrame,
    MAX_DIMENSION, StrokePointInput,
};

#[tauri::command]
fn new_document(
    state: tauri::State<'_, EngineState>,
    width: u32,
    height: u32,
    title: String,
) -> Result<DocumentInfo, String> {
    let width = if width == 0 { DEFAULT_WIDTH } else { width };
    let height = if height == 0 { DEFAULT_HEIGHT } else { height };
    let mut session = state.0.lock().map_err(|e| e.to_string())?;
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(format!("document dimension exceeds {MAX_DIMENSION}"));
    }
    *session = engine::EngineSession::new(width, height, &title);
    Ok(session.info())
}

#[tauri::command]
fn apply_stroke(
    state: tauri::State<'_, EngineState>,
    points: Vec<StrokePointInput>,
    brush: BrushInput,
) -> Result<Frame, String> {
    state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .apply_stroke(points, brush)
}

#[tauri::command]
fn undo(state: tauri::State<'_, EngineState>) -> Result<HistoryFrame, String> {
    let mut session = state.0.lock().map_err(|e| e.to_string())?;
    Ok(session.undo())
}

#[tauri::command]
fn redo(state: tauri::State<'_, EngineState>) -> Result<HistoryFrame, String> {
    let mut session = state.0.lock().map_err(|e| e.to_string())?;
    Ok(session.redo())
}

#[tauri::command]
fn clear_active_layer(state: tauri::State<'_, EngineState>) -> Result<Frame, String> {
    let mut session = state.0.lock().map_err(|e| e.to_string())?;
    Ok(session.clear_active_layer())
}

#[tauri::command]
fn export_png(state: tauri::State<'_, EngineState>) -> Result<Vec<u8>, String> {
    state.0.lock().map_err(|e| e.to_string())?.export_png()
}

pub fn run() {
    let engine = EngineState(std::sync::Mutex::new(engine::EngineSession::new(
        DEFAULT_WIDTH,
        DEFAULT_HEIGHT,
        "Untitled painting",
    )));
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(engine)
        .manage(host::PickedPaths::default())
        .invoke_handler(tauri::generate_handler![
            settings::get_settings,
            settings::set_settings,
            host::pick_open_path,
            host::pick_save_path,
            host::read_file_bytes,
            host::write_file_bytes,
            new_document,
            apply_stroke,
            undo,
            redo,
            clear_active_layer,
            export_png,
        ])
        .run(tauri::generate_context!())
        .expect("error while running mocraft");
}
