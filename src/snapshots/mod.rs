//! Snapshot and baseline management for change checks.
//!
//! The [`SnapshotStore`] manages baseline hashes used by change checks
//! to detect whether targets have changed. Baselines can be:
//! - Per-run (updated after each successful step execution)
//! - Named snapshots (captured via `bivvy snapshot <slug>`)
//!
//! Snapshots are stored per-project in `~/.bivvy/projects/{project_hash}/snapshots/`.

mod baseline_folder;
mod run_baselines;

use baseline_folder::BaselineFolder;
pub use run_baselines::RunBaselines;

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Name of the `each_run` baseline in a step's snapshot file.
pub(crate) const LAST_RUN_BASELINE: &str = "_last_run";

/// Name of the `first_run` baseline in a step's snapshot file.
pub(crate) const FIRST_RUN_BASELINE: &str = "_first_run";

/// Name of the `each_run` baseline that was replaced by a run that has not succeeded.
pub(crate) const UNFINISHED_RUN_BASELINE: &str = "_before_unfinished_run";

/// Saved instead of a hash when a target that had a baseline was missing.
pub(crate) const ABSENT_TARGET: &str = "absent";

/// Saved instead of a hash when a target was there but could not be compared.
pub(crate) const NOT_COMPARED: &str = "not-compared";

/// Describes what happened when a baseline was recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaselineChange {
    /// A new baseline was established (no previous value existed).
    Established,
    /// The baseline was updated (previous hash differed).
    Updated {
        /// The previous hash value.
        old_hash: String,
    },
    /// The baseline hash was unchanged.
    Unchanged,
}

/// Key for looking up baselines in the snapshot store.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SnapshotKey {
    /// Step name.
    pub step_name: String,
    /// Scope: "project" (default) or "workflow:{name}".
    pub scope: String,
    /// Hash of the step's check configuration. Ensures different
    /// check configs produce isolated baselines.
    pub config_hash: String,
}

impl SnapshotKey {
    /// Create a project-scoped key.
    pub fn project(step_name: impl Into<String>, config_hash: impl Into<String>) -> Self {
        Self {
            step_name: step_name.into(),
            scope: "project".to_string(),
            config_hash: config_hash.into(),
        }
    }

    /// Create a workflow-scoped key.
    pub fn workflow(
        step_name: impl Into<String>,
        workflow_name: impl Into<String>,
        config_hash: impl Into<String>,
    ) -> Self {
        Self {
            step_name: step_name.into(),
            scope: format!("workflow:{}", workflow_name.into()),
            config_hash: config_hash.into(),
        }
    }

    /// Returns the filename for this key's storage.
    fn filename(&self) -> String {
        if self.scope == "project" {
            format!("{}_{}.yml", self.step_name, self.config_hash)
        } else {
            let workflow = self.scope.strip_prefix("workflow:").unwrap_or("unknown");
            format!(
                "{}_{}__wf_{}.yml",
                self.step_name, self.config_hash, workflow
            )
        }
    }
}

/// Information about a single baseline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineEntry {
    /// The computed hash, or `absent` or `not-compared` when there was none.
    pub hash: String,
    /// When this baseline was captured.
    pub captured_at: String,
    /// What was hashed, as configured.
    pub target: String,
    /// The folder whose run this describes, from [`WorktreeInstance::id`]. Not set for
    /// named snapshots and baselines saved by bivvy 1.12.0.
    ///
    /// [`WorktreeInstance::id`]: crate::state::WorktreeInstance::id
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_instance: Option<String>,
}

/// Stored snapshot data for a step.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SnapshotData {
    /// Step name.
    pub step: String,
    /// Scope.
    pub scope: String,
    /// Named and run-based baselines.
    #[serde(default)]
    pub baselines: HashMap<String, BaselineEntry>,
}

/// Information about a named snapshot for listing.
#[derive(Debug, Clone)]
pub struct SnapshotInfo {
    /// The snapshot slug.
    pub slug: String,
    /// Step name.
    pub step: String,
    /// Target that was hashed.
    pub target: String,
    /// Hash value.
    pub hash: String,
    /// When captured.
    pub captured_at: String,
}

