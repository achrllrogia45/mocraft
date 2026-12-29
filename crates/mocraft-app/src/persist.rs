//! Crash recovery: bounded snapshot scratch, checksummed autosave, workspace state.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use mocraft_core::scratch::{ScratchStore, content_checksum, prune_abandoned};
use mocraft_project::{Project, load_project, save_project};
use serde::{Deserialize, Serialize};
use tauri::{Manager, command};

use crate::engine::{EngineSession, LoadResult, MAX_DIMENSION};

/// Snapshots kept per session; older ones are pruned and their slots reused.
pub const KEEP_SNAPSHOTS: usize = 8;
const MAX_RECENTS: usize = 8;
const MAX_RECENT_LEN: usize = 256;
const MAX_ABANDONED_AGE_SECS: u64 = 7 * 24 * 60 * 60;
const SESSION_NAME: &str = "active";
const SCRATCH_DIR: &str = "scratch";
const AUTOSAVE_FILE: &str = "autosave.mocraft";
const WORKSPACE_FILE: &str = "workspace.json";
const AUTOSAVE_MAGIC: [u8; 4] = *b"MCAS";
const AUTOSAVE_HEADER_LEN: usize = 4 + 8;

/// Seconds since the Unix epoch, 0 on clock errors.
#[must_use]
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// Resolve the app data directory for a Tauri handle.
pub fn app_data_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|error| format!("cannot resolve data directory: {error}"))
}

/// Writes via a temp file in the same directory then renames, so a crash cannot
/// leave a half-written file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| "no parent directory".to_owned())?;
    fs::create_dir_all(dir).map_err(|error| format!("cannot create data directory: {error}"))?;
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let tmp = dir.join(format!(
        ".{name}.tmp.{}.{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let written = fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()
    });
    if let Err(error) = written {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot write temp file: {error}"));
    }
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot commit file: {error}"));
    }
    #[cfg(unix)]
    if let Ok(handle) = fs::File::open(dir) {
        let _ = handle.sync_all();
    }
    Ok(())
}

fn truncate_utf8(value: &mut String, max_bytes: usize) {
    if value.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
}

