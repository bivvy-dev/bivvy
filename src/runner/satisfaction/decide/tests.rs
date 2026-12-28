use super::*;

use std::collections::HashMap;
use std::fs;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::json;
use tempfile::TempDir;

use crate::checks::evaluator::CheckEvaluator;
use crate::config::interpolation::InterpolationContext;
use crate::runner::evidence::Verdict;
use crate::snapshots::SnapshotStore;
use crate::state::{LastRunOutcome, StepOutcome};

const FILE_CHECK: &str = "{type: presence, kind: file, target: dist}";

fn fingerprint(name: &str) -> Fingerprint {
    serde_json::from_value(json!(format!("tree-{name}"))).unwrap()
}

fn record(result: StepOutcome, recorded_at: DateTime<Utc>) -> StepRecord {
    StepRecord {
        recorded_at,
        last_used_at: recorded_at,
        result,
        duration_ms: 10,
        exit_code: Some(if result == StepOutcome::Pass { 0 } else { 1 }),
        completion_order: 1,
    }
}

fn passed() -> LatestResult {
    LatestResult::Passed(record(
        StepOutcome::Pass,
        Utc::now() - TimeDelta::minutes(5),
    ))
}

fn failed() -> LatestResult {
    LatestResult::Failed(record(
        StepOutcome::Fail,
        Utc::now() - TimeDelta::minutes(5),
    ))
}

fn no_result() -> LatestResult {
    LatestResult::None {
        reason: "no recorded result for the current inputs".to_string(),
    }
}

const UNFINISHED_RUNS: [(LastRunOutcome, &str); 3] = [
    (
        LastRunOutcome::Running,
        "the last run in this folder was interrupted",
    ),
    (
        LastRunOutcome::Cancelled,
        "the last run in this folder was cancelled",
    ),
    (
        LastRunOutcome::Unverified,
        "inputs changed or could not be read during the last run in this folder",
    ),
];

fn last_run(inputs: &str, outcome: LastRunOutcome) -> LastRun {
    let now = Utc::now();
    LastRun {
        fingerprint: Some(fingerprint(inputs)),
        run_id: "run-1".to_string(),
        worktree_instance: "worktree-1".to_string(),
        event_order: 1,
        started_at: now,
        updated_at: now,
        outcome,
        changed_files: None,
    }
}

fn check_conditions() -> ConfiguredConditions {
    ConfiguredConditions {
        satisfied_when: Vec::new(),
        check: Some(serde_yaml::from_str(FILE_CHECK).unwrap()),
    }
}

fn satisfied_when_conditions() -> ConfiguredConditions {
    ConfiguredConditions {
        satisfied_when: serde_yaml::from_str(&format!("[{FILE_CHECK}]")).unwrap(),
        check: None,
    }
}

fn context(conditions: ConfiguredConditions) -> SatisfactionContext {
    SatisfactionContext {
        current: Some(fingerprint("current")),
        last_run_here: Some(last_run("current", LastRunOutcome::Pass)),
        conditions,
        reuse_allowed: true,
        shares_passes: true,
    }
}

fn evidence(field: ConditionField, verdict: Verdict, outputs: Option<Verdict>) -> CheckEvidence {
    CheckEvidence {
        verdict,
        decided_by: Some(field),
        outputs,
        output_problem: match outputs {
            Some(Verdict::Failed | Verdict::NoVerdict) => Some("dist not found".to_string()),
            Some(Verdict::Passed) | None => None,
        },
        history_obstacle: None,
        description: "dist".to_string(),
    }
}

fn undecided_check(outputs: Option<Verdict>) -> CheckEvidence {
    evidence(ConditionField::Check, Verdict::NoVerdict, outputs)
}

fn no_conditions() -> CheckEvidence {
    CheckEvidence {
        verdict: Verdict::NoVerdict,
        decided_by: None,
        outputs: None,
        output_problem: None,
        history_obstacle: None,
        description: "no conditions configured".to_string(),
    }
}

fn assert_not_reused(computed: &ComputedSatisfaction, reason: &str) {
    assert_eq!(computed.description, reason);
    assert!(!computed.satisfied, "{reason}");
    assert_eq!(computed.basis, SatisfactionBasis::RecordedResult);
    assert!(matches!(computed.evidence, SatisfactionEvidence::None));
}

