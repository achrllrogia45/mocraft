mod clipboard;
mod clipboard_host;
mod engine;
mod host;
mod input;
mod persist;
mod settings;

use crate::engine::{
    BrushInput, DEFAULT_HEIGHT, DEFAULT_WIDTH, DocumentInfo, EngineState, Frame, GraphicsMode,
    HistoryFrame, LayerInfo, LayersResult, LoadResult, StrokePointInput, validate_dimension,
};

#[tauri::command]
fn new_document(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    width: u32,
    height: u32,
    title: String,
) -> Result<DocumentInfo, String> {
    let width = validate_dimension(if width == 0 { DEFAULT_WIDTH } else { width })?;
    let height = validate_dimension(if height == 0 { DEFAULT_HEIGHT } else { height })?;
    let data_dir = persist::app_data_dir(&app)?;
    let mut session = engine::EngineSession::new(width, height, &title);
    session = persist::attach(&data_dir, session)?;
    persist::sync_workspace(&data_dir, &session, false)?;
    session.record_snapshot();
    let mut guard = state.0.lock().map_err(|e| e.to_string())?;
    *guard = session;
    Ok(guard.info())
}

#[tauri::command]
fn list_layers(state: tauri::State<'_, EngineState>) -> Result<Vec<LayerInfo>, String> {
    Ok(state.0.lock().map_err(|e| e.to_string())?.list_layers())
}

#[tauri::command]
fn add_layer(state: tauri::State<'_, EngineState>, name: String) -> Result<LayersResult, String> {
    state.0.lock().map_err(|e| e.to_string())?.add_layer(name)
}

#[tauri::command]
fn remove_layer(state: tauri::State<'_, EngineState>, id: u64) -> Result<LayersResult, String> {
    state.0.lock().map_err(|e| e.to_string())?.remove_layer(id)
}

#[tauri::command]
fn reorder_layer(
    state: tauri::State<'_, EngineState>,
    id: u64,
    position: usize,
) -> Result<LayersResult, String> {
    state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .reorder_layer(id, position)
}

#[tauri::command]
fn set_layer_visible(
    state: tauri::State<'_, EngineState>,
    id: u64,
    visible: bool,
) -> Result<LayersResult, String> {
    state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .set_layer_visible(id, visible)
}

#[tauri::command]
fn set_layer_opacity(
    state: tauri::State<'_, EngineState>,
    id: u64,
    opacity: f32,
) -> Result<LayersResult, String> {
    state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .set_layer_opacity(id, opacity)
}

#[tauri::command]
fn set_layer_blend(
    state: tauri::State<'_, EngineState>,
    id: u64,
    blend: String,
) -> Result<LayersResult, String> {
    state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .set_layer_blend(id, &blend)
}

#[tauri::command]
fn set_active_layer(state: tauri::State<'_, EngineState>, id: u64) -> Result<LayersResult, String> {
    state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .set_active_layer(id)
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
fn bucket_fill(
    state: tauri::State<'_, EngineState>,
    x: f32,
    y: f32,
    color: [u8; 4],
    tolerance: u8,
    scope: String,
) -> Result<Frame, String> {
    state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .bucket_fill(x, y, color, tolerance, &scope)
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
    let mut session = state.0.lock().map_err(|e| e.to_string())?;
    session.export_png()
}

#[tauri::command]
fn set_graphics_mode(state: tauri::State<'_, EngineState>, mode: String) -> Result<Frame, String> {
    let mode = match mode.to_ascii_lowercase().as_str() {
        "auto" => GraphicsMode::Auto,
        "software" => GraphicsMode::Software,
        _ => return Err(format!("unknown graphics mode: {mode}")),
    };
    let mut session = state.0.lock().map_err(|e| e.to_string())?;
    Ok(session.set_graphics_mode(mode))
}

#[tauri::command]
fn export_project(state: tauri::State<'_, EngineState>) -> Result<Vec<u8>, String> {
    state.0.lock().map_err(|e| e.to_string())?.export_project()
}

#[tauri::command]
fn import_project(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    bytes: Vec<u8>,
) -> Result<LoadResult, String> {
    let (mut session, result) = engine::EngineSession::import_project(&bytes)?;
    let data_dir = persist::app_data_dir(&app)?;
    session = persist::attach(&data_dir, session)?;
    persist::sync_workspace(&data_dir, &session, true)?;
    session.record_snapshot();
    *state.0.lock().map_err(|e| e.to_string())? = session;
    Ok(result)
}

#[tauri::command]
fn select_rect(
    state: tauri::State<'_, EngineState>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
) -> Result<bool, String> {
    state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .select_rect(x, y, width, height)
}

#[tauri::command]
fn clear_selection(state: tauri::State<'_, EngineState>) -> Result<Frame, String> {
    state.0.lock().map_err(|e| e.to_string())?.clear_selection()
}

#[tauri::command]
fn deselect(state: tauri::State<'_, EngineState>) -> Result<(), String> {
    state.0.lock().map_err(|e| e.to_string())?.deselect();
    Ok(())
}

#[tauri::command]
fn input_capabilities(state: tauri::State<'_, input::InputState>) -> input::InputCapabilities {
    state.capabilities()
}

#[tauri::command]
fn copy_to_clipboard(
    state: tauri::State<'_, EngineState>,
    app: tauri::AppHandle,
) -> Result<Vec<u8>, String> {
    clipboard_host::copy_to_clipboard(&state, &app)
}

#[tauri::command]
fn paste_from_clipboard(
    state: tauri::State<'_, EngineState>,
    app: tauri::AppHandle,
    image: Option<Vec<u8>>,
) -> Result<Frame, String> {
    match image {
        Some(bytes) => clipboard_host::paste_bytes(&state, &bytes),
        None => clipboard_host::paste_from_clipboard(&state, &app),
    }
}

pub fn run() {
    let engine = EngineState(std::sync::Mutex::new(engine::EngineSession::new(
        DEFAULT_WIDTH,
        DEFAULT_HEIGHT,
        "Untitled painting",
    )));
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .manage(engine)
        .manage(host::PickedPaths::default())
        .manage(input::InputState::from_env())
        .invoke_handler(tauri::generate_handler![
            settings::get_settings,
            settings::set_settings,
            persist::recover_session,
            persist::autosave_now,
            host::pick_open_path,
            host::pick_save_path,
            host::read_file_bytes,
            host::write_file_bytes,
            new_document,
            list_layers,
            add_layer,
            remove_layer,
            reorder_layer,
            set_layer_visible,
            set_layer_opacity,
            set_layer_blend,
            set_active_layer,
            apply_stroke,
            bucket_fill,
            undo,
            redo,
            clear_active_layer,
            export_png,
            set_graphics_mode,
            export_project,
            import_project,
            select_rect,
            clear_selection,
            deselect,
            input_capabilities,
            copy_to_clipboard,
            paste_from_clipboard,
        ])
        .run(tauri::generate_context!())
        .expect("error while running mocraft");
}
