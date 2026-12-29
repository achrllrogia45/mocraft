//! Content-addressed snapshot scratch store for crash recovery.
//!
//! Layout under a caller-provided root directory:
//! - `<root>/<session>/marker` — session heartbeat (`updated <unix_secs>`)
//! - `<root>/<session>/slot-NNNNNN.bin` — atomic snapshot file:
//!   magic `MCS1`, sequence u64, content checksum u64, payload length u32, payload.
//!
//! Each snapshot is keyed by its FNV-1a content checksum; slots take the lowest
//! free number so pruning reuses file names instead of growing without bound.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum snapshots accepted by one [`ScratchStore::write_batch`] call.
pub const MAX_BATCH: usize = 16;
/// Maximum payload bytes stored in one snapshot.
pub const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;

const MAGIC: [u8; 4] = *b"MCS1";
const HEADER_LEN: usize = 4 + 8 + 8 + 4;
const MARKER_MAGIC: &str = "mocraft-scratch-session";
const SLOT_PREFIX: &str = "slot-";
const SLOT_SUFFIX: &str = ".bin";

#[derive(Debug)]
pub enum ScratchError {
    Io(std::io::Error),
    InvalidSession,
    BatchTooLarge,
    SnapshotTooLarge,
    OutOfSlots,
}

impl fmt::Display for ScratchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "scratch io error: {e}"),
            Self::InvalidSession => f.write_str("invalid scratch session name"),
            Self::BatchTooLarge => write!(f, "snapshot batch exceeds {MAX_BATCH} items"),
            Self::SnapshotTooLarge => f.write_str("snapshot exceeds size limit"),
            Self::OutOfSlots => f.write_str("no free snapshot slots"),
        }
    }
}