/// A recorded baseline change, for event emission.
#[derive(Debug, Clone)]
pub struct BaselineEvent {
    /// Step name.
    pub step: String,
    /// What was hashed (file path, glob, command).
    pub target: String,
    /// New hash value.
    pub hash: String,
    /// Scope ("project" or "workflow:<name>").
    pub scope: String,
    /// What kind of change occurred.
    pub change: BaselineChange,
}

struct DirtyBaselineOp {
    entry: BaselineEntry,
    if_absent: bool,
}

struct DirtySnapshotOps {
    step: String,
    scope: String,
    upserts: HashMap<String, DirtyBaselineOp>,
    deletes: HashSet<String>,
}

/// Manages baseline hashes for change check comparisons.
///
/// The store reads/writes YAML files in a snapshots directory.
/// Each step+config combination gets its own file.
pub struct SnapshotStore {
    /// Directory where snapshot files are stored.
    dir: PathBuf,
    /// The project folder whose runs the baselines describe.
    folder: BaselineFolder,
    /// In-memory cache of loaded snapshot data.
    cache: HashMap<String, SnapshotData>,
    /// Pending mutations per snapshot file, merged under lock on save.
    dirty: HashMap<String, DirtySnapshotOps>,
    /// Pending baseline changes for event emission.
    pending_events: Vec<BaselineEvent>,
}

