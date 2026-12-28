use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;

use chrono::{DateTime, Utc};

use super::super::fingerprint::Fingerprint;
use super::super::worktree_instance::WorktreeInstance;
use super::completion::Completion;
use super::results_file::SavedResults;
use super::{LastRun, StepRecord};

#[derive(Debug, Clone)]
pub(super) enum Change {
    Record {
        step: String,
        fingerprint: Fingerprint,
        record: StepRecord,
    },
    Touch {
        step: String,
        fingerprint: Fingerprint,
        used_at: DateTime<Utc>,
    },
    Finish(Completion),
}

impl Change {
    pub(super) fn apply(&self, results: &mut SavedResults) {
        match self {
            Self::Record {
                step,
                fingerprint,
                record,
            } => results.add_record(step, fingerprint, record.clone()),
            Self::Touch {
                step,
                fingerprint,
                used_at,
            } => results.mark_used(step, fingerprint, *used_at),
            Self::Finish(completion) => results.add_completion(completion),
        }
    }
}

impl SavedResults {
    pub(super) fn next_order(&mut self) -> io::Result<u64> {
        self.sequence = self.order_after_sequence(Utc::now())?;
        Ok(self.sequence)
    }

    pub(super) fn order_after_sequence(&self, at: DateTime<Utc>) -> io::Result<u64> {
        let next = self.sequence.checked_add(1).ok_or_else(|| {
            io::Error::other("its event numbers are used up, so remove it to start again")
        })?;
        Ok(next.max(order_at(at)))
    }

    pub(super) fn raise_sequence_to_stored_orders(&mut self) {
        let completions = self.steps.values().flat_map(BTreeMap::values);
        let last_runs = self.last_runs.values().flat_map(BTreeMap::values);
        let highest = completions
            .map(|record| record.completion_order)
            .chain(last_runs.map(|last_run| last_run.event_order))
            .max();
        self.sequence = self.sequence.max(highest.unwrap_or_default());
    }

    pub(super) fn record(&self, step: &str, fingerprint: &Fingerprint) -> Option<&StepRecord> {
        self.steps.get(step)?.get(fingerprint)
    }

    fn add_record(&mut self, step: &str, fingerprint: &Fingerprint, record: StepRecord) {
        let replaces = self
            .record(step, fingerprint)
            .is_none_or(|known| record.is_newer_than(known));
        self.merge_record(step, fingerprint, record, replaces);
    }

    fn merge_record(
        &mut self,
        step: &str,
        fingerprint: &Fingerprint,
        mut record: StepRecord,
        replaces: bool,
    ) {
        self.sequence = self.sequence.max(record.completion_order);
        self.mark_used(step, fingerprint, record.last_used_at);
        if !replaces {
            return;
        }
        if let Some(known) = self.record(step, fingerprint) {
            record.last_used_at = known.last_used_at;
        }
        self.steps
            .entry(step.to_string())
            .or_default()
            .insert(fingerprint.clone(), record);
    }

    fn mark_used(&mut self, step: &str, fingerprint: &Fingerprint, used_at: DateTime<Utc>) {
        let known = self
            .steps
            .get_mut(step)
            .and_then(|records| records.get_mut(fingerprint));
        if let Some(record) = known {
            record.last_used_at = record.last_used_at.max(used_at);
        }
    }

    pub(super) fn replace_last_run(&mut self, step: &str, folder: &str, last_run: LastRun) {
        self.last_runs
            .entry(step.to_string())
            .or_default()
            .insert(folder.to_string(), last_run);
    }

    fn add_completion(&mut self, completion: &Completion) {
        if let Some(result) = &completion.result {
            let replaces = self
                .record(&completion.step, &result.fingerprint)
                .is_none_or(|saved| result.replaces(saved));
            self.merge_record(
                &completion.step,
                &result.fingerprint,
                result.record.clone(),
                replaces,
            );
        }
        let known = self
            .last_runs
            .get_mut(&completion.step)
            .and_then(|folders| folders.get_mut(&completion.folder))
            .filter(|known| known.run_id == completion.run_id);
        if let Some(last_run) = known {
            last_run.outcome = completion.outcome;
            last_run.updated_at = completion.completed_at;
            last_run.changed_files.clone_from(&completion.changed_files);
        }
    }

    pub(super) fn remove_missing_folders(&mut self) {
        let mut current_ids: HashMap<String, io::Result<WorktreeInstance>> = HashMap::new();
        for folders in self.last_runs.values_mut() {
            folders.retain(|folder, last_run| {
                let current = current_ids
                    .entry(folder.clone())
                    .or_insert_with(|| WorktreeInstance::identify(Path::new(folder)));
                match current {
                    Ok(current) => current.id() == last_run.worktree_instance,
                    Err(error) => !matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ),
                }
            });
        }
        self.last_runs.retain(|_, folders| !folders.is_empty());
    }

    pub(super) fn keep_most_recently_used(&mut self, max_entries: usize) {
        for records in self.steps.values_mut() {
            remove_least_recently_used(records, max_entries.max(1));
        }
    }
}

fn remove_least_recently_used(records: &mut BTreeMap<Fingerprint, StepRecord>, limit: usize) {
    if records.len() <= limit {
        return;
    }
    let mut by_last_use: Vec<_> = records
        .iter()
        .map(|(fingerprint, record)| {
            (
                Reverse((record.last_used_at, record.completion_order)),
                fingerprint.clone(),
            )
        })
        .collect();
    by_last_use.sort();
    for (_, fingerprint) in by_last_use.drain(limit..) {
        records.remove(&fingerprint);
    }
}

pub(super) fn order_at(at: DateTime<Utc>) -> u64 {
    u64::try_from(at.timestamp_micros()).unwrap_or_default()
}

pub(super) fn folder_key(worktree: &WorktreeInstance) -> String {
    worktree.path().to_string_lossy().into_owned()
}
