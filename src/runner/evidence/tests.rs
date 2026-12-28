use super::*;

use std::fs;

use tempfile::TempDir;

use crate::config::interpolation::InterpolationContext;
use crate::snapshots::SnapshotStore;

struct Project {
    folder: TempDir,
    snapshots: TempDir,
    named: HashMap<String, CheckResult>,
    variables: InterpolationContext,
}

impl Project {
    fn with_files(files: &[&str]) -> Self {
        let folder = TempDir::new().unwrap();
        for file in files {
            fs::write(folder.path().join(file), "content").unwrap();
        }
        Self {
            folder,
            snapshots: TempDir::new().unwrap(),
            named: HashMap::new(),
            variables: InterpolationContext::new(),
        }
    }

    fn evaluate(&self, conditions: &ConfiguredConditions) -> CheckEvidence {
        let mut snapshots = SnapshotStore::new(self.snapshots.path());
        let mut evaluator =
            CheckEvaluator::new(self.folder.path(), &self.variables, &mut snapshots)
                .with_step("install");
        CheckEvidence::evaluate(conditions, &mut evaluator, &self.named, "install")
    }

    fn evaluate_check(&self, yaml: &str) -> CheckEvidence {
        self.evaluate(&check(yaml))
    }

    fn evaluate_satisfied_when(&self, yaml: &str) -> CheckEvidence {
        self.evaluate(&satisfied_when(yaml))
    }
}

fn check(yaml: &str) -> ConfiguredConditions {
    ConfiguredConditions {
        satisfied_when: Vec::new(),
        check: Some(serde_yaml::from_str(yaml).unwrap()),
    }
}

fn satisfied_when(yaml: &str) -> ConfiguredConditions {
    ConfiguredConditions {
        satisfied_when: serde_yaml::from_str(yaml).unwrap(),
        check: None,
    }
}

const PRESENT: &str = "{type: presence, kind: file, target: present.txt}";
const ABSENT: &str = "{type: presence, kind: file, target: absent.txt}";
const NO_BASELINE: &str = "{type: change, target: present.txt}";

fn group(kind: &str, checks: &[&str]) -> String {
    format!("{{type: {kind}, checks: [{}]}}", checks.join(", "))
}

fn list(conditions: &[&str]) -> String {
    format!("[{}]", conditions.join(", "))
}

#[test]
fn step_without_conditions_has_no_verdict_and_no_deciding_field() {
    let evidence = Project::with_files(&[]).evaluate(&ConfiguredConditions::default());

    assert_eq!(
        evidence,
        CheckEvidence {
            verdict: Verdict::NoVerdict,
            decided_by: None,
            outputs: None,
            output_problem: None,
            history_obstacle: None,
            description: "no conditions configured".to_string(),
        }
    );
}

#[test]
fn check_reports_its_verdict_and_its_field() {
    let project = Project::with_files(&["present.txt"]);

    for (yaml, verdict, description) in [
        (PRESENT, Verdict::Passed, "\u{2713} present.txt exists"),
        (ABSENT, Verdict::Failed, "\u{2717} absent.txt not found"),
        (
            NO_BASELINE,
            Verdict::NoVerdict,
            "\u{25C7} No baseline for present.txt - this run will establish it",
        ),
    ] {
        let evidence = project.evaluate_check(yaml);

        assert_eq!(evidence.verdict, verdict, "{yaml}");
        assert_eq!(evidence.decided_by, Some(ConditionField::Check), "{yaml}");
        assert_eq!(evidence.description, description, "{yaml}");
    }
}

#[test]
fn groups_keep_the_existing_all_and_any_verdicts() {
    let project = Project::with_files(&["present.txt"]);

    for (kind, checks, verdict) in [
        ("all", vec![PRESENT, PRESENT], Verdict::Passed),
        ("all", vec![PRESENT, ABSENT], Verdict::Failed),
        ("all", vec![NO_BASELINE, ABSENT], Verdict::Failed),
        ("all", vec![PRESENT, NO_BASELINE], Verdict::NoVerdict),
        ("any", vec![ABSENT, PRESENT], Verdict::Passed),
        ("any", vec![NO_BASELINE, PRESENT], Verdict::Passed),
        ("any", vec![ABSENT, NO_BASELINE], Verdict::NoVerdict),
        ("any", vec![ABSENT, ABSENT], Verdict::Failed),
    ] {
        let yaml = group(kind, &checks);
        let evidence = project.evaluate_check(&yaml);

        assert_eq!(evidence.verdict, verdict, "{yaml}");
        assert_eq!(evidence.decided_by, Some(ConditionField::Check), "{yaml}");
    }
}

