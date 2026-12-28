//! Persistent state storage.
//!
//! This module provides the main state storage for Bivvy projects,
//! tracking per-step execution state. Run history has moved to JSONL
//! event logs (see `src/logging/`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use super::ProjectId;

/// Persistent state for a project.
///
/// As of v3, run history (`runs`, `last_run`, `last_workflow`) has been
/// removed. Workflow execution history is now captured by the JSONL
/// event logger. The state store only tracks per-step execution state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateStore {
    /// Schema version for migration.
    pub version: u32,

    /// Project identification.
    pub project: ProjectInfo,

    /// State for each step.
    pub steps: HashMap<String, StepState>,

    /// Most recent recorded run or check activity across the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<DateTime<Utc>>,

    #[serde(skip)]
    dirty_steps: HashSet<String>,

    #[serde(skip)]
    cleared_steps: HashSet<String>,

    #[serde(skip)]
    cleared_all: bool,

    #[serde(skip)]
    activity_dirty: bool,

    #[serde(skip)]
    migrated: bool,
}

/// Project information stored in state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub path: String,
    pub git_remote: Option<String>,
    pub name: String,
}

/// State for a single step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepState {
    /// When this step last ran.
    pub last_run: Option<DateTime<Utc>>,

    /// Status of the last run.
    pub status: StepStatus,

    /// Duration of the last run in milliseconds.
    pub duration_ms: Option<u64>,

    /// When this step last ran and succeeded, unless a later run did not succeed.
    /// Unlike `last_run`, a step whose check passed does not change it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success: Option<DateTime<Utc>>,

    /// Error or failure reason from the last run (if failed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,

    /// Legacy v1 watches hash. Present only in v1 state files that had
    /// change-detection watches configured. Consumed during migration to
    /// populate SnapshotStore baselines, then cleared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watches_hash: Option<String>,
}

impl StepState {
    /// Return when the step last ran and succeeded, unless a later run did not succeed.
    pub fn last_successful_run(&self) -> Option<DateTime<Utc>> {
        let ran_and_succeeded = self.status == StepStatus::Success && self.duration_ms.is_some();
        self.last_success
            .or(self.last_run.filter(|_| ran_and_succeeded))
    }
}

/// A baseline migration entry extracted from v1 state.
///
/// Each entry represents a `watches_hash` from a v1 `StepState` that
/// should be recorded in the `SnapshotStore` as a `_last_run` baseline.
#[derive(Debug, Clone)]
pub struct BaselineMigration {
    /// Step name.
    pub step_name: String,
    /// The v1 watches hash to use as the initial baseline.
    pub hash: String,
}

/// Status of a step execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepStatus {
    Success,
    Failed,
    Skipped,
    Cancelled,
    NeverRun,
}

/// Summary for status command.
#[derive(Debug, Clone)]
pub struct StatusSummary {
    pub step_count: usize,
    pub complete_count: usize,
}

impl StateStore {
    /// Current schema version.
    ///
    /// v3: Removed `runs`, `last_run`, `last_workflow` fields.
    ///     Run history is now in JSONL event logs.
    pub const CURRENT_VERSION: u32 = 3;

    /// Create a new state store for a project.
    pub fn new(project_id: &ProjectId) -> Self {
        Self {
            version: Self::CURRENT_VERSION,
            project: ProjectInfo {
                path: project_id.path().to_string_lossy().to_string(),
                git_remote: project_id.git_remote().map(String::from),
                name: project_id.name().to_string(),
            },
            steps: HashMap::new(),
            last_activity: None,
            dirty_steps: HashSet::new(),
            cleared_steps: HashSet::new(),
            cleared_all: false,
            activity_dirty: false,
            migrated: false,
        }
    }

    /// Get the state directory for a project.
    pub fn state_dir(project_id: &ProjectId) -> PathBuf {
        project_id.state_dir()
    }

    /// Get the state file path.
    pub fn state_file(project_id: &ProjectId) -> PathBuf {
        Self::state_dir(project_id).join("state.yml")
    }

