//! Keeps the baselines of a step's last run in line with what that run did.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::checks::evaluator::{CapturedBaseline, CapturedBaselines};
use crate::sys::{write_atomic, FileLock};

use super::{
    now_iso8601, BaselineEntry, BaselineFolder, SnapshotData, LAST_RUN_BASELINE, NOT_COMPARED,
    UNFINISHED_RUN_BASELINE,
};

/// The baselines saved for one project folder.
///
/// A step that is stopped halfway leaves its outputs in an unknown state, so what it
/// watched before must not make it look done. Starting a step sets its `each_run`
/// baselines aside, and only a success saves new ones. `first_run` and named snapshot
/// baselines do not describe the last run and are never set aside.
///
/// What runs in an earlier folder at the same path left behind is not used, and is removed
/// when a file is saved.
///
/// Every change is saved at once and only touches the files of its step, also while
/// other steps or other bivvy processes save theirs.
#[derive(Debug, Clone)]
pub struct RunBaselines {
    snapshots: Option<Snapshots>,
}

#[derive(Debug, Clone)]
struct Snapshots {
    location: PathBuf,
    folder: BaselineFolder,
}

impl RunBaselines {
    pub(super) fn new(location: Option<PathBuf>, folder: BaselineFolder) -> Self {
        Self {
            snapshots: location.map(|location| Snapshots { location, folder }),
        }
    }

    /// Set aside every `each_run` baseline of `step` on disk, in every workflow.
    ///
    /// # Errors
    ///
    /// Returns an error if a baseline could not be set aside.
    pub fn set_aside(&self, step: &str) -> io::Result<()> {
        let Some(snapshots) = self
            .snapshots
            .as_ref()
            .filter(|snapshots| snapshots.location.exists())
        else {
            return Ok(());
        };
        let _lock = snapshots.lock()?;
        for (path, mut data) in snapshots.of_step(step)? {
            if let Some(baseline) = data.baselines.remove(LAST_RUN_BASELINE) {
                data.baselines
                    .insert(UNFINISHED_RUN_BASELINE.to_string(), baseline);
                write_snapshots(&path, &data)?;
            }
        }
        Ok(())
    }

    /// Save what a successful run of `step` captured, if `is_last_run` still holds.
    ///
    /// `captured` keeps only the baselines that were saved. When baselines are only
    /// kept in memory, it stays as it is.
    ///
    /// A baseline of another workflow or environment comes back if this run saw the same
    /// in the same target. If it saw something else there, that step has to run again
    /// before it counts as unchanged. If it did not watch the target, the baseline stays
    /// set aside: only a change is noticed then, and recorded results decide otherwise.
    ///
    /// # Errors
    ///
    /// Returns an error if a baseline could not be saved.
    pub fn save(
        &self,
        step: &str,
        captured: &mut CapturedBaselines,
        is_last_run: impl FnOnce() -> bool,
    ) -> io::Result<()> {
        let Some(snapshots) = &self.snapshots else {
            return Ok(());
        };
        if captured.is_empty() && !snapshots.location.exists() {
            return Ok(());
        }
        fs::create_dir_all(&snapshots.location)?;
        let _lock = snapshots.lock()?;
        if !is_last_run() {
            captured.discard();
            return Ok(());
        }
        let seen = captured.entries().to_vec();
        let mut failure = None;
        captured.keep_saved(|baseline| {
            snapshots.save_captured(baseline).unwrap_or_else(|error| {
                failure.get_or_insert(error);
                false
            })
        });
        if let Some(error) = failure {
            return Err(error);
        }
        snapshots.settle_other_baselines(step, &seen)
    }
}

impl Snapshots {
    fn save_captured(&self, captured: &mut CapturedBaseline) -> io::Result<bool> {
        let key = captured.key();
        let path = self.location.join(key.filename());
        let mut data = self.read(&path)?.unwrap_or_else(|| SnapshotData {
            step: key.step_name.clone(),
            scope: key.scope.clone(),
            ..Default::default()
        });
        let name = captured.baseline_name().to_string();
        let set_aside = (name == LAST_RUN_BASELINE)
            .then(|| data.baselines.remove(UNFINISHED_RUN_BASELINE))
            .flatten();
        let existing = data
            .baselines
            .get(&name)
            .cloned()
            .or(set_aside)
            .map(|entry| entry.hash);
        if !captured.replaces(existing.as_deref()) {
            if captured.clears(existing.as_deref()) {
                data.baselines.remove(&name);
                write_snapshots(&path, &data)?;
            }
            return Ok(false);
        }
        let baseline = BaselineEntry {
            hash: captured.hash().to_string(),
            captured_at: now_iso8601(),
            target: captured.target().to_string(),
            worktree_instance: self.folder.to_save_with(&name),
        };
        data.baselines.insert(name, baseline);
        write_snapshots(&path, &data)?;
        captured.set_previous(existing);
        Ok(true)
    }

    fn settle_other_baselines(&self, step: &str, seen: &[CapturedBaseline]) -> io::Result<()> {
        for (path, mut data) in self.of_step(step)? {
            let Some(mut baseline) = data.baselines.remove(UNFINISHED_RUN_BASELINE) else {
                continue;
            };
            let mut seen_target = seen
                .iter()
                .filter(|seen| seen.target() == baseline.target)
                .peekable();
            if seen_target.peek().is_none() {
                continue;
            }
            if !seen_target.any(|seen| seen.hash() == baseline.hash) {
                baseline.hash = NOT_COMPARED.to_string();
            }
            data.baselines
                .entry(LAST_RUN_BASELINE.to_string())
                .or_insert(baseline);
            write_snapshots(&path, &data)?;
        }
        Ok(())
    }

    fn lock(&self) -> io::Result<FileLock> {
        FileLock::lock_exclusive(&self.location.join(".lock"))
    }

    fn of_step(&self, step: &str) -> io::Result<Vec<(PathBuf, SnapshotData)>> {
        let mut snapshots = Vec::new();
        for entry in fs::read_dir(&self.location)? {
            let entry = entry?;
            if !is_file_of_step(&entry.file_name().to_string_lossy(), step) {
                continue;
            }
            let path = entry.path();
            if let Some(data) = self.read(&path)?.filter(|data| data.step == step) {
                snapshots.push((path, data));
            }
        }
        Ok(snapshots)
    }

    fn read(&self, path: &Path) -> io::Result<Option<SnapshotData>> {
        let mut data = read_snapshots(path)?;
        if let Some(data) = &mut data {
            self.folder.forget_earlier_folders(data);
        }
        Ok(data)
    }
}

fn is_file_of_step(file_name: &str, step: &str) -> bool {
    file_name
        .strip_prefix(step)
        .and_then(|rest| rest.strip_prefix('_'))
        .and_then(|rest| rest.strip_suffix(".yml"))
        .is_some_and(|rest| {
            let config_hash = rest.split_once("__wf_").map_or(rest, |(hash, _)| hash);
            !config_hash.contains('_')
        })
}

fn read_snapshots(path: &Path) -> io::Result<Option<SnapshotData>> {
    match fs::read_to_string(path) {
        Ok(content) => Ok(serde_yaml::from_str(&content).ok()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_snapshots(path: &Path, data: &SnapshotData) -> io::Result<()> {
    let content = serde_yaml::to_string(data).map_err(io::Error::other)?;
    write_atomic(path, content.as_bytes())
}

#[cfg(test)]
mod tests;
