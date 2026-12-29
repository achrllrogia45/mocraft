//! Project packages and linked resources in a `mocraft_io::container` MOCF container.
//!
//! Layout (all integers little-endian; per-chunk CRC32 is provided by the container):
//! - `PROJ` — serialized project bytes (version 1 from [`crate::save_project`]).
//! - `MANI` — manifest version u16 (1), resource count u32, then per resource:
//!   id len u32 + UTF-8 id, path len u32 + UTF-8 relative path, byte length u64,
//!   checksum u64 (FNV-1a 64-bit, [`mocraft_core::scratch::content_checksum`]).
//! - `RES ` — resource id len u32 + UTF-8 id, then the resource bytes.
//! - `END ` — optional terminator; any chunk after it is rejected.
//!
//! Linked paths are relative to a caller-supplied base directory: no absolute
//! paths, root/prefix components, `.` or `..` segments, empty segments,
//! backslashes, NUL, or symlink escapes out of the base. Package parsing caps
//! entry count, per-entry size, and total size.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mocraft_core::scratch::content_checksum;
use mocraft_io::IoError;
use mocraft_io::container::{ContainerReader, ContainerWriter, MAX_CHUNK_PAYLOAD, MAX_FILE_SIZE};

use crate::ProjectError;

const VERSION: u16 = 1;
const MAX_RESOURCES: usize = 4096;
const MAX_ID_BYTES: usize = 256;
const MAX_PATH_BYTES: usize = 1024;
const MAX_PROJECT_BYTES: usize = MAX_CHUNK_PAYLOAD;
const MAX_RESOURCE_BYTES: usize = MAX_CHUNK_PAYLOAD - 4 - MAX_ID_BYTES;
const MAX_TOTAL_RESOURCE_BYTES: usize = 256 * 1024 * 1024;

/// Metadata and content digest of one linked resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedResource {
    pub id: String,
    pub relative_path: String,
    pub byte_len: u64,
    pub checksum: u64,
}

/// Versioned list of linked resources for a packaged project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageManifest {
    pub version: u16,
    pub resources: Vec<LinkedResource>,
}

/// Input describing a linked resource and its bytes for [`pack_project`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedResourceInput<'a> {
    pub id: &'a str,
    pub relative_path: &'a str,
    pub bytes: &'a [u8],
}

/// A parsed package: original project bytes, manifest, and verified resource bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnpackedPackage {
    pub project_bytes: Vec<u8>,
    pub manifest: PackageManifest,
    pub resources: Vec<(LinkedResource, Vec<u8>)>,
}

/// Errors from package packing, unpacking, and linked-file access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackageError {
    InvalidPath(String),
    DuplicateId(String),
    DuplicatePath(String),
    ChecksumMismatch(String),
    SizeMismatch(String),
    File(String),
    Package(ProjectError),
}

impl fmt::Display for PackageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(path) => write!(f, "invalid linked path: {path}"),
            Self::DuplicateId(id) => write!(f, "duplicate resource id: {id}"),
            Self::DuplicatePath(path) => write!(f, "duplicate linked path: {path}"),
            Self::ChecksumMismatch(id) => write!(f, "checksum mismatch for resource {id}"),
            Self::SizeMismatch(id) => write!(f, "size mismatch for resource {id}"),
            Self::File(msg) => write!(f, "linked file error: {msg}"),
            Self::Package(err) => write!(f, "package error: {err}"),
        }
    }
}

