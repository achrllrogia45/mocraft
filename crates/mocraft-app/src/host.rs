//! Trusted file boundary: dialogs, allowlisted reads/writes, and typed errors.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use tauri::{Manager, command};
use tauri_plugin_dialog::DialogExt;

/// Picked paths, canonicalized once at pick time and held as managed state.
pub struct PickedPaths(pub Mutex<HashSet<PathBuf>>);

impl Default for PickedPaths {
    fn default() -> Self {
        Self(Mutex::new(HashSet::new()))
    }
}

#[derive(Debug)]
pub enum HostError {
    OutsideAllowlist,
    InvalidPath,
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutsideAllowlist => f.write_str("path outside allowlist"),
            Self::InvalidPath => f.write_str("invalid path"),
        }
    }
}

/// Roots are injected (and canonicalized where they exist) so this check needs
/// no Tauri runtime. Paths are compared by canonical components, never by
/// string prefix, so `/root-evil` cannot pass as a child of `/root`.
pub struct AllowedRoots {
    pub config: PathBuf,
    pub data: PathBuf,
    pub projects: PathBuf,
}

impl AllowedRoots {
    pub fn new(config: PathBuf, data: PathBuf, projects: PathBuf) -> Self {
        Self {
            config: canonicalize_or_self(&config),
            data: canonicalize_or_self(&data),
            projects: canonicalize_or_self(&projects),
        }
    }
}

fn canonicalize_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn within(path: &Path, root: &Path) -> bool {
    let mut path = path.components();
    let mut root = root.components();
    loop {
        match (path.next(), root.next()) {
            (None, None) => return true, // exact root
            (None, Some(_)) => return false,
            (Some(_), None) => return true, // strict descendant
            (Some(a), Some(b)) if a == b => {}
            _ => return false,
        }
    }
}

/// `requested` must already be canonicalized. Non-existing save targets are
/// canonicalized via their parent directory in the command layer.
pub fn is_path_allowed(requested: &Path, roots: &AllowedRoots, picked: &HashSet<PathBuf>) -> bool {
    [&roots.config, &roots.data, &roots.projects]
        .iter()
        .any(|root| within(requested, root))
        || picked.iter().any(|path| within(requested, path))
}

fn canonical_for_check(path: &str, for_write: bool) -> Result<PathBuf, HostError> {
    if path.is_empty() {
        return Err(HostError::InvalidPath);
    }
    let raw = PathBuf::from(path);
    if let Ok(canonical) = fs::canonicalize(&raw) {
        return Ok(canonical);
    }
    if !for_write {
        return Err(HostError::InvalidPath);
    }
    // A new save target has no canonical form; canonicalize its nearest
    // existing parent and append the remaining components verbatim.
    let parent = raw.parent().ok_or(HostError::InvalidPath)?;
    let base = fs::canonicalize(parent).map_err(|_| HostError::InvalidPath)?;
    let tail = raw
        .strip_prefix(parent)
        .map_err(|_| HostError::InvalidPath)?;
    if tail.as_os_str().is_empty()
        || tail
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(HostError::InvalidPath);
    }
    Ok(base.join(tail))
}

fn app_roots(app: &tauri::AppHandle) -> Result<AllowedRoots, HostError> {
    let home = app.path().home_dir().map_err(|_| HostError::InvalidPath)?;
    let projects = home.join(".local/share/mocraft/projects");
    fs::create_dir_all(&projects).map_err(|_| HostError::InvalidPath)?;
    Ok(AllowedRoots::new(
        app.path()
            .app_config_dir()
            .map_err(|_| HostError::InvalidPath)?,
        app.path()
            .app_data_dir()
            .map_err(|_| HostError::InvalidPath)?,
        projects,
    ))
}

fn checked_path(
    app: &tauri::AppHandle,
    picked: &tauri::State<'_, PickedPaths>,
    path: &str,
    for_write: bool,
) -> Result<PathBuf, HostError> {
    let canonical = canonical_for_check(path, for_write)?;
    let snapshot = picked.0.lock().map_err(|_| HostError::InvalidPath)?.clone();
    if !is_path_allowed(&canonical, &app_roots(app)?, &snapshot) {
        return Err(HostError::OutsideAllowlist);
    }
    Ok(canonical)
}

fn path_string(file: tauri_plugin_dialog::FilePath) -> Option<String> {
    file.into_path().ok()?.to_str().map(str::to_owned)
}

#[command]
pub async fn pick_open_path(
    app: tauri::AppHandle,
    picked: tauri::State<'_, PickedPaths>,
) -> Result<Option<String>, String> {
    // Documents from the docs: blocking_* must run off the main thread. An
    // async command runs on a worker, but spawn_blocking keeps the async
    // executor free while the native dialog is open.
    let choice = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .blocking_pick_file()
            .and_then(path_string)
    })
    .await
    .map_err(|e| e.to_string())?;
    if let Some(ref path) = choice {
        if let Ok(canonical) = fs::canonicalize(path) {
            let mut set = picked.0.lock().map_err(|e| e.to_string())?;
            set.insert(canonical);
        }
    }
    Ok(choice)
}

