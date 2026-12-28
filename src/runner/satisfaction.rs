//! Satisfaction evaluation for steps.
//!
//! Evaluates `satisfied_when` conditions to determine if a step's purpose
//! is already fulfilled. Satisfaction is distinct from check evaluation:
//! checks report facts about the world, while satisfaction declares when
//! a step's work is already done.
//!
//! # Ref Resolution
//!
//! `satisfied_when` conditions can reference named checks:
//! - `ref: check_name` — references a named check on the same step
//! - `ref: step_name.check_name` — references a named check on another step

use std::collections::HashMap;

use crate::checks::evaluator::CheckEvaluator;
use crate::checks::{Check, CheckResult, SatisfactionCondition};
use crate::state::satisfaction::{
    PresenceKind as EvidencePresenceKind, SatisfactionEvidence, SatisfactionSource,
};

mod decide;

pub use decide::{
    counts_as_passed, decide_satisfaction, set_window_requests_rerun, LatestResult,
    SatisfactionBasis, SatisfactionContext,
};
pub(super) use decide::{unverified_run_problem, valid_recorded_pass};

/// Find the result a `ref: <name>` condition points to.
///
/// Tries two lookup strategies:
/// 1. Qualified: `step_name.check_name` - look up directly
/// 2. Unqualified: `check_name` - look up as `step_name.check_name` (same step)
pub(super) fn find_named_result<'r>(
    check_ref: &str,
    named_check_results: &'r HashMap<String, CheckResult>,
    step_name: &str,
) -> Option<&'r CheckResult> {
    named_check_results.get(check_ref).or_else(|| {
        let is_unqualified = !check_ref.contains('.');
        is_unqualified
            .then(|| named_check_results.get(&format!("{step_name}.{check_ref}")))
            .flatten()
    })
}

/// Collect named check results from evaluating a step's checks.
///
/// Walks the check tree and evaluates each named check, storing results
/// keyed by `"step_name.check_name"`.
pub fn collect_named_check_results(
    step_name: &str,
    check: &Check,
    evaluator: &mut CheckEvaluator<'_>,
) -> HashMap<String, CheckResult> {
    let mut results = HashMap::new();
    collect_named_recursive(step_name, check, evaluator, &mut results);
    results
}

/// Result of computing a step's satisfaction through the full hierarchy.
#[derive(Debug, Clone)]
pub struct ComputedSatisfaction {
    /// Whether the step is satisfied.
    pub satisfied: bool,
    /// Whether the step's own conditions or its recorded results decided.
    pub basis: SatisfactionBasis,
    /// What signal produced the satisfaction (or lack thereof).
    pub source: SatisfactionSource,
    /// The verifiable evidence behind the decision.
    pub evidence: SatisfactionEvidence,
    /// Human-readable description of why the step is/isn't satisfied.
    pub description: String,
}

/// Convert a check to the corresponding satisfaction source.
fn check_to_source(check: &Check) -> SatisfactionSource {
    match check {
        Check::Presence { .. } => SatisfactionSource::PresenceCheck,
        Check::Change { .. } => SatisfactionSource::ChangeCheck,
        Check::Execution { .. } => SatisfactionSource::ExecutionCheck,
        Check::All { .. } | Check::Any { .. } => SatisfactionSource::ExplicitCondition,
    }
}

/// Convert a check + result into satisfaction evidence.
fn check_to_evidence(check: &Check, result: &CheckResult) -> SatisfactionEvidence {
    match check {
        Check::Presence { target, kind, .. } => {
            let ek = match kind {
                Some(crate::checks::PresenceKind::File) => EvidencePresenceKind::File,
                Some(crate::checks::PresenceKind::Binary) => EvidencePresenceKind::Binary,
                Some(crate::checks::PresenceKind::Custom) | None => EvidencePresenceKind::Custom,
            };
            SatisfactionEvidence::Presence {
                target: target.clone().unwrap_or_default(),
                kind: ek,
            }
        }
        Check::Change { target, .. } => SatisfactionEvidence::ChangeBaseline {
            target: target.clone(),
            hash: result.description.clone(),
        },
        Check::Execution { command, .. } => SatisfactionEvidence::CommandSuccess {
            command: command.clone(),
        },
        Check::All { .. } | Check::Any { .. } => SatisfactionEvidence::None,
    }
}

/// Return the evidence behind a `satisfied_when` list whose conditions all passed.
fn satisfied_when_evidence(conditions: &[SatisfactionCondition]) -> SatisfactionEvidence {
    SatisfactionEvidence::Composite(
        conditions
            .iter()
            .map(|condition| match condition {
                SatisfactionCondition::Check(check) => condition_check_to_evidence(check),
                SatisfactionCondition::Ref { .. } => SatisfactionEvidence::None,
            })
            .collect(),
    )
}

