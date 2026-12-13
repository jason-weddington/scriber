//! The data folder over `std::fs`, plus the engine's private tracked
//! persistence boundary for durable update-install flushes.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use scriber_core::ports::{Encoder, Files, PortError, fail};
use scriber_core::sync::lock;

/// The data folder at a root the consumer chooses; the layout inside it is
/// [`scriber_core::store`]'s.
pub struct DataDir {
    root: PathBuf,
    next_partial: AtomicU64,
}

impl DataDir {
    /// The data folder at `root`, which need not exist yet.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            next_partial: AtomicU64::new(0),
        }
    }

    /// The folder's root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Lists entries in `folder` without creating a missing directory: a
    /// missing directory returns empty.
    pub(crate) fn list_existing(&self, folder: &str) -> Result<Vec<String>, PortError> {
        match std::fs::read_dir(self.root.join(folder)) {
            Ok(entries) => {
                let names = entries.flatten().map(|e| e.file_name().into_string());
                Ok(names.flatten().collect())
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(fail(e)),
        }
    }
}

impl Files for DataDir {
    fn read(&self, path: &str) -> Result<Vec<u8>, PortError> {
        std::fs::read(self.root.join(path)).map_err(fail)
    }

    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
        let file = self.root.join(path);
        std::fs::create_dir_all(file.parent().unwrap_or(&self.root)).map_err(fail)?;
        std::fs::write(file, bytes).map_err(fail)
    }

    fn list(&self, folder: &str) -> Result<Vec<String>, PortError> {
        // Made if missing: the port promises a missing folder lists empty.
        std::fs::create_dir_all(self.root.join(folder)).map_err(fail)?;
        let entries = std::fs::read_dir(self.root.join(folder)).map_err(fail)?;
        let names = entries.flatten().map(|e| e.file_name().into_string());
        Ok(names.flatten().collect())
    }

    fn remove(&self, path: &str) -> Result<(), PortError> {
        std::fs::remove_file(self.root.join(path)).map_err(fail)
    }

    fn append(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
        let file = OpenOptions::new().append(true).open(self.root.join(path));
        file.map_err(fail)?.write_all(bytes).map_err(fail)
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), PortError> {
        std::fs::rename(self.root.join(from), self.root.join(to)).map_err(fail)
    }

    fn reserve_partial(&self, target: &str) -> Result<Option<String>, PortError> {
        let seq = self.next_partial.fetch_add(1, Ordering::Relaxed);
        let partial = format!("{target}.part.{}.{seq}", std::process::id());
        let file = self.root.join(&partial);
        std::fs::create_dir_all(file.parent().unwrap_or(&self.root)).map_err(fail)?;
        match OpenOptions::new().write(true).create_new(true).open(&file) {
            Ok(_handle) => Ok(Some(partial)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(None),
            Err(e) => Err(fail(e)),
        }
    }

    fn sync(&self, path: &str) -> Result<(), PortError> {
        File::open(self.root.join(path))
            .map_err(fail)?
            .sync_all()
            .map_err(fail)
    }
}

/// Underlying storage for [`TrackedFiles`]: [`DataDir`] in production and
/// recording/failing/barrier wrappers in crate-private tests.
pub(crate) trait PersistenceBackend: Files + Send + Sync {
    fn root(&self) -> &Path;
    fn list_existing(&self, folder: &str) -> Result<Vec<String>, PortError>;
    fn path_is_file(&self, path: &Path) -> bool;
    fn path_is_dir(&self, path: &Path) -> bool;
}

impl PersistenceBackend for DataDir {
    fn root(&self) -> &Path {
        self.root()
    }

    fn list_existing(&self, folder: &str) -> Result<Vec<String>, PortError> {
        Self::list_existing(self, folder)
    }

    fn path_is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn path_is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
}

/// Normalizes a relative path and returns `Some` iff it falls within the
/// engine-owned durability scope: `settings.json`, `settings.json.partial`,
/// and the `library` tree.
fn tracked_rel(path: &str) -> Option<String> {
    if path.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        parts.push(part);
    }
    let normalized = parts.join("/");
    (normalized == "settings.json"
        || normalized == "settings.json.partial"
        || normalized == "library"
        || normalized.starts_with("library/"))
    .then_some(normalized)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum DirTarget {
    /// A directory at or below the data root (`""` names the data root itself).
    InRoot(String),
    /// An ancestor strictly above the data root (`depth_above == 1` is `root.parent()`).
    AboveRoot { depth_above: usize, path: PathBuf },
}

