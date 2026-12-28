//! Tests for required steps that are part of the run.

use std::fs;

use crate::reuse_project::{
    assert_ran, assert_ran_because, assert_reused, assert_satisfied, ReuseProject, ALL_CASES,
};

use super::{
    assert_blocked, blocked_in_the_run, follow, no_valid_pass, project_with_a_step_between, BOTH,
    COUNTED_LINT, FORCE_LINT, LINT_WITH_OUTPUT, TEST_NEEDS_LINT,
};

const REMOVE_OUTPUT_ON_FLAG: &str = "test ! -f '{outside}remove' || rm -f dist/report.txt";

#[test]
fn required_step_in_the_run_runs_even_if_its_check_passes_without_a_result() {
    for conditions in [
        "check: {type: presence, target: Cargo.toml, kind: file}",
        "satisfied_when: [{type: presence, target: Cargo.toml, kind: file}]",
    ] {
        for case in ALL_CASES {
            let project = ReuseProject::new(
                case,
                "",
                &TEST_NEEDS_LINT.replacen(
                    "input_files:",
                    &format!("{conditions}\n    input_files:"),
                    1,
                ),
            );

            let first = project.run(&[]);
            assert_ran_because(
                &first,
                "lint",
                "a later step needs it to have passed: no recorded result for the current inputs",
                case,
            );
            assert_ran(&first, "test", case);

            let second = project.run(&[]);
            assert_satisfied(&second, "lint", case);
            assert_reused(&second, "test", case);
            assert_eq!(project.count("lint"), 1, "{case:?}");
        }
    }
}

#[test]
fn step_that_nothing_requires_is_still_skipped_by_its_check() {
    let config = TEST_NEEDS_LINT
        .replacen(
            "input_files:",
            "check: {type: presence, target: Cargo.toml, kind: file}\n    input_files:",
            1,
        )
        .replace("requires_passed: [lint]", "depends_on: [lint]");
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &config);

        let report = project.run(&[]);

        assert_satisfied(&report, "lint", case);
        assert_ran(&report, "test", case);
        assert_eq!(project.count("lint"), 0, "{case:?}");
    }
}

#[test]
fn required_step_whose_latest_result_failed_runs() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}; test ! -f '{outside}fail'"
    input_files: ["src/**"]
    check: {type: presence, target: Cargo.toml, kind: file}
  test:
    command: "{count:test}"
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, test]
"#,
        );
        project.set_flag("fail");
        let failed = project.run(&["--only", "lint", "--force", "lint"]);
        assert_eq!(failed.exit_code, Some(1), "{case:?}");
        project.clear_flag("fail");

        let failure = "failed seconds ago with the same inputs";
        let reason = no_valid_pass("lint", failure, FORCE_LINT);
        let blocked = project.run(&["--only", "test"]);
        assert_blocked(&blocked, "test", &reason, case);

        let report = project.run(&[]);
        assert_ran_because(
            &report,
            "lint",
            &format!("a later step needs it to have passed: {failure}"),
            case,
        );
        assert_ran(&report, "test", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");

        project.set_flag("fail");
        project.run(&["--only", "lint", "--force", "lint"]);
        project.clear_flag("fail");
        assert_ran(&follow(&project, &blocked, "test"), "lint", case);
        let forced = project.run(&["--only", "test", "--force", "test"]);
        assert_ran(&forced, "test", case);
    }
}

#[test]
fn required_step_that_fails_in_the_run_blocks_its_dependent() {
    for allow_failure in [false, true] {
        for case in ALL_CASES {
            let project = ReuseProject::new(
                case,
                "",
                &TEST_NEEDS_LINT.replacen(
                    "command: \"{count:lint}\"",
                    &format!(
                        "command: \"{{count:lint}}; test -f '{{outside}}fixed'\"\n    allow_failure: {allow_failure}"
                    ),
                    1,
                ),
            );

            let report = project.run(&["--force-all"]);

            assert_eq!(report.exit_code, Some(1), "{case:?}");
            assert_eq!(report.step("lint")["decision"], "failed", "{case:?}");
            assert_eq!(report.step("test")["decision"], "blocked", "{case:?}");
            assert_eq!(
                report.reason("test"),
                blocked_in_the_run("failed in this run and has to be fixed first", BOTH),
                "{case:?}"
            );
            assert_eq!(project.count("lint"), 1, "{case:?}");
            assert_eq!(project.count("test"), 0, "{case:?}");

            project.set_flag("fixed");
            assert_ran(&follow(&project, &report, "test"), "test", case);
        }
    }
}