#[test]
fn description_names_only_the_conditions_behind_the_verdict() {
    let project = Project::with_files(&["present.txt"]);
    let any_passes = group("any", &[ABSENT, PRESENT]);
    let other_absent = "{type: presence, kind: file, target: other.txt}";

    let failed = project.evaluate_check(&group("all", &[&any_passes, other_absent]));
    let passed = project.evaluate_check(&group("all", &[&any_passes, PRESENT]));

    assert_eq!(failed.description, "\u{2717} other.txt not found");
    assert_eq!(
        passed.description,
        "\u{2713} present.txt exists, \u{2713} present.txt exists"
    );
}

#[test]
fn satisfied_when_passes_only_when_every_condition_passes() {
    let project = Project::with_files(&["present.txt"]);

    for (conditions, verdict) in [
        (vec![PRESENT], Verdict::Passed),
        (vec![PRESENT, PRESENT], Verdict::Passed),
        (vec![PRESENT, ABSENT], Verdict::Failed),
        (vec![PRESENT, NO_BASELINE], Verdict::NoVerdict),
        (vec![NO_BASELINE, ABSENT], Verdict::Failed),
    ] {
        let yaml = list(&conditions);
        let evidence = project.evaluate_satisfied_when(&yaml);

        assert_eq!(evidence.verdict, verdict, "{yaml}");
        assert_eq!(
            evidence.decided_by,
            Some(ConditionField::SatisfiedWhen),
            "{yaml}"
        );
    }
}

#[test]
fn satisfied_when_evaluates_nested_groups() {
    let project = Project::with_files(&["present.txt"]);
    let any_passes = group("any", &[ABSENT, PRESENT]);
    let all_fails = group("all", &[PRESENT, ABSENT]);
    let any_undecided = group("any", &[ABSENT, NO_BASELINE]);

    let passed =
        project.evaluate_satisfied_when(&list(&[PRESENT, &group("all", &[&any_passes, PRESENT])]));
    let failed =
        project.evaluate_satisfied_when(&list(&[&group("all", &[&any_passes, &all_fails])]));

    let undecided = project.evaluate_satisfied_when(&list(&[PRESENT, &any_undecided]));

    assert_eq!(passed.verdict, Verdict::Passed);
    assert_eq!(undecided.verdict, Verdict::NoVerdict);
    assert_eq!(failed.verdict, Verdict::Failed);
    assert_eq!(failed.description, "\u{2717} absent.txt not found");
}

#[test]
fn satisfied_when_decides_alone_and_the_check_is_not_evaluated() {
    let project = Project::with_files(&["present.txt"]);
    let conditions = ConfiguredConditions {
        satisfied_when: serde_yaml::from_str(&list(&[ABSENT])).unwrap(),
        check: Some(
            serde_yaml::from_str("{type: execution, command: 'touch check-ran.txt'}").unwrap(),
        ),
    };

    let evidence = project.evaluate(&conditions);

    assert_eq!(evidence.verdict, Verdict::Failed);
    assert_eq!(evidence.decided_by, Some(ConditionField::SatisfiedWhen));
    assert!(!project.folder.path().join("check-ran.txt").exists());
}

#[test]
fn satisfied_when_resolves_named_refs() {
    let mut project = Project::with_files(&[]);
    project.named = HashMap::from([
        ("install.ready".to_string(), CheckResult::passed("ready")),
        (
            "build.done".to_string(),
            CheckResult::failed("not done", "no output"),
        ),
        (
            "install.unsure".to_string(),
            CheckResult::indeterminate("unsure", "no baseline"),
        ),
    ]);

    for (reference, verdict, description) in [
        ("ready", Verdict::Passed, "'ready' passed"),
        ("install.ready", Verdict::Passed, "'install.ready' passed"),
        ("build.done", Verdict::Failed, "'build.done' failed"),
        ("done", Verdict::Failed, "named check 'done' not found"),
        ("unsure", Verdict::NoVerdict, "'unsure' gave no verdict"),
    ] {
        let evidence = project.evaluate_satisfied_when(&format!("[{{ref: {reference}}}]"));

        assert_eq!(evidence.verdict, verdict, "{reference}");
        assert_eq!(evidence.description, description, "{reference}");
    }
}

#[test]
fn change_conditions_name_no_output() {
    let project = Project::with_files(&["present.txt"]);

    let single = project.evaluate_check(NO_BASELINE);
    let grouped = project.evaluate_check(&group("all", &[NO_BASELINE, NO_BASELINE]));

    assert_eq!(single.decided_by, Some(ConditionField::Check));
    assert_eq!(single.outputs, None);
    assert_eq!(grouped.decided_by, Some(ConditionField::Check));
    assert_eq!(grouped.outputs, None);
}

