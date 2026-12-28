use std::io;

use chrono::{DateTime, Utc};

use super::super::changed_files::ChangedFiles;
use super::super::fingerprint::Fingerprint;
use super::merge::folder_key;
use super::results_file::SavedResults;
use super::{FinishedRun, LastRunOutcome, StartedRun, StepOutcome, StepRecord};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Completion {
    pub(super) step: String,
    pub(super) folder: String,
    pub(super) run_id: String,
    pub(super) completed_at: DateTime<Utc>,
    pub(super) outcome: LastRunOutcome,
    pub(super) changed_files: Option<ChangedFiles>,
    pub(super) result: Option<CompletedResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CompletedResult {
    pub(super) fingerprint: Fingerprint,
    pub(super) record: StepRecord,
    replaced: Option<StepRecord>,
}

impl Completion {
    pub(super) fn new(
        run: &StartedRun,
        finished: &FinishedRun,
        known: &SavedResults,
    ) -> io::Result<Self> {
        let completed_at = Utc::now();
        let result = run
            .shared_result(finished)
            .map(|(fingerprint, outcome)| {
                let record = StepRecord {
                    recorded_at: completed_at,
                    last_used_at: completed_at,
                    result: outcome,
                    duration_ms: u64::try_from(finished.duration.as_millis()).unwrap_or(u64::MAX),
                    exit_code: finished.exit_code,
                    completion_order: known.order_after_sequence(completed_at)?,
                };
                let replaced = known.record(&run.step, &fingerprint).cloned();
                Ok::<_, io::Error>(CompletedResult {
                    fingerprint,
                    record,
                    replaced,
                })
            })
            .transpose()?;
        let outcome = run.local_outcome(finished);
        Ok(Self {
            step: run.step.clone(),
            folder: folder_key(&run.worktree),
            run_id: run.last_run.run_id.clone(),
            completed_at,
            outcome,
            changed_files: finished
                .changed_files
                .clone()
                .filter(|_| outcome == LastRunOutcome::Unverified),
            result,
        })
    }
}

impl CompletedResult {
    pub(super) fn replaces(&self, saved: &StepRecord) -> bool {
        if saved.is_same_completion(&self.record) {
            return false;
        }
        let was_known_at_completion = self
            .replaced
            .as_ref()
            .is_some_and(|replaced| replaced.is_same_completion(saved));
        was_known_at_completion || self.wins_over_unseen(saved)
    }

    fn wins_over_unseen(&self, saved: &StepRecord) -> bool {
        match (self.record.result, saved.result) {
            (StepOutcome::Pass, StepOutcome::Fail) => false,
            (StepOutcome::Fail, StepOutcome::Pass) => {
                let clock_settles_it =
                    self.record.order_is_from_clock() && saved.order_is_from_clock();
                !clock_settles_it || self.record.is_newer_than(saved)
            }
            _ => self.record.is_newer_than(saved),
        }
    }
}
