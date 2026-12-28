//! Decides whether a step is satisfied by its conditions or by a recorded pass.

use crate::checks::{Check, CheckResult};
use crate::runner::evidence::{CheckEvidence, ConditionField, ConfiguredConditions, Verdict};
use crate::runner::RerunWindow;
use crate::state::satisfaction::{SatisfactionEvidence, SatisfactionSource};
use crate::state::{Fingerprint, LastRun, LastRunOutcome, StepRecord};
use crate::steps::SatisfiedBy;

use super::{
    check_to_evidence, check_to_source, format_time_since_brief, satisfied_when_evidence,
    ComputedSatisfaction,
};

/// What decided whether a step is satisfied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SatisfactionBasis {
    /// The step's own conditions. This is never a recorded pass.
    Conditions(ConditionField),
    /// The step's recorded results.
    RecordedResult,
}

impl From<SatisfactionBasis> for SatisfiedBy {
    fn from(basis: SatisfactionBasis) -> Self {
        match basis {
            SatisfactionBasis::Conditions(ConditionField::Check) => Self::Check,
            SatisfactionBasis::Conditions(ConditionField::SatisfiedWhen) => Self::SatisfiedWhen,
            SatisfactionBasis::RecordedResult => Self::RecordedPass,
        }
    }
}

/// The newest completed result for a step's current fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LatestResult {
    /// The step ran and succeeded.
    Passed(StepRecord),
    /// The step ran and failed.
    Failed(StepRecord),
    /// No result can be compared.
    None {
        /// Why there is no result, in words for the user.
        reason: String,
    },
}

/// Everything besides evidence and results that decides whether a step is satisfied.
#[derive(Debug, Clone)]
pub struct SatisfactionContext {
    /// The step's fingerprint now, or `None` when it could not be computed.
    pub current: Option<Fingerprint>,
    /// The last time the step ran in this folder.
    pub last_run_here: Option<LastRun>,
    /// The conditions the evidence was evaluated from.
    pub conditions: ConfiguredConditions,
    /// Whether recorded results may be used. Turned off by `--fresh` and
    /// `reuse_recorded_result: false`.
    pub reuse_allowed: bool,
    /// Whether a pass from another folder counts, which it does in tree mode.
    pub shares_passes: bool,
}

/// Decide whether a step is satisfied.
///
/// The step's own conditions decide whenever they can. A nonempty `satisfied_when`
/// always decides alone. Recorded results only count when a `check` gives no
/// verdict, or the step has no conditions.
///
/// A recorded pass counts when it is the latest result for the current fingerprint
/// and this folder's last run was not left unfinished or unverified. If the `check`
/// names an output, that output must be in place and this folder's last run must be
/// a pass with the same fingerprint. It never counts while the `check` watches
/// something that is there but can't be compared, or before the step has run in this
/// folder unless passes are shared between folders.
///
/// ```
/// use bivvy::runner::evidence::{CheckEvidence, ConfiguredConditions, Verdict};
/// use bivvy::runner::satisfaction::{decide_satisfaction, LatestResult, SatisfactionContext};
///
/// let evidence = CheckEvidence {
///     verdict: Verdict::NoVerdict,
///     decided_by: None,
///     outputs: None,
///     output_problem: None,
///     history_obstacle: None,
///     description: "no conditions configured".to_string(),
/// };
/// let latest = LatestResult::None {
///     reason: "no recorded result for the current inputs".to_string(),
/// };
/// let context = SatisfactionContext {
///     current: None,
///     last_run_here: None,
///     conditions: ConfiguredConditions::default(),
///     reuse_allowed: true,
///     shares_passes: false,
/// };
///
/// let computed = decide_satisfaction(&evidence, &latest, &context);
///
/// assert!(!computed.satisfied);
/// assert_eq!(computed.description, "no recorded result for the current inputs");
/// ```
pub fn decide_satisfaction(
    evidence: &CheckEvidence,
    latest: &LatestResult,
    context: &SatisfactionContext,
) -> ComputedSatisfaction {
    match (evidence.decided_by, evidence.verdict) {
        (Some(field), Verdict::Passed) => satisfied_by_conditions(field, evidence, context),
        (Some(field), Verdict::Failed) | (Some(field @ ConditionField::SatisfiedWhen), _) => {
            unsatisfied_by_conditions(field, evidence, context)
        }
        (Some(ConditionField::Check) | None, _) => decide_from_history(evidence, latest, context),
    }
}