    /// Load state from disk, applying migrations if needed.
    ///
    /// Returns the state store and any baseline migrations that need to be
    /// applied to the `SnapshotStore` (from v1 `watches_hash` fields).
    pub fn load(project_id: &ProjectId) -> crate::error::Result<(Self, Vec<BaselineMigration>)> {
        let path = Self::state_file(project_id);

        if !path.exists() {
            if let Some(legacy_id) = project_id.legacy_folder_id() {
                let legacy_path = Self::state_file(&legacy_id);
                if legacy_path.exists() {
                    let (mut migrated, baselines) = Self::load_from_path(&legacy_path)?;
                    for step_name in migrated.steps.keys().cloned().collect::<Vec<_>>() {
                        migrated.dirty_steps.insert(step_name);
                    }
                    if let Err(err) = migrated.save(project_id) {
                        tracing::debug!(
                            "Failed to persist migrated repo state to {}: {err}",
                            path.display()
                        );
                    }
                    return Ok((migrated, baselines));
                }
            }
            return Ok((Self::new(project_id), Vec::new()));
        }

        Self::load_from_path(&path)
    }

    fn load_from_path(
        path: &std::path::Path,
    ) -> crate::error::Result<(Self, Vec<BaselineMigration>)> {
        let content = fs::read_to_string(path)?;
        let mut state: Self = serde_yaml::from_str(&content).map_err(|e| {
            crate::error::BivvyError::ConfigParseError {
                path: path.to_path_buf(),
                message: e.to_string(),
            }
        })?;

        let baselines = if state.version < Self::CURRENT_VERSION {
            state.migrate()
        } else {
            Vec::new()
        };

        Ok((state, baselines))
    }

    /// Apply any pending migrations to bring state to the current version.
    ///
    /// Returns baseline migrations extracted from v1 `watches_hash` fields.
    /// The caller should apply these to the `SnapshotStore`.
    fn migrate(&mut self) -> Vec<BaselineMigration> {
        let baselines = self.migrate_v1_watches_hashes();
        self.version = Self::CURRENT_VERSION;
        self.migrated = true;
        baselines
    }

    fn migrate_v1_watches_hashes(&mut self) -> Vec<BaselineMigration> {
        let mut baselines = Vec::new();
        if self.version < 2 {
            for (step_name, step_state) in &mut self.steps {
                if let Some(hash) = step_state.watches_hash.take() {
                    baselines.push(BaselineMigration {
                        step_name: step_name.clone(),
                        hash,
                    });
                }
            }
        }
        baselines
    }

    /// Save state to disk using an exclusive file lock and atomic write.
    pub fn save(&mut self, project_id: &ProjectId) -> crate::error::Result<()> {
        let path = Self::state_file(project_id);
        if !self.cleared_all
            && self.dirty_steps.is_empty()
            && self.cleared_steps.is_empty()
            && !self.activity_dirty
            && !self.migrated
            && path.exists()
        {
            return Ok(());
        }

        let dir = Self::state_dir(project_id);
        fs::create_dir_all(&dir)?;

        let _lock = crate::sys::FileLock::lock_exclusive(&dir.join("state.lock"))?;

        let merged = if !self.cleared_all && path.exists() {
            match fs::read_to_string(&path)
                .ok()
                .and_then(|c| serde_yaml::from_str::<Self>(&c).ok())
            {
                Some(mut disk) => {
                    if disk.version < Self::CURRENT_VERSION {
                        disk.migrate();
                    }
                    for step in &self.cleared_steps {
                        disk.steps.remove(step);
                    }
                    for step in &self.dirty_steps {
                        if let Some(step_state) = self.steps.get(step) {
                            disk.steps.insert(step.clone(), step_state.clone());
                        }
                    }
                    if self.activity_dirty {
                        disk.last_activity = match (disk.last_activity, self.last_activity) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            (a, b) => a.or(b),
                        };
                    }
                    disk
                }
                None => self.clone(),
            }
        } else {
            self.clone()
        };

        let content = serde_yaml::to_string(&merged).map_err(|e| {
            crate::error::BivvyError::ConfigValidationError {
                message: format!("Failed to serialize state: {}", e),
            }
        })?;

        crate::sys::write_atomic(&path, content.as_bytes())?;

        self.steps = merged.steps;
        self.version = merged.version;
        self.last_activity = merged.last_activity;
        self.dirty_steps.clear();
        self.cleared_steps.clear();
        self.cleared_all = false;
        self.activity_dirty = false;
        self.migrated = false;