#[test]
fn presence_and_command_conditions_name_an_output() {
    let project = Project::with_files(&["present.txt"]);

    for (condition, outputs) in [
        (PRESENT, Verdict::Passed),
        (ABSENT, Verdict::Failed),
        (
            "{type: execution, command: 'test -f present.txt'}",
            Verdict::Passed,
        ),
        (
            "{type: execution, command: 'test -f absent.txt'}",
            Verdict::Failed,
        ),
        (
            "{type: presence, kind: custom, command: 'test -f present.txt'}",
            Verdict::Passed,
        ),
    ] {
        let evidence = project.evaluate_check(condition);

        assert_eq!(evidence.outputs, Some(outputs), "{condition}");
    }
}

#[test]
fn undecided_groups_report_how_their_outputs_did() {
    let project = Project::with_files(&["present.txt"]);
    let either_output = group("any", &[ABSENT, PRESENT]);
    let missing_output = group("any", &[ABSENT, NO_BASELINE]);

    for (kind, checks, outputs) in [
        ("all", vec![PRESENT, NO_BASELINE], Verdict::Passed),
        (
            "all",
            vec![either_output.as_str(), NO_BASELINE],
            Verdict::Passed,
        ),
        ("any", vec![ABSENT, NO_BASELINE], Verdict::Failed),
        (
            "all",
            vec![PRESENT, missing_output.as_str()],
            Verdict::Failed,
        ),
    ] {
        let yaml = group(kind, &checks);
        let evidence = project.evaluate_check(&yaml);

        assert_eq!(evidence.verdict, Verdict::NoVerdict, "{yaml}");
        assert_eq!(evidence.outputs, Some(outputs), "{yaml}");
    }
}

#[test]
fn output_that_was_not_evaluated_has_no_verdict() {
    let project = Project::with_files(&["present.txt"]);
    record_baseline(&project, "present.txt");
    fs::write(project.folder.path().join("present.txt"), "edited").unwrap();
    fs::write(project.folder.path().join("other.txt"), "content").unwrap();
    let stops_before_output = group("all", &[NO_BASELINE, ABSENT]);
    let undecided = "{type: change, target: other.txt}";

    let stopped = project.evaluate_check(&stops_before_output);
    let evidence = project.evaluate_check(&group("any", &[&stops_before_output, undecided]));

    assert_eq!(stopped.verdict, Verdict::Failed);
    assert_eq!(stopped.outputs, Some(Verdict::NoVerdict));
    assert_eq!(evidence.verdict, Verdict::NoVerdict);
    assert_eq!(evidence.outputs, Some(Verdict::NoVerdict));
}

fn record_baseline(project: &Project, target: &str) {
    let change: Check =
        serde_yaml::from_str(&format!("{{type: change, target: {target}}}")).unwrap();
    let mut snapshots = SnapshotStore::new(project.snapshots.path());
    CheckEvaluator::new(project.folder.path(), &project.variables, &mut snapshots)
        .with_step("install")
        .record_run_baselines(&change);
    snapshots.save().unwrap();
}

#[test]
fn undecided_check_runs_each_command_once() {
    let project = Project::with_files(&["present.txt"]);
    let command = "{type: execution, command: 'printf x >> runs.txt'}";

    let evidence = project.evaluate_check(&group("all", &[command, NO_BASELINE]));

    assert_eq!(evidence.outputs, Some(Verdict::Passed));
    let runs = fs::read_to_string(project.folder.path().join("runs.txt")).unwrap();
    assert_eq!(runs, "x");
}

#[test]
fn description_never_contains_a_variables_value() {
    let mut project = Project::with_files(&[]);
    project
        .variables
        .env
        .insert("FAKE_TOKEN".to_string(), "fake-secret-value".to_string());

    for (command, verdict, description) in [
        (
            "test -n ${FAKE_TOKEN}",
            Verdict::Passed,
            "'test -n ${FAKE_TOKEN}' passed",
        ),
        (
            "test -z ${FAKE_TOKEN}",
            Verdict::Failed,
            "'test -z ${FAKE_TOKEN}' failed",
        ),
    ] {
        for condition in [
            format!("{{type: execution, command: '{command}'}}"),
            format!("{{type: presence, kind: custom, command: '{command}'}}"),
        ] {
            let evidence = project.evaluate_check(&condition);

            assert_eq!(evidence.verdict, verdict, "{condition}");
            assert_eq!(evidence.description, description, "{condition}");
        }
    }
}

