//! What has happened to each step so far in one run.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::state::FingerprintOutcome;
use crate::steps::StepResult;

/// What happened to a step in this run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepVisit {
    /// Its turn has not come, or it is not part of the run.
    NotReached,
    /// It was satisfied, but a later step now needs it to run first.
    Requested,
    /// Its command is running, or failed and may still be tried again.
    Running,
    /// It was satisfied, so it did not run.
    Satisfied {
        /// Whether that was decided again after a later step needed it.
        again: bool,
    },
    /// `prompt_on_rerun` kept it from running.
    PolicySkipped,
    /// The user declined to run it.
    Declined,
    /// It could not start.
    Blocked,
    /// It would run, but this is a dry run.
    DryRun,
    /// Its last attempt failed.
    Failed,
    /// It was stopped before it completed.
    Cancelled,
    /// It ran and succeeded.
    Passed(Box<InputsOfRun>),
    /// It ran and succeeded, but no results are recorded in this run.
    NotRecorded,
}

/// A step's inputs when it started and when it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputsOfRun {
    /// The inputs it started with.
    pub start: FingerprintOutcome,
    /// The inputs it left behind.
    pub end: FingerprintOutcome,
}

/// Follows every step of one run, also while steps run at the same time.
///
/// ```
/// use bivvy::runner::run_progress::{RunProgress, StepVisit};
///
/// let progress = RunProgress::default();
/// progress.note("lint", StepVisit::Satisfied { again: false });
/// progress.request("lint");
/// progress.note("lint", StepVisit::Satisfied { again: false });
///
/// assert_eq!(progress.visit("lint"), StepVisit::Satisfied { again: true });
/// ```
#[derive(Debug, Default)]
pub struct RunProgress {
    visits: Mutex<HashMap<String, StepVisit>>,
    failed_attempts: Mutex<HashMap<String, StepResult>>,
    attempts_over: AtomicUsize,
}

impl RunProgress {
    fn visits(&self) -> MutexGuard<'_, HashMap<String, StepVisit>> {
        self.visits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Return what happened to `step` last.
    pub fn visit(&self, step: &str) -> StepVisit {
        self.visits()
            .get(step)
            .cloned()
            .unwrap_or(StepVisit::NotReached)
    }

    /// Return whether `step` is running or still has to run for a later step.
    pub fn is_pending(&self, step: &str) -> bool {
        matches!(self.visit(step), StepVisit::Requested | StepVisit::Running)
    }

    /// Return the places in `planned` of the steps in `names` that are pending.
    pub(super) fn pending_positions(&self, names: &[String], planned: &[String]) -> Vec<usize> {
        planned
            .iter()
            .enumerate()
            .filter(|(_, name)| names.contains(name) && self.is_pending(name))
            .map(|(position, _)| position)
            .collect()
    }

    /// Keep how attempt number `attempts` of a step failed, in case the next one is refused.
    pub fn keep_failed_attempt(&self, failed: &StepResult, attempts: u32) {
        let error = failed.error.clone().unwrap_or_default();
        let mut kept = StepResult::failure(&failed.name, failed.duration, error, None);
        kept.exit_code = failed.exit_code;
        kept.started_at = failed.started_at;
        kept.attempts = attempts;
        self.failed_attempts().insert(failed.name.clone(), kept);
    }

    /// Return how the last failed attempt of `step` in this run ended, and forget it.
    pub fn take_failed_attempt(&self, step: &str) -> Option<StepResult> {
        self.failed_attempts().remove(step)
    }

    fn failed_attempts(&self) -> MutexGuard<'_, HashMap<String, StepResult>> {
        self.failed_attempts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Note what happened to `step`.
    pub fn note(&self, step: &str, visit: StepVisit) {
        let mut visits = self.visits();
        let was_requested = visits.get(step) == Some(&StepVisit::Requested);
        let visit = match visit {
            StepVisit::Satisfied { .. } if was_requested => StepVisit::Satisfied { again: true },
            other => other,
        };
        visits.insert(step.to_string(), visit);
    }

    /// Note that a step that was satisfied has to run before a later one.
    ///
    /// Does nothing if anything else happened to the step in the meantime.
    pub fn request(&self, step: &str) {
        if let Some(visit @ StepVisit::Satisfied { again: false }) = self.visits().get_mut(step) {
            *visit = StepVisit::Requested;
        }
    }

    /// Return how often a step that ran a command has ended.
    pub fn attempts_over(&self) -> usize {
        self.attempts_over.load(Ordering::Relaxed)
    }

    /// Note that the last attempt to run `step` is over, unless its result is already known.
    pub fn note_attempt_over(&self, step: &str, succeeded: bool) {
        self.attempts_over.fetch_add(1, Ordering::Relaxed);
        let mut visits = self.visits();
        let is_known = matches!(
            visits.get(step),
            Some(StepVisit::Passed(_) | StepVisit::Failed | StepVisit::Cancelled)
        );
        if !is_known {
            let visit = if succeeded {
                StepVisit::NotRecorded
            } else {
                StepVisit::Failed
            };
            visits.insert(step.to_string(), visit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_result_of_an_attempt_is_kept() {
        let progress = RunProgress::default();
        for (known, succeeded) in [(StepVisit::Failed, true), (StepVisit::Cancelled, false)] {
            progress.note("lint", known.clone());
            progress.note_attempt_over("lint", succeeded);
            assert_eq!(progress.visit("lint"), known);
        }
    }

    #[test]
    fn failed_attempt_is_kept_until_it_is_taken() {
        let progress = RunProgress::default();
        let duration = std::time::Duration::from_millis(5);
        let mut failed = StepResult::failure("test", duration, "exit 3".to_string(), None);
        failed.exit_code = Some(3);
        progress.keep_failed_attempt(&failed, 2);

        assert!(progress.take_failed_attempt("lint").is_none());
        let kept = progress.take_failed_attempt("test").unwrap();
        assert_eq!((kept.attempts, kept.exit_code), (2, Some(3)));
        assert_eq!(kept.error.as_deref(), Some("exit 3"));
        assert!(progress.take_failed_attempt("test").is_none());
    }

    #[test]
    fn attempt_without_a_known_result_still_ends_a_request() {
        for (succeeded, expected) in [(true, StepVisit::NotRecorded), (false, StepVisit::Failed)] {
            let progress = RunProgress::default();
            progress.note("lint", StepVisit::Satisfied { again: false });
            progress.request("lint");
            progress.note_attempt_over("lint", succeeded);
            assert_eq!(progress.visit("lint"), expected);
            assert_eq!(progress.visit("test"), StepVisit::NotReached);
        }
    }

    #[test]
    fn request_changes_only_a_step_that_was_satisfied_once() {
        let unread = FingerprintOutcome::Unknown {
            reason: "not read".to_string(),
        };
        let passed = StepVisit::Passed(Box::new(InputsOfRun {
            start: unread.clone(),
            end: unread,
        }));
        for (before, after) in [
            (StepVisit::Satisfied { again: false }, StepVisit::Requested),
            (
                StepVisit::Satisfied { again: true },
                StepVisit::Satisfied { again: true },
            ),
            (passed.clone(), passed),
            (StepVisit::Failed, StepVisit::Failed),
            (StepVisit::Running, StepVisit::Running),
        ] {
            let progress = RunProgress::default();
            progress.note("lint", before);
            progress.request("lint");
            assert_eq!(progress.visit("lint"), after);
        }

        let progress = RunProgress::default();
        progress.request("lint");
        assert_eq!(progress.visit("lint"), StepVisit::NotReached);
    }
}