/// Return whether a step has a recorded pass that still holds.
///
/// The latest result for the current fingerprint has to be a pass, this folder's last
/// run must not be left unfinished or unverified, and the step's own conditions must
/// not fail. While those conditions give no verdict, the same rules apply as for
/// reusing a recorded pass. Settings that turn off reuse do not matter here.
pub fn counts_as_passed(
    evidence: &CheckEvidence,
    latest: &LatestResult,
    context: &SatisfactionContext,
) -> bool {
    valid_recorded_pass(evidence, latest, context).is_ok()
}

fn satisfied_by_conditions(
    field: ConditionField,
    evidence: &CheckEvidence,
    context: &SatisfactionContext,
) -> ComputedSatisfaction {
    let conditions = &context.conditions;
    let supporting = match (field, &conditions.check) {
        (ConditionField::SatisfiedWhen, _) => satisfied_when_evidence(&conditions.satisfied_when),
        (ConditionField::Check, Some(check)) => {
            check_to_evidence(check, &CheckResult::passed(&evidence.description))
        }
        (ConditionField::Check, None) => SatisfactionEvidence::None,
    };
    ComputedSatisfaction {
        satisfied: true,
        basis: SatisfactionBasis::Conditions(field),
        source: condition_source(field, conditions),
        evidence: supporting,
        description: describe_passing(field, conditions, &evidence.description),
    }
}

fn describe_passing(
    field: ConditionField,
    conditions: &ConfiguredConditions,
    description: &str,
) -> String {
    match (field, &conditions.check) {
        (ConditionField::Check, Some(Check::All { checks, .. })) if !checks.is_empty() => {
            format!("All passed: {description}")
        }
        (ConditionField::Check, Some(Check::Any { .. })) => format!("Any: {description} passed"),
        _ => description.to_string(),
    }
}

fn unsatisfied_by_conditions(
    field: ConditionField,
    evidence: &CheckEvidence,
    context: &SatisfactionContext,
) -> ComputedSatisfaction {
    ComputedSatisfaction {
        satisfied: false,
        basis: SatisfactionBasis::Conditions(field),
        source: condition_source(field, &context.conditions),
        evidence: SatisfactionEvidence::None,
        description: describe_unsatisfied(field, evidence),
    }
}

fn describe_unsatisfied(field: ConditionField, evidence: &CheckEvidence) -> String {
    let name = field.name();
    let outcome = match evidence.verdict {
        Verdict::Failed => "failed",
        Verdict::NoVerdict | Verdict::Passed => "gave no verdict",
    };
    format!("{name} {outcome}: {}", evidence.description)
}

fn condition_source(
    field: ConditionField,
    conditions: &ConfiguredConditions,
) -> SatisfactionSource {
    match (field, &conditions.check) {
        (ConditionField::Check, Some(check)) => check_to_source(check),
        _ => SatisfactionSource::ExplicitCondition,
    }
}

fn decide_from_history(
    evidence: &CheckEvidence,
    latest: &LatestResult,
    context: &SatisfactionContext,
) -> ComputedSatisfaction {
    let reusable = if context.reuse_allowed {
        valid_recorded_pass(evidence, latest, context)
    } else {
        Err("recorded results are not being used".to_string())
    };
    match reusable {
        Ok(record) => ComputedSatisfaction {
            satisfied: true,
            basis: SatisfactionBasis::RecordedResult,
            source: SatisfactionSource::ExecutionHistory,
            evidence: SatisfactionEvidence::HistoricalRun {
                ran_at: record.recorded_at,
                exit_code: 0,
            },
            description: describe_record("passed", record),
        },
        Err(reason) => ComputedSatisfaction {
            satisfied: false,
            basis: SatisfactionBasis::RecordedResult,
            source: SatisfactionSource::NeverEvaluated,
            evidence: SatisfactionEvidence::None,
            description: reason,
        },
    }
}