        Ok(())
    }

    /// Get state for a step.
    pub fn get_step(&self, name: &str) -> Option<&StepState> {
        self.steps.get(name)
    }

    /// Update state for a step.
    pub fn update_step(&mut self, name: &str, state: StepState) {
        self.cleared_steps.remove(name);
        self.dirty_steps.insert(name.to_string());
        self.steps.insert(name.to_string(), state);
    }

    /// Record a step execution result.
    pub fn record_step_result(
        &mut self,
        step: &str,
        status: StepStatus,
        duration: std::time::Duration,
    ) {
        self.record_step_result_with_error(step, status, duration, None);
    }

    /// Record a step execution result along with an optional failure reason.
    pub fn record_step_result_with_error(
        &mut self,
        step: &str,
        status: StepStatus,
        duration: std::time::Duration,
        error: Option<String>,
    ) {
        let now = Utc::now();
        let last_success = match status {
            StepStatus::Success => Some(now),
            StepStatus::Failed | StepStatus::Cancelled => None,
            _ => self
                .steps
                .get(step)
                .and_then(StepState::last_successful_run),
        };
        let state = StepState {
            last_run: Some(now),
            last_success,
            status,
            duration_ms: Some(duration.as_millis() as u64),
            error: if status == StepStatus::Failed {
                error
            } else {
                None
            },
            watches_hash: None,
        };
        self.cleared_steps.remove(step);
        self.dirty_steps.insert(step.to_string());
        self.steps.insert(step.to_string(), state);
        self.record_activity(now);
    }

    /// Record a step whose satisfaction check passed without executing its command.
    ///
    /// When `from_history` is true (satisfied only because a prior run was within
    /// the step's `rerun_window`), an existing successful `last_run` timestamp is
    /// preserved so the rerun window does not slide indefinitely, while project
    /// `last_activity` still advances to the current run.
    pub fn record_step_satisfied(&mut self, step: &str, from_history: bool) {
        let now = Utc::now();
        self.record_activity(now);

        let keep_existing_timestamp = from_history
            && self
                .steps
                .get(step)
                .is_some_and(|s| s.status == StepStatus::Success && s.last_run.is_some());

        if keep_existing_timestamp {
            return;
        }

        let last_success = self
            .steps
            .get(step)
            .and_then(StepState::last_successful_run);
        let state = StepState {
            last_run: Some(now),
            last_success,
            status: StepStatus::Success,
            duration_ms: None,
            error: None,
            watches_hash: None,
        };
        self.cleared_steps.remove(step);
        self.dirty_steps.insert(step.to_string());
        self.steps.insert(step.to_string(), state);
    }

    fn record_activity(&mut self, timestamp: DateTime<Utc>) {
        self.last_activity = Some(match self.last_activity {
            Some(prev) => prev.max(timestamp),
            None => timestamp,
        });
        self.activity_dirty = true;
    }

    /// Return the most recent activity timestamp across project runs and steps.
    pub fn latest_activity(&self) -> Option<DateTime<Utc>> {
        let step_max = self.steps.values().filter_map(|s| s.last_run).max();
        match (self.last_activity, step_max) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// Check if a step has been run successfully.
    pub fn is_step_complete(&self, step: &str) -> bool {
        self.steps
            .get(step)
            .map(|s| s.status == StepStatus::Success)
            .unwrap_or(false)
    }

    /// Get the last run time for a step.
    pub fn step_last_run(&self, step: &str) -> Option<DateTime<Utc>> {
        self.steps.get(step).and_then(|s| s.last_run)
    }

    /// Clear state for a specific step.
    pub fn clear_step(&mut self, step: &str) {
        self.dirty_steps.remove(step);
        self.cleared_steps.insert(step.to_string());
        self.steps.remove(step);
    }

    /// Clear all step states.
    pub fn clear_all_steps(&mut self) {
        self.dirty_steps.clear();
        self.cleared_steps.clear();
        self.cleared_all = true;
        self.activity_dirty = false;
        self.last_activity = None;
        self.steps.clear();
    }

    /// Get a summary for the status command.
    pub fn status_summary(&self) -> StatusSummary {
        StatusSummary {
            step_count: self.steps.len(),
            complete_count: self
                .steps
                .values()
                .filter(|s| s.status == StepStatus::Success)
                .count(),
        }
    }
}

