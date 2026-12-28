//! Recorded step results, and what last happened to each step in each folder.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{BivvyError, Result};

use super::changed_files::ChangedFiles;
use super::fingerprint::Fingerprint;
use super::worktree_instance::WorktreeInstance;

mod completion;
mod merge;
mod results_file;

use completion::Completion;
use merge::{folder_key, Change};
use results_file::SavedResults;

/// How a completed step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    /// The step ran and succeeded.
    Pass,
    /// The step ran and failed.
    Fail,
}

/// The newest completed result for one step and fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRecord {
    /// When the step completed.
    pub recorded_at: DateTime<Utc>,
    /// When the result was last recorded or reused.
    pub last_used_at: DateTime<Utc>,
    /// How the step ended.
    pub result: StepOutcome,
    /// How long the step took, in milliseconds.
    pub duration_ms: u64,
    /// The command's exit code, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Place in the store's order of events, from [`StepResultStore::next_order`].
    pub completion_order: u64,
}

impl StepRecord {
    fn is_newer_than(&self, other: &Self) -> bool {
        let rank = |record: &Self| {
            (
                record.completion_order,
                record.result,
                record.recorded_at,
                record.duration_ms,
                record.exit_code,
            )
        };
        rank(self) > rank(other)
    }

    fn is_same_completion(&self, other: &Self) -> bool {
        self.completion_order == other.completion_order && self.recorded_at == other.recorded_at
    }

    fn order_is_from_clock(&self) -> bool {
        merge::order_at(self.recorded_at) == self.completion_order
    }
}

/// What is known about the last time a step ran in a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LastRunOutcome {
    /// The step started and never reported an end.
    Running,
    /// The step succeeded and its inputs stayed the same while it ran.
    Pass,
    /// The step failed.
    Fail,
    /// The step was stopped before it completed.
    Cancelled,
    /// The step completed, but its inputs changed or could not be read.
    Unverified,
}

/// The last time a step ran in one folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRun {
    /// The step's fingerprint when it started, when it could be computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Fingerprint>,
    /// Unique to this run.
    pub run_id: String,
    /// The folder the step ran in, from [`WorktreeInstance::id`].
    pub worktree_instance: String,
    /// Place in the store's order of events, from [`StepResultStore::next_order`].
    pub event_order: u64,
    /// When the run started.
    pub started_at: DateTime<Utc>,
    /// When `outcome` last changed.
    pub updated_at: DateTime<Utc>,
    /// How the run ended, or that it has not.
    pub outcome: LastRunOutcome,
    /// The input files that changed while it ran, when that made it unverified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<ChangedFiles>,
}

/// How a run ended, before its fingerprints are compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnding {
    /// The step succeeded. With `after_always`, a failing `after` hook does not change this.
    Pass,
    /// The step failed.
    Fail,
    /// The run was stopped before it completed.
    Cancelled,
}

/// What a run reports when it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedRun {
    /// How the run ended.
    pub ending: RunEnding,
    /// How long the run took.
    pub duration: Duration,
    /// The command's exit code, when it had one.
    pub exit_code: Option<i32>,
    /// The step's fingerprint computed after the run, when it could be computed.
    pub fingerprint_after: Option<Fingerprint>,
    /// The input files that changed while it ran, when they are known.
    pub changed_files: Option<ChangedFiles>,
}

/// A run that [`StepResultStore::begin_run`] has saved as started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedRun {
    step: String,
    worktree: WorktreeInstance,
    last_run: LastRun,
    completion: OnceLock<Completion>,
}

impl StartedRun {
    /// Return the state that was saved when the run started.
    pub fn last_run(&self) -> &LastRun {
        &self.last_run
    }

    fn local_outcome(&self, finished: &FinishedRun) -> LastRunOutcome {
        let before = self.last_run.fingerprint.as_ref();
        let inputs_held = before.is_some() && before == finished.fingerprint_after.as_ref();
        match finished.ending {
            RunEnding::Cancelled => LastRunOutcome::Cancelled,
            RunEnding::Pass if inputs_held => LastRunOutcome::Pass,
            RunEnding::Fail if inputs_held => LastRunOutcome::Fail,
            RunEnding::Pass | RunEnding::Fail => LastRunOutcome::Unverified,
        }
    }