/// Return the recorded pass that still holds for a step, or why there is none.
pub(in crate::runner) fn valid_recorded_pass<'r>(
    evidence: &CheckEvidence,
    latest: &'r LatestResult,
    context: &SatisfactionContext,
) -> Result<&'r StepRecord, String> {
    if let (Some(field), Verdict::Failed) = (evidence.decided_by, evidence.verdict) {
        return Err(describe_unsatisfied(field, evidence));
    }
    let record = match (latest, &context.current) {
        (LatestResult::None { reason }, _) => return Err(reason.clone()),
        (_, None) => {
            return Err("the step's inputs could not be compared with earlier runs".to_string())
        }
        (LatestResult::Failed(record), _) => return Err(describe_record("failed", record)),
        (LatestResult::Passed(record), _) => record,
    };
    let obstacle = if evidence.verdict == Verdict::Passed {
        local_run_obstacle(None, context)
    } else {
        evidence
            .history_obstacle
            .clone()
            .or_else(|| output_obstacle(evidence))
            .or_else(|| local_run_obstacle(evidence.outputs, context))
    };
    match obstacle {
        Some(reason) => Err(reason),
        None => Ok(record),
    }
}

fn output_obstacle(evidence: &CheckEvidence) -> Option<String> {
    let outcome = match evidence.outputs {
        Some(Verdict::Failed) => "did not pass",
        Some(Verdict::NoVerdict) => "gave no verdict",
        Some(Verdict::Passed) | None => return None,
    };
    let problem = evidence
        .output_problem
        .as_ref()
        .map(|problem| format!(": {problem}"))
        .unwrap_or_default();
    Some(format!(
        "a condition in the step's check {outcome}{problem}"
    ))
}

/// Return why nothing is known about what `last_run` left behind, if it was not verified.
pub(in crate::runner) fn unverified_run_problem(last_run: &LastRun) -> Option<String> {
    let problem = match (last_run.outcome, &last_run.changed_files) {
        (LastRunOutcome::Running, _) => "the last run in this folder was interrupted",
        (LastRunOutcome::Cancelled, _) => "the last run in this folder was cancelled",
        (LastRunOutcome::Unverified, Some(files)) => {
            return Some(format!(
                "inputs changed during the last run in this folder: {files}"
            ))
        }
        (LastRunOutcome::Unverified, None) => {
            "inputs changed or could not be read during the last run in this folder"
        }
        (LastRunOutcome::Pass | LastRunOutcome::Fail, _) => return None,
    };
    Some(problem.to_string())
}

fn local_run_obstacle(outputs: Option<Verdict>, context: &SatisfactionContext) -> Option<String> {
    let Some(last_run) = &context.last_run_here else {
        let needs_a_run_here = outputs.is_some() || !context.shares_passes;
        return needs_a_run_here.then(|| "the step has not run in this folder".to_string());
    };
    unverified_run_problem(last_run).or_else(|| {
        outputs?;
        let problem = if last_run.outcome == LastRunOutcome::Fail {
            "the last run in this folder failed"
        } else if last_run.fingerprint != context.current {
            "the last run in this folder had different inputs"
        } else {
            return None;
        };
        Some(problem.to_string())
    })
}

fn describe_record(outcome: &str, record: &StepRecord) -> String {
    let time_since = format_time_since_brief(record.recorded_at);
    format!("{outcome} {time_since} with the same inputs")
}

/// Return whether an expired rerun window asks for a step that is satisfied to run.
///
/// Only a window the user set counts, so pass `None` for the default one. It only
/// asks when a recorded pass is the reason the step is satisfied.
pub fn set_window_requests_rerun(
    computed: &ComputedSatisfaction,
    set_window: Option<&RerunWindow>,
) -> bool {
    let recorded_at = match (computed.basis, &computed.evidence) {
        (SatisfactionBasis::RecordedResult, SatisfactionEvidence::HistoricalRun { ran_at, .. }) => {
            *ran_at
        }
        _ => return false,
    };
    set_window.is_some_and(|window| !window.is_within_window(recorded_at))
}

#[cfg(test)]
mod tests;