fn assert_reused(computed: &ComputedSatisfaction) {
    assert_eq!(
        computed.description,
        "passed 5 minutes ago with the same inputs"
    );
    assert!(computed.satisfied);
    assert_eq!(computed.basis, SatisfactionBasis::RecordedResult);
    assert_eq!(computed.source, SatisfactionSource::ExecutionHistory);
    assert!(matches!(
        computed.evidence,
        SatisfactionEvidence::HistoricalRun { exit_code: 0, .. }
    ));
}

fn evaluate_in_project(conditions: &ConfiguredConditions, files: &[&str]) -> CheckEvidence {
    let project = TempDir::new().unwrap();
    let snapshot_folder = TempDir::new().unwrap();
    for file in files {
        fs::write(project.path().join(file), "content").unwrap();
    }
    let variables = InterpolationContext::new();
    let mut snapshots = SnapshotStore::new(snapshot_folder.path());
    let mut evaluator =
        CheckEvaluator::new(project.path(), &variables, &mut snapshots).with_step("install");
    CheckEvidence::evaluate(conditions, &mut evaluator, &HashMap::new(), "install")
}

fn decide_from_files(
    conditions: ConfiguredConditions,
    files: &[&str],
) -> [ComputedSatisfaction; 2] {
    let evidence = evaluate_in_project(&conditions, files);

    [Some(fingerprint("current")), None].map(|current| {
        let context = SatisfactionContext {
            current,
            last_run_here: None,
            conditions: conditions.clone(),
            reuse_allowed: true,
            shares_passes: true,
        };
        decide_satisfaction(&evidence, &no_result(), &context)
    })
}

#[test]
fn passing_check_without_history_skips() {
    for computed in decide_from_files(check_conditions(), &["dist"]) {
        assert!(computed.satisfied);
        assert_eq!(
            computed.basis,
            SatisfactionBasis::Conditions(ConditionField::Check)
        );
        assert_eq!(computed.source, SatisfactionSource::PresenceCheck);
        assert_eq!(computed.description, "\u{2713} dist exists");
        assert!(matches!(
            computed.evidence,
            SatisfactionEvidence::Presence { ref target, .. } if target == "dist"
        ));
    }
}

#[test]
fn satisfied_when_presence_skips_without_history() {
    for computed in decide_from_files(satisfied_when_conditions(), &["dist"]) {
        assert!(computed.satisfied);
        assert_eq!(
            computed.basis,
            SatisfactionBasis::Conditions(ConditionField::SatisfiedWhen)
        );
        assert_eq!(computed.source, SatisfactionSource::ExplicitCondition);
        assert_eq!(computed.description, "\u{2713} dist exists");
        assert!(matches!(
            computed.evidence,
            SatisfactionEvidence::Composite(ref parts) if parts.len() == 1
        ));
    }
}

#[test]
fn failing_satisfied_when_does_not_fall_through_to_check_or_history() {
    let mut conditions = satisfied_when_conditions();
    conditions.check =
        Some(serde_yaml::from_str("{type: presence, kind: file, target: present}").unwrap());

    let [computed, _] = decide_from_files(conditions.clone(), &["present"]);
    assert!(!computed.satisfied);
    assert_eq!(
        computed.description,
        "satisfied_when failed: \u{2717} dist not found"
    );

    let evidence = evidence(ConditionField::SatisfiedWhen, Verdict::Failed, None);
    let computed = decide_satisfaction(&evidence, &passed(), &context(conditions));
    assert!(!computed.satisfied);
    assert_eq!(
        computed.basis,
        SatisfactionBasis::Conditions(ConditionField::SatisfiedWhen)
    );
    assert_eq!(computed.description, "satisfied_when failed: dist");
}

#[test]
fn satisfied_when_without_a_verdict_does_not_fall_through_to_history() {
    let evidence = evidence(ConditionField::SatisfiedWhen, Verdict::NoVerdict, None);

    let computed = decide_satisfaction(&evidence, &passed(), &context(satisfied_when_conditions()));

    assert!(!computed.satisfied);
    assert_eq!(
        computed.basis,
        SatisfactionBasis::Conditions(ConditionField::SatisfiedWhen)
    );
    assert_eq!(computed.description, "satisfied_when gave no verdict: dist");
}