    fn shared_result(&self, finished: &FinishedRun) -> Option<(Fingerprint, StepOutcome)> {
        let fingerprint = self.last_run.fingerprint.clone()?;
        match (finished.ending, self.local_outcome(finished)) {
            (RunEnding::Pass, LastRunOutcome::Pass) => Some((fingerprint, StepOutcome::Pass)),
            (RunEnding::Fail, _) => Some((fingerprint, StepOutcome::Fail)),
            _ => None,
        }
    }
}

fn new_run_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    crate::sys::random_bytes(&mut bytes)?;
    Ok(hex::encode(bytes))
}

/// Results shared by every folder of a project, saved in `step-results.json`.
///
/// Every save reads the file again under a lock and merges into it, so several
/// Bivvy processes can use it at once. A file saved by a newer Bivvy is never
/// changed: this version then uses `step-results.v1.json` beside it.
///
/// ```
/// use std::time::Duration;
/// use bivvy::state::{FinishedRun, LastRunOutcome, RunEnding, StepResultStore, WorktreeInstance};
///
/// let temp = tempfile::TempDir::new()?;
/// let worktree = WorktreeInstance::identify(temp.path())?;
/// let mut store = StepResultStore::load(temp.path().join("step-results.json"));
///
/// let run = store.begin_run("install", &worktree, None)?;
/// let finished = FinishedRun {
///     ending: RunEnding::Pass,
///     duration: Duration::from_millis(812),
///     exit_code: Some(0),
///     fingerprint_after: None,
///     changed_files: None,
/// };
///
/// assert_eq!(store.finish_run(&run, &finished, 50)?, LastRunOutcome::Unverified);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone)]
pub struct StepResultStore {
    path: PathBuf,
    results: SavedResults,
    unsaved: Vec<Change>,
}

impl StepResultStore {
    /// Load the results saved at `path`. A missing or unreadable file means no results.
    pub fn load(path: PathBuf) -> Self {
        Self {
            results: results_file::read_or_empty(&path),
            path,
            unsaved: Vec::new(),
        }
    }

    /// Read the results file again, keeping unsaved changes.
    pub fn refresh(&mut self) {
        self.show(results_file::read_or_empty(&self.path));
    }

    /// Return the path of the results file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return the newest completed result for `step` with exactly this fingerprint.
    pub fn latest(&self, step: &str, fingerprint: &Fingerprint) -> Option<&StepRecord> {
        self.results.record(step, fingerprint)
    }

    /// Return what last happened to `step` in this folder.
    ///
    /// Nothing is returned for an earlier folder at the same path.
    pub fn last_run(&self, step: &str, worktree: &WorktreeInstance) -> Option<&LastRun> {
        self.results
            .last_runs
            .get(step)?
            .get(&folder_key(worktree))
            .filter(|last_run| last_run.worktree_instance == worktree.id())
    }

    /// Reserve the next place in the order of events shared by every process.
    ///
    /// Also saves any unsaved changes.
    ///
    /// # Errors
    ///
    /// Returns an error if the results file cannot be read or saved.
    pub fn next_order(&mut self) -> Result<u64> {
        self.commit(SavedResults::next_order)
    }

    /// Add a completed result, unless a newer one is known. Kept by the next save.
    pub fn record(&mut self, step: &str, fingerprint: &Fingerprint, record: StepRecord) {
        self.change(Change::Record {
            step: step.to_string(),
            fingerprint: fingerprint.clone(),
            record,
        });
    }

    /// Mark a result as used now, so it is removed later than unused ones.
    pub fn touch(&mut self, step: &str, fingerprint: &Fingerprint) {
        self.change(Change::Touch {
            step: step.to_string(),
            fingerprint: fingerprint.clone(),
            used_at: Utc::now(),
        });
    }

