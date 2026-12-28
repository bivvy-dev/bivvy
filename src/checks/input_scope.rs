//! Change checks on the project folder, which compare a step's own inputs.
//!
//! A change check whose target is `.` does not read a folder. It compares the files
//! and settings that identify the step's recorded results, as they are now, with what
//! they were when the step last ran in this folder:
//!
//! - It passes when that run passed with the same inputs.
//! - It fails when that run passed with different inputs.
//! - It has no verdict when that run did not pass, when the step has not run in this
//!   folder, or when the inputs can't be read.
//!
//! The files are the ones the step's `input_files` select, or every project file that
//! is not ignored. The last run is the only baseline, so nothing else is stored.

use super::change::evaluate_change;
use super::{CheckResult, OnChange};

const OWN_INPUTS: &str = "the step's inputs";

/// How a step's inputs compare with those of its last run in this folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeComparison {
    /// The last run passed with the same inputs.
    Unchanged,
    /// The last run passed with different inputs.
    Changed,
    /// The step has not run in this folder, or its last run did not pass.
    NoPassingRun,
    /// The inputs could not be read.
    Unknown {
        /// What could not be read. Never contains a variable's value.
        reason: String,
    },
}

/// Compares the inputs of the step that wrote a check with its last run.
pub trait InputScope {
    /// Compare the step's inputs now with those of its last run in this folder.
    fn compare_with_last_run(&self) -> ScopeComparison;
}

/// Turn a comparison into the result of a change check on the project folder.
///
/// `on_change` and `require_step` mean the same as for every other target.
pub fn evaluate_scope_comparison(
    comparison: &ScopeComparison,
    on_change: &OnChange,
    require_step: Option<&str>,
) -> CheckResult {
    let changed = match comparison {
        ScopeComparison::Unchanged => false,
        ScopeComparison::Changed => true,
        ScopeComparison::NoPassingRun => {
            return CheckResult::indeterminate(
                format!("\u{25C7} No passing run in this folder to compare {OWN_INPUTS} with"),
                "The step has not run in this folder, or its last run here did not pass",
            )
        }
        ScopeComparison::Unknown { reason } => {
            return CheckResult::indeterminate(
                format!("{OWN_INPUTS} can't be compared: {reason}"),
                reason,
            )
        }
    };
    evaluate_change(OWN_INPUTS, changed, on_change, require_step)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::Cell;

    use tempfile::TempDir;

    use crate::checks::evaluator::{CheckEvaluator, EvaluatedCheck};
    use crate::checks::{Check, CheckOutcome};
    use crate::config::interpolation::InterpolationContext;
    use crate::snapshots::SnapshotStore;

    struct FixedScope {
        comparison: ScopeComparison,
        comparisons_made: Cell<usize>,
    }

    impl InputScope for FixedScope {
        fn compare_with_last_run(&self) -> ScopeComparison {
            self.comparisons_made.set(self.comparisons_made.get() + 1);
            self.comparison.clone()
        }
    }

    fn evaluate(comparison: ScopeComparison, check: &str) -> (EvaluatedCheck, usize) {
        let project = TempDir::new().unwrap();
        let variables = InterpolationContext::new();
        let mut snapshots = SnapshotStore::empty();
        let scope = FixedScope {
            comparison,
            comparisons_made: Cell::new(0),
        };
        let check: Check = serde_yaml::from_str(check).unwrap();
        let evaluated = CheckEvaluator::new(project.path(), &variables, &mut snapshots)
            .with_step("build")
            .with_input_scope(&scope)
            .evaluate_with_parts(&check);
        (evaluated, scope.comparisons_made.get())
    }

    fn unknown() -> ScopeComparison {
        ScopeComparison::Unknown {
            reason: "could not list the project's files".to_string(),
        }
    }

    #[test]
    fn comparison_decides_the_verdict() {
        for on_change in ["proceed", "fail"] {
            let check = format!("{{type: change, target: ., on_change: {on_change}}}");

            let (unchanged, comparisons) = evaluate(ScopeComparison::Unchanged, &check);
            assert_eq!(comparisons, 1);
            assert_eq!(unchanged.result.outcome, CheckOutcome::Passed);
            assert_eq!(
                unchanged.result.description,
                "\u{2713} the step's inputs unchanged"
            );

            let (changed, _) = evaluate(ScopeComparison::Changed, &check);
            assert_eq!(changed.result.outcome, CheckOutcome::Failed, "{on_change}");
        }
    }

    #[test]
    fn missing_passing_run_and_unknown_inputs_have_no_verdict() {
        let check = "{type: change, target: .}";

        let (no_run, _) = evaluate(ScopeComparison::NoPassingRun, check);
        assert!(matches!(
            no_run.result.outcome,
            CheckOutcome::Indeterminate(_)
        ));
        assert_eq!(
            no_run.result.description,
            "\u{25C7} No passing run in this folder to compare the step's inputs with"
        );
        assert!(!no_run.blocks_history);

        let (unread, _) = evaluate(unknown(), check);
        assert!(matches!(
            unread.result.outcome,
            CheckOutcome::Indeterminate(_)
        ));
        assert_eq!(
            unread.result.description,
            "the step's inputs can't be compared: could not list the project's files"
        );
        assert!(unread.blocks_history);
    }

    #[test]
    fn on_change_require_never_has_a_verdict() {
        let check = "{type: change, target: ., on_change: require, require_step: deps}";
        for comparison in [ScopeComparison::Unchanged, ScopeComparison::Changed] {
            let (evaluated, comparisons) = evaluate(comparison, check);
            assert_eq!(comparisons, 1);
            assert!(matches!(
                evaluated.result.outcome,
                CheckOutcome::Indeterminate(_)
            ));
            assert!(evaluated.result.description.contains("deps"));
        }
    }

    #[test]
    fn groups_treat_it_as_any_other_condition() {
        let group = |kind: &str| {
            format!(
                "{{type: {kind}, checks: [{{type: change, target: .}}, {{type: presence, target: absent, kind: file}}]}}"
            )
        };
        for (kind, comparison, expected) in [
            ("any", ScopeComparison::Unchanged, CheckOutcome::Passed),
            ("any", ScopeComparison::Changed, CheckOutcome::Failed),
            ("all", ScopeComparison::Unchanged, CheckOutcome::Failed),
            ("all", ScopeComparison::Changed, CheckOutcome::Failed),
        ] {
            let (evaluated, comparisons) = evaluate(comparison.clone(), &group(kind));
            assert_eq!(comparisons, 1, "{kind} {comparison:?}");
            assert_eq!(evaluated.result.outcome, expected, "{kind} {comparison:?}");
        }
    }

    #[test]
    fn command_called_dot_and_other_targets_do_not_use_the_scope() {
        for check in [
            "{type: change, target: ., kind: command}",
            "{type: change, target: src}",
            "{type: presence, target: ., kind: file}",
        ] {
            let (_, comparisons) = evaluate(ScopeComparison::Unchanged, check);
            assert_eq!(comparisons, 0, "{check}");
        }
    }

    #[test]
    fn setting_that_cannot_apply_has_no_verdict_and_blocks_history() {
        let check = "{type: change, target: ., baseline: first_run}";
        let (evaluated, _) = evaluate(ScopeComparison::Unchanged, check);

        assert!(matches!(
            evaluated.result.outcome,
            CheckOutcome::Indeterminate(_)
        ));
        assert!(evaluated.result.description.contains("baseline"));
        assert!(evaluated.blocks_history);
    }
}