impl Default for StepState {
    fn default() -> Self {
        Self {
            last_run: None,
            last_success: None,
            status: StepStatus::NeverRun,
            duration_ms: None,
            error: None,
            watches_hash: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn state_store_new() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();
        let state = StateStore::new(&project);

        assert_eq!(state.version, 3);
        assert_eq!(state.version, StateStore::CURRENT_VERSION);
        assert!(state.steps.is_empty());
    }

    #[test]
    fn state_store_save_and_load() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut state = StateStore::new(&project);
        state.update_step(
            "test_step",
            StepState {
                status: StepStatus::Success,
                last_run: Some(Utc::now()),
                last_success: None,
                duration_ms: Some(1000),
                error: None,
                watches_hash: None,
            },
        );

        state.save(&project).unwrap();

        let (loaded, _) = StateStore::load(&project).unwrap();
        assert!(loaded.get_step("test_step").is_some());
        assert_eq!(
            loaded.get_step("test_step").unwrap().status,
            StepStatus::Success
        );
    }

    #[test]
    fn state_store_load_nonexistent_returns_new() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let (state, _) = StateStore::load(&project).unwrap();
        assert!(state.steps.is_empty());
    }

    #[test]
    fn step_status_serializes() {
        let state = StepState {
            status: StepStatus::Success,
            ..Default::default()
        };

        let yaml = serde_yaml::to_string(&state).unwrap();
        assert!(yaml.contains("Success"));
    }

    #[test]
    fn save_uses_atomic_write() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut state = StateStore::new(&project);
        state.update_step(
            "test_step",
            StepState {
                status: StepStatus::Success,
                ..Default::default()
            },
        );
        state.save(&project).unwrap();
        let temp_path = StateStore::state_file(&project).with_extension("yml.tmp");
        assert!(
            !temp_path.exists(),
            "Temp file should not exist after successful save"
        );
        let (loaded, _) = StateStore::load(&project).unwrap();
        assert_eq!(
            loaded.get_step("test_step").unwrap().status,
            StepStatus::Success
        );
    }

    #[test]
    fn concurrent_state_saves_preserve_all_steps_without_corruption() {
        use std::sync::{Arc, Barrier};

        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let (mut state_a, _) = StateStore::load(&project).unwrap();
        let (mut state_b, _) = StateStore::load(&project).unwrap();

        state_a.record_step_result(
            "lint",
            StepStatus::Success,
            std::time::Duration::from_millis(10),
        );
        state_a.save(&project).unwrap();

        state_b.record_step_result(
            "test",
            StepStatus::Success,
            std::time::Duration::from_millis(20),
        );
        state_b.save(&project).unwrap();

        let (reloaded, _) = StateStore::load(&project).unwrap();
        assert_eq!(
            reloaded.get_step("lint").map(|s| s.status),
            Some(StepStatus::Success)
        );
        assert_eq!(
            reloaded.get_step("test").map(|s| s.status),
            Some(StepStatus::Success)
        );

        let thread_count = 6;
        let barrier = Arc::new(Barrier::new(thread_count));
        let mut handles = Vec::new();
        for tid in 0..thread_count {
            let p = ProjectId::from_path(temp.path()).unwrap();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                let (mut s, _) = StateStore::load(&p).unwrap();
                s.record_step_result(
                    &format!("step_{}", tid),
                    StepStatus::Success,
                    std::time::Duration::from_millis(tid as u64),
                );
                s.save(&p).unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let (final_state, _) = StateStore::load(&project).unwrap();
        for tid in 0..thread_count {
            assert_eq!(
                final_state
                    .get_step(&format!("step_{}", tid))
                    .map(|s| s.status),
                Some(StepStatus::Success),
                "missing concurrent step_{}",
                tid
            );
        }
    }

    #[test]
    fn repeated_state_save_does_not_replay_clear_all_or_stale_updates() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut state_a = StateStore::new(&project);
        state_a.clear_all_steps();
        state_a.record_step_result(
            "a",
            StepStatus::Success,
            std::time::Duration::from_millis(5),
        );
        state_a.save(&project).unwrap();

        let (mut state_b, _) = StateStore::load(&project).unwrap();
        state_b.record_step_result("a", StepStatus::Failed, std::time::Duration::from_millis(9));
        state_b.record_step_result(
            "b",
            StepStatus::Success,
            std::time::Duration::from_millis(3),
        );
        state_b.save(&project).unwrap();

        state_a.record_step_result(
            "c",
            StepStatus::Success,
            std::time::Duration::from_millis(1),
        );
        state_a.save(&project).unwrap();

        let (reloaded, _) = StateStore::load(&project).unwrap();
        assert_eq!(
            reloaded.get_step("a").map(|s| s.status),
            Some(StepStatus::Failed)
        );
        assert_eq!(
            reloaded.get_step("b").map(|s| s.status),
            Some(StepStatus::Success)
        );
        assert_eq!(
            reloaded.get_step("c").map(|s| s.status),
            Some(StepStatus::Success)
        );
    }
}

