//! Tests that a template's fields decide like the same fields written in the project.

use std::collections::{BTreeMap, HashMap};
use std::fs;

use bivvy::config::StepConfig;
use bivvy::registry::template::Template;
use bivvy::steps::ResolvedStep;

use crate::reuse_project::{one_step, Case, Report, ReuseProject, ALL_CASES};
use crate::template_project::{BOTH_MODES, STEP};

const TEMPLATE_FILE: &str = ".bivvy/templates/steps/demo.yml";

fn template(step_fields: &str) -> Template {
    let step: serde_yaml::Value =
        serde_yaml::from_str(&format!("command: make\n{step_fields}")).unwrap();
    let whole = serde_yaml::to_string(&BTreeMap::from([
        ("name", serde_yaml::Value::from("demo")),
        ("description", "Demo".into()),
        ("category", "project".into()),
        ("step", step),
    ]))
    .unwrap();
    serde_yaml::from_str(&whole).unwrap()
}

fn step_config(fields: &str) -> StepConfig {
    serde_yaml::from_str(&format!("title: Demo\n{fields}")).unwrap()
}

fn from_template(template_fields: &str, project_fields: &str) -> ResolvedStep {
    in_environment(template_fields, project_fields, None)
}

fn in_environment(
    template_fields: &str,
    project_fields: &str,
    environment: Option<&str>,
) -> ResolvedStep {
    ResolvedStep::from_template(
        STEP,
        &template(template_fields),
        &step_config(project_fields),
        &HashMap::new(),
        environment,
    )
}

fn written_directly(fields: &str) -> ResolvedStep {
    ResolvedStep::from_config(STEP, &step_config(fields), None)
}

pub fn deciding_fields(step: &ResolvedStep) -> BTreeMap<&'static str, String> {
    let execution = &step.execution;
    BTreeMap::from([
        ("check", format!("{:?}", execution.effective_check())),
        ("precondition", format!("{:?}", execution.precondition)),
        ("satisfied_when", format!("{:?}", step.satisfied_when)),
        ("input_files", format!("{:?}", execution.input_files)),
        ("result_key", format!("{:?}", execution.result_key)),
        ("force", format!("{:?}", step.behavior.force)),
        ("rerun_window", format!("{:?}", step.behavior.rerun_window)),
    ])
}

const FIELDS: [(&str, &str, &str); 8] = [
    (
        "check",
        "check: {type: presence, target: a, kind: file}",
        "check: {type: presence, target: b, kind: file}",
    ),
    (
        "checks",
        "checks: [{type: presence, target: a, kind: file}]",
        "checks: [{type: presence, target: b, kind: file}]",
    ),
    (
        "satisfied_when",
        "satisfied_when: [{type: presence, target: a, kind: file}]",
        "satisfied_when: [{type: presence, target: b, kind: file}]",
    ),
    (
        "precondition",
        "precondition: {type: execution, command: test -f a}",
        "precondition: {type: execution, command: test -f b}",
    ),
    (
        "input_files",
        "input_files: [\"a/**\"]",
        "input_files: [\"b/**\"]",
    ),
    (
        "result_key",
        "result_key: {env: [A]}",
        "result_key: {env: [B]}",
    ),
    ("force", "force: true", "force: false"),
    ("rerun_window", "rerun_window: 1h", "rerun_window: 2h"),
];

fn all_template_fields_except(field: &str) -> String {
    let skipped = match field {
        "check" => "checks",
        _ => "check",
    };
    FIELDS
        .iter()
        .filter(|(name, _, _)| *name != skipped)
        .map(|(_, written, _)| format!("{written}\n"))
        .collect()
}

#[test]
fn project_value_replaces_the_template_value() {
    for (field, in_template, in_project) in FIELDS {
        let template_fields = all_template_fields_except(field);
        assert!(template_fields.contains(in_template));

        let resolved = from_template(&template_fields, in_project);

        let expected = template_fields.replace(in_template, in_project);
        assert_eq!(
            deciding_fields(&resolved),
            deciding_fields(&written_directly(&expected)),
            "{field}"
        );
    }
}