impl SnapshotStore {
    /// Create a new store backed by the given directory.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            ..Self::empty()
        }
    }

    /// Create an empty in-memory store not backed by any directory.
    ///
    /// Useful when check evaluation doesn't need snapshot storage
    /// (e.g., evaluating presence or execution checks only).
    /// Change checks evaluated against this store will always get
    /// `None` baselines (indeterminate results).
    pub fn empty() -> Self {
        Self {
            dir: PathBuf::new(),
            folder: BaselineFolder::default(),
            cache: HashMap::new(),
            dirty: HashMap::new(),
            pending_events: Vec::new(),
        }
    }

    /// Return a store with the same baselines, whose changes stay out of this one.
    pub(crate) fn fork(&self) -> Self {
        Self {
            dir: self.dir.clone(),
            folder: self.folder.clone(),
            cache: self.cache.clone(),
            ..Self::empty()
        }
    }

    /// Load or create a snapshot store for a project.
    ///
    /// Uses `~/.bivvy/projects/{project_hash}/snapshots/` as the storage
    /// directory, matching the state store's project isolation scheme.
    pub fn load_for_project(project_id: &crate::state::ProjectId) -> Self {
        let folder_id = project_id
            .legacy_folder_id()
            .unwrap_or_else(|| project_id.clone());
        let dir = crate::sys::home_dir()
            .unwrap_or_else(|| PathBuf::from("~"))
            .join(".bivvy")
            .join("projects")
            .join(folder_id.hash())
            .join("snapshots");
        Self {
            folder: BaselineFolder::of_project(project_id),
            ..Self::new(dir)
        }
    }

    /// Return the saved `each_run` baselines, to remove a step's while it runs.
    pub fn run_baselines(&self) -> RunBaselines {
        let saved_in = (!self.dir.as_os_str().is_empty()).then(|| self.dir.clone());
        RunBaselines::new(saved_in, self.folder.clone())
    }

    /// Get the baseline hash for a change check.
    ///
    /// The `baseline_name` parameter selects which baseline to compare against:
    /// - `"_last_run"` for `each_run` baseline config
    /// - `"_first_run"` for `first_run` baseline config
    /// - A named slug for `snapshot:<slug>` baseline config
    pub fn get_baseline(&mut self, key: &SnapshotKey, baseline_name: &str) -> Option<String> {
        self.ensure_loaded(key);
        let filename = key.filename();
        self.cache
            .get(&filename)
            .and_then(|data| data.baselines.get(baseline_name))
            .map(|entry| entry.hash.clone())
    }

    /// Record a new baseline after successful step execution.
    ///
    /// Returns [`BaselineChange`] indicating whether this was a new baseline
    /// or an update to an existing one (with the old hash).
    pub fn record_baseline(
        &mut self,
        key: &SnapshotKey,
        baseline_name: &str,
        hash: String,
        target: String,
    ) -> BaselineChange {
        let previous = self.get_baseline(key, baseline_name);
        let (change, entry) = self.show_baseline(key, baseline_name, hash, target, previous);
        self.mark_unsaved(key, baseline_name, entry, false);
        change
    }

    /// Take over a baseline that is on disk already, where it replaced `previous`, so
    /// [`save`](Self::save) leaves it alone.
    pub fn note_saved_baseline(
        &mut self,
        key: &SnapshotKey,
        baseline_name: &str,
        hash: String,
        target: String,
        previous: Option<String>,
    ) -> BaselineChange {
        self.ensure_loaded(key);
        self.show_baseline(key, baseline_name, hash, target, previous)
            .0
    }

    /// Record a baseline unless there is one already.
    pub fn record_baseline_if_absent(
        &mut self,
        key: &SnapshotKey,
        baseline_name: &str,
        hash: String,
        target: String,
    ) -> BaselineChange {
        if self.get_baseline(key, baseline_name).is_some() {
            return BaselineChange::Unchanged;
        }
        let (change, entry) = self.show_baseline(key, baseline_name, hash, target, None);
        self.mark_unsaved(key, baseline_name, entry, true);
        change
    }

    fn show_baseline(
        &mut self,
        key: &SnapshotKey,
        baseline_name: &str,
        hash: String,
        target: String,
        previous: Option<String>,
    ) -> (BaselineChange, BaselineEntry) {
        let change = match previous {
            None => BaselineChange::Established,
            Some(old_hash) if old_hash == hash => BaselineChange::Unchanged,
            Some(old_hash) => BaselineChange::Updated { old_hash },
        };
        if change != BaselineChange::Unchanged {
            self.pending_events.push(BaselineEvent {
                step: key.step_name.clone(),
                target: target.clone(),
                hash: hash.clone(),
                scope: key.scope.clone(),
                change: change.clone(),
            });
        }
        let entry = BaselineEntry {
            hash,
            captured_at: now_iso8601(),
            target,
            worktree_instance: self.folder.to_save_with(baseline_name),
        };
        if let Some(data) = self.cache.get_mut(&key.filename()) {
            data.baselines
                .insert(baseline_name.to_string(), entry.clone());
        }
        (change, entry)
    }

    fn mark_unsaved(
        &mut self,
        key: &SnapshotKey,
        baseline_name: &str,
        entry: BaselineEntry,
        if_absent: bool,
    ) {
        let ops = self
            .dirty
            .entry(key.filename())
            .or_insert_with(|| DirtySnapshotOps {
                step: key.step_name.clone(),
                scope: key.scope.clone(),
                upserts: HashMap::new(),
                deletes: HashSet::new(),
            });
        ops.deletes.remove(baseline_name);
        ops.upserts.insert(
            baseline_name.to_string(),
            DirtyBaselineOp { entry, if_absent },
        );
    }

    /// Drain pending baseline change events.
    ///
    /// Returns all baseline changes that occurred since the last drain.
    /// The orchestrator calls this after check evaluation to emit
    /// `BaselineEstablished` / `BaselineUpdated` events.
    pub fn drain_events(&mut self) -> Vec<BaselineEvent> {
        std::mem::take(&mut self.pending_events)
    }

    /// Capture a named snapshot.
    pub fn capture_named(&mut self, key: &SnapshotKey, slug: &str, hash: String, target: String) {
        self.record_baseline(key, slug, hash, target);
    }

    /// List all named snapshots (excludes internal baselines like _last_run).
    pub fn list_named(&mut self) -> Vec<SnapshotInfo> {
        self.load_all();
        let mut result = Vec::new();
        for data in self.cache.values() {
            for (name, entry) in &data.baselines {
                if !name.starts_with('_') {
                    result.push(SnapshotInfo {
                        slug: name.clone(),
                        step: data.step.clone(),
                        target: entry.target.clone(),
                        hash: entry.hash.clone(),
                        captured_at: entry.captured_at.clone(),
                    });
                }
            }
        }
        result.sort_by(|a, b| a.slug.cmp(&b.slug));
        result
    }

    /// Delete a named snapshot.
    pub fn delete_named(&mut self, slug: &str) -> bool {
        self.load_all();
        let mut found = false;
        for (filename, data) in &mut self.cache {
            if data.baselines.remove(slug).is_some() {
                let dirty_ops =
                    self.dirty
                        .entry(filename.clone())
                        .or_insert_with(|| DirtySnapshotOps {
                            step: data.step.clone(),
                            scope: data.scope.clone(),
                            upserts: HashMap::new(),
                            deletes: HashSet::new(),
                        });
                dirty_ops.upserts.remove(slug);
                dirty_ops.deletes.insert(slug.to_string());
                found = true;
            }
        }
        found
    }

    /// Save all modified data to disk using an exclusive file lock and atomic rename.
    pub fn save(&mut self) -> std::io::Result<()> {
        if self.dirty.is_empty() {
            return Ok(());
        }

        std::fs::create_dir_all(&self.dir)?;
        let _lock = crate::sys::FileLock::lock_exclusive(&self.dir.join(".lock"))?;

        let mut updated_cache = Vec::with_capacity(self.dirty.len());
        for (filename, ops) in &self.dirty {
            let path = self.dir.join(filename);
            let mut merged = if path.exists() {
                std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|contents| serde_yaml::from_str::<SnapshotData>(&contents).ok())
                    .unwrap_or_else(|| SnapshotData {
                        step: ops.step.clone(),
                        scope: ops.scope.clone(),
                        baselines: HashMap::new(),
                    })
            } else {
                SnapshotData {
                    step: ops.step.clone(),
                    scope: ops.scope.clone(),
                    baselines: HashMap::new(),
                }
            };

            self.folder.forget_earlier_folders(&mut merged);
            for slug in &ops.deletes {
                merged.baselines.remove(slug);
            }
            for (name, op) in &ops.upserts {
                if op.if_absent {
                    merged
                        .baselines
                        .entry(name.clone())
                        .or_insert_with(|| op.entry.clone());
                } else {
                    merged.baselines.insert(name.clone(), op.entry.clone());
                }
            }

            let yaml = serde_yaml::to_string(&merged).map_err(std::io::Error::other)?;
            crate::sys::write_atomic(&path, yaml.as_bytes())?;
            updated_cache.push((filename.clone(), merged));
        }

        for (filename, merged) in updated_cache {
            self.cache.insert(filename, merged);
        }
        self.dirty.clear();
        Ok(())
    }

    /// Load snapshot data for a key if not already cached.
    fn ensure_loaded(&mut self, key: &SnapshotKey) {
        let filename = key.filename();
        if self.cache.contains_key(&filename) {
            return;
        }
        let path = self.dir.join(&filename);
        if path.exists() {
            if let Ok(contents) = std::fs::read_to_string(&path) {
                if let Ok(mut data) = serde_yaml::from_str::<SnapshotData>(&contents) {
                    self.folder.forget_earlier_folders(&mut data);
                    self.cache.insert(filename, data);
                    return;
                }
            }
        }
        self.cache.insert(
            filename,
            SnapshotData {
                step: key.step_name.clone(),
                scope: key.scope.clone(),
                baselines: HashMap::new(),
            },
        );
    }

    /// Load all snapshot files from disk.
    fn load_all(&mut self) {
        if !self.dir.exists() {
            return;
        }
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "yml") {
                    let Some(filename) = path.file_name().map(|n| n.to_string_lossy().into_owned())
                    else {
                        continue;
                    };
                    if self.cache.contains_key(&filename) {
                        continue;
                    }
                    if let Ok(contents) = std::fs::read_to_string(&path) {
                        if let Ok(mut data) = serde_yaml::from_str::<SnapshotData>(&contents) {
                            self.folder.forget_earlier_folders(&mut data);
                            self.cache.insert(filename, data);
                        }
                    }
                }
            }
        }
    }
}