impl DirTarget {
    fn sync_key(&self) -> (u8, Reverse<usize>, usize, &str) {
        match self {
            Self::InRoot(rel) => {
                let depth = if rel.is_empty() {
                    0
                } else {
                    rel.split('/').count()
                };
                (0, Reverse(depth), 0, rel.as_str())
            }
            Self::AboveRoot { depth_above, path } => (
                1,
                Reverse(0),
                *depth_above,
                path.to_str().unwrap_or_default(),
            ),
        }
    }

    fn sync_path(&self) -> String {
        match self {
            Self::InRoot(rel) => rel.clone(),
            Self::AboveRoot { path, .. } => path.to_string_lossy().into_owned(),
        }
    }

    fn fs_path(&self, root: &Path) -> PathBuf {
        match self {
            Self::InRoot(rel) => root.join(rel),
            Self::AboveRoot { path, .. } => path.clone(),
        }
    }
}

fn parent_in_root(rel: &str) -> DirTarget {
    match rel.rsplit_once('/') {
        Some((parent, _)) => DirTarget::InRoot(parent.to_string()),
        None => DirTarget::InRoot(String::new()),
    }
}

fn parent_of_dir(dir: &DirTarget, root: &Path) -> Option<DirTarget> {
    match dir {
        DirTarget::InRoot(rel) => match rel.as_str() {
            "" => Some(DirTarget::AboveRoot {
                depth_above: 1,
                path: root.parent()?.to_path_buf(),
            }),
            non_empty => Some(parent_in_root(non_empty)),
        },
        DirTarget::AboveRoot { depth_above, path } => Some(DirTarget::AboveRoot {
            depth_above: depth_above.saturating_add(1),
            path: path.parent()?.to_path_buf(),
        }),
    }
}

#[derive(Default)]
struct DirtySet {
    files: BTreeSet<String>,
    dirs: BTreeSet<DirTarget>,
}

/// Private engine persistence boundary wrapping [`PersistenceBackend`].
///
/// Tracks surviving file and directory obligations inside `settings.json`,
/// `settings.json.partial` and `library/**` (including created ancestor
/// directories up through the data root's parent when a tracked save created
/// the data root), keeps `Files::list` side-effect-free on missing folders,
/// and flushes distinct obligations files-before-directories and
/// children-before-ancestors on demand.
pub(crate) struct TrackedFiles {
    backend: Arc<dyn PersistenceBackend>,
    dirty: Mutex<DirtySet>,
}

impl TrackedFiles {
    pub(crate) fn new(backend: Arc<dyn PersistenceBackend>) -> Self {
        Self {
            backend,
            dirty: Mutex::default(),
        }
    }

    pub(crate) fn new_data_dir(root: PathBuf) -> Self {
        Self::new(Arc::new(DataDir::new(root)))
    }

    pub(crate) fn root(&self) -> &Path {
        self.backend.root()
    }

    fn observe_missing_ancestors(&self, rel_file: &str) -> Vec<DirTarget> {
        let root = self.backend.root();
        let mut missing = Vec::new();
        let mut current = Some(parent_in_root(rel_file));
        while let Some(dir) = current {
            if self.backend.path_is_dir(&dir.fs_path(root)) {
                break;
            }
            let next = parent_of_dir(&dir, root);
            missing.push(dir);
            current = next;
        }
        missing
    }

    fn record_created_ancestry(&self, dirty: &mut DirtySet, missing_dirs: &[DirTarget]) {
        let root = self.backend.root();
        for dir in missing_dirs {
            if self.backend.path_is_dir(&dir.fs_path(root)) {
                let _added_dir = dirty.dirs.insert(dir.clone());
                if let Some(parent) = parent_of_dir(dir, root) {
                    let _added_parent = dirty.dirs.insert(parent);
                }
            }
        }
    }

    fn record_file_effect(&self, rel: &str, existed_before: bool, missing_dirs: &[DirTarget]) {
        let root = self.backend.root();
        let mut dirty = lock(&self.dirty);
        self.record_created_ancestry(&mut dirty, missing_dirs);
        if self.backend.path_is_file(&root.join(rel)) {
            let _added_file = dirty.files.insert(rel.to_string());
            if !existed_before {
                let _added_parent = dirty.dirs.insert(parent_in_root(rel));
            }
        }
    }