impl std::error::Error for PackageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Package(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ProjectError> for PackageError {
    fn from(err: ProjectError) -> Self {
        Self::Package(err)
    }
}

impl From<IoError> for PackageError {
    fn from(err: IoError) -> Self {
        Self::Package(ProjectError::Io(err))
    }
}

fn package_err(msg: &'static str) -> PackageError {
    PackageError::Package(ProjectError::Malformed(msg))
}

fn checked_string_len(len: usize, max: usize) -> Result<(), PackageError> {
    if len == 0 || len > max {
        Err(package_err("invalid package string length"))
    } else {
        Ok(())
    }
}

struct PayloadReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PayloadReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], PackageError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| package_err("length overflow"))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| package_err("truncated payload"))?;
        self.pos = end;
        Ok(slice)
    }

    fn u16(&mut self) -> Result<u16, PackageError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, PackageError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, PackageError> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn string(&mut self, max: usize) -> Result<String, PackageError> {
        let len = self.u32()? as usize;
        checked_string_len(len, max)?;
        String::from_utf8(self.take(len)?.to_vec())
            .map_err(|_| package_err("invalid UTF-8 in package"))
    }

    fn rest(&mut self) -> Result<&'a [u8], PackageError> {
        let rest = self
            .bytes
            .get(self.pos..)
            .ok_or_else(|| package_err("truncated payload"))?;
        self.pos = self.bytes.len();
        Ok(rest)
    }

    fn done(&self) -> Result<(), PackageError> {
        if self.pos == self.bytes.len() {
            Ok(())
        } else {
            Err(package_err("trailing bytes in payload"))
        }
    }
}

fn push_string(out: &mut Vec<u8>, value: &str, max: usize) -> Result<(), PackageError> {
    checked_string_len(value.len(), max)?;
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

/// Validate a linked path against the base directory rules and return its parts.
fn validate_relative_path(relative_path: &str) -> Result<Vec<String>, PackageError> {
    if relative_path.is_empty()
        || relative_path.len() > MAX_PATH_BYTES
        || relative_path.contains('\0')
        || relative_path.contains('\\')
        || Path::new(relative_path).is_absolute()
    {
        return Err(PackageError::InvalidPath(relative_path.to_owned()));
    }
    if relative_path
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(PackageError::InvalidPath(relative_path.to_owned()));
    }
    let mut parts = Vec::new();
    for component in Path::new(relative_path).components() {
        match component {
            Component::Normal(part) => {
                let text = part
                    .to_str()
                    .ok_or_else(|| PackageError::InvalidPath(relative_path.to_owned()))?;
                parts.push(text.to_owned());
            }
            _ => return Err(PackageError::InvalidPath(relative_path.to_owned())),
        }
    }
    if parts.is_empty() {
        return Err(PackageError::InvalidPath(relative_path.to_owned()));
    }
    Ok(parts)
}

/// Resolve a validated relative path inside `base_dir`, rejecting symlink escapes.
fn resolve_linked_path(base_dir: &Path, parts: &[String]) -> Result<PathBuf, PackageError> {
    let mut current = base_dir.to_path_buf();
    for (depth, part) in parts.iter().enumerate() {
        current.push(part);
        if current.components().count() > base_dir.components().count() + depth + 1 {
            return Err(PackageError::InvalidPath(parts.join("/")));
        }
        let meta = fs::symlink_metadata(&current).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                PackageError::File(format!("linked path not found: {}", current.display()))
            } else {
                PackageError::File(format!("cannot inspect {}: {err}", current.display()))
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(PackageError::InvalidPath(parts.join("/")));
        }
        if depth + 1 < parts.len() && !meta.is_dir() {
            return Err(PackageError::InvalidPath(parts.join("/")));
        }
    }
    Ok(current)
}

/// Resolve a linked path that may name a not-yet-existing file (for write-back).
fn resolve_new_linked_path(base_dir: &Path, parts: &[String]) -> Result<PathBuf, PackageError> {
    let mut current = base_dir.to_path_buf();
    for (depth, part) in parts.iter().enumerate() {
        current.push(part);
        if current.components().count() > base_dir.components().count() + depth + 1 {
            return Err(PackageError::InvalidPath(parts.join("/")));
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(PackageError::InvalidPath(parts.join("/")));
                }
                if depth + 1 < parts.len() && !meta.is_dir() {
                    return Err(PackageError::InvalidPath(parts.join("/")));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if depth + 1 < parts.len() {
                    fs::create_dir_all(&current).map_err(|e| {
                        PackageError::File(format!("cannot create {}: {e}", current.display()))
                    })?;
                }
            }
            Err(err) => {
                return Err(PackageError::File(format!(
                    "cannot inspect {}: {err}",
                    current.display()
                )));
            }
        }
    }
    Ok(current)
}