#[test]
fn passing_check_is_never_a_recorded_pass() {
    let evidence = evidence(
        ConditionField::Check,
        Verdict::Passed,
        Some(Verdict::Passed),
    );

    for latest in [passed(), failed(), no_result()] {
        let computed = decide_satisfaction(&evidence, &latest, &context(check_conditions()));

        assert!(computed.satisfied);
        assert_eq!(
            computed.basis,
            SatisfactionBasis::Conditions(ConditionField::Check)
        );
        assert_eq!(computed.description, "dist");
    }
}

#[test]
fn passing_conditions_skip_after_an_unfinished_run_here() {
    for (field, conditions) in [
        (ConditionField::Check, check_conditions()),
        (ConditionField::SatisfiedWhen, satisfied_when_conditions()),
    ] {
        let evidence = evidence(field, Verdict::Passed, Some(Verdict::Passed));
        for (outcome, _) in UNFINISHED_RUNS {
            let mut context = context(conditions.clone());
            context.last_run_here = Some(last_run("current", outcome));

            let computed = decide_satisfaction(&evidence, &passed(), &context);

            assert!(computed.satisfied, "{field:?} after {outcome:?}");
            assert_eq!(computed.basis, SatisfactionBasis::Conditions(field));
        }
    }
}

#[test]
fn failing_check_is_not_overridden_by_a_recorded_pass() {
    let evidence = evidence(
        ConditionField::Check,
        Verdict::Failed,
        Some(Verdict::Failed),
    );

    let computed = decide_satisfaction(&evidence, &passed(), &context(check_conditions()));

    assert!(!computed.satisfied);
    assert_eq!(
        computed.basis,
        SatisfactionBasis::Conditions(ConditionField::Check)
    );
    assert_eq!(computed.description, "check failed: dist");
}

#[test]
fn failing_command_check_is_described_as_an_execution_check() {
    let mut conditions = check_conditions();
    conditions.check =
        Some(serde_yaml::from_str("{type: execution, command: git no-such-command}").unwrap());
    let evidence = evaluate_in_project(&conditions, &[]);

    let computed = decide_satisfaction(&evidence, &passed(), &context(conditions));

    assert!(!computed.satisfied);
    assert_eq!(computed.source, SatisfactionSource::ExecutionCheck);
}

#[test]
fn check_group_and_satisfied_when_are_told_apart() {
    let mut conditions = check_conditions();
    conditions.check =
        Some(serde_yaml::from_str(&format!("{{type: all, checks: [{FILE_CHECK}]}}")).unwrap());

    let [grouped, _] = decide_from_files(conditions, &["dist"]);
    let [explicit, _] = decide_from_files(satisfied_when_conditions(), &["dist"]);

    assert_eq!(grouped.source, explicit.source);
    assert_eq!(
        grouped.basis,
        SatisfactionBasis::Conditions(ConditionField::Check)
    );
    assert_eq!(
        explicit.basis,
        SatisfactionBasis::Conditions(ConditionField::SatisfiedWhen)
    );
}

#[test]
fn step_without_a_verdict_reuses_a_matching_pass() {
    assert_reused(&decide_satisfaction(
        &no_conditions(),
        &passed(),
        &context(ConfiguredConditions::default()),
    ));
    assert_reused(&decide_satisfaction(
        &undecided_check(None),
        &passed(),
        &context(check_conditions()),
    ));
    assert_reused(&decide_satisfaction(
        &undecided_check(Some(Verdict::Passed)),
        &passed(),
        &context(check_conditions()),
    ));
}

#[test]
fn unknown_fingerprint_cannot_reuse_a_pass() {
    let mut context = context(ConfiguredConditions::default());
    context.current = None;
    let unreadable = LatestResult::None {
        reason: "could not read input.txt".to_string(),
    };

    assert_not_reused(
        &decide_satisfaction(&no_conditions(), &passed(), &context),
        "the step's inputs could not be compared with earlier runs",
    );
    assert_not_reused(
        &decide_satisfaction(&no_conditions(), &unreadable, &context),
        "could not read input.txt",
    );
}

#[test]
fn latest_failure_or_missing_result_is_not_reused() {
    for evidence in [no_conditions(), undecided_check(Some(Verdict::Passed))] {
        let context = context(check_conditions());

        assert_not_reused(
            &decide_satisfaction(&evidence, &failed(), &context),
            "failed 5 minutes ago with the same inputs",
        );
        assert_not_reused(
            &decide_satisfaction(&evidence, &no_result(), &context),
            "no recorded result for the current inputs",
        );
    }
}