    /// Flushes all distinct unsynced tracked files and affected directories in
    /// dependency order (files before directories, children before ancestors).
    ///
    /// On sync failure, obligations that succeeded before the error are
    /// cleared while the failed obligation and all unattempted obligations
    /// (including every ancestor dependency of unsynced children) remain dirty
    /// for retry.
    pub(crate) fn flush_dirty(&self) -> Result<(), PortError> {
        let (files, mut dirs) = {
            let dirty = lock(&self.dirty);
            (
                dirty.files.iter().cloned().collect::<Vec<_>>(),
                dirty.dirs.iter().cloned().collect::<Vec<_>>(),
            )
        };
        dirs.sort_by(|a, b| a.sync_key().cmp(&b.sync_key()));
        for file in files {
            self.backend.sync(&file)?;
            let _removed = lock(&self.dirty).files.remove(&file);
        }
        for dir in dirs {
            let path = dir.sync_path();
            self.backend.sync(&path)?;
            let _removed = lock(&self.dirty).dirs.remove(&dir);
        }
        Ok(())
    }
}

impl Files for TrackedFiles {
    fn read(&self, path: &str) -> Result<Vec<u8>, PortError> {
        self.backend.read(path)
    }

    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
        let Some(rel) = tracked_rel(path) else {
            return self.backend.write(path, bytes);
        };
        let existed_before = self.backend.path_is_file(&self.backend.root().join(&rel));
        let missing_dirs = self.observe_missing_ancestors(&rel);
        let result = self.backend.write(path, bytes);
        self.record_file_effect(&rel, existed_before, &missing_dirs);
        result
    }

    fn list(&self, folder: &str) -> Result<Vec<String>, PortError> {
        self.backend.list_existing(folder)
    }

    fn remove(&self, path: &str) -> Result<(), PortError> {
        let rel = tracked_rel(path);
        let result = self.backend.remove(path);
        if let Some(rel) = rel
            && result.is_ok()
        {
            let mut dirty = lock(&self.dirty);
            let _removed = dirty.files.remove(&rel);
            let _inserted = dirty.dirs.insert(parent_in_root(&rel));
        }
        result
    }

    fn append(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
        let Some(rel) = tracked_rel(path) else {
            return self.backend.append(path, bytes);
        };
        let result = self.backend.append(path, bytes);
        if self.backend.path_is_file(&self.backend.root().join(&rel)) {
            let _inserted = lock(&self.dirty).files.insert(rel);
        }
        result
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), PortError> {
        let from_rel = tracked_rel(from);
        let to_rel = tracked_rel(to);
        let result = self.backend.rename(from, to);
        if from_rel.is_some() || to_rel.is_some() {
            let mut dirty = lock(&self.dirty);
            if result.is_ok() {
                if let Some(src) = from_rel {
                    let _removed = dirty.files.remove(&src);
                    let _inserted = dirty.dirs.insert(parent_in_root(&src));
                }
                if let Some(dst) = to_rel {
                    let _added_dst = dirty.files.insert(dst.clone());
                    let _added_dst_parent = dirty.dirs.insert(parent_in_root(&dst));
                }
            } else if let Some(src) = from_rel
                && self.backend.path_is_file(&self.backend.root().join(&src))
            {
                let _inserted = dirty.files.insert(src);
            }
        }
        result
    }

    fn reserve_partial(&self, target: &str) -> Result<Option<String>, PortError> {
        let Some(rel) = tracked_rel(target) else {
            return self.backend.reserve_partial(target);
        };
        let missing_dirs = self.observe_missing_ancestors(&rel);
        let result = self.backend.reserve_partial(target);
        let mut dirty = lock(&self.dirty);
        self.record_created_ancestry(&mut dirty, &missing_dirs);
        if let Ok(Some(partial)) = &result
            && let Some(rel_partial) = tracked_rel(partial)
            && self
                .backend
                .path_is_file(&self.backend.root().join(&rel_partial))
        {
            let _added_partial = dirty.files.insert(rel_partial.clone());
            let _added_parent = dirty.dirs.insert(parent_in_root(&rel_partial));
        }
        result
    }

    fn sync(&self, path: &str) -> Result<(), PortError> {
        self.backend.sync(path)
    }
}

/// Wraps an [`Encoder`] in the engine's [`TrackedFiles`] boundary so actual
/// encoded output (including partial files left behind on converter error) is
/// tracked for durable flush without editing the underlying command adapter.
pub(crate) struct TrackedEncoder {
    inner: Box<dyn Encoder + Send + Sync>,
    files: Arc<TrackedFiles>,
}