    /// Merge unsaved changes into the results file.
    ///
    /// Keeps the `max_entries` most recently used results of each step, and drops
    /// the last runs of folders that no longer exist.
    ///
    /// # Errors
    ///
    /// Returns an error if the results file cannot be read or saved.
    pub fn save(&mut self, max_entries: usize) -> Result<()> {
        if self.unsaved.is_empty() {
            return Ok(());
        }
        self.commit(|results| {
            results.keep_most_recently_used(max_entries);
            Ok(())
        })
    }

    /// Save that `step` is running in this folder, before anything it runs can change files.
    ///
    /// # Errors
    ///
    /// Returns an error if the start cannot be saved. The step must not run then,
    /// because an earlier pass would still count for this folder.
    pub fn begin_run(
        &mut self,
        step: &str,
        worktree: &WorktreeInstance,
        fingerprint: Option<&Fingerprint>,
    ) -> Result<StartedRun> {
        let run_id = new_run_id()?;
        let last_run = self.commit(|results| {
            let started_at = Utc::now();
            let last_run = LastRun {
                fingerprint: fingerprint.cloned(),
                run_id,
                worktree_instance: worktree.id().to_string(),
                event_order: results.next_order()?,
                started_at,
                updated_at: started_at,
                outcome: LastRunOutcome::Running,
                changed_files: None,
            };
            results.replace_last_run(step, &folder_key(worktree), last_run.clone());
            Ok(last_run)
        })?;
        Ok(StartedRun {
            step: step.to_string(),
            worktree: worktree.clone(),
            last_run,
            completion: OnceLock::new(),
        })
    }

    /// Save how a run ended and return what is now known about it.
    ///
    /// A pass counts only if the fingerprint is the same as when the run started.
    /// A failure counts against the fingerprint it started with. If the step was
    /// started again in this folder in the meantime, that newer run stays the last run.
    ///
    /// The first call settles when the run completed, and what it reported. Calling
    /// this again only tries to save that same end again.
    ///
    /// # Errors
    ///
    /// Returns an error if the end cannot be saved. This store still counts it at
    /// once, and saves it with its next successful save. Until then, other processes
    /// see an unfinished run and any earlier result.
    pub fn finish_run(
        &mut self,
        run: &StartedRun,
        finished: &FinishedRun,
        max_entries: usize,
    ) -> Result<LastRunOutcome> {
        let outcome = self.complete_run(run, finished)?;
        self.commit(|results| {
            results.keep_most_recently_used(max_entries);
            Ok(())
        })?;
        Ok(outcome)
    }

    fn complete_run(&mut self, run: &StartedRun, finished: &FinishedRun) -> Result<LastRunOutcome> {
        let completion = match run.completion.get() {
            Some(completion) => completion,
            None => {
                self.refresh_if_readable();
                let completion = Completion::new(run, finished, &self.results)
                    .map_err(|source| self.not_saved(source))?;
                run.completion.get_or_init(|| completion)
            }
        };
        let is_unsaved = self
            .unsaved
            .iter()
            .any(|change| matches!(change, Change::Finish(known) if known == completion));
        if !is_unsaved {
            self.change(Change::Finish(completion.clone()));
        }
        Ok(completion.outcome)
    }

    fn refresh_if_readable(&mut self) {
        if let Ok(results) = results_file::read(&self.path) {
            self.show(results);
        }
    }

    fn show(&mut self, results: SavedResults) {
        self.results = results;
        for change in &self.unsaved {
            change.apply(&mut self.results);
        }
    }

    fn not_saved(&self, source: io::Error) -> BivvyError {
        BivvyError::StepResultsNotSaved {
            path: self.path.clone(),
            source,
        }
    }

    fn change(&mut self, change: Change) {
        change.apply(&mut self.results);
        self.unsaved.push(change);
    }

    fn commit<T>(&mut self, event: impl FnOnce(&mut SavedResults) -> io::Result<T>) -> Result<T> {
        let unsaved = &self.unsaved;
        let (results, value) = results_file::update(&self.path, |results| {
            for change in unsaved {
                change.apply(results);
            }
            let value = event(results)?;
            results.remove_missing_folders();
            Ok(value)
        })
        .map_err(|source| self.not_saved(source))?;
        self.results = results;
        self.unsaved.clear();
        Ok(value)
    }
}

#[cfg(test)]
mod tests;