/// Convert a satisfaction condition check into evidence (without a result).
/// Used for `satisfied_when` conditions where we have the check type but
/// want evidence based on the check's structural info.
fn condition_check_to_evidence(check: &Check) -> SatisfactionEvidence {
    match check {
        Check::Presence { target, kind, .. } => {
            let ek = match kind {
                Some(crate::checks::PresenceKind::File) => EvidencePresenceKind::File,
                Some(crate::checks::PresenceKind::Binary) => EvidencePresenceKind::Binary,
                Some(crate::checks::PresenceKind::Custom) | None => EvidencePresenceKind::Custom,
            };
            SatisfactionEvidence::Presence {
                target: target.clone().unwrap_or_default(),
                kind: ek,
            }
        }
        Check::Change { target, .. } => SatisfactionEvidence::ChangeBaseline {
            target: target.clone(),
            hash: String::new(),
        },
        Check::Execution { command, .. } => SatisfactionEvidence::CommandSuccess {
            command: command.clone(),
        },
        Check::All { .. } | Check::Any { .. } => SatisfactionEvidence::None,
    }
}

/// Brief time-since formatting for satisfaction descriptions.
fn format_time_since_brief(timestamp: chrono::DateTime<chrono::Utc>) -> String {
    let elapsed = chrono::Utc::now().signed_duration_since(timestamp);
    let secs = elapsed.num_seconds();
    if secs < 60 {
        "seconds ago".to_string()
    } else if secs < 3600 {
        let mins = secs / 60;
        if mins == 1 {
            "1 minute ago".to_string()
        } else {
            format!("{} minutes ago", mins)
        }
    } else if secs < 86400 {
        let hours = secs / 3600;
        if hours == 1 {
            "1 hour ago".to_string()
        } else {
            format!("{} hours ago", hours)
        }
    } else {
        let days = secs / 86400;
        if days == 1 {
            "1 day ago".to_string()
        } else {
            format!("{} days ago", days)
        }
    }
}

fn collect_named_recursive(
    step_name: &str,
    check: &Check,
    evaluator: &mut CheckEvaluator<'_>,
    results: &mut HashMap<String, CheckResult>,
) {
    if let Some(name) = check.name() {
        let result = evaluator.evaluate(check);
        results.insert(format!("{}.{}", step_name, name), result);
    }
    match check {
        Check::All { checks, .. } | Check::Any { checks, .. } => {
            for sub_check in checks {
                collect_named_recursive(step_name, sub_check, evaluator, results);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_named_check_results_from_single_named_check() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("node_modules"), "").unwrap();

        let check = Check::Presence {
            name: Some("deps_installed".to_string()),
            target: Some("node_modules".to_string()),
            kind: Some(crate::checks::PresenceKind::File),
            command: None,
        };

        let mut snapshots = crate::snapshots::SnapshotStore::new(std::env::temp_dir());
        let context = crate::config::interpolation::InterpolationContext::new();
        let mut evaluator = CheckEvaluator::new(dir.path(), &context, &mut snapshots);

        let results = collect_named_check_results("install_deps", &check, &mut evaluator);
        assert!(results.contains_key("install_deps.deps_installed"));
        assert!(results["install_deps.deps_installed"].passed_check());
    }

    #[test]
    fn unnamed_checks_not_collected() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("file_a"), "").unwrap();

        let check = Check::Presence {
            name: None,
            target: Some("file_a".to_string()),
            kind: Some(crate::checks::PresenceKind::File),
            command: None,
        };

        let mut snapshots = crate::snapshots::SnapshotStore::new(std::env::temp_dir());
        let context = crate::config::interpolation::InterpolationContext::new();
        let mut evaluator = CheckEvaluator::new(dir.path(), &context, &mut snapshots);

        let results = collect_named_check_results("my_step", &check, &mut evaluator);
        assert!(results.is_empty());
    }

    #[test]
    fn collect_named_check_results_from_combinator() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("file_a"), "").unwrap();

        let check = Check::All {
            name: None,
            checks: vec![
                Check::Presence {
                    name: Some("a_exists".to_string()),
                    target: Some("file_a".to_string()),
                    kind: Some(crate::checks::PresenceKind::File),
                    command: None,
                },
                Check::Presence {
                    name: Some("b_exists".to_string()),
                    target: Some("file_b".to_string()),
                    kind: Some(crate::checks::PresenceKind::File),
                    command: None,
                },
            ],
        };

        let mut snapshots = crate::snapshots::SnapshotStore::new(std::env::temp_dir());
        let context = crate::config::interpolation::InterpolationContext::new();
        let mut evaluator = CheckEvaluator::new(dir.path(), &context, &mut snapshots);

        let results = collect_named_check_results("my_step", &check, &mut evaluator);
        assert_eq!(results.len(), 2);
        assert!(results["my_step.a_exists"].passed_check());
        assert!(!results["my_step.b_exists"].passed_check());
    }
}
