use super::*;

use chrono::TimeDelta;

use crate::runner::evidence::ConditionField;
use crate::runner::satisfaction::SatisfactionBasis;
use crate::state::satisfaction::{SatisfactionEvidence, SatisfactionSource};

const SETTINGS: [(bool, bool, bool); 8] = [
    (false, false, false),
    (false, false, true),
    (false, true, false),
    (false, true, true),
    (true, false, false),
    (true, false, true),
    (true, true, false),
    (true, true, true),
];

fn recorded_pass(age: TimeDelta) -> ComputedSatisfaction {
    ComputedSatisfaction {
        satisfied: true,
        basis: SatisfactionBasis::RecordedResult,
        source: SatisfactionSource::ExecutionHistory,
        evidence: SatisfactionEvidence::HistoricalRun {
            ran_at: Utc::now() - age,
            exit_code: 0,
        },
        description: "passed earlier".to_string(),
    }
}

fn no_recorded_pass() -> ComputedSatisfaction {
    ComputedSatisfaction {
        satisfied: false,
        basis: SatisfactionBasis::RecordedResult,
        source: SatisfactionSource::NeverEvaluated,
        evidence: SatisfactionEvidence::None,
        description: "no recorded result".to_string(),
    }
}

fn by_conditions(satisfied: bool) -> ComputedSatisfaction {
    ComputedSatisfaction {
        satisfied,
        basis: SatisfactionBasis::Conditions(ConditionField::Check),
        source: SatisfactionSource::PresenceCheck,
        evidence: SatisfactionEvidence::None,
        description: "the check".to_string(),
    }
}

fn policy(prompt_on_rerun: bool, interactive: bool, tree_mode: bool) -> RerunPolicy {
    RerunPolicy {
        set_window: None,
        prompt_on_rerun,
        interactive,
        tree_mode,
    }
}

fn runs(reason: &str) -> RerunAction {
    RerunAction::Run {
        reason: reason.to_string(),
    }
}

fn minutes_ago(minutes: i64) -> Option<DateTime<Utc>> {
    Some(Utc::now() - TimeDelta::minutes(minutes))
}

#[test]
fn conditions_decide_whatever_the_policy_says() {
    for (prompt_on_rerun, interactive, tree_mode) in SETTINGS {
        let policy = RerunPolicy {
            set_window: Some(RerunWindow::Never),
            ..policy(prompt_on_rerun, interactive, tree_mode)
        };

        assert_eq!(
            apply_rerun_policy(&by_conditions(true), minutes_ago(5), &policy),
            RerunAction::Satisfied,
            "{policy:?}"
        );
        assert_eq!(
            apply_rerun_policy(&by_conditions(false), minutes_ago(5), &policy),
            runs("the check"),
            "{policy:?}"
        );
    }
}

#[test]
fn matching_pass_asks_only_in_an_interactive_local_run_with_the_prompt_on() {
    for (prompt_on_rerun, interactive, tree_mode) in SETTINGS {
        let policy = policy(prompt_on_rerun, interactive, tree_mode);
        let asks = prompt_on_rerun && interactive && !tree_mode;

        assert_eq!(
            apply_rerun_policy(
                &recorded_pass(TimeDelta::minutes(5)),
                minutes_ago(5),
                &policy
            ),
            if asks {
                RerunAction::Ask
            } else {
                RerunAction::Satisfied
            },
            "{policy:?}"
        );
    }
}

#[test]
fn matching_pass_outside_the_default_window_is_reused_without_asking() {
    assert_eq!(
        apply_rerun_policy(
            &recorded_pass(TimeDelta::hours(5)),
            minutes_ago(300),
            &policy(true, true, false)
        ),
        RerunAction::Satisfied
    );
}

#[test]
fn expired_set_window_runs_the_step_whatever_the_prompt_setting() {
    for (prompt_on_rerun, interactive, tree_mode) in SETTINGS {
        let policy = RerunPolicy {
            set_window: Some(RerunWindow::Never),
            ..policy(prompt_on_rerun, interactive, tree_mode)
        };

        assert_eq!(
            apply_rerun_policy(
                &recorded_pass(TimeDelta::minutes(5)),
                minutes_ago(5),
                &policy
            ),
            runs("the step's rerun window has passed"),
            "{policy:?}"
        );
    }
}

#[test]
fn policy_skip_needs_a_local_run_nobody_can_answer_and_the_prompt_on() {
    for (prompt_on_rerun, interactive, tree_mode) in SETTINGS {
        let policy = policy(prompt_on_rerun, interactive, tree_mode);
        let skips = prompt_on_rerun && !interactive && !tree_mode;

        assert_eq!(
            apply_rerun_policy(&no_recorded_pass(), minutes_ago(5), &policy),
            if skips {
                RerunAction::PolicySkip
            } else {
                runs("no recorded result")
            },
            "{policy:?}"
        );
    }
}

#[test]
fn policy_skip_ends_with_the_window() {
    let two_hours = Some(RerunWindow::Duration(std::time::Duration::from_secs(7200)));
    for (set_window, minutes, action) in [
        (None, 239, RerunAction::PolicySkip),
        (None, 241, runs("no recorded result")),
        (two_hours.clone(), 119, RerunAction::PolicySkip),
        (two_hours, 121, runs("no recorded result")),
        (Some(RerunWindow::Never), 0, runs("no recorded result")),
        (Some(RerunWindow::Forever), 99_999, RerunAction::PolicySkip),
    ] {
        let policy = RerunPolicy {
            set_window,
            ..policy(true, false, false)
        };

        assert_eq!(
            apply_rerun_policy(&no_recorded_pass(), minutes_ago(minutes), &policy),
            action,
            "{policy:?} {minutes}"
        );
    }
}

#[test]
fn policy_skip_needs_an_earlier_success_here() {
    assert_eq!(
        apply_rerun_policy(&no_recorded_pass(), None, &policy(true, false, false)),
        runs("no recorded result")
    );
}