impl std::error::Error for ScratchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ScratchError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// FNV-1a 64-bit content checksum; detects corruption, not tampering.
#[must_use]
pub fn content_checksum(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checksum(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub sequence: u64,
    pub checksum: Checksum,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Latest {
    pub snapshot: Option<Snapshot>,
    pub skipped_corrupt: usize,
}

#[derive(Clone, Debug)]
pub struct ScratchStore {
    session_dir: PathBuf,
    next_sequence: u64,
}

impl ScratchStore {
    pub fn open(root: &Path, session: &str) -> Result<Self, ScratchError> {
        if !valid_session_name(session) {
            return Err(ScratchError::InvalidSession);
        }
        let session_dir = root.join(session);
        fs::create_dir_all(&session_dir)?;
        cleanup_temp_files(&session_dir);
        let next_sequence = next_sequence(&session_dir)?;
        Ok(Self {
            session_dir,
            next_sequence,
        })
    }

    /// Write one snapshot and return its content checksum.
    pub fn write(&mut self, bytes: &[u8]) -> Result<Checksum, ScratchError> {
        let mut written = self.write_batch(&[bytes])?;
        written.pop().ok_or(ScratchError::OutOfSlots)
    }

    /// Atomically write up to [`MAX_BATCH`] snapshots, reusing freed slots.
    pub fn write_batch(&mut self, snapshots: &[&[u8]]) -> Result<Vec<Checksum>, ScratchError> {
        if snapshots.len() > MAX_BATCH {
            return Err(ScratchError::BatchTooLarge);
        }
        for bytes in snapshots {
            if bytes.len() > MAX_SNAPSHOT_BYTES {
                return Err(ScratchError::SnapshotTooLarge);
            }
        }
        let mut used = used_slots(&self.session_dir)?;
        let mut checksums = Vec::with_capacity(snapshots.len());
        for bytes in snapshots {
            let slot = lowest_free_slot(&used)?;
            let checksum = content_checksum(bytes);
            let sequence = self.next_sequence;
            let encoded = encode_snapshot(sequence, checksum, bytes)?;
            let target = self.session_dir.join(slot_name(slot));
            write_file_atomic(&self.session_dir, &target, &encoded)?;
            used.insert(slot);
            self.next_sequence = sequence.checked_add(1).ok_or(ScratchError::OutOfSlots)?;
            checksums.push(Checksum(checksum));
        }
        Ok(checksums)
    }

    /// Valid snapshots, newest first, plus the number of corrupt files skipped.
    pub fn load_valid(&self) -> Result<(Vec<Snapshot>, usize), ScratchError> {
        let mut valid = Vec::new();
        let mut skipped = 0usize;
        for entry in fs::read_dir(&self.session_dir)? {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !is_file || slot_number(name).is_none() {
                continue;
            }
            match read_snapshot(&entry.path()) {
                Ok(snapshot) => valid.push(snapshot),
                Err(()) => skipped += 1,
            }
        }
        valid.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.sequence));
        Ok((valid, skipped))
    }

    /// Newest valid snapshot, skipping corrupt files without panicking.
    pub fn load_latest(&self) -> Result<Latest, ScratchError> {
        let (mut valid, skipped_corrupt) = self.load_valid()?;
        let snapshot = if valid.is_empty() {
            None
        } else {
            Some(valid.remove(0))
        };
        Ok(Latest {
            snapshot,
            skipped_corrupt,
        })
    }

    /// Delete all but the newest `keep` slot files, freeing their slots.
    pub fn prune_keep(&self, keep: usize) -> Result<usize, ScratchError> {
        let mut entries: Vec<(u64, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&self.session_dir)? {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if slot_number(name).is_none() {
                continue;
            }
            let path = entry.path();
            let sequence = read_header(&path).map_or(0, |header| header.0);
            entries.push((sequence, path));
        }
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        let mut removed = 0usize;
        for (_, path) in entries.into_iter().skip(keep) {
            match fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(removed)
    }

    /// Refresh the session heartbeat marker for abandoned-session pruning.
    pub fn touch(&self, now_secs: u64) -> Result<(), ScratchError> {
        let path = self.session_dir.join("marker");
        let body = format!("{MARKER_MAGIC}\nupdated {now_secs}\n");
        write_file_atomic(&self.session_dir, &path, body.as_bytes())
    }
}

/// Remove session directories whose marker is older than `max_age_secs`.
/// Directories without a valid marker are left untouched.
pub fn prune_abandoned(
    root: &Path,
    now_secs: u64,
    max_age_secs: u64,
) -> Result<Vec<String>, ScratchError> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut removed = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let path = entry.path();
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !valid_session_name(name) {
            continue;
        }
        let Some(updated) = read_marker(&path) else {
            continue;
        };
        if now_secs.saturating_sub(updated) > max_age_secs {
            fs::remove_dir_all(&path)?;
            removed.push(name.to_owned());
        }
    }
    Ok(removed)
}

fn valid_session_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn slot_name(slot: u64) -> String {
    format!("{SLOT_PREFIX}{slot:06}{SLOT_SUFFIX}")
}

fn slot_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix(SLOT_PREFIX)?.strip_suffix(SLOT_SUFFIX)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn lowest_free_slot(used: &BTreeSet<u64>) -> Result<u64, ScratchError> {
    let mut slot = 0u64;
    loop {
        if !used.contains(&slot) {
            return Ok(slot);
        }
        slot = slot.checked_add(1).ok_or(ScratchError::OutOfSlots)?;
    }
}

fn used_slots(dir: &Path) -> Result<BTreeSet<u64>, ScratchError> {
    let mut used = BTreeSet::new();
    for entry in fs::read_dir(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if let Some(slot) = slot_number(name) {
            used.insert(slot);
        }
    }
    Ok(used)
}

fn next_sequence(dir: &Path) -> Result<u64, ScratchError> {
    let mut max = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if slot_number(name).is_none() {
            continue;
        }
        if let Some((sequence, _, _)) = read_header(&entry.path()) {
            max = max.max(sequence);
        }
    }
    Ok(max.saturating_add(1))
}