impl TrackedEncoder {
    pub(crate) fn new(inner: Box<dyn Encoder + Send + Sync>, files: Arc<TrackedFiles>) -> Self {
        Self { inner, files }
    }
}

impl Encoder for TrackedEncoder {
    fn to_m4a(&self, wav: &str, m4a: &str) -> Result<(), PortError> {
        let Some(rel) = tracked_rel(m4a) else {
            return self.inner.to_m4a(wav, m4a);
        };
        let existed_before = self
            .files
            .backend
            .path_is_file(&self.files.backend.root().join(&rel));
        let missing_dirs = self.files.observe_missing_ancestors(&rel);
        let result = self.inner.to_m4a(wav, m4a);
        self.files
            .record_file_effect(&rel, existed_before, &missing_dirs);
        result
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use scriber_core::ports::{Encoder, Files, PortError, fail};
    use scriber_core::sync::lock;
    use tempfile::TempDir;

    use super::{DataDir, PersistenceBackend, TrackedEncoder, TrackedFiles, tracked_rel};

    #[derive(Default)]
    struct FaultState {
        syncs: Vec<String>,
        fail_sync_on: BTreeSet<String>,
        fail_write_after_truncate: Option<String>,
        fail_write_after_dirs: Option<String>,
        fail_rename: bool,
        fail_remove: Option<String>,
    }

    struct RecordingBackend {
        inner: DataDir,
        state: Mutex<FaultState>,
    }

    impl RecordingBackend {
        fn new(root: PathBuf) -> Arc<Self> {
            Arc::new(Self {
                inner: DataDir::new(root),
                state: Mutex::default(),
            })
        }

        fn take_syncs(&self) -> Vec<String> {
            std::mem::take(&mut lock(&self.state).syncs)
        }
    }

    impl Files for RecordingBackend {
        fn read(&self, path: &str) -> Result<Vec<u8>, PortError> {
            self.inner.read(path)
        }

        fn write(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
            let (after_truncate, after_dirs) = {
                let s = lock(&self.state);
                (
                    s.fail_write_after_truncate.clone(),
                    s.fail_write_after_dirs.clone(),
                )
            };
            if after_dirs.as_deref() == Some(path) {
                let file = self.inner.root().join(path);
                std::fs::create_dir_all(file.parent().unwrap_or(self.inner.root()))
                    .map_err(fail)?;
                return Err(fail("injected write error after mkdir"));
            }
            if after_truncate.as_deref() == Some(path) {
                self.inner.write(path, b"")?;
                return Err(fail("injected write error after truncate"));
            }
            self.inner.write(path, bytes)
        }

        fn list(&self, folder: &str) -> Result<Vec<String>, PortError> {
            self.inner.list(folder)
        }

        fn remove(&self, path: &str) -> Result<(), PortError> {
            if lock(&self.state).fail_remove.as_deref() == Some(path) {
                return Err(fail("injected remove error"));
            }
            self.inner.remove(path)
        }

        fn append(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
            self.inner.append(path, bytes)
        }

        fn rename(&self, from: &str, to: &str) -> Result<(), PortError> {
            if lock(&self.state).fail_rename {
                return Err(fail("injected rename error"));
            }
            self.inner.rename(from, to)
        }

        fn reserve_partial(&self, target: &str) -> Result<Option<String>, PortError> {
            self.inner.reserve_partial(target)
        }

        fn sync(&self, path: &str) -> Result<(), PortError> {
            let mut state = lock(&self.state);
            state.syncs.push(path.to_string());
            if state.fail_sync_on.contains(path) {
                return Err(fail(format!("injected sync failure on {path}")));
            }
            drop(state);
            self.inner.sync(path)
        }
    }

    impl PersistenceBackend for RecordingBackend {
        fn root(&self) -> &Path {
            self.inner.root()
        }

        fn list_existing(&self, folder: &str) -> Result<Vec<String>, PortError> {
            self.inner.list_existing(folder)
        }

        fn path_is_file(&self, path: &Path) -> bool {
            path.is_file()
        }

        fn path_is_dir(&self, path: &Path) -> bool {
            path.is_dir()
        }
    }

    struct StubEncoder {
        root: PathBuf,
        write_bytes: Vec<u8>,
        fail: bool,
    }

    impl Encoder for StubEncoder {
        fn to_m4a(&self, _wav: &str, m4a: &str) -> Result<(), PortError> {
            let target = self.root.join(m4a);
            std::fs::create_dir_all(target.parent().unwrap_or(&self.root)).map_err(fail)?;
            std::fs::write(target, &self.write_bytes).map_err(fail)?;
            if self.fail {
                Err(fail("converter failed"))
            } else {
                Ok(())
            }
        }
    }

    fn tracked_over(backend: &Arc<RecordingBackend>) -> TrackedFiles {
        let cloned = Arc::clone(backend);
        let dyn_backend: Arc<dyn PersistenceBackend> = cloned;
        TrackedFiles::new(dyn_backend)
    }

    #[test]
    fn tracked_rel_filters_scope_and_normalizes() {
        assert_eq!(
            tracked_rel("settings.json"),
            Some("settings.json".to_string()),
            "settings.json tracked"
        );
        assert_eq!(
            tracked_rel("./settings.json.partial"),
            Some("settings.json.partial".to_string()),
            "dot-normalized partial tracked"
        );
        assert_eq!(
            tracked_rel("library"),
            Some("library".to_string()),
            "library root tracked"
        );
        assert_eq!(
            tracked_rel("library//20261026-140309/entry.json"),
            Some("library/20261026-140309/entry.json".to_string()),
            "library descendant normalized"
        );
        assert_eq!(
            tracked_rel("/abs/settings.json"),
            None,
            "absolute path outside tracking scope"
        );
        assert_eq!(
            tracked_rel("library/../settings.json"),
            None,
            "parent traversal rejected"
        );
        assert_eq!(
            tracked_rel("segments/segment-0000.wav"),
            None,
            "session segments outside tracking scope"
        );
        assert_eq!(
            tracked_rel("model-log.jsonl"),
            None,
            "logs outside tracking scope"
        );
    }

    #[test]
    fn tracked_files_ignores_unrelated_and_preserves_missing_list_read_only() {
        let dir = TempDir::new().unwrap();
        let backend = RecordingBackend::new(dir.path().to_path_buf());
        let tracked = tracked_over(&backend);

        assert_eq!(tracked.root(), dir.path(), "root matches backend");
        assert_eq!(
            tracked.list("library").unwrap(),
            Vec::<String>::new(),
            "missing library lists empty"
        );
        assert!(
            !dir.path().join("library").exists(),
            "listing missing library never creates it"
        );

        // Cover DataDir::list_existing non-NotFound error (file where dir expected).
        tracked.write("not-a-dir", b"x").unwrap();
        assert!(
            tracked.list("not-a-dir").is_err(),
            "listing a file fails with non-NotFound error"
        );
        // Unrelated operations are never tracked.
        tracked.append("not-a-dir", b"y").unwrap();
        assert_eq!(tracked.read("not-a-dir").unwrap(), b"xy", "read delegates");
        let part = tracked.reserve_partial("models/m.bin").unwrap().unwrap();
        tracked.rename(&part, "models/m.bin").unwrap();
        tracked.remove("models/m.bin").unwrap();
        // Direct DataDir list through backend stays covered.
        assert_eq!(
            backend.list("models").unwrap(),
            Vec::<String>::new(),
            "list"
        );
        // Direct sync delegation.
        tracked.sync("not-a-dir").unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["not-a-dir"],
            "direct sync forwards"
        );

        tracked.flush_dirty().unwrap();
        assert!(
            backend.take_syncs().is_empty(),
            "unrelated writes produce zero flush sync obligations"
        );
    }

