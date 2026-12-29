mod clipboard;
mod clipboard_host;
mod engine;
mod host;
mod input;
mod persist;
mod settings;
mod timelapse;
mod views;

use mocraft_io::print::{PaperSize, PrintOptions, render_print_pdf};
use mocraft_raster::Surface;
use tauri::{Emitter, Manager};

use crate::engine::{
    BrushInput, DEFAULT_HEIGHT, DEFAULT_WIDTH, DocumentInfo, EngineState, Frame, GraphicsMode,
    HistoryFrame, LayerInfo, LayersResult, LoadResult, StrokePointInput, validate_dimension,
};

fn emit_sync(
    app: &tauri::AppHandle,
    view_state: &tauri::State<'_, views::ViewState>,
    kind: &str,
    width: u32,
    height: u32,
    title: &str,
) {
    if let Ok(mut tracker) = view_state.0.lock() {
        let payload = tracker.bump_revision(kind, width, height, title);
        let _ = app.emit(views::DETACHED_VIEW_EVENT, payload);
    }
}

fn emit_layers_sync(
    app: &tauri::AppHandle,
    view_state: &tauri::State<'_, views::ViewState>,
    state: &tauri::State<'_, EngineState>,
    kind: &str,
    result: &LayersResult,
) {
    let title = state
        .0
        .lock()
        .ok()
        .map(|session| session.title().to_owned())
        .unwrap_or_default();
    emit_sync(
        app,
        view_state,
        kind,
        result.frame.width,
        result.frame.height,
        &title,
    );
}

#[tauri::command]
fn new_document(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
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
    let info = {
        let mut guard = state.0.lock().map_err(|e| e.to_string())?;
        *guard = session;
        guard.info()
    };
    emit_sync(&app, &view_state, "new", info.width, info.height, &title);
    Ok(info)
}

#[tauri::command]
fn get_frame_if_newer(
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    known_revision: u64,
) -> Result<Option<views::RevisionedFrame>, String> {
    let revision = view_state.0.lock().map_err(|e| e.to_string())?.revision();
    if known_revision > 0 && !views::should_refresh_view(known_revision, revision) {
        return Ok(None);
    }
    let mut session = state.0.lock().map_err(|e| e.to_string())?;
    let title = session.title().to_owned();
    let frame = session.frame();
    Ok(Some(views::RevisionedFrame {
        revision,
        title,
        frame,
    }))
}

#[tauri::command]
fn list_layers(state: tauri::State<'_, EngineState>) -> Result<Vec<LayerInfo>, String> {
    Ok(state.0.lock().map_err(|e| e.to_string())?.list_layers())
}

#[tauri::command]
fn add_layer(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    name: String,
) -> Result<LayersResult, String> {
    let result = state.0.lock().map_err(|e| e.to_string())?.add_layer(name)?;
    emit_layers_sync(&app, &view_state, &state, "layer", &result);
    Ok(result)
}

#[tauri::command]
fn remove_layer(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    id: u64,
) -> Result<LayersResult, String> {
    let result = state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .remove_layer(id)?;
    emit_layers_sync(&app, &view_state, &state, "layer", &result);
    Ok(result)
}

#[tauri::command]
fn reorder_layer(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    id: u64,
    position: usize,
) -> Result<LayersResult, String> {
    let result = state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .reorder_layer(id, position)?;
    emit_layers_sync(&app, &view_state, &state, "layer", &result);
    Ok(result)
}

#[tauri::command]
fn set_layer_visible(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    id: u64,
    visible: bool,
) -> Result<LayersResult, String> {
    let result = state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .set_layer_visible(id, visible)?;
    emit_layers_sync(&app, &view_state, &state, "layer", &result);
    Ok(result)
}

#[tauri::command]
fn set_layer_opacity(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    id: u64,
    opacity: f32,
) -> Result<LayersResult, String> {
    let result = state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .set_layer_opacity(id, opacity)?;
    emit_layers_sync(&app, &view_state, &state, "layer", &result);
    Ok(result)
}