#[test]
fn turning_reuse_off_turns_off_history_only() {
    let mut context = context(check_conditions());
    context.reuse_allowed = false;
    let passing = evidence(
        ConditionField::Check,
        Verdict::Passed,
        Some(Verdict::Passed),
    );
    let explicit = evidence(ConditionField::SatisfiedWhen, Verdict::Passed, None);

    assert_not_reused(
        &decide_satisfaction(&no_conditions(), &passed(), &context),
        "recorded results are not being used",
    );
    assert_not_reused(
        &decide_satisfaction(&undecided_check(None), &passed(), &context),
        "recorded results are not being used",
    );
    assert!(decide_satisfaction(&passing, &no_result(), &context).satisfied);
    context.conditions = satisfied_when_conditions();
    assert!(decide_satisfaction(&explicit, &no_result(), &context).satisfied);
}

#[test]
fn output_that_did_not_pass_prevents_reuse() {
    let context = context(check_conditions());

    assert_not_reused(
        &decide_satisfaction(&undecided_check(Some(Verdict::Failed)), &passed(), &context),
        "a condition in the step's check did not pass: dist not found",
    );
    assert_not_reused(
        &decide_satisfaction(
            &undecided_check(Some(Verdict::NoVerdict)),
            &passed(),
            &context,
        ),
        "a condition in the step's check gave no verdict: dist not found",
    );
}

#[test]
fn named_output_needs_a_matching_pass_in_this_folder() {
    let evidence = undecided_check(Some(Verdict::Passed));

    for (last_run_here, reason) in [
        (None, "the step has not run in this folder"),
        (
            Some(last_run("other", LastRunOutcome::Pass)),
            "the last run in this folder had different inputs",
        ),
        (
            Some(LastRun {
                fingerprint: None,
                ..last_run("current", LastRunOutcome::Pass)
            }),
            "the last run in this folder had different inputs",
        ),
        (
            Some(last_run("current", LastRunOutcome::Running)),
            "the last run in this folder was interrupted",
        ),
        (
            Some(last_run("current", LastRunOutcome::Cancelled)),
            "the last run in this folder was cancelled",
        ),
        (
            Some(last_run("current", LastRunOutcome::Fail)),
            "the last run in this folder failed",
        ),
        (
            Some(last_run("current", LastRunOutcome::Unverified)),
            "inputs changed or could not be read during the last run in this folder",
        ),
    ] {
        let mut context = context(check_conditions());
        context.last_run_here = last_run_here;

        assert_not_reused(&decide_satisfaction(&evidence, &passed(), &context), reason);
    }
}

#[test]
fn step_without_a_named_output_reuses_a_pass_from_any_worktree() {
    for last_run_here in [
        None,
        Some(last_run("other", LastRunOutcome::Pass)),
        Some(last_run("other", LastRunOutcome::Fail)),
        Some(last_run("current", LastRunOutcome::Fail)),
    ] {
        let mut context = context(ConfiguredConditions::default());
        context.last_run_here = last_run_here;

        assert_reused(&decide_satisfaction(&no_conditions(), &passed(), &context));
        assert_reused(&decide_satisfaction(
            &undecided_check(None),
            &passed(),
            &context,
        ));
    }
}

#[test]
fn pass_needs_a_run_in_this_folder_unless_passes_are_shared() {
    let passing = evidence(ConditionField::Check, Verdict::Passed, None);
    let mut context = context(ConfiguredConditions::default());
    context.shares_passes = false;

    assert_reused(&decide_satisfaction(&no_conditions(), &passed(), &context));
    assert!(counts_as_passed(&passing, &passed(), &context));

    context.last_run_here = None;
    for evidence in [no_conditions(), undecided_check(None)] {
        assert_not_reused(
            &decide_satisfaction(&evidence, &passed(), &context),
            "the step has not run in this folder",
        );
    }
    assert!(!counts_as_passed(&passing, &passed(), &context));

    context.shares_passes = true;
    assert!(counts_as_passed(&passing, &passed(), &context));
}