#[command]
pub async fn pick_save_path(
    app: tauri::AppHandle,
    picked: tauri::State<'_, PickedPaths>,
) -> Result<Option<String>, String> {
    let choice = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .blocking_save_file()
            .and_then(path_string)
    })
    .await
    .map_err(|e| e.to_string())?;
    if let Some(ref path) = choice {
        if let Ok(canonical) = canonical_for_check(path, true) {
            let mut set = picked.0.lock().map_err(|e| e.to_string())?;
            set.insert(canonical);
        }
    }
    Ok(choice)
}

#[command]
pub fn read_file_bytes(
    app: tauri::AppHandle,
    picked: tauri::State<'_, PickedPaths>,
    path: String,
) -> Result<Vec<u8>, String> {
    let target = checked_path(&app, &picked, &path, false).map_err(|e| e.to_string())?;
    fs::read(target).map_err(|e| e.to_string())
}

#[command]
pub fn write_file_bytes(
    app: tauri::AppHandle,
    picked: tauri::State<'_, PickedPaths>,
    path: String,
    bytes: Vec<u8>,
) -> Result<(), String> {
    let target = checked_path(&app, &picked, &path, true).map_err(|e| e.to_string())?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(target, bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let unique = format!(
                "mocraft-host-{tag}-{}-{}-{}",
                std::process::id(),
                stamp,
                COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(unique);
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn join(&self, parts: &str) -> PathBuf {
            self.0.join(parts)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn roots(temp: &TempDir) -> AllowedRoots {
        let config = temp.join("config");
        let data = temp.join("data");
        let projects = temp.join("projects");
        for dir in [&config, &data, &projects] {
            fs::create_dir_all(dir).expect("create root");
        }
        AllowedRoots::new(config, data, projects)
    }

    #[test]
    fn allows_files_under_roots() {
        let temp = TempDir::new("roots");
        let roots = roots(&temp);
        let file = roots.projects.join("doc.mocraft");
        fs::write(&file, b"x").unwrap();
        let canonical = fs::canonicalize(&file).unwrap();
        assert!(is_path_allowed(&canonical, &roots, &HashSet::new()));
    }

    #[test]
    fn allows_exact_root() {
        let temp = TempDir::new("exact");
        let roots = roots(&temp);
        let canonical = fs::canonicalize(&roots.data).unwrap();
        assert!(is_path_allowed(&canonical, &roots, &HashSet::new()));
    }

    #[test]
    fn rejects_prefix_trick_siblings() {
        let temp = TempDir::new("prefix");
        let roots = roots(&temp);
        let sibling = temp.join("projects-evil/doc.mocraft");
        fs::create_dir_all(sibling.parent().unwrap()).unwrap();
        fs::write(&sibling, b"x").unwrap();
        let canonical = fs::canonicalize(&sibling).unwrap();
        assert!(!is_path_allowed(&canonical, &roots, &HashSet::new()));
    }

    #[test]
    fn rejects_unrelated_paths() {
        let temp = TempDir::new("outside");
        let roots = roots(&temp);
        let outside = temp.join("elsewhere/file.txt");
        fs::create_dir_all(outside.parent().unwrap()).unwrap();
        fs::write(&outside, b"x").unwrap();
        let canonical = fs::canonicalize(&outside).unwrap();
        assert!(!is_path_allowed(&canonical, &roots, &HashSet::new()));
    }

    #[test]
    fn allows_exact_picked_path() {
        let temp = TempDir::new("picked");
        let roots = roots(&temp);
        let chosen = temp.join("chosen.png");
        fs::write(&chosen, b"x").unwrap();
        let canonical = fs::canonicalize(&chosen).unwrap();
        let picked = HashSet::from([canonical.clone()]);
        assert!(is_path_allowed(&canonical, &roots, &picked));
        // A sibling of the picked file, however, is not allowed.
        let sibling = temp.join("chosen.png.bak");
        fs::write(&sibling, b"x").unwrap();
        assert!(!is_path_allowed(
            &fs::canonicalize(&sibling).unwrap(),
            &roots,
            &picked
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("symlink");
        let roots = roots(&temp);
        let outside = temp.join("secret.txt");
        fs::write(&outside, b"x").unwrap();
        let link = roots.projects.join("escape.txt");
        symlink(&outside, &link).unwrap();
        // Callers canonicalize before checking, which resolves the symlink out
        // of the root and therefore rejects it.
        let canonical = fs::canonicalize(&link).unwrap();
        assert_eq!(canonical, fs::canonicalize(&outside).unwrap());
        assert!(!is_path_allowed(&canonical, &roots, &HashSet::new()));
    }
}