#[test]
fn unset_project_value_keeps_the_template_value() {
    for (field, in_template, _) in FIELDS {
        let resolved = from_template(in_template, "");
        let direct = written_directly(in_template);

        assert_eq!(
            deciding_fields(&resolved),
            deciding_fields(&direct),
            "{field}"
        );
        assert_ne!(
            deciding_fields(&resolved),
            deciding_fields(&written_directly("")),
            "{field}"
        );
    }
}

#[test]
fn empty_list_clears_the_template_list() {
    for (in_template, in_project) in [
        (
            "checks: [{type: presence, target: a, kind: file}]",
            "checks: []",
        ),
        (
            "check: {type: presence, target: a, kind: file}",
            "checks: []",
        ),
        (
            "satisfied_when: [{type: presence, target: a, kind: file}]",
            "satisfied_when: []",
        ),
        ("input_files: [\"a/**\"]", "input_files: []"),
    ] {
        let cleared = from_template(in_template, in_project);
        assert_eq!(
            deciding_fields(&cleared),
            deciding_fields(&written_directly("")),
            "{in_template} with {in_project}"
        );

        let saved = serde_yaml::to_string(&step_config(in_project)).unwrap();
        assert!(saved.contains(in_project), "{saved}");
        assert_ne!(
            deciding_fields(&from_template(in_template, "")),
            deciding_fields(&cleared),
            "{in_template}"
        );
    }
}

#[test]
fn force_false_turns_off_template_force() {
    assert!(from_template("force: true", "").behavior.force);
    assert!(!from_template("force: true", "force: false").behavior.force);
    assert!(from_template("", "force: true").behavior.force);
    let saved = serde_yaml::to_string(&step_config("force: false")).unwrap();
    assert!(saved.contains("force: false"), "{saved}");
}

const TEMPLATE_CHECKS: [&str; 2] = [
    "check: {type: presence, target: from_template, kind: file}",
    "checks: [{type: presence, target: from_template, kind: file}, {type: change, target: a.lock}]",
];
const TEMPLATE_CONDITION: &str = "satisfied_when: [{type: execution, command: test -f condition}]";

#[test]
fn project_check_overrides_the_template_check() {
    for in_template in TEMPLATE_CHECKS {
        for in_project in [
            "check: {type: presence, target: from_project, kind: file}",
            "checks: [{type: presence, target: from_project, kind: file}]",
        ] {
            let template_fields = format!("{in_template}\n{TEMPLATE_CONDITION}");
            let resolved = from_template(&template_fields, in_project);

            let expected = written_directly(&format!("{in_project}\n{TEMPLATE_CONDITION}"));
            assert_eq!(
                deciding_fields(&resolved),
                deciding_fields(&expected),
                "{in_template} with {in_project}"
            );
        }
    }
}

#[test]
fn environment_check_overrides_the_template_check() {
    let in_ci = "environments: {ci: {check: {type: presence, target: from_ci, kind: file}}}";
    let ci_check = "check: {type: presence, target: from_ci, kind: file}";
    for in_template in TEMPLATE_CHECKS {
        let template_fields = format!("{in_template}\n{TEMPLATE_CONDITION}");

        let resolved = in_environment(&template_fields, in_ci, Some("ci"));
        let expected = written_directly(&format!("{ci_check}\n{TEMPLATE_CONDITION}"));
        assert_eq!(
            deciding_fields(&resolved),
            deciding_fields(&expected),
            "{in_template}"
        );

        let elsewhere = in_environment(&template_fields, in_ci, Some("dev"));
        let unchanged = written_directly(&template_fields);
        assert_eq!(
            deciding_fields(&elsewhere),
            deciding_fields(&unchanged),
            "{in_template}"
        );
    }
}