#[test]
fn unverified_run_names_the_files_that_changed() {
    let digests = |digest: &str| {
        std::collections::BTreeMap::from([("stamp.txt".to_string(), digest.to_string())])
    };
    let mut context = context(ConfiguredConditions::default());
    context.last_run_here = Some(LastRun {
        changed_files: crate::state::ChangedFiles::between(&digests("1"), &digests("2"), 3),
        ..last_run("current", LastRunOutcome::Unverified)
    });

    assert_not_reused(
        &decide_satisfaction(&no_conditions(), &passed(), &context),
        "inputs changed during the last run in this folder: stamp.txt",
    );
}

#[test]
fn unfinished_last_run_here_prevents_reuse_without_a_named_output() {
    for (outcome, reason) in UNFINISHED_RUNS {
        for inputs in [Some("current"), Some("other"), None] {
            let mut context = context(check_conditions());
            context.last_run_here = Some(LastRun {
                fingerprint: inputs.map(fingerprint),
                ..last_run("current", outcome)
            });

            for evidence in [no_conditions(), undecided_check(None)] {
                assert_not_reused(&decide_satisfaction(&evidence, &passed(), &context), reason);
            }
        }
    }
}

#[test]
fn build_check_without_a_change_verdict_needs_its_output_and_a_pass_here() {
    let conditions = ConfiguredConditions {
        satisfied_when: Vec::new(),
        check: Some(
            serde_yaml::from_str(&format!(
                "{{type: all, checks: [{FILE_CHECK}, {{type: change, target: \".\"}}]}}"
            ))
            .unwrap(),
        ),
    };
    let decide = |files: &[&str], last_run_here| {
        let mut context = context(conditions.clone());
        context.last_run_here = last_run_here;
        decide_satisfaction(
            &evaluate_in_project(&conditions, files),
            &passed(),
            &context,
        )
    };

    assert_not_reused(
        &decide(&["dist"], None),
        "the step has not run in this folder",
    );
    assert_not_reused(
        &decide(
            &["dist"],
            Some(last_run("current", LastRunOutcome::Cancelled)),
        ),
        "the last run in this folder was cancelled",
    );
    let missing_output = decide(&[], Some(last_run("current", LastRunOutcome::Pass)));
    assert!(!missing_output.satisfied);
    assert_eq!(
        missing_output.basis,
        SatisfactionBasis::Conditions(ConditionField::Check)
    );
    assert_eq!(
        missing_output.description,
        "check failed: \u{2717} dist not found"
    );
}

fn old_pass() -> LatestResult {
    LatestResult::Passed(StepRecord {
        last_used_at: Utc::now(),
        ..record(StepOutcome::Pass, Utc::now() - TimeDelta::days(30))
    })
}

fn hours(count: u64) -> RerunWindow {
    RerunWindow::Duration(Duration::from_secs(count * 3600))
}

#[test]
fn only_an_expired_set_window_asks_for_a_run() {
    let computed = decide_satisfaction(
        &no_conditions(),
        &old_pass(),
        &context(ConfiguredConditions::default()),
    );

    assert!(computed.satisfied);
    assert_eq!(
        computed.description,
        "passed 30 days ago with the same inputs"
    );
    assert!(set_window_requests_rerun(&computed, Some(&hours(1))));
    assert!(set_window_requests_rerun(
        &computed,
        Some(&RerunWindow::Never)
    ));
    assert!(!set_window_requests_rerun(&computed, None));
    assert!(!set_window_requests_rerun(&computed, Some(&hours(24 * 31))));
    assert!(!set_window_requests_rerun(
        &computed,
        Some(&RerunWindow::Forever)
    ));
}

#[test]
fn expired_set_window_does_not_override_passing_conditions() {
    let from_history = decide_satisfaction(
        &no_conditions(),
        &old_pass(),
        &context(ConfiguredConditions::default()),
    );
    assert!(set_window_requests_rerun(
        &from_history,
        Some(&RerunWindow::Never)
    ));

    for (field, conditions) in [
        (ConditionField::Check, check_conditions()),
        (ConditionField::SatisfiedWhen, satisfied_when_conditions()),
    ] {
        let evidence = evidence(field, Verdict::Passed, Some(Verdict::Passed));
        let computed = decide_satisfaction(&evidence, &old_pass(), &context(conditions));

        assert!(computed.satisfied);
        assert!(!set_window_requests_rerun(
            &computed,
            Some(&RerunWindow::Never)
        ));
    }
}