#[tauri::command]
fn set_layer_blend(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    id: u64,
    blend: String,
) -> Result<LayersResult, String> {
    let result = state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .set_layer_blend(id, &blend)?;
    emit_layers_sync(&app, &view_state, &state, "layer", &result);
    Ok(result)
}

#[tauri::command]
fn rename_layer(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    id: u64,
    name: String,
) -> Result<LayersResult, String> {
    let result = state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .rename_layer(id, name)?;
    emit_layers_sync(&app, &view_state, &state, "layer", &result);
    Ok(result)
}

#[tauri::command]
fn update_layer_props(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    id: u64,
    name: String,
    opacity: f32,
    blend: String,
) -> Result<LayersResult, String> {
    let result = state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .update_layer_props(id, name, opacity, &blend)?;
    emit_layers_sync(&app, &view_state, &state, "layer", &result);
    Ok(result)
}

#[tauri::command]
fn set_active_layer(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    id: u64,
) -> Result<LayersResult, String> {
    let result = state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .set_active_layer(id)?;
    emit_layers_sync(&app, &view_state, &state, "layer", &result);
    Ok(result)
}

#[tauri::command]
fn get_brush(state: tauri::State<'_, EngineState>) -> Result<BrushInput, String> {
    Ok(state.0.lock().map_err(|e| e.to_string())?.get_brush())
}

#[tauri::command]
fn set_brush(
    state: tauri::State<'_, EngineState>,
    brush: BrushInput,
) -> Result<BrushInput, String> {
    state.0.lock().map_err(|e| e.to_string())?.set_brush(brush)
}

#[tauri::command]
fn list_brush_presets() -> Vec<views::BrushPreset> {
    views::brush_presets()
}

#[tauri::command]
fn apply_stroke(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    points: Vec<StrokePointInput>,
    brush: BrushInput,
) -> Result<Frame, String> {
    let (frame, title) = {
        let mut session = state.0.lock().map_err(|e| e.to_string())?;
        let frame = session.apply_stroke(points, brush)?;
        (frame, session.title().to_owned())
    };
    emit_sync(
        &app,
        &view_state,
        "stroke",
        frame.width,
        frame.height,
        &title,
    );
    Ok(frame)
}

#[tauri::command]
fn bucket_fill(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    x: f32,
    y: f32,
    color: [u8; 4],
    tolerance: u8,
    scope: String,
) -> Result<Frame, String> {
    let (frame, title) = {
        let mut session = state.0.lock().map_err(|e| e.to_string())?;
        let frame = session.bucket_fill(x, y, color, tolerance, &scope)?;
        (frame, session.title().to_owned())
    };
    emit_sync(
        &app,
        &app.state::<views::ViewState>(),
        "fill",
        frame.width,
        frame.height,
        &title,
    );
    Ok(frame)
}

#[tauri::command]
fn undo(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
) -> Result<HistoryFrame, String> {
    let (result, title) = {
        let mut session = state.0.lock().map_err(|e| e.to_string())?;
        (session.undo(), session.title().to_owned())
    };
    if result.changed {
        emit_sync(
            &app,
            &view_state,
            "undo",
            result.frame.width,
            result.frame.height,
            &title,
        );
    }
    Ok(result)
}

#[tauri::command]
fn redo(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
) -> Result<HistoryFrame, String> {
    let (result, title) = {
        let mut session = state.0.lock().map_err(|e| e.to_string())?;
        (session.redo(), session.title().to_owned())
    };
    if result.changed {
        emit_sync(
            &app,
            &view_state,
            "redo",
            result.frame.width,
            result.frame.height,
            &title,
        );
    }
    Ok(result)
}

#[tauri::command]
fn clear_active_layer(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
) -> Result<Frame, String> {
    let (frame, title) = {
        let mut session = state.0.lock().map_err(|e| e.to_string())?;
        (session.clear_active_layer(), session.title().to_owned())
    };
    emit_sync(
        &app,
        &view_state,
        "clear",
        frame.width,
        frame.height,
        &title,
    );
    Ok(frame)
}