#[test]
fn environment_settings_override_the_other_template_fields() {
    let template_fields = "precondition: {type: execution, command: test -f a}\ninput_files: [\"a/**\"]\nresult_key: {env: [A]}\nrerun_window: 1h";
    let ci_fields = "precondition: {type: execution, command: test -f b}\ninput_files: []\nresult_key: {env: [B]}\nrerun_window: 2h";
    let nested = ci_fields.replace('\n', "\n    ");
    let in_project = format!("environments:\n  ci:\n    {nested}");

    let resolved = in_environment(template_fields, &in_project, Some("ci"));

    assert_eq!(
        deciding_fields(&resolved),
        deciding_fields(&written_directly(ci_fields))
    );
}

enum Change {
    None,
    Add(&'static str),
    Remove(&'static str),
    Env(&'static str),
}

struct FieldCase {
    field: &'static str,
    in_template: &'static str,
    ran: [bool; 3],
    changes: [Change; 2],
}

const FIELD_CASES: [FieldCase; 9] = [
    FieldCase {
        field: "named check",
        in_template: "check: {name: done, type: execution, command: \"test -f ${marker}\"}\nsatisfied_when: [{ref: done}]",
        ran: [true, false, true],
        changes: [Change::Add("done.txt"), Change::Remove("done.txt")],
    },
    FieldCase {
        field: "check",
        in_template: "check: {type: execution, command: \"test -f ${marker}\"}",
        ran: [true, false, true],
        changes: [Change::Add("done.txt"), Change::Remove("done.txt")],
    },
    FieldCase {
        field: "checks",
        in_template: "checks: [{type: presence, target: docs, kind: file}, {type: execution, command: \"test -f ${marker}\"}]",
        ran: [true, false, true],
        changes: [Change::Add("done.txt"), Change::Remove("done.txt")],
    },
    FieldCase {
        field: "satisfied_when",
        in_template: "satisfied_when: [{type: execution, command: \"test -f ${marker}\"}]",
        ran: [true, false, true],
        changes: [Change::Add("done.txt"), Change::Remove("done.txt")],
    },
    FieldCase {
        field: "precondition",
        in_template: "precondition: {type: execution, command: \"test -f ${marker}\"}",
        ran: [false, true, false],
        changes: [Change::Add("done.txt"), Change::Remove("done.txt")],
    },
    FieldCase {
        field: "input_files",
        in_template: "input_files: [\"src/**\"]",
        ran: [true, false, true],
        changes: [Change::Add("docs/new.md"), Change::Add("src/new.rs")],
    },
    FieldCase {
        field: "result_key",
        in_template: "result_key: {env: [RELEASE]}",
        ran: [true, false, true],
        changes: [Change::None, Change::Env("second")],
    },
    FieldCase {
        field: "force",
        in_template: "force: true",
        ran: [true, true, true],
        changes: [Change::None, Change::None],
    },
    FieldCase {
        field: "rerun_window",
        in_template: "rerun_window: \"0\"",
        ran: [true, true, true],
        changes: [Change::None, Change::None],
    },
];

fn demo_template(project: &ReuseProject, step_fields: &str) {
    let count = project.outside("step.count");
    let fields: String = step_fields
        .lines()
        .map(|line| format!("  {line}\n"))
        .collect();
    project.edit(
        TEMPLATE_FILE,
        &format!(
            "name: demo\ndescription: Demo\ncategory: project\ninputs:\n  marker: {{description: File that marks the work as done, type: string, default: done.txt}}\nstep:\n  command: \"printf 'run\\\\n' >> '{}'\"\n{fields}",
            count.display()
        ),
    );
}

fn templated_project(case: Case, settings: &str, step_fields: &str) -> ReuseProject {
    let project = ReuseProject::new(case, settings, &one_step(STEP, "template: demo"));
    demo_template(&project, step_fields);
    project
}

fn play(project: &ReuseProject, changes: &[Change]) -> Vec<Report> {
    let mut release = "first";
    let mut reports = vec![project.run_with_env(&[], &[("RELEASE", release)])];
    for change in changes {
        match change {
            Change::None => {}
            Change::Add(path) => project.edit(path, "added"),
            Change::Remove(path) => fs::remove_file(project.root.join(path)).unwrap(),
            Change::Env(value) => release = value,
        }
        reports.push(project.run_with_env(&[], &[("RELEASE", release)]));
    }
    reports
}

fn decisions(reports: &[Report]) -> Vec<(Option<i32>, bool, String)> {
    reports
        .iter()
        .map(|report| {
            let step = report.step(STEP);
            let ran = step["ran"].as_bool().unwrap();
            (report.exit_code, ran, step["decision"].to_string())
        })
        .collect()
}

#[test]
fn template_and_the_same_step_written_directly_decide_alike() {
    for case in ALL_CASES {
        for row in &FIELD_CASES {
            let templated = templated_project(case, "", row.in_template);
            let in_project = row.in_template.replace("${marker}", "done.txt");
            let direct = ReuseProject::new(
                case,
                "",
                &one_step(STEP, &format!("command: \"{{count:step}}\"\n{in_project}")),
            );

            let from_template = decisions(&play(&templated, &row.changes));
            let written_directly = decisions(&play(&direct, &row.changes));

            let ran: Vec<bool> = written_directly.iter().map(|(_, ran, _)| *ran).collect();
            assert_eq!(ran, row.ran, "{} written directly, {case:?}", row.field);
            assert_eq!(from_template, written_directly, "{} {case:?}", row.field);
        }
    }
}

#[test]
fn template_rerun_window_wins_over_the_default_for_all_steps() {
    for case in BOTH_MODES {
        let settings = "  defaults: {rerun_window: 7d}";
        let project = templated_project(case, settings, "rerun_window: \"0\"");

        for _ in 0..2 {
            assert_eq!(project.run(&[]).step(STEP)["ran"], true, "{case:?}");
        }

        let overridden = ReuseProject::new(
            case,
            settings,
            &one_step(STEP, "template: demo\nrerun_window: 1h"),
        );
        demo_template(&overridden, "rerun_window: \"0\"");
        let ran = [overridden.run(&[]), overridden.run(&[])]
            .map(|report| report.step(STEP)["ran"].clone());
        assert_eq!(ran, [true, false], "{case:?}");
    }
}

#[test]
fn unusable_template_settings_are_config_errors() {
    for (field, message) in [
        (
            "check: {type: change, target: ., baseline_git: main}",
            "Step 'step' check compares the step's own inputs with its last run in this folder (target '.'), so it can't use baseline_git",
        ),
        (
            "requires_passed: [missing]",
            "Step 'step' requires_passed references undefined step 'missing'",
        ),
        (
            "requires_passed: [step]",
            "Step 'step' requires_passed cannot reference itself ('step')",
        ),
        (
            "requires_passed: {steps: [lint], hard: false}",
            "requires_passed takes a list of step names. Write it as requires_passed: [lint]",
        ),
    ] {
        let project = templated_project(BOTH_MODES[0], "", field);

        let (exit_code, printed) = project.bivvy(&["run", "--non-interactive"]);

        assert_eq!(exit_code, Some(2), "{field}: {printed}");
        let printed = printed.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(printed.contains(message), "{field}: {printed}");
        assert_eq!(project.count(STEP), 0, "{field}");
    }
}

#[test]
fn project_that_replaces_an_unusable_template_check_runs() {
    let project = ReuseProject::new(
        BOTH_MODES[0],
        "",
        &one_step(STEP, "template: demo\nchecks: []"),
    );
    demo_template(
        &project,
        "check: {type: change, target: ., baseline_git: main}",
    );

    let report = project.run(&[]);

    assert_eq!(report.exit_code, Some(0), "{}", report.stderr);
    assert_eq!(project.count(STEP), 1);
}

#[test]
fn required_step_named_by_a_template_blocks_until_it_passes() {
    for case in BOTH_MODES {
        let config = "steps:\n  lint: {command: \"test ! -f '{outside}fail'\"}\n  step: {template: demo}\nworkflows:\n  default:\n    steps: [step]\n  all:\n    steps: [lint, step]\n";
        let project = ReuseProject::new(case, "", config);
        demo_template(&project, "requires_passed: [lint]");
        project.set_flag("fail");

        assert_ne!(project.run(&["-w", "all"]).exit_code, Some(0), "{case:?}");
        assert_eq!(project.count(STEP), 0, "{case:?}");

        project.clear_flag("fail");
        assert_eq!(project.run(&["-w", "all"]).exit_code, Some(0), "{case:?}");
        assert_eq!(project.count(STEP), 1, "{case:?}");
    }
}

#[test]
fn null_means_that_the_project_did_not_set_the_field() {
    for (field, in_template, _) in FIELDS {
        let kept = deciding_fields(&from_template(in_template, ""));
        for unset in [
            format!("{field}: null"),
            format!("environments: {{ci: {{{field}: null}}}}"),
        ] {
            if unset.starts_with("environments") && !can_be_set_per_environment(field) {
                continue;
            }
            let resolved = in_environment(in_template, &unset, Some("ci"));
            assert_eq!(deciding_fields(&resolved), kept, "{unset}");
        }
    }
}

fn can_be_set_per_environment(field: &str) -> bool {
    [
        "check",
        "precondition",
        "input_files",
        "result_key",
        "rerun_window",
    ]
    .contains(&field)
}

#[test]
fn project_command_keeps_the_template_checks() {
    for in_template in TEMPLATE_CHECKS {
        for in_project in [
            "command: make release",
            "environments: {ci: {command: make release}}",
        ] {
            let resolved = in_environment(in_template, in_project, Some("ci"));
            assert_eq!(resolved.execution.command, "make release");
            assert_eq!(
                deciding_fields(&resolved),
                deciding_fields(&written_directly(in_template)),
                "{in_project}"
            );
        }
    }
}

#[test]
fn workflow_override_replaces_the_template_value() {
    let rows: [(&str, &str, Change, bool); 4] = [
        (
            "input_files: [\"src/**\"]",
            "input_files: []",
            Change::Add("docs/new.md"),
            true,
        ),
        (
            "input_files: [\"docs/**\"]",
            "input_files: [\"src/**\"]",
            Change::Add("docs/new.md"),
            false,
        ),
        (
            "rerun_window: 7d",
            "rerun_window: \"0\"",
            Change::None,
            true,
        ),
        (
            "result_key: {env: [RELEASE]}",
            "result_key: {env: [OTHER]}",
            Change::Env("second"),
            false,
        ),
    ];
    for case in BOTH_MODES {
        for (in_template, in_workflow, change, runs_again) in &rows {
            for (overrides, expected) in [("", !runs_again), (*in_workflow, *runs_again)] {
                let config = format!("steps:\n  step: {{template: demo}}\nworkflows:\n  default:\n    steps: [step]\n    overrides: {{step: {{{overrides}}}}}\n");
                let project = ReuseProject::new(case, "", &config);
                demo_template(&project, in_template);

                let reports = play(&project, std::slice::from_ref(change));

                let ran = reports[1].step(STEP)["ran"].as_bool().unwrap();
                assert_eq!(ran, expected, "{in_template} with {overrides:?}, {case:?}");
            }
        }
    }
}

#[test]
fn lint_reports_invalid_input_files_from_a_template() {
    let project = templated_project(BOTH_MODES[0], "", "input_files: [\"\"]");

    let (exit_code, printed) = project.bivvy(&["lint"]);

    assert_eq!(exit_code, Some(1), "{printed}");
    let printed = printed.split_whitespace().collect::<Vec<_>>().join(" ");
    let problem = "Step 'step' input_files[0] is invalid: input pattern must not be empty";
    assert!(printed.contains(problem), "{printed}");
}
