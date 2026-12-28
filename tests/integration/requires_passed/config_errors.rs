//! Tests for `requires_passed` settings that are refused.

use crate::reuse_project::{assert_ran, ReuseProject, ALL_CASES, FOLDER_CASES};

use super::TEST_NEEDS_LINT;

const TWO_STEPS: &str = r#"
steps:
  lint:
    command: "{count:lint}"
  review:
    command: "{count:review}"
"#;

fn assert_refused_with(project: &ReuseProject, args: &[&str], message: &str) {
    let (exit_code, output) = project.bivvy(args);
    assert_eq!(exit_code, Some(2), "{output}");
    assert!(output.contains(message), "{output}");
    assert_eq!(project.count("test"), 0);
}

#[test]
fn list_form_loads_and_object_form_returns_actionable_list_migration_error() {
    let levels = [
        (
            "Step 'test'",
            "  test:\n    command: \"{count:test}\"\n    requires_passed: REQUIRED\nworkflows:\n  default:\n    steps: [lint, review, test]\n",
        ),
        (
            "Step 'test' environment 'ci'",
            "  test:\n    command: \"{count:test}\"\n    environments:\n      ci:\n        requires_passed: REQUIRED\nworkflows:\n  default:\n    steps: [lint, review, test]\n",
        ),
        (
            "Workflow 'default' override for step 'test'",
            "  test:\n    command: \"{count:test}\"\nworkflows:\n  default:\n    steps: [lint, review, test]\n    overrides:\n      test:\n        requires_passed: REQUIRED\n",
        ),
    ];
    let case = FOLDER_CASES[0];
    let args = ["run", "--non-interactive", "--env", "ci"];
    for (level, config) in levels {
        let config = format!("{TWO_STEPS}{config}");

        let list = ReuseProject::new(case, "", &config.replace("REQUIRED", "[lint, review]"));
        let report = list.run(&["--env", "ci", "--only", "test"]);
        assert_eq!(report.exit_code, Some(6), "{level}");
        assert!(report.reason("test").contains("'review'"), "{level}");
        assert_ran(&list.run(&["--env", "ci"]), "test", case);

        for (object, replacement) in [
            ("{steps: [lint, review]}", "[lint, review]"),
            ("{steps: [lint], hard: true}", "[lint]"),
            ("{hard: true}", "[step-name]"),
        ] {
            let project = ReuseProject::new(case, "", &config.replace("REQUIRED", object));
            assert_refused_with(
                &project,
                &args,
                &format!("{level}: requires_passed takes a list of step names. Write it as requires_passed: {replacement}"),
            );
        }
    }
}

#[test]
fn hard_false_object_form_is_rejected() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            &TEST_NEEDS_LINT.replace(
                "requires_passed: [lint]",
                "requires_passed: {steps: [lint], hard: false}",
            ),
        );

        for args in [
            &["run", "--non-interactive"][..],
            &["run", "--non-interactive", "--step", "test", "--force-all"],
        ] {
            assert_refused_with(
                &project,
                args,
                "Step 'test': requires_passed takes a list of step names. Write it as requires_passed: [lint]",
            );
        }
        assert_eq!(project.count("lint"), 0, "{case:?}");
    }
}

#[test]
fn object_form_in_an_included_workflow_file_is_rejected() {
    let bundled_step = "workflow:\n  steps: [lint, test]\nsteps:\n  test:\n    command: git status\n    requires_passed: {steps: [lint], hard: false}\n";
    let new_form = "workflow:\n  steps: [lint]\n  overrides:\n    lint:\n      requires_passed: {steps: [review]}\n";
    let earlier_form =
        "steps: [lint]\noverrides:\n  lint:\n    requires_passed: {steps: [review]}\n";
    let override_message = "Workflow 'checks' override for step 'lint': requires_passed takes a list of step names. Write it as requires_passed: [review]";
    for (file, message) in [
        (
            bundled_step,
            "Step 'test': requires_passed takes a list of step names. Write it as requires_passed: [lint]",
        ),
        (new_form, override_message),
        (earlier_form, override_message),
    ] {
        let project = ReuseProject::new(
            FOLDER_CASES[0],
            "",
            &format!("{TWO_STEPS}workflows:\n  default:\n    steps:\n      - workflow: checks\n"),
        );
        project.edit(".bivvy/workflows/checks.yml", file);

        assert_refused_with(&project, &["run", "--non-interactive"], message);
        assert_eq!(project.count("lint"), 0);
    }
}

#[test]
fn cycle_made_by_an_override_is_a_config_error() {
    let environment = TEST_NEEDS_LINT.replacen(
        "input_files:",
        "environments: {ci: {requires_passed: [test]}}\n    input_files:",
        1,
    );
    let workflow = TEST_NEEDS_LINT.replace(
        "steps: [test, lint]",
        "steps: [test, lint]\n    overrides: {lint: {requires_passed: [test]}}",
    );
    for case in ALL_CASES {
        for (config, args, place) in [
            (&environment, &["--env", "ci"][..], "environment 'ci'"),
            (&workflow, &[], "workflow 'default'"),
        ] {
            let project = ReuseProject::new(case, "", config);

            let mut all_args = vec!["run", "--non-interactive"];
            all_args.extend(args);
            assert_refused_with(
                &project,
                &all_args,
                &format!(
                    "Circular requires_passed dependency detected in {place}: lint -> test -> lint"
                ),
            );
            assert_eq!(project.count("lint"), 0, "{case:?}");
        }
    }
}