#[cfg(test)]
mod step_state_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn record_step_result() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project);

        state.record_step_result(
            "test",
            StepStatus::Success,
            std::time::Duration::from_secs(5),
        );

        let step = state.get_step("test").unwrap();
        assert_eq!(step.status, StepStatus::Success);
        assert_eq!(step.duration_ms, Some(5000));
    }

    #[test]
    fn is_step_complete() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project);

        assert!(!state.is_step_complete("test"));

        state.record_step_result(
            "test",
            StepStatus::Success,
            std::time::Duration::from_secs(1),
        );

        assert!(state.is_step_complete("test"));
    }

    #[test]
    fn is_step_complete_false_for_failed() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project);

        state.record_step_result(
            "test",
            StepStatus::Failed,
            std::time::Duration::from_secs(1),
        );

        assert!(!state.is_step_complete("test"));
    }

    #[test]
    fn clear_step() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project);

        state.record_step_result("test", StepStatus::Success, std::time::Duration::ZERO);
        assert!(state.get_step("test").is_some());

        state.clear_step("test");
        assert!(state.get_step("test").is_none());
    }

    #[test]
    fn clear_all_steps() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project);

        state.record_step_result("a", StepStatus::Success, std::time::Duration::ZERO);
        state.record_step_result("b", StepStatus::Success, std::time::Duration::ZERO);

        state.clear_all_steps();

        assert!(state.steps.is_empty());
    }
}