#[test]
fn undecided_check_names_the_condition_that_did_not_pass() {
    let project = Project::with_files(&["present.txt"]);
    let failing_command = "{type: execution, command: 'test -f absent.txt'}";

    for (kind, checks, problem) in [
        ("all", vec![PRESENT, NO_BASELINE], None),
        ("any", vec![NO_BASELINE], None),
        (
            "any",
            vec![ABSENT, NO_BASELINE],
            Some("\u{2717} absent.txt not found"),
        ),
        (
            "any",
            vec![failing_command, NO_BASELINE],
            Some("\u{2717} test -f absent.txt failed (exit code 1)"),
        ),
    ] {
        let yaml = group(kind, &checks);
        let evidence = project.evaluate_check(&yaml);

        assert_eq!(evidence.verdict, Verdict::NoVerdict, "{yaml}");
        assert_eq!(evidence.output_problem.as_deref(), problem, "{yaml}");
    }
}

#[test]
fn long_command_with_a_variable_is_shortened_by_characters() {
    let mut project = Project::with_files(&[]);
    project
        .variables
        .env
        .insert("FAKE_TOKEN".to_string(), "fake-secret-value".to_string());
    let command = format!("test -n ${{FAKE_TOKEN}}\n{}", "true \u{e9}\n".repeat(20));

    let evidence = project.evaluate(&ConfiguredConditions {
        satisfied_when: Vec::new(),
        check: Some(Check::Execution {
            name: None,
            command,
            validation: crate::checks::ValidationMode::Success,
        }),
    });

    assert_eq!(
        evidence.description,
        "'test -n ${FAKE_TOKEN} true \u{e9} true \u{e9} true \u{e9} true...' passed"
    );
}

fn conditions_of_step(yaml: &str) -> ConfiguredConditions {
    let config: crate::config::StepConfig = serde_yaml::from_str(yaml).unwrap();
    ConfiguredConditions::from_step(&ResolvedStep::from_config("install", &config, None))
}

#[test]
fn step_conditions_come_from_check_checks_and_satisfied_when() {
    let project = Project::with_files(&["present.txt"]);

    for (yaml, verdict, decided_by) in [
        (
            format!("check: {PRESENT}"),
            Verdict::Passed,
            ConditionField::Check,
        ),
        (
            format!("checks: [{PRESENT}, {ABSENT}]"),
            Verdict::Failed,
            ConditionField::Check,
        ),
        (
            format!("checks: [{PRESENT}, {PRESENT}]"),
            Verdict::Passed,
            ConditionField::Check,
        ),
        (
            format!("checks: [{ABSENT}]\nsatisfied_when: [{PRESENT}]"),
            Verdict::Passed,
            ConditionField::SatisfiedWhen,
        ),
    ] {
        let evidence = project.evaluate(&conditions_of_step(&format!("command: 'true'\n{yaml}")));

        assert_eq!(evidence.verdict, verdict, "{yaml}");
        assert_eq!(evidence.decided_by, Some(decided_by), "{yaml}");
    }

    let none = conditions_of_step("command: 'true'");
    assert!(none.check.is_none() && none.satisfied_when.is_empty());
}

const WATCHED_TOO_LARGE: &str = "{type: change, target: present.txt, size_limit: 3}";
const TOO_LARGE: &str = "Change target 'present.txt' exceeds size limit (0.0 MB > 0.0 MB)";

#[test]
fn watched_target_that_cannot_be_compared_is_an_obstacle_to_history() {
    let project = Project::with_files(&["present.txt"]);

    for yaml in [
        WATCHED_TOO_LARGE.to_string(),
        group("all", &[PRESENT, WATCHED_TOO_LARGE]),
        group("any", &[ABSENT, &group("all", &[WATCHED_TOO_LARGE])]),
    ] {
        let evidence = project.evaluate_check(&yaml);
        assert_eq!(evidence.verdict, Verdict::NoVerdict, "{yaml}");
        assert_eq!(
            evidence.history_obstacle.as_deref(),
            Some(TOO_LARGE),
            "{yaml}"
        );
    }
}

#[test]
fn watched_target_without_a_baseline_is_no_obstacle_to_history() {
    let project = Project::with_files(&["present.txt"]);
    fs::create_dir(project.folder.path().join("folder")).unwrap();

    for target in ["present.txt", "absent.txt", "absent-*.txt", "folder", "."] {
        let evidence = project.evaluate_check(&format!("{{type: change, target: \"{target}\"}}"));
        assert_eq!(evidence.verdict, Verdict::NoVerdict, "{target}");
        assert_eq!(evidence.history_obstacle, None, "{target}");
    }
}