    #[test]
    fn tracked_files_tracks_created_ancestry_including_root_parent_and_partial_failures() {
        let outer = TempDir::new().unwrap();
        let nested = outer.path().join("sub");
        let data_root = nested.join("data");
        let backend = RecordingBackend::new(data_root.clone());
        let tracked = tracked_over(&backend);

        // Fail after create_dir_all creates sub/data and library/id, before creating file.
        lock(&backend.state).fail_write_after_dirs = Some("library/id/a.txt".to_string());
        assert!(
            tracked.write("library/id/a.txt", b"hi").is_err(),
            "write fails after mkdir"
        );
        assert!(
            !data_root.join("library/id/a.txt").exists(),
            "file was not created"
        );
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec![
                "library/id".to_string(),
                "library".to_string(),
                String::new(),
                nested.to_string_lossy().into_owned(),
                outer.path().to_string_lossy().into_owned(),
            ],
            "created directory ancestry synced children-before-ancestors including root parent"
        );

        // Failed create_dir_all (file blocks child dir) records no non-existent child dir.
        lock(&backend.state).fail_write_after_dirs = None;
        tracked.write("library/blocked", b"file").unwrap();
        tracked.flush_dirty().unwrap();
        let _clean = backend.take_syncs();
        assert!(
            tracked.write("library/blocked/child/a.txt", b"hi").is_err(),
            "blocked parent dir fails write"
        );
        tracked.flush_dirty().unwrap();
        assert!(
            backend.take_syncs().is_empty(),
            "uncreated blocked directories are never scheduled for sync"
        );