fn read_header(path: &Path) -> Option<(u64, u64, usize)> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; HEADER_LEN];
    file.read_exact(&mut header).ok()?;
    if header[..4] != MAGIC {
        return None;
    }
    let sequence = u64::from_le_bytes(header[4..12].try_into().ok()?);
    let checksum = u64::from_le_bytes(header[12..20].try_into().ok()?);
    let len = u32::from_le_bytes(header[20..24].try_into().ok()?) as usize;
    Some((sequence, checksum, len))
}

fn encode_snapshot(sequence: u64, checksum: u64, payload: &[u8]) -> Result<Vec<u8>, ScratchError> {
    let len = u32::try_from(payload.len()).map_err(|_| ScratchError::SnapshotTooLarge)?;
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&checksum.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

fn read_snapshot(path: &Path) -> Result<Snapshot, ()> {
    let metadata = fs::metadata(path).map_err(|_| ())?;
    let limit = (HEADER_LEN as u64).saturating_add(MAX_SNAPSHOT_BYTES as u64);
    if metadata.len() < HEADER_LEN as u64 || metadata.len() > limit {
        return Err(());
    }
    let data = fs::read(path).map_err(|_| ())?;
    if data.len() < HEADER_LEN || data[..4] != MAGIC {
        return Err(());
    }
    let sequence = u64::from_le_bytes(data[4..12].try_into().map_err(|_| ())?);
    let expected = u64::from_le_bytes(data[12..20].try_into().map_err(|_| ())?);
    let len = u32::from_le_bytes(data[20..24].try_into().map_err(|_| ())?) as usize;
    let payload = &data[HEADER_LEN..];
    if payload.len() != len || content_checksum(payload) != expected {
        return Err(());
    }
    Ok(Snapshot {
        sequence,
        checksum: Checksum(expected),
        bytes: payload.to_vec(),
    })
}

fn read_marker(session_dir: &Path) -> Option<u64> {
    let text = fs::read_to_string(session_dir.join("marker")).ok()?;
    let mut lines = text.lines();
    if lines.next()? != MARKER_MAGIC {
        return None;
    }
    let updated = lines.next()?.strip_prefix("updated ")?.trim();
    updated.parse().ok()
}

fn write_file_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> Result<(), ScratchError> {
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(dir)?;
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("snapshot");
    let tmp = dir.join(format!(
        ".tmp-{}-{}-{name}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let written = File::create(&tmp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()
    });
    if let Err(error) = written {
        let _ = fs::remove_file(&tmp);
        return Err(error.into());
    }
    if let Err(error) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(error.into());
    }
    #[cfg(unix)]
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
    Ok(())
}