#[cfg(test)]
mod query_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn status_summary() {
        let temp = TempDir::new().unwrap();
        let project = super::super::ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project);

        state.record_step_result("step1", StepStatus::Success, std::time::Duration::ZERO);
        state.record_step_result("step2", StepStatus::Failed, std::time::Duration::ZERO);

        let summary = state.status_summary();
        assert_eq!(summary.step_count, 2);
        assert_eq!(summary.complete_count, 1);
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn v3_state_loads_correctly() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut state = StateStore::new(&project);
        assert_eq!(state.version, 3);
        state.update_step(
            "step1",
            StepState {
                status: StepStatus::Success,
                ..Default::default()
            },
        );
        state.save(&project).unwrap();

        let (loaded, _) = StateStore::load(&project).unwrap();
        assert_eq!(loaded.version, 3);
        assert_eq!(
            loaded.get_step("step1").unwrap().status,
            StepStatus::Success,
        );
    }

    #[test]
    fn migrate_v1_extracts_watches_hash_as_baseline() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();
        let state_dir = StateStore::state_dir(&project);
        std::fs::create_dir_all(&state_dir).unwrap();
        let state_file = state_dir.join("state.yml");
        std::fs::write(
            &state_file,
            r#"version: 1
project:
  path: /tmp/test
  name: test
last_run: null
last_workflow: null
steps:
  build:
    last_run: null
    status: Success
    duration_ms: 100
    watches_hash: "abc123def456"
  test:
    last_run: null
    status: NeverRun
    duration_ms: null
runs: []
"#,
        )
        .unwrap();

        let (loaded, baselines) = StateStore::load(&project).unwrap();
        assert_eq!(loaded.version, 3);
        assert_eq!(baselines.len(), 1);
        assert_eq!(baselines[0].step_name, "build");
        assert_eq!(baselines[0].hash, "abc123def456");
        assert!(loaded.get_step("build").unwrap().watches_hash.is_none());
    }

    #[test]
    fn migrate_v2_drops_runs_field() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();
        let state_dir = StateStore::state_dir(&project);
        std::fs::create_dir_all(&state_dir).unwrap();
        let state_file = state_dir.join("state.yml");
        std::fs::write(
            &state_file,
            r#"version: 2
project:
  path: /tmp/test
  name: test
last_run: "2026-04-25T10:00:00Z"
last_workflow: "default"
steps:
  build:
    last_run: "2026-04-25T10:00:00Z"
    status: Success
    duration_ms: 1500
runs:
  - timestamp: "2026-04-25T10:00:00Z"
    workflow: default
    duration_ms: 5000
    status: Success
    steps_run:
      - build
    steps_skipped: []
    error: null
"#,
        )
        .unwrap();

        let (loaded, baselines) = StateStore::load(&project).unwrap();
        assert_eq!(loaded.version, 3);
        assert!(baselines.is_empty());
        assert_eq!(
            loaded.get_step("build").unwrap().status,
            StepStatus::Success,
        );
        assert_eq!(loaded.get_step("build").unwrap().duration_ms, Some(1500));
    }

    #[test]
    fn migrate_v3_returns_no_baselines() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut state = StateStore::new(&project);
        state.update_step(
            "step1",
            StepState {
                status: StepStatus::Success,
                ..Default::default()
            },
        );
        state.save(&project).unwrap();

        let (_, baselines) = StateStore::load(&project).unwrap();
        assert!(baselines.is_empty());
    }

    #[test]
    fn record_step_result_with_error_persists_failure_reason_and_clears_on_success() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut state = StateStore::new(&project);
        state.record_step_result_with_error(
            "test-suite",
            StepStatus::Failed,
            std::time::Duration::from_secs(30),
            Some("Command timed out after 30s".to_string()),
        );
        state.save(&project).unwrap();

        let (mut loaded, _) = StateStore::load(&project).unwrap();
        let failed = loaded.get_step("test-suite").unwrap();
        assert_eq!(failed.status, StepStatus::Failed);
        assert_eq!(failed.error.as_deref(), Some("Command timed out after 30s"));

        loaded.record_step_result_with_error(
            "test-suite",
            StepStatus::Success,
            std::time::Duration::from_secs(5),
            Some("ignored".to_string()),
        );
        loaded.save(&project).unwrap();

        let (reloaded, _) = StateStore::load(&project).unwrap();
        let passed = reloaded.get_step("test-suite").unwrap();
        assert_eq!(passed.status, StepStatus::Success);
        assert_eq!(passed.error, None);
    }

    #[test]
    fn record_step_satisfied_records_success_and_advances_activity() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut state = StateStore::new(&project);
        state.record_step_result_with_error(
            "clippy",
            StepStatus::Failed,
            std::time::Duration::from_millis(200),
            Some("missing component".to_string()),
        );
        state.save(&project).unwrap();

        let (mut loaded, _) = StateStore::load(&project).unwrap();
        loaded.record_step_satisfied("clippy", false);
        loaded.save(&project).unwrap();

        let (reloaded, _) = StateStore::load(&project).unwrap();
        let step = reloaded.get_step("clippy").unwrap();
        assert_eq!(step.status, StepStatus::Success);
        assert_eq!(step.duration_ms, None);
        assert_eq!(step.error, None);
        assert!(step.last_run.is_some());
        assert!(reloaded.latest_activity().is_some());
    }

    #[test]
    fn record_step_satisfied_from_history_preserves_last_run_and_updates_activity() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();
        let past = Utc::now() - chrono::Duration::hours(2);

        let mut state = StateStore::new(&project);
        state.update_step(
            "deps",
            StepState {
                last_run: Some(past),
                last_success: None,
                status: StepStatus::Success,
                duration_ms: Some(250),
                error: None,
                watches_hash: None,
            },
        );
        state.save(&project).unwrap();

        let (mut loaded, _) = StateStore::load(&project).unwrap();
        loaded.record_step_satisfied("deps", true);
        loaded.save(&project).unwrap();

        let (reloaded, _) = StateStore::load(&project).unwrap();
        let step = reloaded.get_step("deps").unwrap();
        assert_eq!(step.status, StepStatus::Success);
        assert_eq!(step.last_run, Some(past));
        assert_eq!(step.duration_ms, Some(250));
        let activity = reloaded.latest_activity().unwrap();
        assert!(activity > past);
    }

    #[test]
    fn save_persists_schema_migration_without_dirty_steps() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let state_dir = StateStore::state_dir(&project);
        std::fs::create_dir_all(&state_dir).unwrap();
        let state_file = state_dir.join("state.yml");
        std::fs::write(
            &state_file,
            r#"version: 2
project:
  path: /tmp/test
  name: test
steps:
  build:
    last_run: "2026-04-25T10:00:00Z"
    status: Success
    duration_ms: 1500
runs: []
"#,
        )
        .unwrap();

        let (mut loaded, _) = StateStore::load(&project).unwrap();
        assert_eq!(loaded.version, StateStore::CURRENT_VERSION);
        loaded.save(&project).unwrap();

        let raw = std::fs::read_to_string(&state_file).unwrap();
        assert!(
            raw.contains("version: 3"),
            "expected migrated v3 on disk:\n{raw}"
        );
    }

    #[test]
    fn save_skips_write_when_unchanged_and_file_exists() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut initial = StateStore::new(&project);
        initial.record_step_result(
            "alpha",
            StepStatus::Success,
            std::time::Duration::from_millis(50),
        );
        initial.save(&project).unwrap();

        let (mut unchanged, _) = StateStore::load(&project).unwrap();

        let (mut other_writer, _) = StateStore::load(&project).unwrap();
        other_writer.record_step_result(
            "beta",
            StepStatus::Success,
            std::time::Duration::from_millis(75),
        );
        other_writer.save(&project).unwrap();

        let state_file = StateStore::state_file(&project);
        let before = std::fs::read_to_string(&state_file).unwrap();
        unchanged.save(&project).unwrap();
        let after = std::fs::read_to_string(&state_file).unwrap();

        assert_eq!(after, before);
        let (reloaded, _) = StateStore::load(&project).unwrap();
        assert!(reloaded.get_step("alpha").is_some());
        assert!(reloaded.get_step("beta").is_some());
    }

    #[test]
    fn save_creates_file_when_missing_even_with_no_steps() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();
        let state_file = StateStore::state_file(&project);
        assert!(!state_file.exists());

        let mut state = StateStore::new(&project);
        state.save(&project).unwrap();

        assert!(state_file.exists());
        let (reloaded, _) = StateStore::load(&project).unwrap();
        assert!(reloaded.steps.is_empty());
    }

    #[test]
    fn save_merges_last_activity_keeping_latest_timestamp() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut seed = StateStore::new(&project);
        seed.save(&project).unwrap();

        let (mut older_writer, _) = StateStore::load(&project).unwrap();
        let (mut newer_writer, _) = StateStore::load(&project).unwrap();

        older_writer.record_step_satisfied("older-step", false);
        let older_ts = older_writer.latest_activity().unwrap();

        std::thread::sleep(std::time::Duration::from_millis(20));

        newer_writer.record_step_satisfied("newer-step", false);
        let newer_ts = newer_writer.latest_activity().unwrap();
        assert!(newer_ts > older_ts);

        newer_writer.save(&project).unwrap();
        older_writer.save(&project).unwrap();

        assert_eq!(older_writer.latest_activity(), Some(newer_ts));

        let (reloaded, _) = StateStore::load(&project).unwrap();
        assert_eq!(reloaded.latest_activity(), Some(newer_ts));
        assert!(reloaded.get_step("older-step").is_some());
        assert!(reloaded.get_step("newer-step").is_some());
    }

    #[test]
    fn only_a_successful_run_starts_the_rerun_window() {
        let temp = TempDir::new().unwrap();
        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        let duration = std::time::Duration::from_millis(5);
        let last_success = |state: &StateStore| {
            state
                .get_step("lint")
                .and_then(StepState::last_successful_run)
        };

        state.record_step_satisfied("lint", false);
        assert_eq!(last_success(&state), None);

        state.record_step_result("lint", StepStatus::Success, duration);
        let ran_at = last_success(&state);
        assert!(ran_at.is_some());

        state.record_step_satisfied("lint", false);
        state.record_step_satisfied("lint", true);
        assert_eq!(last_success(&state), ran_at);

        for status in [StepStatus::Failed, StepStatus::Cancelled] {
            state.record_step_result("lint", StepStatus::Success, duration);
            state.record_step_result("lint", status, duration);
            assert_eq!(last_success(&state), None, "{status:?}");
        }
    }

    #[test]
    fn success_saved_by_an_earlier_version_still_counts() {
        let saved = |duration: &str| -> StepState {
            serde_yaml::from_str(&format!(
                "last_run: 2026-01-02T03:04:05Z\nstatus: Success\nduration_ms: {duration}\n"
            ))
            .unwrap()
        };

        assert!(saved("5").last_successful_run().is_some());
        assert_eq!(saved("null").last_successful_run(), None);
    }
}