fn now_iso8601() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_key() -> SnapshotKey {
        SnapshotKey::project("bundle_install", "abc12345")
    }

    fn workflow_key() -> SnapshotKey {
        SnapshotKey::workflow("bundle_install", "ci", "abc12345")
    }

    #[test]
    fn snapshot_key_project_filename() {
        let key = test_key();
        assert_eq!(key.filename(), "bundle_install_abc12345.yml");
    }

    #[test]
    fn snapshot_key_workflow_filename() {
        let key = workflow_key();
        assert_eq!(key.filename(), "bundle_install_abc12345__wf_ci.yml");
    }

    #[test]
    fn record_and_retrieve_baseline() {
        let temp = TempDir::new().unwrap();
        let mut store = SnapshotStore::new(temp.path());
        let key = test_key();

        store.record_baseline(
            &key,
            "_last_run",
            "sha256:abc123".to_string(),
            "Gemfile.lock".to_string(),
        );

        let hash = store.get_baseline(&key, "_last_run");
        assert_eq!(hash, Some("sha256:abc123".to_string()));
    }

    #[test]
    fn get_baseline_returns_none_when_missing() {
        let temp = TempDir::new().unwrap();
        let mut store = SnapshotStore::new(temp.path());
        let key = test_key();

        assert!(store.get_baseline(&key, "_last_run").is_none());
    }

    #[test]
    fn record_updates_existing_baseline() {
        let temp = TempDir::new().unwrap();
        let mut store = SnapshotStore::new(temp.path());
        let key = test_key();

        store.record_baseline(
            &key,
            "_last_run",
            "sha256:old".to_string(),
            "Gemfile.lock".to_string(),
        );
        store.record_baseline(
            &key,
            "_last_run",
            "sha256:new".to_string(),
            "Gemfile.lock".to_string(),
        );

        assert_eq!(
            store.get_baseline(&key, "_last_run"),
            Some("sha256:new".to_string())
        );
    }

    #[test]
    fn capture_named_snapshot() {
        let temp = TempDir::new().unwrap();
        let mut store = SnapshotStore::new(temp.path());
        let key = test_key();

        store.capture_named(
            &key,
            "v1.0",
            "sha256:release".to_string(),
            "Gemfile.lock".to_string(),
        );

        assert_eq!(
            store.get_baseline(&key, "v1.0"),
            Some("sha256:release".to_string())
        );
    }

    #[test]
    fn list_named_excludes_internal() {
        let temp = TempDir::new().unwrap();
        let mut store = SnapshotStore::new(temp.path());
        let key = test_key();

        store.record_baseline(
            &key,
            "_last_run",
            "sha256:abc".to_string(),
            "Gemfile.lock".to_string(),
        );
        store.record_baseline(
            &key,
            "_first_run",
            "sha256:def".to_string(),
            "Gemfile.lock".to_string(),
        );
        store.capture_named(
            &key,
            "v1.0",
            "sha256:ghi".to_string(),
            "Gemfile.lock".to_string(),
        );

        let named = store.list_named();
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].slug, "v1.0");
    }

    #[test]
    fn delete_named_snapshot() {
        let temp = TempDir::new().unwrap();
        let mut store = SnapshotStore::new(temp.path());
        let key = test_key();

        store.capture_named(
            &key,
            "v1.0",
            "sha256:abc".to_string(),
            "Gemfile.lock".to_string(),
        );
        assert!(store.delete_named("v1.0"));
        assert!(store.get_baseline(&key, "v1.0").is_none());
    }

    #[test]
    fn delete_nonexistent_returns_false() {
        let temp = TempDir::new().unwrap();
        let mut store = SnapshotStore::new(temp.path());
        assert!(!store.delete_named("nonexistent"));
    }

    #[test]
    fn save_and_reload() {
        let temp = TempDir::new().unwrap();
        let key = test_key();

        {
            let mut store = SnapshotStore::new(temp.path());
            store.record_baseline(
                &key,
                "_last_run",
                "sha256:persisted".to_string(),
                "Gemfile.lock".to_string(),
            );
            store.save().unwrap();
        }

        {
            let mut store = SnapshotStore::new(temp.path());
            let hash = store.get_baseline(&key, "_last_run");
            assert_eq!(hash, Some("sha256:persisted".to_string()));
        }
    }

    #[test]
    fn project_and_workflow_scopes_are_isolated() {
        let temp = TempDir::new().unwrap();
        let mut store = SnapshotStore::new(temp.path());
        let project_key = test_key();
        let workflow_key = workflow_key();

        store.record_baseline(
            &project_key,
            "_last_run",
            "sha256:project".to_string(),
            "Gemfile.lock".to_string(),
        );
        store.record_baseline(
            &workflow_key,
            "_last_run",
            "sha256:workflow".to_string(),
            "Gemfile.lock".to_string(),
        );

        assert_eq!(
            store.get_baseline(&project_key, "_last_run"),
            Some("sha256:project".to_string())
        );
        assert_eq!(
            store.get_baseline(&workflow_key, "_last_run"),
            Some("sha256:workflow".to_string())
        );
    }

    #[test]
    fn different_config_hashes_are_isolated() {
        let temp = TempDir::new().unwrap();
        let mut store = SnapshotStore::new(temp.path());

        let key1 = SnapshotKey::project("step", "config_a");
        let key2 = SnapshotKey::project("step", "config_b");

        store.record_baseline(
            &key1,
            "_last_run",
            "sha256:a".to_string(),
            "file.txt".to_string(),
        );
        store.record_baseline(
            &key2,
            "_last_run",
            "sha256:b".to_string(),
            "file.txt".to_string(),
        );

        assert_eq!(
            store.get_baseline(&key1, "_last_run"),
            Some("sha256:a".to_string())
        );
        assert_eq!(
            store.get_baseline(&key2, "_last_run"),
            Some("sha256:b".to_string())
        );
    }

    #[test]
    fn empty_dir_load_all_works() {
        let temp = TempDir::new().unwrap();
        let mut store = SnapshotStore::new(temp.path());
        let named = store.list_named();
        assert!(named.is_empty());
    }

    #[test]
    fn concurrent_stores_do_not_lose_baselines() {
        let temp = TempDir::new().unwrap();
        let key = test_key();

        let mut store_a = SnapshotStore::new(temp.path());
        let mut store_b = SnapshotStore::new(temp.path());

        assert!(store_a.get_baseline(&key, "snap_a").is_none());
        assert!(store_b.get_baseline(&key, "snap_b").is_none());

        store_a.capture_named(
            &key,
            "snap_a",
            "sha256:aaa".to_string(),
            "a.lock".to_string(),
        );
        store_a.save().unwrap();

        store_b.capture_named(
            &key,
            "snap_b",
            "sha256:bbb".to_string(),
            "b.lock".to_string(),
        );
        store_b.save().unwrap();

        let mut reloaded = SnapshotStore::new(temp.path());
        assert_eq!(
            reloaded.get_baseline(&key, "snap_a"),
            Some("sha256:aaa".to_string())
        );
        assert_eq!(
            reloaded.get_baseline(&key, "snap_b"),
            Some("sha256:bbb".to_string())
        );
    }

    #[test]
    fn read_only_lookup_does_not_clobber_other_writers_baseline() {
        let temp = TempDir::new().unwrap();
        let key_other = SnapshotKey::project("other_step", "cfg1");
        let key_own = SnapshotKey::project("own_step", "cfg2");

        let mut store_a = SnapshotStore::new(temp.path());
        assert!(store_a.get_baseline(&key_other, "_last_run").is_none());

        let mut store_b = SnapshotStore::new(temp.path());
        store_b.record_baseline(
            &key_other,
            "_last_run",
            "sha256:from_b".to_string(),
            "other.lock".to_string(),
        );
        store_b.save().unwrap();

        store_a.record_baseline(
            &key_own,
            "_last_run",
            "sha256:from_a".to_string(),
            "own.lock".to_string(),
        );
        store_a.save().unwrap();

        let mut reloaded = SnapshotStore::new(temp.path());
        assert_eq!(
            reloaded.get_baseline(&key_other, "_last_run"),
            Some("sha256:from_b".to_string())
        );
        assert_eq!(
            reloaded.get_baseline(&key_own, "_last_run"),
            Some("sha256:from_a".to_string())
        );
    }

    #[test]
    fn concurrent_threads_saving_snapshots_preserve_all_entries_without_corruption() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Barrier,
        };

        let temp = TempDir::new().unwrap();
        let dir = Arc::new(temp.path().to_path_buf());
        let key = test_key();
        let thread_count = 6;
        let iters = 10;
        let barrier = Arc::new(Barrier::new(thread_count + 1));
        let done = Arc::new(AtomicBool::new(false));

        let reader_dir = Arc::clone(&dir);
        let reader_barrier = Arc::clone(&barrier);
        let reader_done = Arc::clone(&done);
        let reader_file = dir.join(key.filename());
        let reader = std::thread::spawn(move || {
            reader_barrier.wait();
            while !reader_done.load(Ordering::Relaxed) {
                if let Ok(contents) = std::fs::read_to_string(&reader_file) {
                    let parsed: Result<SnapshotData, _> = serde_yaml::from_str(&contents);
                    assert!(
                        parsed.is_ok(),
                        "reader observed corrupt YAML in {}: {:?}\n{}",
                        reader_dir.display(),
                        parsed.err(),
                        contents
                    );
                }
            }
        });

        let mut handles = Vec::new();
        for tid in 0..thread_count {
            let d = Arc::clone(&dir);
            let b = Arc::clone(&barrier);
            let k = key.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                for iter in 0..iters {
                    let mut store = SnapshotStore::new((*d).clone());
                    let slug = format!("t{}_i{}", tid, iter);
                    let hash = format!("sha256:{}_{}", tid, iter);
                    store.capture_named(&k, &slug, hash, "Gemfile.lock".to_string());
                    store.save().unwrap();
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
        reader.join().unwrap();

        let mut final_store = SnapshotStore::new(temp.path());
        for tid in 0..thread_count {
            for iter in 0..iters {
                let slug = format!("t{}_i{}", tid, iter);
                let expected = format!("sha256:{}_{}", tid, iter);
                assert_eq!(
                    final_store.get_baseline(&key, &slug),
                    Some(expected),
                    "missing baseline {}",
                    slug
                );
            }
        }

        for entry in std::fs::read_dir(temp.path()).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(!name.ends_with(".tmp"), "leftover temp file: {}", name);
        }
    }

    #[test]
    fn delete_named_persists_without_clobbering_concurrent_addition() {
        let temp = TempDir::new().unwrap();
        let key = test_key();

        let mut initial = SnapshotStore::new(temp.path());
        initial.capture_named(&key, "old", "sha256:old".to_string(), "a.lock".to_string());
        initial.save().unwrap();

        let mut deleter = SnapshotStore::new(temp.path());
        assert!(deleter.delete_named("old"));

        let mut adder = SnapshotStore::new(temp.path());
        adder.capture_named(&key, "new", "sha256:new".to_string(), "a.lock".to_string());
        adder.save().unwrap();

        deleter.save().unwrap();

        let mut reloaded = SnapshotStore::new(temp.path());
        assert!(reloaded.get_baseline(&key, "old").is_none());
        assert_eq!(
            reloaded.get_baseline(&key, "new"),
            Some("sha256:new".to_string())
        );
    }

    #[test]
    fn concurrent_first_run_baseline_does_not_overwrite_established_value() {
        let temp = TempDir::new().unwrap();
        let key = test_key();

        let mut store_a = SnapshotStore::new(temp.path());
        let mut store_b = SnapshotStore::new(temp.path());

        assert!(store_a.get_baseline(&key, "_first_run").is_none());
        assert!(store_b.get_baseline(&key, "_first_run").is_none());

        store_a.record_baseline_if_absent(
            &key,
            "_first_run",
            "sha256:first".to_string(),
            "Gemfile.lock".to_string(),
        );
        store_a.save().unwrap();

        store_b.record_baseline_if_absent(
            &key,
            "_first_run",
            "sha256:second".to_string(),
            "Gemfile.lock".to_string(),
        );
        store_b.save().unwrap();

        let mut reloaded = SnapshotStore::new(temp.path());
        assert_eq!(
            reloaded.get_baseline(&key, "_first_run"),
            Some("sha256:first".to_string())
        );
    }

    #[test]
    fn repeated_save_does_not_replay_stale_snapshot_mutations() {
        let temp = TempDir::new().unwrap();
        let key = test_key();

        let mut store_a = SnapshotStore::new(temp.path());
        store_a.capture_named(
            &key,
            "v1",
            "sha256:from_a".to_string(),
            "a.lock".to_string(),
        );
        store_a.save().unwrap();

        let mut store_b = SnapshotStore::new(temp.path());
        store_b.capture_named(
            &key,
            "v1",
            "sha256:from_b".to_string(),
            "a.lock".to_string(),
        );
        store_b.save().unwrap();

        store_a.capture_named(&key, "v2", "sha256:v2".to_string(), "a.lock".to_string());
        store_a.save().unwrap();

        let mut reloaded = SnapshotStore::new(temp.path());
        assert_eq!(
            reloaded.get_baseline(&key, "v1"),
            Some("sha256:from_b".to_string())
        );
        assert_eq!(
            reloaded.get_baseline(&key, "v2"),
            Some("sha256:v2".to_string())
        );
    }
}