#[test]
fn required_step_that_is_blocked_blocks_its_dependent() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            &TEST_NEEDS_LINT.replacen(
                "input_files:",
                "check: {type: presence, target: Cargo.toml, kind: file}\n    precondition: {type: presence, target: absent.txt, kind: file}\n    input_files:",
                1,
            ),
        );

        let report = project.run(&[]);

        assert_blocked(
            &report,
            "test",
            &blocked_in_the_run(
                "was blocked in this run and has to be unblocked first",
                BOTH,
            ),
            case,
        );
        assert_eq!(report.step("lint")["block_reason"], "precondition_failed");
        assert_eq!(project.count("lint"), 0, "{case:?}");
        assert_eq!(project.count("test"), 0, "{case:?}");

        project.edit("absent.txt", "");
        let followed = follow(&project, &report, "test");
        assert_ran(&followed, "lint", case);
        assert_ran(&followed, "test", case);
    }
}

#[test]
fn blocked_required_step_with_a_valid_pass_does_not_block_its_dependent() {
    let config = TEST_NEEDS_LINT.replacen(
        "input_files:",
        "precondition: {type: presence, target: docs/guide.md, kind: file}\n    input_files:",
        1,
    );
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&[]), "test", case);
        fs::remove_file(project.root.join("docs/guide.md")).unwrap();

        let report = project.run(&["--force", "test"]);

        assert_eq!(report.exit_code, Some(6), "{case:?}");
        assert_eq!(report.step("lint")["block_reason"], "precondition_failed");
        assert_eq!(report.step("test")["decision"], "passed", "{case:?}");
        assert_eq!(project.count("lint"), 1, "{case:?}");
        assert_eq!(project.count("test"), 2, "{case:?}");
    }
}

#[test]
fn output_deleted_later_in_the_same_run_blocks() {
    for case in ALL_CASES {
        let project = project_with_a_step_between(case, LINT_WITH_OUTPUT, "rm dist/report.txt");

        let report = project.run(&[]);

        assert_blocked(
            &report,
            "test",
            &blocked_in_the_run(
                "passed in this run, but its check no longer passes: \u{2717} dist/report.txt not found",
                BOTH,
            ),
            case,
        );
        assert_eq!(report.step("lint")["decision"], "passed", "{case:?}");
        assert_eq!(project.count("lint"), 1, "{case:?}");
        assert_eq!(project.count("test"), 0, "{case:?}");

        assert_ran(&follow(&project, &report, "test"), "test", case);
    }
}