fn cleanup_temp_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let is_tmp = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(".tmp-"));
        if is_tmp {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "mocraft-scratch-{tag}-{}-{}-{}",
                std::process::id(),
                stamp,
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn slot_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read dir")
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
            .filter(|name| slot_number(name).is_some())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn round_trip_recovers_latest_from_new_store_instance() {
        let temp = TempDir::new("roundtrip");
        let root = temp.0.join("scratch");
        let mut store = ScratchStore::open(&root, "active").expect("open");
        store.write(b"first").expect("write first");
        let checksum = store.write(b"second").expect("write second");
        assert_eq!(checksum, Checksum(content_checksum(b"second")));

        let reopened = ScratchStore::open(&root, "active").expect("reopen");
        let latest = reopened.load_latest().expect("latest");
        assert_eq!(latest.skipped_corrupt, 0);
        let snapshot = latest.snapshot.expect("snapshot");
        assert_eq!(snapshot.bytes, b"second");
        assert_eq!(snapshot.sequence, 2);
        assert_eq!(snapshot.checksum, checksum);
    }

    #[test]
    fn corrupt_newest_snapshot_is_skipped_and_previous_restored() {
        let temp = TempDir::new("corrupt");
        let root = temp.0.join("scratch");
        let mut store = ScratchStore::open(&root, "active").expect("open");
        store.write(b"good").expect("write good");
        store.write(b"newer").expect("write newer");
        let session_dir = root.join("active");
        let newest = session_dir.join(slot_name(1));
        let mut bytes = fs::read(&newest).expect("read newest");
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&newest, bytes).expect("corrupt newest");
        fs::write(session_dir.join(slot_name(2)), b"garbage").expect("garbage slot");

        let reopened = ScratchStore::open(&root, "active").expect("reopen");
        let latest = reopened.load_latest().expect("latest");
        assert_eq!(latest.skipped_corrupt, 2);
        let snapshot = latest.snapshot.expect("fallback snapshot");
        assert_eq!(snapshot.bytes, b"good");
        assert_eq!(snapshot.sequence, 1);
    }

    #[test]
    fn free_list_reuses_freed_slots_and_batch_is_bounded() {
        let temp = TempDir::new("slots");
        let root = temp.0.join("scratch");
        let mut store = ScratchStore::open(&root, "active").expect("open");
        let too_many: Vec<&[u8]> = (0..=MAX_BATCH).map(|_| &b"x"[..]).collect();
        assert!(matches!(
            store.write_batch(&too_many),
            Err(ScratchError::BatchTooLarge)
        ));
        assert!(slot_files(&root.join("active")).is_empty());

        store
            .write_batch(&[&b"a"[..], &b"b"[..], &b"c"[..]])
            .expect("batch");
        assert_eq!(
            slot_files(&root.join("active")),
            vec!["slot-000000.bin", "slot-000001.bin", "slot-000002.bin"]
        );
        assert_eq!(store.prune_keep(1).expect("prune"), 2);
        store.write(b"d").expect("write after prune");
        let files = slot_files(&root.join("active"));
        assert_eq!(files, vec!["slot-000000.bin", "slot-000002.bin"]);
        let stale_tmp = root.join("active").join(".tmp-stale");
        fs::write(&stale_tmp, b"x").expect("stale tmp");
        let reopened = ScratchStore::open(&root, "active").expect("reopen");
        assert!(!stale_tmp.exists());
        let latest = reopened.load_latest().expect("latest");
        assert_eq!(latest.snapshot.expect("snapshot").bytes, b"d");
    }

    #[test]
    fn abandoned_sessions_are_pruned_by_marker_age_only() {
        let temp = TempDir::new("prune");
        let root = temp.0.join("scratch");
        let mut old = ScratchStore::open(&root, "old_session").expect("old");
        old.write(b"old").expect("write old");
        old.touch(100).expect("touch old");
        let fresh = ScratchStore::open(&root, "fresh_session").expect("fresh");
        fresh.touch(900).expect("touch fresh");
        let unrelated = root.join("not-a-session");
        fs::create_dir_all(&unrelated).expect("unrelated");
        fs::write(unrelated.join("keep.txt"), b"x").expect("keep");

        let removed = prune_abandoned(&root, 1000, 500).expect("prune abandoned");
        assert_eq!(removed, vec!["old_session".to_owned()]);
        assert!(!root.join("old_session").exists());
        assert!(root.join("fresh_session").exists());
        assert!(unrelated.join("keep.txt").exists());
    }

    #[test]
    fn invalid_session_names_and_oversized_payloads_are_rejected() {
        let temp = TempDir::new("invalid");
        let root = temp.0.join("scratch");
        let long = "x".repeat(65);
        for name in ["", "../escape", "a/b", "space name", long.as_str()] {
            assert!(matches!(
                ScratchStore::open(&root, name),
                Err(ScratchError::InvalidSession)
            ));
        }
        let mut store = ScratchStore::open(&root, "active").expect("open");
        let huge = vec![0u8; MAX_SNAPSHOT_BYTES + 1];
        assert!(matches!(
            store.write(&huge),
            Err(ScratchError::SnapshotTooLarge)
        ));
        assert!(matches!(
            prune_abandoned(&root.join("missing"), 1, 1),
            Ok(removed) if removed.is_empty()
        ));
    }
}