        // Existing file overwritten/truncated before failing still records surviving file only.
        lock(&backend.state).fail_write_after_dirs = None;
        tracked.write("settings.json", b"{\"v\":1}").unwrap();
        tracked.flush_dirty().unwrap();
        let _initial = backend.take_syncs();

        lock(&backend.state).fail_write_after_truncate = Some("settings.json".to_string());
        assert!(
            tracked.write("settings.json", b"{\"v\":2}").is_err(),
            "write fails after truncating existing file"
        );
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["settings.json"],
            "truncated surviving file synced without rewriting parent dir"
        );

        // Creating a new file that fails after creation records file AND parent dir.
        lock(&backend.state).fail_write_after_truncate = Some("settings.json.partial".to_string());
        assert!(
            tracked.write("settings.json.partial", b"partial").is_err(),
            "new partial write fails after creating file"
        );
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["settings.json.partial", ""],
            "new failing partial file records both file and parent dir"
        );
    }

    #[test]
    fn tracked_files_tracks_rename_parents_failed_rename_failed_remove_append_and_reserve() {
        let dir = TempDir::new().unwrap();
        let backend = RecordingBackend::new(dir.path().to_path_buf());
        let tracked = tracked_over(&backend);

        // Pre-seed two directories and flush them clean.
        tracked.write("library/a/seed.txt", b"s").unwrap();
        tracked.write("library/b/seed.txt", b"s").unwrap();
        tracked.flush_dirty().unwrap();
        let _clean = backend.take_syncs();

        // Cross-directory rename marks destination file and BOTH changed parents.
        tracked.write("library/a/src.txt", b"data").unwrap();
        tracked
            .rename("library/a/src.txt", "library/b/dst.txt")
            .unwrap();
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["library/b/dst.txt", "library/a", "library/b"],
            "cross-dir rename retires source and syncs destination plus both parents"
        );

        // Failed rename keeps surviving dirty source and never adds destination.
        tracked.write("settings.json.partial", b"new").unwrap();
        lock(&backend.state).fail_rename = true;
        assert!(
            tracked
                .rename("settings.json.partial", "settings.json")
                .is_err(),
            "rename fails"
        );
        lock(&backend.state).fail_rename = false;
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["settings.json.partial", ""],
            "failed rename preserves surviving source without marking destination"
        );

        // Failed rename on already-clean surviving source still preserves surviving source.
        lock(&backend.state).fail_rename = true;
        assert!(
            tracked
                .rename("settings.json.partial", "settings.json")
                .is_err(),
            "second failed rename"
        );
        lock(&backend.state).fail_rename = false;
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["settings.json.partial"],
            "surviving source recorded on failed rename"
        );

        // Failed rename on missing source records nothing.
        lock(&backend.state).fail_rename = true;
        assert!(
            tracked
                .rename("library/a/missing.txt", "library/a/x.txt")
                .is_err(),
            "missing source rename fails"
        );
        lock(&backend.state).fail_rename = false;
        tracked.flush_dirty().unwrap();
        assert!(
            backend.take_syncs().is_empty(),
            "missing source on failed rename creates no dirty target"
        );

        // Append on tracked file marks file dirty.
        tracked.append("library/b/dst.txt", b"!").unwrap();
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["library/b/dst.txt"],
            "tracked append marks file dirty"
        );

        // Failed removal retains dirty surviving file; successful removal retires file and retains parent.
        tracked.write("library/b/temp.txt", b"1").unwrap();
        lock(&backend.state).fail_remove = Some("library/b/temp.txt".to_string());
        assert!(
            tracked.remove("library/b/temp.txt").is_err(),
            "remove fails"
        );
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["library/b/temp.txt", "library/b"],
            "failed removal retains dirty surviving file"
        );
        lock(&backend.state).fail_remove = None;
        tracked.remove("library/b/temp.txt").unwrap();
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["library/b"],
            "successful removal retires file and syncs changed parent"
        );

        // Tracked reserve_partial records new sibling partial and created dir ancestry.
        let reserved = tracked
            .reserve_partial("library/c/entry.json")
            .unwrap()
            .expect("partial reserved");
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec![reserved, "library/c".to_string(), "library".to_string()],
            "tracked reserve_partial tracks sibling and created parent"
        );
    }

    #[test]
    fn tracked_encoder_covers_success_and_untracked() {
        let dir = TempDir::new().unwrap();
        let backend = RecordingBackend::new(dir.path().to_path_buf());
        let tracked = Arc::new(tracked_over(&backend));

        // Untracked output path bypasses tracking.
        let untracked_enc = TrackedEncoder::new(
            Box::new(StubEncoder {
                root: dir.path().to_path_buf(),
                write_bytes: b"raw".to_vec(),
                fail: false,
            }),
            Arc::clone(&tracked),
        );
        untracked_enc
            .to_m4a("segments/a.wav", "segments/a.m4a")
            .unwrap();
        tracked.flush_dirty().unwrap();
        assert!(
            backend.take_syncs().is_empty(),
            "untracked encoder output adds no obligations"
        );

        // Successful encode + WAV removal leaves audio.m4a and parent dir.
        tracked
            .write("library/20261026-140309/audio.wav", b"wav")
            .unwrap();
        let ok_enc = TrackedEncoder::new(
            Box::new(StubEncoder {
                root: dir.path().to_path_buf(),
                write_bytes: b"m4a".to_vec(),
                fail: false,
            }),
            Arc::clone(&tracked),
        );
        ok_enc
            .to_m4a(
                "library/20261026-140309/audio.wav",
                "library/20261026-140309/audio.m4a",
            )
            .unwrap();
        tracked.remove("library/20261026-140309/audio.wav").unwrap();
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec![
                "library/20261026-140309/audio.m4a",
                "library/20261026-140309",
                "library",
                "",
            ],
            "successful encode replaces wav with m4a obligation"
        );
    }

    #[test]
    fn tracked_encoder_covers_partial_failure_wav_fallback_and_failed_removal() {
        let dir = TempDir::new().unwrap();
        let backend = RecordingBackend::new(dir.path().to_path_buf());
        let tracked = Arc::new(tracked_over(&backend));

        // Failed converter leaving partial M4A where removal succeeds -> WAV fallback stays dirty, m4a retired.
        tracked
            .write("library/20261026-140310/audio.wav", b"wav2")
            .unwrap();
        let fail_partial_enc = TrackedEncoder::new(
            Box::new(StubEncoder {
                root: dir.path().to_path_buf(),
                write_bytes: b"partial-m4a".to_vec(),
                fail: true,
            }),
            Arc::clone(&tracked),
        );
        assert!(
            fail_partial_enc
                .to_m4a(
                    "library/20261026-140310/audio.wav",
                    "library/20261026-140310/audio.m4a",
                )
                .is_err(),
            "converter error preserved"
        );
        tracked.remove("library/20261026-140310/audio.m4a").unwrap();
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec![
                "library/20261026-140310/audio.wav",
                "library/20261026-140310",
                "library",
                "",
            ],
            "failed converter with cleaned partial keeps WAV fallback obligation"
        );

        // Failed converter leaving partial M4A when removal ALSO fails -> BOTH wav and surviving m4a remain dirty.
        tracked
            .write("library/20261026-140311/audio.wav", b"wav3")
            .unwrap();
        assert!(
            fail_partial_enc
                .to_m4a(
                    "library/20261026-140311/audio.wav",
                    "library/20261026-140311/audio.m4a",
                )
                .is_err(),
            "converter error preserved"
        );
        lock(&backend.state).fail_remove = Some("library/20261026-140311/audio.m4a".to_string());
        assert!(
            tracked.remove("library/20261026-140311/audio.m4a").is_err(),
            "removal fails"
        );
        lock(&backend.state).fail_remove = None;
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec![
                "library/20261026-140311/audio.m4a",
                "library/20261026-140311/audio.wav",
                "library/20261026-140311",
                "library",
            ],
            "failed converter plus failed removal retains both surviving files"
        );
    }

    #[test]
    fn flush_dirty_retries_exact_residual_set_after_file_or_dir_sync_failure() {
        let dir = TempDir::new().unwrap();
        let backend = RecordingBackend::new(dir.path().to_path_buf());
        let tracked = tracked_over(&backend);

        tracked
            .write("library/20261026-140309/entry.json", b"{}")
            .unwrap();
        tracked.write("settings.json", b"{}").unwrap();

        // Fail on second file: first file clears, second file and all dirs stay.
        let _fail_file = lock(&backend.state)
            .fail_sync_on
            .insert("settings.json".to_string());
        assert!(
            tracked.flush_dirty().is_err(),
            "flush fails on settings.json"
        );
        assert_eq!(
            backend.take_syncs(),
            vec!["library/20261026-140309/entry.json", "settings.json"],
            "stopped at failing file without touching dirs"
        );

        // Clear file failure, fail on parent directory "library": settings.json and entry dir clear; library and root stay.
        {
            let mut state = lock(&backend.state);
            state.fail_sync_on.clear();
            let _fail_dir = state.fail_sync_on.insert("library".to_string());
        }
        assert!(tracked.flush_dirty().is_err(), "flush fails on library dir");
        assert_eq!(
            backend.take_syncs(),
            vec!["settings.json", "library/20261026-140309", "library"],
            "retry skips already-synced entry.json and stops at failing dir"
        );

        // Final retry syncs ONLY residual dirs.
        lock(&backend.state).fail_sync_on.clear();
        tracked.flush_dirty().unwrap();
        assert_eq!(
            backend.take_syncs(),
            vec!["library", ""],
            "final retry syncs exact residual ancestor directories"
        );

        // Subsequent flush is a no-op.
        tracked.flush_dirty().unwrap();
        assert!(
            backend.take_syncs().is_empty(),
            "clean state performs zero syncs"
        );
    }

    #[test]
    fn tracked_files_over_real_data_dir_tracks_files_dirs_and_cross_boundary_renames() {
        use super::DirTarget;
        let dir = TempDir::new().unwrap();
        let nested = dir.path().join("nested");
        let data_root = nested.join("data");
        let tracked = TrackedFiles::new_data_dir(data_root);

        tracked.write("library/a.wav", b"wav").unwrap();
        tracked.write("settings.json", b"{}").unwrap();
        {
            let dirty = lock(&tracked.dirty);
            assert_eq!(
                dirty.files,
                ["library/a.wav".to_string(), "settings.json".to_string()]
                    .into_iter()
                    .collect(),
                "real DataDir records surviving tracked files"
            );
            assert_eq!(
                dirty.dirs,
                [
                    DirTarget::InRoot(String::new()),
                    DirTarget::InRoot("library".to_string()),
                    DirTarget::AboveRoot {
                        depth_above: 1,
                        path: nested,
                    },
                    DirTarget::AboveRoot {
                        depth_above: 2,
                        path: dir.path().to_path_buf(),
                    },
                ]
                .into_iter()
                .collect(),
                "real DataDir records exact created ancestry including ancestors above root"
            );
        }
        tracked.flush_dirty().unwrap();
        assert!(
            lock(&tracked.dirty).files.is_empty() && lock(&tracked.dirty).dirs.is_empty(),
            "real DataDir flush clears all obligations"
        );

        // Cross-boundary renames (untracked -> tracked, then tracked -> untracked).
        tracked.write("tmp/stage.wav", b"staged").unwrap();
        tracked
            .rename("tmp/stage.wav", "library/stage.wav")
            .unwrap();
        {
            let dirty = lock(&tracked.dirty);
            assert_eq!(
                dirty.files,
                ["library/stage.wav".to_string()].into_iter().collect(),
                "untracked -> tracked rename records destination file"
            );
            assert_eq!(
                dirty.dirs,
                [DirTarget::InRoot("library".to_string())]
                    .into_iter()
                    .collect(),
                "untracked -> tracked rename records destination parent"
            );
        }
        tracked.flush_dirty().unwrap();

        tracked.rename("library/stage.wav", "tmp/done.wav").unwrap();
        {
            let dirty = lock(&tracked.dirty);
            assert!(
                dirty.files.is_empty(),
                "tracked -> untracked rename retires source file"
            );
            assert_eq!(
                dirty.dirs,
                [DirTarget::InRoot("library".to_string())]
                    .into_iter()
                    .collect(),
                "tracked -> untracked rename records changed source parent"
            );
        }
        tracked.flush_dirty().unwrap();
    }
}