#[test]
fn required_step_with_stale_output_that_has_not_run_yet_runs_once() {
    for case in ALL_CASES {
        let project = project_with_a_step_between(case, LINT_WITH_OUTPUT, REMOVE_OUTPUT_ON_FLAG);
        assert_ran(&project.run(&[]), "test", case);
        project.set_flag("remove");

        let report = project.run(&[]);

        assert_ran_because(
            &report,
            "lint",
            "a later step needs it to have passed: check failed: \u{2717} dist/report.txt not found",
            case,
        );
        assert_ran(&report, "between", case);
        assert_ran(&report, "test", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
        assert_eq!(project.count("test"), 2, "{case:?}");
        assert!(project.root.join("dist/report.txt").exists(), "{case:?}");
    }
}

#[test]
fn stale_required_steps_of_a_required_step_run_first() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  format:
    command: "{count:format}; printf 'format ' >> '{outside}order'; mkdir -p dist; touch dist/format"
    input_files: ["src/**"]
    check: {type: presence, target: dist/format, kind: file}
  lint:
    command: "{count:lint}; printf 'lint ' >> '{outside}order'; mkdir -p dist; touch dist/lint"
    input_files: ["src/**"]
    check: {type: presence, target: dist/lint, kind: file}
    requires_passed: [format]
  between:
    command: "test ! -f '{outside}remove' || rm -r dist"
    force: true
    depends_on: [lint]
  test:
    command: "{count:test}; printf 'test ' >> '{outside}order'"
    force: true
    depends_on: [between]
    requires_passed: [lint]
workflows:
  default:
    steps: [format, lint, between, test]
"#,
        );
        assert_ran(&project.run(&[]), "test", case);
        fs::remove_file(project.outside("order")).unwrap();
        project.set_flag("remove");

        let report = project.run(&[]);

        for step in ["format", "lint", "test"] {
            assert_ran(&report, step, case);
            assert_eq!(project.count(step), 2, "{case:?} {step}");
        }
        let order = fs::read_to_string(project.outside("order")).unwrap();
        assert_eq!(order, "format lint test ", "{case:?}");
    }
}

#[test]
fn required_step_that_already_ran_is_not_run_again_and_blocks() {
    for case in ALL_CASES {
        let project =
            project_with_a_step_between(case, COUNTED_LINT, "printf 'edited' > src/lib.rs");

        let report = project.run(&[]);

        assert_blocked(
            &report,
            "test",
            &blocked_in_the_run(
                "passed in this run, but its input files changed afterwards: src/lib.rs",
                BOTH,
            ),
            case,
        );
        assert_eq!(project.count("lint"), 1, "{case:?}");
        assert_eq!(project.count("test"), 0, "{case:?}");

        let next = follow(&project, &report, "test");
        assert_ran(&next, "lint", case);
        assert_ran(&next, "test", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn step_that_writes_its_own_input_is_recorded_on_the_next_run() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            &TEST_NEEDS_LINT.replacen(
                "command: \"{count:lint}\"",
                "command: \"{count:lint}; printf 'formatted' > src/lib.rs\"",
                1,
            ),
        );

        let blocked = project.run(&[]);
        assert_blocked(
            &blocked,
            "test",
            &blocked_in_the_run(
                "ran, but its input files changed while it ran: src/lib.rs",
                BOTH,
            ),
            case,
        );
        assert_eq!(project.count("lint"), 1, "{case:?}");

        let next = follow(&project, &blocked, "test");
        assert_ran(&next, "lint", case);
        assert_ran(&next, "test", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
        assert_eq!(project.count("test"), 1, "{case:?}");
    }
}

const STALE_OUTPUT_NEEDED_TWICE: &str = r#"
steps:
  lint:
    command: "{count:lint}; printf 'lint ' >> '{outside}order'; mkdir -p dist; touch dist/report.txt"
    input_files: ["src/**"]
    check: {type: presence, target: dist/report.txt, kind: file}
  between:
    command: "test ! -f '{outside}remove' || rm dist/report.txt"
    force: true
    depends_on: [lint]
  test:
    command: "{count:test}; test -f dist/report.txt; printf 'needs ' >> '{outside}order'"
    force: true
    depends_on: [between]
    requires_passed: [lint]
  audit:
    command: "{count:audit}; test -f dist/report.txt; printf 'needs ' >> '{outside}order'"
    force: true
    depends_on: [between]
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, between, test, audit]
"#;

#[test]
fn stale_required_step_runs_once_before_all_its_dependents() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", STALE_OUTPUT_NEEDED_TWICE);
        assert_ran(&project.run(&[]), "test", case);
        fs::remove_file(project.outside("order")).unwrap();
        project.set_flag("remove");

        let report = project.run(&[]);

        for step in ["lint", "between", "test", "audit"] {
            assert_ran(&report, step, case);
        }
        let order = fs::read_to_string(project.outside("order")).unwrap();
        assert_eq!(order, "lint needs needs ", "{case:?}");
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}