/// Compute the checksum of a linked resource's bytes.
#[must_use]
pub fn linked_checksum(bytes: &[u8]) -> u64 {
    content_checksum(bytes)
}

/// Pack a serialized project and its linked resources into one MOCF container.
///
/// `project_bytes` must be non-empty and within `MAX_PROJECT_BYTES`. Resource
/// ids and relative paths are unique and validated; each resource's `byte_len`
/// and `checksum` are computed from `bytes` and stored in the manifest.
pub fn pack_project(
    project_bytes: &[u8],
    resources: &[LinkedResourceInput<'_>],
) -> Result<Vec<u8>, PackageError> {
    if project_bytes.is_empty() || project_bytes.len() > MAX_PROJECT_BYTES {
        return Err(package_err("invalid project size"));
    }
    if resources.len() > MAX_RESOURCES {
        return Err(package_err("too many resources"));
    }

    let mut writer = ContainerWriter::new();
    writer.push(*b"PROJ", project_bytes)?;

    let mut manifest = Vec::new();
    manifest.extend_from_slice(&VERSION.to_le_bytes());
    manifest.extend_from_slice(&(resources.len() as u32).to_le_bytes());
    let mut ids = HashSet::with_capacity(resources.len());
    let mut paths = HashSet::with_capacity(resources.len());
    let mut total = 0usize;
    let mut records = Vec::with_capacity(resources.len());

    for input in resources {
        validate_relative_path(input.relative_path)?;
        if !ids.insert(input.id) {
            return Err(PackageError::DuplicateId(input.id.to_owned()));
        }
        if !paths.insert(input.relative_path) {
            return Err(PackageError::DuplicatePath(input.relative_path.to_owned()));
        }
        total = total
            .checked_add(input.bytes.len())
            .ok_or_else(|| package_err("resource size overflow"))?;
        if input.bytes.len() > MAX_RESOURCE_BYTES || total > MAX_TOTAL_RESOURCE_BYTES {
            return Err(package_err("resource size limit exceeded"));
        }
        let entry = LinkedResource {
            id: input.id.to_owned(),
            relative_path: input.relative_path.to_owned(),
            byte_len: input.bytes.len() as u64,
            checksum: linked_checksum(input.bytes),
        };
        push_string(&mut manifest, &entry.id, MAX_ID_BYTES)?;
        push_string(&mut manifest, &entry.relative_path, MAX_PATH_BYTES)?;
        manifest.extend_from_slice(&entry.byte_len.to_le_bytes());
        manifest.extend_from_slice(&entry.checksum.to_le_bytes());
        records.push((entry, input.bytes));
    }
    writer.push(*b"MANI", &manifest)?;

    for (entry, bytes) in records {
        let mut payload = Vec::with_capacity(4 + entry.id.len() + bytes.len());
        push_string(&mut payload, &entry.id, MAX_ID_BYTES)?;
        payload.extend_from_slice(bytes);
        writer.push(*b"RES ", &payload)?;
    }
    writer.push(*b"END ", &[])?;

    let out = writer.finish();
    if out.len() > MAX_FILE_SIZE {
        return Err(IoError::TooLarge {
            what: "container file",
            limit: MAX_FILE_SIZE,
        }
        .into());
    }
    Ok(out)
}

/// Unpack and verify a package container with bounded counts and sizes.
pub fn unpack_project(bytes: &[u8]) -> Result<UnpackedPackage, PackageError> {
    let mut reader = ContainerReader::new(bytes)?;
    let mut project_bytes = None;
    let mut manifest_bytes = None;
    let mut res_chunks = Vec::new();
    let mut ended = false;

    while let Some(chunk) = reader.next_chunk()? {
        if ended {
            return Err(package_err("chunk after END"));
        }
        match &chunk.kind {
            b"PROJ" if project_bytes.is_none() => {
                if chunk.payload.is_empty() || chunk.payload.len() > MAX_PROJECT_BYTES {
                    return Err(package_err("invalid project size"));
                }
                project_bytes = Some(chunk.payload);
            }
            b"PROJ" => return Err(package_err("duplicate PROJ chunk")),
            b"MANI" if manifest_bytes.is_none() => manifest_bytes = Some(chunk.payload),
            b"MANI" => return Err(package_err("duplicate MANI chunk")),
            b"RES " => {
                if res_chunks.len() >= MAX_RESOURCES {
                    return Err(package_err("too many resources"));
                }
                res_chunks.push(chunk.payload);
            }
            b"END " => ended = true,
            other => return Err(ProjectError::UnknownChunk(*other).into()),
        }
    }

    let project_bytes = project_bytes.ok_or_else(|| package_err("missing PROJ chunk"))?;
    let manifest_bytes = manifest_bytes.ok_or_else(|| package_err("missing MANI chunk"))?;
    let mut mani = PayloadReader::new(&manifest_bytes);
    let version = mani.u16()?;
    if version != VERSION {
        return Err(ProjectError::UnsupportedVersion(version).into());
    }
    let count = mani.u32()? as usize;
    if count > MAX_RESOURCES || count != res_chunks.len() {
        return Err(package_err("resource count mismatch"));
    }

    let mut entries = Vec::with_capacity(count);
    let mut ids = HashSet::with_capacity(count);
    let mut paths = HashSet::with_capacity(count);
    let mut total = 0usize;
    for _ in 0..count {
        let id = mani.string(MAX_ID_BYTES)?;
        let relative_path = mani.string(MAX_PATH_BYTES)?;
        validate_relative_path(&relative_path)?;
        let byte_len = mani.u64()?;
        let checksum = mani.u64()?;
        if !ids.insert(id.clone()) {
            return Err(PackageError::DuplicateId(id));
        }
        if !paths.insert(relative_path.clone()) {
            return Err(PackageError::DuplicatePath(relative_path));
        }
        let len = usize::try_from(byte_len).map_err(|_| package_err("resource too large"))?;
        if len > MAX_RESOURCE_BYTES {
            return Err(package_err("resource too large"));
        }
        total = total
            .checked_add(len)
            .ok_or_else(|| package_err("resource size overflow"))?;
        if total > MAX_TOTAL_RESOURCE_BYTES {
            return Err(package_err("total resource size limit exceeded"));
        }
        entries.push(LinkedResource {
            id,
            relative_path,
            byte_len,
            checksum,
        });
    }
    mani.done()?;

    let mut resources = Vec::with_capacity(count);
    for (entry, payload) in entries.into_iter().zip(res_chunks) {
        let mut res = PayloadReader::new(&payload);
        let id = res.string(MAX_ID_BYTES)?;
        if id != entry.id {
            return Err(package_err("resource id mismatch"));
        }
        let data = res.rest()?;
        if data.len() as u64 != entry.byte_len {
            return Err(PackageError::SizeMismatch(entry.id));
        }
        if linked_checksum(data) != entry.checksum {
            return Err(PackageError::ChecksumMismatch(entry.id));
        }
        resources.push((entry, data.to_vec()));
    }

    Ok(UnpackedPackage {
        project_bytes,
        manifest: PackageManifest {
            version,
            resources: resources.iter().map(|(entry, _)| entry.clone()).collect(),
        },
        resources,
    })
}

fn check_linked_bytes(entry: &LinkedResource, bytes: &[u8]) -> Result<(), PackageError> {
    if entry.byte_len > MAX_RESOURCE_BYTES as u64 || bytes.len() > MAX_RESOURCE_BYTES {
        return Err(package_err("resource too large"));
    }
    if bytes.len() as u64 != entry.byte_len {
        return Err(PackageError::SizeMismatch(entry.id.clone()));
    }
    if linked_checksum(bytes) != entry.checksum {
        return Err(PackageError::ChecksumMismatch(entry.id.clone()));
    }
    Ok(())
}

/// Verify that a linked file under `base_dir` matches its size and checksum.
pub fn verify_linked(base_dir: &Path, entry: &LinkedResource) -> Result<Vec<u8>, PackageError> {
    let parts = validate_relative_path(&entry.relative_path)?;
    let path = resolve_linked_path(base_dir, &parts)?;
    let meta = fs::metadata(&path)
        .map_err(|err| PackageError::File(format!("cannot inspect {}: {err}", path.display())))?;
    if meta.len() != entry.byte_len {
        return Err(PackageError::SizeMismatch(entry.id.clone()));
    }
    let bytes = fs::read(&path)
        .map_err(|err| PackageError::File(format!("cannot read {}: {err}", path.display())))?;
    check_linked_bytes(entry, &bytes)?;
    Ok(bytes)
}

/// Write `bytes` to the linked path under `base_dir` via a temp file + rename.
///
/// Checks the path rules and verifies `bytes` against the entry's size and
/// checksum before creating any file; removes the temp file on any failure.
pub fn write_back_linked(
    base_dir: &Path,
    entry: &LinkedResource,
    bytes: &[u8],
) -> Result<(), PackageError> {
    let parts = validate_relative_path(&entry.relative_path)?;
    check_linked_bytes(entry, bytes)?;
    let path = resolve_new_linked_path(base_dir, &parts)?;
    let dir = path
        .parent()
        .ok_or_else(|| PackageError::InvalidPath(entry.relative_path.clone()))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| PackageError::InvalidPath(entry.relative_path.clone()))?;
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(format!(
        ".{name}.tmp.{}.{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let written = File::create(&tmp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()
    });
    if let Err(err) = written {
        let _ = fs::remove_file(&tmp);
        return Err(PackageError::File(format!(
            "cannot write {}: {err}",
            tmp.display()
        )));
    }
    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(PackageError::File(format!(
            "cannot commit {}: {err}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempBase {
        path: PathBuf,
    }

    impl TempBase {
        fn new(tag: &str) -> Self {
            let unique = format!(
                "mocraft-pkg-{tag}-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(unique);
            fs::create_dir_all(&path).expect("create temp base");
            Self { path }
        }
    }

    impl Drop for TempBase {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn input<'a>(id: &'a str, path: &'a str, bytes: &'a [u8]) -> LinkedResourceInput<'a> {
        LinkedResourceInput {
            id,
            relative_path: path,
            bytes,
        }
    }

    fn push_str(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
    }

    fn explicit_container(manifest: &[u8], resources: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ContainerWriter::new();
        writer.push(*b"PROJ", b"p").unwrap();
        writer.push(*b"MANI", manifest).unwrap();
        for (id, bytes) in resources {
            let mut payload = Vec::new();
            push_str(&mut payload, id);
            payload.extend_from_slice(bytes);
            writer.push(*b"RES ", &payload).unwrap();
        }
        writer.push(*b"END ", &[]).unwrap();
        writer.finish()
    }

    fn manifest_for(entries: &[(String, String, u64, u64)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (id, path, len, checksum) in entries {
            push_str(&mut out, id);
            push_str(&mut out, path);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&checksum.to_le_bytes());
        }
        out
    }

    #[test]
    fn round_trip_preserves_project_and_resources() {
        let resources = [
            input("base", "layers/base.bin", b"alpha"),
            input("mask", "masks/m.bin", b""),
        ];
        let bytes = pack_project(b"project-bytes", &resources).expect("pack");
        let unpacked = unpack_project(&bytes).expect("unpack");

        assert_eq!(unpacked.project_bytes, b"project-bytes");
        assert_eq!(unpacked.manifest.version, VERSION);
        assert_eq!(unpacked.manifest.resources.len(), 2);
        assert_eq!(unpacked.manifest.resources[0].byte_len, 5);
        assert_eq!(
            unpacked.manifest.resources[0].checksum,
            linked_checksum(b"alpha")
        );
        assert_eq!(
            unpacked.resources[0],
            (unpacked.manifest.resources[0].clone(), b"alpha".to_vec())
        );
        assert_eq!(unpacked.resources[1].1, b"");

        let base = TempBase::new("rt");
        for (entry, data) in &unpacked.resources {
            write_back_linked(&base.path, entry, data).expect("write back");
            assert_eq!(verify_linked(&base.path, entry).expect("verify"), *data);
        }
        assert_eq!(
            fs::read(base.path.join("layers/base.bin")).unwrap(),
            b"alpha"
        );
        assert!(
            fs::read_dir(&base.path)
                .unwrap()
                .all(|e| { !e.unwrap().file_name().to_string_lossy().starts_with('.') })
        );
    }

    #[test]
    fn rejects_checksum_mismatch_on_unpack_and_verify() {
        let bytes = pack_project(b"p", &[input("a", "a.bin", b"hello")]).unwrap();
        let unpacked = unpack_project(&bytes).unwrap();
        let entry = &unpacked.manifest.resources[0];
        let bytes = explicit_container(
            &manifest_for(&[("a".into(), "a.bin".into(), 5, linked_checksum(b"hellx"))]),
            &[("a", b"hello")],
        );
        assert_eq!(
            unpack_project(&bytes),
            Err(PackageError::ChecksumMismatch("a".into()))
        );

        let base = TempBase::new("checksum");
        fs::write(base.path.join("a.bin"), b"hellx").unwrap();
        assert_eq!(
            verify_linked(&base.path, entry),
            Err(PackageError::ChecksumMismatch("a".into()))
        );
        assert_eq!(
            write_back_linked(&base.path, entry, b"hellx"),
            Err(PackageError::ChecksumMismatch("a".into()))
        );
        assert!(
            fs::read_dir(&base.path)
                .unwrap()
                .all(|e| { !e.unwrap().file_name().to_string_lossy().starts_with('.') })
        );
    }

    #[test]
    fn rejects_path_traversal_and_duplicates() {
        for bad in [
            "../x", "/abs", "a/../b", "a\\..\\b", ".", "", "a/./", "a\0b",
        ] {
            assert!(
                matches!(
                    pack_project(b"p", &[input("a", bad, b"x")]),
                    Err(PackageError::InvalidPath(_))
                ),
                "accepted {bad}"
            );
        }
        assert!(matches!(
            pack_project(
                b"p",
                &[input("a", "a.bin", b"1"), input("a", "b.bin", b"2")]
            ),
            Err(PackageError::DuplicateId(_))
        ));
        assert!(matches!(
            pack_project(
                b"p",
                &[input("a", "a.bin", b"1"), input("b", "a.bin", b"2")]
            ),
            Err(PackageError::DuplicatePath(_))
        ));
        let dup_id = manifest_for(&[
            ("a".into(), "a.bin".into(), 1, linked_checksum(b"x")),
            ("a".into(), "b.bin".into(), 1, linked_checksum(b"y")),
        ]);
        assert_eq!(
            unpack_project(&explicit_container(&dup_id, &[("a", b"x"), ("a", b"y")])),
            Err(PackageError::DuplicateId("a".into()))
        );
    }

    #[test]
    fn symlink_escape_is_rejected() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let base = TempBase::new("symlink");
            let outside = std::env::temp_dir().join(format!(
                "mocraft-pkg-outside-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            fs::write(&outside, b"secret").unwrap();
            symlink(&outside, base.path.join("link.bin")).unwrap();
            let entry = LinkedResource {
                id: "a".into(),
                relative_path: "link.bin".into(),
                byte_len: 6,
                checksum: linked_checksum(b"secret"),
            };
            assert!(matches!(
                verify_linked(&base.path, &entry),
                Err(PackageError::InvalidPath(_))
            ));
            assert!(matches!(
                write_back_linked(&base.path, &entry, b"secret"),
                Err(PackageError::InvalidPath(_))
            ));
            let _ = fs::remove_file(&outside);
        }
    }

    #[test]
    fn missing_and_size_mismatched_linked_files_fail() {
        let base = TempBase::new("missing");
        let entry = LinkedResource {
            id: "a".into(),
            relative_path: "a.bin".into(),
            byte_len: 3,
            checksum: linked_checksum(b"abc"),
        };
        assert!(matches!(
            verify_linked(&base.path, &entry),
            Err(PackageError::File(_))
        ));
        fs::write(base.path.join("a.bin"), b"ab").unwrap();
        assert_eq!(
            verify_linked(&base.path, &entry),
            Err(PackageError::SizeMismatch("a".into()))
        );
        assert!(matches!(
            write_back_linked(&base.path, &entry, &[0u8; MAX_RESOURCE_BYTES + 1]),
            Err(PackageError::Package(ProjectError::Malformed(_)))
        ));
    }

    #[test]
    fn enforces_entry_count_and_size_limits() {
        let bytes = vec![0u8; MAX_RESOURCE_BYTES + 1];
        assert!(matches!(
            pack_project(b"p", &[input("a", "a.bin", &bytes)]),
            Err(PackageError::Package(ProjectError::Malformed(_)))
        ));
        let oversized =
            manifest_for(&[("a".into(), "a.bin".into(), MAX_RESOURCE_BYTES as u64 + 1, 0)]);
        assert_eq!(
            unpack_project(&explicit_container(&oversized, &[("a", b"x")])),
            Err(PackageError::Package(ProjectError::Malformed(
                "resource too large"
            )))
        );
        let count = MAX_TOTAL_RESOURCE_BYTES / MAX_RESOURCE_BYTES + 1;
        let sum_overflow = manifest_for(
            &(0..count)
                .map(|i| {
                    (
                        format!("r{i}"),
                        format!("{i}.bin"),
                        MAX_RESOURCE_BYTES as u64,
                        0,
                    )
                })
                .collect::<Vec<_>>(),
        );
        let res_ids: Vec<String> = (0..count).map(|i| format!("r{i}")).collect();
        let res_chunks: Vec<(&str, &[u8])> = res_ids
            .iter()
            .map(|id| (id.as_str(), b"".as_slice()))
            .collect();
        assert_eq!(
            unpack_project(&explicit_container(&sum_overflow, &res_chunks)),
            Err(PackageError::Package(ProjectError::Malformed(
                "total resource size limit exceeded"
            )))
        );
        let many: Vec<_> = (0..=MAX_RESOURCES)
            .map(|i| (format!("r{i}"), format!("{i}.bin"), 0, linked_checksum(b"")))
            .collect();
        let mut writer = ContainerWriter::new();
        writer.push(*b"PROJ", b"p").unwrap();
        writer.push(*b"MANI", &manifest_for(&many)).unwrap();
        assert!(matches!(
            unpack_project(&writer.finish()),
            Err(PackageError::Package(ProjectError::Malformed(_)))
        ));
    }

    #[test]
    fn rejects_malformed_manifest_and_corrupt_resource_payload() {
        let bytes = pack_project(b"p", &[input("a", "a.bin", b"abc")]).unwrap();
        let mut reader = ContainerReader::new(&bytes).unwrap();
        let mut writer = ContainerWriter::new();
        while let Some(chunk) = reader.next_chunk().unwrap() {
            if chunk.kind == *b"RES " {
                writer
                    .push(chunk.kind, &chunk.payload[..chunk.payload.len() - 1])
                    .unwrap();
            } else {
                writer.push(chunk.kind, &chunk.payload).unwrap();
            }
        }
        assert_eq!(
            unpack_project(&writer.finish()),
            Err(PackageError::SizeMismatch("a".into()))
        );

        let bad_version = manifest_for(&[]);
        let mut bytes = bad_version;
        bytes[0] ^= 0x01;
        assert!(matches!(
            unpack_project(&explicit_container(&bytes, &[])),
            Err(PackageError::Package(ProjectError::UnsupportedVersion(_)))
        ));

        let traversal = manifest_for(&[(
            "a".into(),
            "../escape.bin".into(),
            3,
            linked_checksum(b"abc"),
        )]);
        assert!(matches!(
            unpack_project(&explicit_container(&traversal, &[("a", b"abc")])),
            Err(PackageError::InvalidPath(_))
        ));

        let mut writer = ContainerWriter::new();
        writer.push(*b"PROJ", b"p").unwrap();
        writer.push(*b"MANI", &manifest_for(&[])).unwrap();
        writer.push(*b"END ", &[]).unwrap();
        writer.push(*b"RES ", b"late").unwrap();
        assert!(matches!(
            unpack_project(&writer.finish()),
            Err(PackageError::Package(ProjectError::Malformed(_)))
        ));
    }
}