#[tauri::command]
fn export_png(state: tauri::State<'_, EngineState>) -> Result<Vec<u8>, String> {
    let mut session = state.0.lock().map_err(|e| e.to_string())?;
    session.export_png()
}

/// `shortcut: fixed default print settings; print preview UI and options deferred.`
#[tauri::command]
fn export_print_pdf(state: tauri::State<'_, EngineState>) -> Result<Vec<u8>, String> {
    let frame = state.0.lock().map_err(|e| e.to_string())?.frame();
    let surface = Surface::from_rgba(frame.width, frame.height, &frame.pixels)
        .ok_or_else(|| "invalid composited frame".to_owned())?;
    let options = PrintOptions {
        paper: PaperSize::A4,
        landscape: false,
        margin_pt: 36.0,
    };
    render_print_pdf(&surface, &options).map_err(|error| error.to_string())
}

#[tauri::command]
fn set_graphics_mode(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    mode: String,
) -> Result<Frame, String> {
    let mode = match mode.to_ascii_lowercase().as_str() {
        "auto" => GraphicsMode::Auto,
        "software" => GraphicsMode::Software,
        _ => return Err(format!("unknown graphics mode: {mode}")),
    };
    let (frame, title) = {
        let mut session = state.0.lock().map_err(|e| e.to_string())?;
        (session.set_graphics_mode(mode), session.title().to_owned())
    };
    emit_sync(
        &app,
        &view_state,
        "graphics",
        frame.width,
        frame.height,
        &title,
    );
    Ok(frame)
}

#[tauri::command]
fn export_project(state: tauri::State<'_, EngineState>) -> Result<Vec<u8>, String> {
    state.0.lock().map_err(|e| e.to_string())?.export_project()
}

#[tauri::command]
fn import_project(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
    bytes: Vec<u8>,
) -> Result<LoadResult, String> {
    let (mut session, result) = engine::EngineSession::import_project(&bytes)?;
    let data_dir = persist::app_data_dir(&app)?;
    session = persist::attach(&data_dir, session)?;
    persist::sync_workspace(&data_dir, &session, true)?;
    session.record_snapshot();
    *state.0.lock().map_err(|e| e.to_string())? = session;
    emit_sync(
        &app,
        &view_state,
        "import",
        result.frame.width,
        result.frame.height,
        &result.title,
    );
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
fn clear_selection(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
) -> Result<Frame, String> {
    let (frame, title) = {
        let mut session = state.0.lock().map_err(|e| e.to_string())?;
        (session.clear_selection()?, session.title().to_owned())
    };
    emit_sync(
        &app,
        &view_state,
        "clear-selection",
        frame.width,
        frame.height,
        &title,
    );
    Ok(frame)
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
    let frame = match image {
        Some(bytes) => clipboard_host::paste_bytes(&state, &bytes),
        None => clipboard_host::paste_from_clipboard(&state, &app),
    }?;
    let title = state
        .0
        .lock()
        .ok()
        .map(|session| session.title().to_owned())
        .unwrap_or_default();
    emit_sync(
        &app,
        &app.state::<views::ViewState>(),
        "paste",
        frame.width,
        frame.height,
        &title,
    );
    Ok(frame)
}

#[tauri::command]
async fn open_detached_view(
    app: tauri::AppHandle,
    state: tauri::State<'_, EngineState>,
    view_state: tauri::State<'_, views::ViewState>,
) -> Result<views::DetachedViewInfo, String> {
    let (title, width, height) = {
        let session = state.0.lock().map_err(|e| e.to_string())?;
        let info = session.info();
        let raw = session.title().trim();
        let title = if raw.is_empty() {
            "Untitled painting".to_owned()
        } else {
            raw.to_owned()
        };
        (title, info.width, info.height)
    };
    let label = view_state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .reserve_detached_label()?;
    let window = tauri::WebviewWindowBuilder::new(
        &app,
        &label,
        tauri::WebviewUrl::App("detached.html".into()),
    )
    .title(format!("{title} — View"))
    .inner_size(f64::from(width.min(960)), f64::from(height.min(640)))
    .min_inner_size(420.0, 320.0)
    .build()
    .map_err(|error| format!("detached view unavailable: {error}"))?;

    let (info, a11y) = {
        let mut tracker = view_state.0.lock().map_err(|e| e.to_string())?;
        let info = tracker.register_detached(label.clone(), title);
        (info, tracker.accessibility_state())
    };
    let _ = app.emit(views::A11Y_EVENT, a11y);

    let app_for_close = app.clone();
    let label_for_close = label;
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::Destroyed = event {
            let snapshot = app_for_close
                .state::<views::ViewState>()
                .0
                .lock()
                .ok()
                .and_then(|mut tracker| {
                    tracker
                        .unregister_detached(&label_for_close)
                        .then(|| tracker.accessibility_state())
                });
            if let Some(a11y) = snapshot {
                let _ = app_for_close.emit(views::A11Y_EVENT, a11y);
            }
        }
    });
    Ok(info)
}