#[test]
fn watched_target_that_cannot_be_compared_prevents_reuse() {
    let context = context(check_conditions());
    for outputs in [None, Some(Verdict::Passed)] {
        let mut evidence = undecided_check(outputs);
        assert_reused(&decide_satisfaction(&evidence, &passed(), &context));

        evidence.history_obstacle = Some("package-lock.json could not be read".to_string());

        assert_not_reused(
            &decide_satisfaction(&evidence, &passed(), &context),
            "package-lock.json could not be read",
        );
    }
}

#[test]
fn only_a_pass_for_known_inputs_counts_as_passed() {
    let passing = evidence(
        ConditionField::Check,
        Verdict::Passed,
        Some(Verdict::Passed),
    );
    for evidence in [passing, no_conditions(), undecided_check(None)] {
        let known = context(check_conditions());
        let mut unknown = known.clone();
        unknown.current = None;

        assert!(counts_as_passed(&evidence, &passed(), &known));
        assert!(!counts_as_passed(&evidence, &failed(), &known));
        assert!(!counts_as_passed(&evidence, &no_result(), &known));
        assert!(!counts_as_passed(&evidence, &passed(), &unknown));
    }
}

#[test]
fn failed_conditions_never_count_as_passed() {
    for field in [ConditionField::Check, ConditionField::SatisfiedWhen] {
        for outputs in [None, Some(Verdict::Passed), Some(Verdict::Failed)] {
            let failing = evidence(field, Verdict::Failed, outputs);

            assert!(
                !counts_as_passed(&failing, &passed(), &context(check_conditions())),
                "{field:?} {outputs:?}"
            );
        }
    }
}

#[test]
fn passing_conditions_and_a_pass_from_another_folder_count_as_passed() {
    for field in [ConditionField::Check, ConditionField::SatisfiedWhen] {
        let passing = evidence(field, Verdict::Passed, Some(Verdict::Passed));
        for last_run_here in [
            None,
            Some(last_run("other", LastRunOutcome::Pass)),
            Some(last_run("other", LastRunOutcome::Fail)),
        ] {
            let mut context = context(check_conditions());
            context.last_run_here = last_run_here;

            assert!(counts_as_passed(&passing, &passed(), &context), "{field:?}");
        }
    }
}

#[test]
fn undecided_output_needs_a_matching_pass_in_this_folder_to_count() {
    for (last_run_here, counts) in [
        (Some(last_run("current", LastRunOutcome::Pass)), true),
        (Some(last_run("other", LastRunOutcome::Pass)), false),
        (Some(last_run("current", LastRunOutcome::Fail)), false),
        (None, false),
    ] {
        let mut context = context(check_conditions());
        context.last_run_here = last_run_here.clone();
        let present = undecided_check(Some(Verdict::Passed));

        assert_eq!(
            counts_as_passed(&present, &passed(), &context),
            counts,
            "{last_run_here:?}"
        );
        for outputs in [Verdict::Failed, Verdict::NoVerdict] {
            let unproven = undecided_check(Some(outputs));
            assert!(!counts_as_passed(&unproven, &passed(), &context));
        }
        assert!(counts_as_passed(
            &undecided_check(None),
            &passed(),
            &context
        ));
    }
}

#[test]
fn unfinished_last_run_here_never_counts_as_passed() {
    let passing = evidence(
        ConditionField::Check,
        Verdict::Passed,
        Some(Verdict::Passed),
    );
    for evidence in [passing, no_conditions(), undecided_check(None)] {
        for (outcome, _) in UNFINISHED_RUNS {
            for inputs in ["current", "other"] {
                let mut context = context(check_conditions());
                context.last_run_here = Some(last_run(inputs, outcome));

                assert!(
                    !counts_as_passed(&evidence, &passed(), &context),
                    "{outcome:?} {inputs}"
                );
            }
        }
    }
}

#[test]
fn watched_target_that_cannot_be_compared_never_counts_as_passed() {
    let mut unreadable = undecided_check(None);
    unreadable.history_obstacle = Some("lock can't be read".to_string());

    assert!(!counts_as_passed(
        &unreadable,
        &passed(),
        &context(check_conditions())
    ));
}

#[test]
fn turning_reuse_off_does_not_change_what_counts_as_passed() {
    let mut context = context(ConfiguredConditions::default());
    context.reuse_allowed = false;

    assert!(counts_as_passed(&no_conditions(), &passed(), &context));
    assert!(!counts_as_passed(&no_conditions(), &no_result(), &context));
}