fn cleanup_temp_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let is_tmp = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with('.') && name.contains(".tmp."));
        if is_tmp {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Persisted workspace and session summary. Unknown JSON keys are ignored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceState {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub recents: Vec<String>,
    #[serde(default)]
    pub panel: PanelState,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelState {
    #[serde(default)]
    pub active_layer_id: u64,
}

impl WorkspaceState {
    fn sanitize(&mut self) {
        truncate_utf8(&mut self.title, MAX_RECENT_LEN);
        self.width = self.width.min(MAX_DIMENSION);
        self.height = self.height.min(MAX_DIMENSION);
        self.recents.truncate(MAX_RECENTS);
        for recent in &mut self.recents {
            truncate_utf8(recent, MAX_RECENT_LEN);
        }
    }
}

fn parse_workspace(bytes: &[u8]) -> Result<WorkspaceState, serde_json::Error> {
    let mut workspace: WorkspaceState = serde_json::from_slice(bytes)?;
    workspace.sanitize();
    Ok(workspace)
}

#[must_use]
pub fn read_workspace(data_dir: &Path) -> WorkspaceState {
    match fs::read(data_dir.join(WORKSPACE_FILE)) {
        Ok(bytes) => parse_workspace(&bytes).unwrap_or_default(),
        Err(_) => WorkspaceState::default(),
    }
}

pub fn write_workspace(data_dir: &Path, workspace: &WorkspaceState) -> Result<(), String> {
    let mut workspace = workspace.clone();
    workspace.sanitize();
    let bytes = serde_json::to_vec_pretty(&workspace)
        .map_err(|error| format!("cannot serialize workspace: {error}"))?;
    write_atomic(&data_dir.join(WORKSPACE_FILE), &bytes)
}

/// Update workspace title/size/panel from the live session, optionally
/// pushing the document title onto the recents list.
pub fn sync_workspace(
    data_dir: &Path,
    session: &EngineSession,
    push_recent: bool,
) -> Result<(), String> {
    let mut workspace = read_workspace(data_dir);
    let info = session.info();
    let mut title = session.title().to_owned();
    truncate_utf8(&mut title, MAX_RECENT_LEN);
    workspace.title = title.clone();
    workspace.width = info.width;
    workspace.height = info.height;
    workspace.panel.active_layer_id = info.active_layer_id;
    if push_recent && !title.is_empty() {
        workspace.recents.retain(|entry| entry != &title);
        workspace.recents.insert(0, title);
        workspace.recents.truncate(MAX_RECENTS);
    }
    write_workspace(data_dir, &workspace)
}

fn encode_autosave(project: &Project) -> Result<Vec<u8>, String> {
    let payload = save_project(project).map_err(|error| error.to_string())?;
    let mut bytes = Vec::with_capacity(AUTOSAVE_HEADER_LEN + payload.len());
    bytes.extend_from_slice(&AUTOSAVE_MAGIC);
    bytes.extend_from_slice(&content_checksum(&payload).to_le_bytes());
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

fn decode_autosave(bytes: &[u8]) -> Result<Project, String> {
    if bytes.len() < AUTOSAVE_HEADER_LEN || bytes[..4] != AUTOSAVE_MAGIC {
        return Err("invalid autosave header".to_owned());
    }
    let expected = u64::from_le_bytes(
        bytes[4..12]
            .try_into()
            .map_err(|_| "invalid autosave header".to_owned())?,
    );
    let payload = &bytes[AUTOSAVE_HEADER_LEN..];
    if content_checksum(payload) != expected {
        return Err("autosave checksum mismatch".to_owned());
    }
    load_project(payload).map_err(|error| error.to_string())
}

/// Write a checksummed atomic autosave of the active project.
pub fn write_autosave(data_dir: &Path, project: &Project) -> Result<(), String> {
    let bytes = encode_autosave(project)?;
    write_atomic(&data_dir.join(AUTOSAVE_FILE), &bytes)
}

/// Periodic autosave hook: project bytes plus workspace/session state.
pub fn autosave(data_dir: &Path, session: &EngineSession) -> Result<(), String> {
    write_autosave(data_dir, &session.snapshot_project())?;
    sync_workspace(data_dir, session, false)
}

/// Snapshot recorder attached to the live session.
#[derive(Clone, Debug)]
pub struct Persist {
    store: ScratchStore,
    last_error: Option<String>,
}

impl Persist {
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        let store = ScratchStore::open(&data_dir.join(SCRATCH_DIR), SESSION_NAME)
            .map_err(|error| format!("scratch store: {error}"))?;
        Ok(Self {
            store,
            last_error: None,
        })
    }

    /// Record the committed project state; failures are kept for reporting and
    /// never fail the edit itself.
    // shortcut: one snapshot per edit, batch when strokes coalesce.
    pub fn record(&mut self, project: &Project) {
        if let Err(error) = self.record_inner(project) {
            self.last_error = Some(error);
        }
    }

    fn record_inner(&mut self, project: &Project) -> Result<(), String> {
        let bytes =
            save_project(project).map_err(|error| format!("snapshot encode failed: {error}"))?;
        self.store
            .write_batch(&[bytes.as_slice()])
            .map_err(|error| format!("snapshot write failed: {error}"))?;
        self.store
            .prune_keep(KEEP_SNAPSHOTS)
            .map_err(|error| format!("snapshot prune failed: {error}"))?;
        self.store
            .touch(now_secs())
            .map_err(|error| format!("session marker failed: {error}"))?;
        Ok(())
    }

    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }
}

/// Attach a snapshot recorder to the live session.
pub fn attach(data_dir: &Path, session: EngineSession) -> Result<EngineSession, String> {
    let persist = Persist::open(data_dir)?;
    Ok(session.with_persist(persist))
}

/// Result of scanning on-disk recovery data at startup.
#[derive(Debug)]
pub struct Recovery {
    pub project: Option<Project>,
    pub notice: String,
    pub recovered: bool,
    pub source: Option<&'static str>,
    pub workspace: WorkspaceState,
}

/// Recover the latest safe state: newest valid snapshot, else autosave.
/// Corrupt autosave files are discarded and reported in the notice.
#[must_use]
pub fn recover(data_dir: &Path, now_secs: u64) -> Recovery {
    cleanup_temp_files(data_dir);
    let mut notices: Vec<String> = Vec::new();
    let workspace = match fs::read(data_dir.join(WORKSPACE_FILE)) {
        Ok(bytes) => match parse_workspace(&bytes) {
            Ok(workspace) => workspace,
            Err(_) => {
                notices.push("Workspace state was corrupt and reset.".to_owned());
                WorkspaceState::default()
            }
        },
        Err(_) => WorkspaceState::default(),
    };

    let scratch_root = data_dir.join(SCRATCH_DIR);
    let _ = prune_abandoned(&scratch_root, now_secs, MAX_ABANDONED_AGE_SECS);
    let mut project = None;
    let mut source = None;
    let mut skipped = 0usize;
    match ScratchStore::open(&scratch_root, SESSION_NAME) {
        Ok(store) => {
            let _ = store.touch(now_secs);
            match store.load_valid() {
                Ok((snapshots, corrupt)) => {
                    skipped = corrupt;
                    for snapshot in snapshots {
                        match load_project(&snapshot.bytes) {
                            Ok(restored) => {
                                project = Some(restored);
                                source = Some("snapshot");
                                break;
                            }
                            Err(_) => skipped += 1,
                        }
                    }
                    if project.is_some() {
                        let _ = store.prune_keep(KEEP_SNAPSHOTS);
                    }
                }
                Err(_) => notices.push("Snapshot store was unreadable.".to_owned()),
            }
        }
        Err(_) => notices.push("Snapshot store was unreadable.".to_owned()),
    }
    if skipped > 0 {
        notices.push(format!("Skipped {skipped} corrupt snapshot(s)."));
    }

    if project.is_none() {
        let autosave_path = data_dir.join(AUTOSAVE_FILE);
        match fs::read(&autosave_path) {
            Ok(bytes) => match decode_autosave(&bytes) {
                Ok(restored) => {
                    project = Some(restored);
                    source = Some("autosave");
                }
                Err(_) => {
                    let _ = fs::remove_file(&autosave_path);
                    notices.push("Autosave was corrupt and discarded — started fresh.".to_owned());
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => notices.push("Autosave could not be read and was ignored.".to_owned()),
        }
    }

    let recovered = project.is_some();
    let mut notice = match (recovered, source) {
        (true, Some("snapshot")) => "Recovered your last session from disk.".to_owned(),
        (true, _) => "Recovered autosave from disk.".to_owned(),
        (false, _) => String::new(),
    };
    if !notices.is_empty() {
        if !notice.is_empty() {
            notice.push(' ');
        }
        notice.push_str(&notices.join(" "));
    }
    Recovery {
        project,
        notice,
        recovered,
        source,
        workspace,
    }
}

/// Startup payload for the UI: recovery outcome, frame, and workspace state.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryInfo {
    pub recovered: bool,
    pub notice: String,
    pub source: Option<String>,
    pub title: String,
    pub workspace: WorkspaceState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<LoadResult>,
}

/// Startup recovery command: restores the engine session when a valid copy exists.
#[command]
pub fn recover_session(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::engine::EngineState>,
) -> Result<RecoveryInfo, String> {
    let data_dir = app_data_dir(&app)?;
    let outcome = recover(&data_dir, now_secs());
    let mut guard = state.0.lock().map_err(|error| error.to_string())?;
    let mut result = None;
    if let Some(project) = outcome.project {
        let restored = attach(&data_dir, EngineSession::restore_project(project))?;
        *guard = restored;
        result = Some(LoadResult {
            frame: guard.frame(),
            title: guard.title().to_owned(),
        });
    }
    Ok(RecoveryInfo {
        recovered: outcome.recovered,
        notice: outcome.notice,
        source: outcome.source.map(str::to_owned),
        title: guard.title().to_owned(),
        workspace: outcome.workspace,
        result,
    })
}

/// Periodic autosave command driven by the UI timer.
#[command]
pub fn autosave_now(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::engine::EngineState>,
) -> Result<Option<String>, String> {
    let data_dir = app_data_dir(&app)?;
    let session = state.0.lock().map_err(|error| error.to_string())?;
    let warning = session.persist_error().map(str::to_owned);
    autosave(&data_dir, &session)?;
    Ok(warning)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{BlendModeInput, BrushInput, EngineSession, StrokePointInput};
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "mocraft-persist-{tag}-{}-{}-{}",
                std::process::id(),
                stamp,
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn data(&self) -> PathBuf {
            let dir = self.0.join("data");
            fs::create_dir_all(&dir).expect("create data dir");
            dir
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn brush() -> BrushInput {
        BrushInput {
            radius: 2.0,
            hardness: 1.0,
            color: [255, 255, 255, 255],
            opacity: 1.0,
            blend: BlendModeInput::Normal,
        }
    }

    fn stroke(x: f32, y: f32) -> Vec<StrokePointInput> {
        vec![StrokePointInput {
            x,
            y,
            pressure: 1.0,
        }]
    }

    #[test]
    fn edits_schedule_snapshots_and_restart_recovers_latest_safe_state() {
        let temp = TempDir::new("snapshot");
        let data_dir = temp.data();
        let mut session = EngineSession::new(8, 6, "Sketch");
        session = session.with_persist(Persist::open(&data_dir).expect("persist"));
        session
            .apply_stroke(stroke(2.0, 2.0), brush())
            .expect("stroke");
        session.add_layer("Top".to_owned()).expect("add layer");
        session
            .apply_stroke(stroke(5.0, 4.0), brush())
            .expect("stroke");
        session.select_rect(1.0, 1.0, 3.0, 3.0).expect("select");
        assert!(session.persist_error().is_none());
        let expected_frame = session.frame();
        let expected_layers = session.list_layers();
        let expected_selection = session.selection().cloned();
        drop(session);

        let outcome = recover(&data_dir, 10_000);
        assert!(outcome.recovered);
        assert_eq!(outcome.source, Some("snapshot"));
        assert!(outcome.notice.contains("Recovered"));
        let mut restored = EngineSession::restore_project(outcome.project.expect("project"));
        assert_eq!(restored.frame(), expected_frame);
        assert_eq!(restored.list_layers(), expected_layers);
        assert_eq!(restored.selection(), expected_selection.as_ref());
    }

    #[test]
    fn undo_and_redo_commit_snapshots() {
        let temp = TempDir::new("undo");
        let data_dir = temp.data();
        let mut session = EngineSession::new(4, 4, "Undo");
        session = session.with_persist(Persist::open(&data_dir).expect("persist"));
        let blank = session.frame();
        session
            .apply_stroke(stroke(1.0, 1.0), brush())
            .expect("stroke");
        assert!(session.undo().changed);
        drop(session);
        let mut restored = EngineSession::restore_project(
            recover(&data_dir, 10_000)
                .project
                .expect("snapshot after undo"),
        );
        assert_eq!(restored.frame(), blank);

        let temp = TempDir::new("redo");
        let data_dir = temp.data();
        let mut session = EngineSession::new(4, 4, "Redo");
        session = session.with_persist(Persist::open(&data_dir).expect("persist"));
        session
            .apply_stroke(stroke(1.0, 1.0), brush())
            .expect("stroke");
        let painted = session.frame();
        assert!(session.undo().changed);
        assert!(session.redo().changed);
        drop(session);
        let mut restored = EngineSession::restore_project(
            recover(&data_dir, 10_000)
                .project
                .expect("snapshot after redo"),
        );
        assert_eq!(restored.frame(), painted);
    }

    #[test]
    fn corrupt_newest_snapshot_falls_back_and_reports() {
        let temp = TempDir::new("corrupt-snap");
        let data_dir = temp.data();
        let mut session = EngineSession::new(4, 4, "Sketch");
        session = session.with_persist(Persist::open(&data_dir).expect("persist"));
        session
            .apply_stroke(stroke(1.0, 1.0), brush())
            .expect("stroke");
        let first_frame = session.frame();
        session
            .apply_stroke(stroke(3.0, 3.0), brush())
            .expect("stroke");
        drop(session);

        let newest = data_dir
            .join(SCRATCH_DIR)
            .join(SESSION_NAME)
            .join("slot-000001.bin");
        let mut bytes = fs::read(&newest).expect("read newest");
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&newest, bytes).expect("corrupt newest");

        let outcome = recover(&data_dir, 10_000);
        assert!(outcome.recovered);
        assert_eq!(outcome.source, Some("snapshot"));
        assert!(outcome.notice.contains("corrupt"));
        let mut restored = EngineSession::restore_project(outcome.project.expect("fallback"));
        assert_eq!(restored.frame(), first_frame);
    }

    #[test]
    fn corrupt_autosave_is_discarded_with_notice() {
        let temp = TempDir::new("autosave");
        let data_dir = temp.data();
        let mut session = EngineSession::new(8, 6, "Autosave");
        session
            .apply_stroke(stroke(2.0, 2.0), brush())
            .expect("stroke");
        autosave(&data_dir, &session).expect("autosave");

        let outcome = recover(&data_dir, 500);
        assert!(outcome.recovered);
        assert_eq!(outcome.source, Some("autosave"));
        let mut restored = EngineSession::restore_project(outcome.project.expect("project"));
        assert_eq!(restored.frame(), session.frame());

        let path = data_dir.join(AUTOSAVE_FILE);
        let mut bytes = fs::read(&path).expect("read autosave");
        bytes[AUTOSAVE_HEADER_LEN] ^= 0xff;
        fs::write(&path, bytes).expect("corrupt autosave");

        let outcome = recover(&data_dir, 600);
        assert!(!outcome.recovered);
        assert!(outcome.project.is_none());
        assert!(outcome.notice.contains("corrupt"));
        assert!(outcome.notice.contains("discarded"));
        assert!(!path.exists());
    }

    #[test]
    fn workspace_persists_session_state_and_ignores_unknown_keys() {
        let temp = TempDir::new("workspace");
        let data_dir = temp.data();
        let session = EngineSession::new(32, 16, "Sketch");
        sync_workspace(&data_dir, &session, true).expect("sync");
        sync_workspace(&data_dir, &session, true).expect("sync again");
        let workspace = read_workspace(&data_dir);
        assert_eq!(workspace.title, "Sketch");
        assert_eq!((workspace.width, workspace.height), (32, 16));
        assert_eq!(
            workspace.panel.active_layer_id,
            session.info().active_layer_id
        );
        assert_eq!(workspace.recents, vec!["Sketch".to_owned()]);

        let raw = r#"{"title":"FromDisk","width":64,"height":32,"recents":["A"],"panel":{"activeLayerId":7},"futureKey":{"x":1}}"#;
        fs::write(data_dir.join(WORKSPACE_FILE), raw).expect("write raw workspace");
        let parsed = read_workspace(&data_dir);
        assert_eq!(parsed.title, "FromDisk");
        assert_eq!((parsed.width, parsed.height), (64, 32));
        assert_eq!(parsed.panel.active_layer_id, 7);
        assert_eq!(parsed.recents, vec!["A".to_owned()]);
        let outcome = recover(&data_dir, 10);
        assert_eq!(outcome.workspace.title, "FromDisk");
    }

    #[test]
    fn long_multibyte_titles_are_truncated_safely_and_deduplicated() {
        let temp = TempDir::new("long-title");
        let data_dir = temp.data();
        let title = "é".repeat(200);
        let session = EngineSession::new(8, 8, &title);
        sync_workspace(&data_dir, &session, true).expect("sync long title");
        sync_workspace(&data_dir, &session, true).expect("sync long title again");
        let workspace = read_workspace(&data_dir);
        assert!(workspace.title.len() <= MAX_RECENT_LEN);
        assert!(workspace.title.len() < title.len());
        assert!(workspace.title.is_char_boundary(workspace.title.len()));
        assert_eq!(workspace.recents.len(), 1);
        assert_eq!(workspace.recents[0], workspace.title);

        let raw_workspace = WorkspaceState {
            title: title.clone(),
            recents: vec![title],
            ..WorkspaceState::default()
        };
        write_workspace(&data_dir, &raw_workspace).expect("write long workspace");
        let parsed = read_workspace(&data_dir);
        assert_eq!(parsed.recents.len(), 1);
        assert!(parsed.recents[0].len() <= MAX_RECENT_LEN);
    }

    #[test]
    fn recover_removes_stale_temp_files() {
        let temp = TempDir::new("tmp-cleanup");
        let data_dir = temp.data();
        let stale_autosave = data_dir.join(".autosave.mocraft.tmp.1.2");
        let stale_workspace = data_dir.join(".workspace.json.tmp.3.4");
        fs::write(&stale_autosave, b"partial").expect("stale autosave");
        fs::write(&stale_workspace, b"partial").expect("stale workspace");
        let outcome = recover(&data_dir, 100);
        assert!(!outcome.recovered);
        assert!(!stale_autosave.exists());
        assert!(!stale_workspace.exists());
    }

    #[test]
    fn clearing_layer_snapshot_drops_selection() {
        let temp = TempDir::new("clear-selection");
        let data_dir = temp.data();
        let mut session = EngineSession::new(4, 4, "Clear");
        session = session.with_persist(Persist::open(&data_dir).expect("persist"));
        session.select_rect(0.0, 0.0, 2.0, 2.0).expect("select");
        session.clear_active_layer();
        drop(session);
        let restored =
            EngineSession::restore_project(recover(&data_dir, 100).project.expect("project"));
        assert!(restored.selection().is_none());
    }

    #[test]
    fn new_document_snapshot_supersedes_older_session_snapshot() {
        let temp = TempDir::new("supersede");
        let data_dir = temp.data();
        let mut old = EngineSession::new(4, 4, "Old");
        old = old.with_persist(Persist::open(&data_dir).expect("persist"));
        old.apply_stroke(stroke(1.0, 1.0), brush()).expect("stroke");
        drop(old);

        let mut fresh = EngineSession::new(6, 5, "New");
        fresh = fresh.with_persist(Persist::open(&data_dir).expect("persist"));
        fresh.record_snapshot();
        drop(fresh);

        let outcome = recover(&data_dir, 100);
        let mut restored = EngineSession::restore_project(outcome.project.expect("project"));
        assert_eq!(restored.title(), "New");
        assert_eq!(restored.info().width, 6);
        assert!(restored.frame().pixels.iter().all(|byte| *byte == 0));
    }
}