#[tauri::command]
fn list_detached_views(
    view_state: tauri::State<'_, views::ViewState>,
) -> Result<Vec<views::DetachedViewInfo>, String> {
    Ok(view_state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .detached_views())
}

#[tauri::command]
fn close_detached_view(
    app: tauri::AppHandle,
    view_state: tauri::State<'_, views::ViewState>,
    label: String,
) -> Result<bool, String> {
    if !label.starts_with(views::DETACHED_LABEL_PREFIX) {
        return Err("invalid detached view label".to_owned());
    }
    if let Some(window) = app.get_webview_window(&label) {
        window.close().map_err(|e| e.to_string())?;
        return Ok(true);
    }
    let (removed, a11y) = {
        let mut tracker = view_state.0.lock().map_err(|e| e.to_string())?;
        let removed = tracker.unregister_detached(&label);
        (removed, tracker.accessibility_state())
    };
    if removed {
        let _ = app.emit(views::A11Y_EVENT, a11y);
    }
    Ok(removed)
}

#[tauri::command]
fn get_accessibility_state(
    view_state: tauri::State<'_, views::ViewState>,
) -> Result<views::AccessibilityState, String> {
    Ok(view_state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .accessibility_state())
}

#[tauri::command]
fn update_accessibility_state(
    app: tauri::AppHandle,
    view_state: tauri::State<'_, views::ViewState>,
    update: views::A11yUpdate,
) -> Result<views::AccessibilityState, String> {
    let (snapshot, changed) = view_state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .apply_a11y_update(update);
    if changed {
        let _ = app.emit(views::A11Y_EVENT, snapshot.clone());
    }
    Ok(snapshot)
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
        .manage(timelapse::TimelapseState::default())
        .manage(views::ViewState::default())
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
            get_frame_if_newer,
            list_layers,
            add_layer,
            remove_layer,
            reorder_layer,
            set_layer_visible,
            set_layer_opacity,
            set_layer_blend,
            rename_layer,
            update_layer_props,
            set_active_layer,
            get_brush,
            set_brush,
            list_brush_presets,
            apply_stroke,
            bucket_fill,
            undo,
            redo,
            clear_active_layer,
            export_png,
            export_print_pdf,
            set_graphics_mode,
            export_project,
            import_project,
            select_rect,
            clear_selection,
            deselect,
            input_capabilities,
            copy_to_clipboard,
            paste_from_clipboard,
            open_detached_view,
            list_detached_views,
            close_detached_view,
            get_accessibility_state,
            update_accessibility_state,
            // shortcut: timelapse commands have no UI controls yet; wire toolbar/export dialog when timelapse UI lands.
            timelapse::timelapse_record,
            timelapse::timelapse_export_start,
            timelapse::timelapse_export_status,
            timelapse::timelapse_export_cancel,
        ])
        .run(tauri::generate_context!())
        .expect("error while running mocraft");
}
