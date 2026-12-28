//! Tests for rerun windows, the prompt policy and force.

use chrono::TimeDelta;

use crate::reuse_project::{
    assert_ran, assert_ran_because, Case, Report, ReuseProject, ALL_CASES, FOLDER_CASES, TREE_CASES,
};

const POLICY_REASON: &str =
    "prompt_on_rerun is set and nobody can be asked, so the step was not run again";
const WINDOW_REASON: &str = "the step's rerun window has passed";

fn lint_with(fields: &str) -> String {
    format!(
        "steps:\n  lint:\n    command: \"{{count:lint}}\"\n    input_files: [\"src/**\"]\n{fields}workflows:\n  default:\n    steps: [lint]\n"
    )
}

fn assert_reused(report: &Report, case: Case) {
    assert_eq!(report.exit_code, Some(0), "{case:?}: {}", report.stderr);
    assert_eq!(
        report.step("lint")["decision"],
        "reused_recorded_result",
        "{case:?}"
    );
}

#[test]
fn expired_explicit_time_policy_requests_rerun() {
    let at_the_step = lint_with("    rerun_window: \"30m\"\n");
    let in_an_environment =
        lint_with("    environments:\n      development:\n        rerun_window: \"30m\"\n");
    let in_the_workflow =
        lint_with("") + "    overrides:\n      lint:\n        rerun_window: \"30m\"\n";
    let unset = lint_with("");
    for case in ALL_CASES {
        for (settings, config) in [
            ("", &at_the_step),
            ("", &in_an_environment),
            ("", &in_the_workflow),
            ("  defaults:\n    rerun_window: \"30m\"", &unset),
            ("  default_rerun_window: \"30m\"", &unset),
        ] {
            let project = ReuseProject::new(case, settings, config);
            let args = ["--env", "development"];
            assert_ran(&project.run(&args), "lint", case);
            assert_reused(&project.run(&args), case);

            project.age_results(TimeDelta::hours(1));

            assert_ran_because(&project.run(&args), "lint", WINDOW_REASON, case);
            assert_eq!(project.count("lint"), 2, "{case:?} {settings} {config}");
        }
    }
}

#[test]
fn environment_window_wins_over_the_settings_window() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "  defaults:\n    rerun_window: \"30m\"",
            &lint_with("    environments:\n      development:\n        rerun_window: \"2h\"\n"),
        );
        let args = ["--env", "development"];
        assert_ran(&project.run(&args), "lint", case);

        project.age_results(TimeDelta::hours(1));

        assert_reused(&project.run(&args), case);
    }
}

#[test]
fn default_window_never_expires_a_valid_pass() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &lint_with(""));
        assert_ran(&project.run(&[]), "lint", case);

        project.age_results(TimeDelta::days(30));

        assert_reused(&project.run(&[]), case);
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[test]
fn expired_set_window_does_not_override_passing_authored_check() {
    for case in ALL_CASES {
        for conditions in [
            "    check: {type: presence, target: Cargo.toml, kind: file}\n",
            "    satisfied_when: [{type: presence, target: Cargo.toml, kind: file}]\n",
        ] {
            let config = lint_with(&format!("    rerun_window: \"0\"\n{conditions}"));
            let project = ReuseProject::new(case, "", &config);

            let report = project.run(&[]);

            assert_eq!(report.step("lint")["ran"], false, "{case:?}");
            assert_eq!(report.step("lint")["decision"], "satisfied", "{case:?}");
            assert_eq!(project.count("lint"), 0, "{case:?}");
        }
    }
}

#[test]
fn noninteractive_prompt_policy_skip_is_not_satisfied() {
    for case in FOLDER_CASES {
        for window in ["", "    rerun_window: \"4h\"\n"] {
            let config = lint_with(&format!("    prompt_on_rerun: true\n{window}"));
            let project = ReuseProject::new(case, "", &config);
            assert_ran(&project.run(&[]), "lint", case);
            assert_reused(&project.run(&[]), case);

            project.edit("src/lib.rs", "pub fn second() {}\n");
            let results_before = project.saved_results();
            let report = project.run(&[]);

            assert_eq!(report.exit_code, Some(0), "{case:?}: {}", report.stderr);
            let lint = report.step("lint");
            assert_eq!(lint["ran"], false, "{case:?}");
            assert_eq!(lint["decision"], "skipped", "{case:?}");
            assert_eq!(lint["skip_reason"], "prompt_policy", "{case:?}");
            assert_eq!(report.reason("lint"), POLICY_REASON, "{case:?}");
            assert_eq!(project.saved_results(), results_before, "{case:?}");
            assert_eq!(project.count("lint"), 1, "{case:?}");

            project.age_results(TimeDelta::hours(5));
            assert_ran(&project.run(&[]), "lint", case);
            assert_eq!(project.count("lint"), 2, "{case:?}");
        }
    }
}

#[test]
fn prompt_policy_does_not_skip_when_recorded_results_are_ignored() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(case, "", &lint_with("    prompt_on_rerun: true\n"));
        assert_ran(&project.run(&[]), "lint", case);

        assert_ran(&project.run(&["--fresh"]), "lint", case);

        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn tree_mode_prompt_policy_does_not_skip_changed_inputs() {
    for case in TREE_CASES {
        let project = ReuseProject::new(case, "", &lint_with("    prompt_on_rerun: true\n"));
        assert_ran(&project.run(&[]), "lint", case);
        assert_reused(&project.run(&[]), case);

        project.edit("src/lib.rs", "pub fn second() {}\n");

        assert_ran_because(
            &project.run(&[]),
            "lint",
            "inputs changed since the last run in this folder",
            case,
        );
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn failing_check_runs_despite_the_prompt_policy() {
    for case in ALL_CASES {
        for field in [
            "check: {type: presence, target: absent.txt, kind: file}",
            "satisfied_when: [{type: presence, target: absent.txt, kind: file}]",
        ] {
            let config = lint_with(&format!("    prompt_on_rerun: true\n    {field}\n"));
            let project = ReuseProject::new(case, "", &config);

            for expected_runs in [1, 2] {
                assert_ran(&project.run(&[]), "lint", case);
                assert_eq!(project.count("lint"), expected_runs, "{case:?}");
            }
        }
    }
}

#[test]
fn cli_force_keeps_its_documented_behavior() {
    for case in ALL_CASES {
        for flags in [vec!["--force", "lint"], vec!["--force-all"]] {
            let config = lint_with("    check: {type: presence, target: Cargo.toml, kind: file}\n");
            let project = ReuseProject::new(case, "", &config);

            assert_ran_because(&project.run(&flags), "lint", "forced", case);

            assert_eq!(project.count("lint"), 1, "{case:?} {flags:?}");
        }
    }
}

#[test]
fn force_does_not_bypass_a_precondition() {
    for case in ALL_CASES {
        let config = lint_with(
            "    force: true\n    precondition: {type: presence, target: absent.txt, kind: file}\n",
        );
        let project = ReuseProject::new(case, "", &config);

        let report = project.run(&["--force-all"]);

        assert_eq!(report.exit_code, Some(6), "{case:?}");
        assert_eq!(
            report.step("lint")["block_reason"],
            "precondition_failed",
            "{case:?}"
        );
        assert_eq!(project.count("lint"), 0, "{case:?}");
    }
}

fn assert_skipped_by_policy(report: &Report, case: Case) {
    assert_eq!(report.exit_code, Some(0), "{case:?}: {}", report.stderr);
    assert_eq!(
        report.step("lint")["skip_reason"],
        "prompt_policy",
        "{case:?}"
    );
}

#[test]
fn policy_skip_does_not_renew_the_window() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(case, "", &lint_with("    prompt_on_rerun: true\n"));
        assert_ran(&project.run(&[]), "lint", case);
        project.edit("src/lib.rs", "pub fn second() {}\n");

        project.age_results(TimeDelta::hours(3));
        assert_skipped_by_policy(&project.run(&[]), case);
        project.age_results(TimeDelta::hours(2));

        assert_ran(&project.run(&[]), "lint", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

const PROMPTED_LINT_WITH_A_READY_FILE: &str = "    prompt_on_rerun: true
    check:
      type: any
      checks:
        - {type: presence, target: ready.txt, kind: file}
        - {type: change, target: absent.txt}
";

#[test]
fn passing_check_does_not_start_the_window() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(case, "", &lint_with(PROMPTED_LINT_WITH_A_READY_FILE));
        project.edit("ready.txt", "");
        assert_eq!(project.run(&[]).step("lint")["decision"], "satisfied");
        std::fs::remove_file(project.root.join("ready.txt")).unwrap();

        assert_ran(&project.run(&[]), "lint", case);
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[test]
fn passing_check_does_not_renew_or_end_the_window() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(case, "", &lint_with(PROMPTED_LINT_WITH_A_READY_FILE));
        assert_ran(&project.run(&[]), "lint", case);
        project.age_results(TimeDelta::hours(3));
        project.edit("ready.txt", "");
        assert_eq!(project.run(&[]).step("lint")["decision"], "satisfied");
        std::fs::remove_file(project.root.join("ready.txt")).unwrap();

        assert_skipped_by_policy(&project.run(&[]), case);
        project.age_results(TimeDelta::hours(2));

        assert_ran(&project.run(&[]), "lint", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn dependent_step_runs_after_a_policy_skip() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
    prompt_on_rerun: true
  report:
    command: "{count:report}"
    depends_on: [lint]
    reuse_recorded_result: false
workflows:
  default:
    steps: [lint, report]
"#,
        );
        assert_ran(&project.run(&[]), "lint", case);
        project.edit("src/lib.rs", "pub fn second() {}\n");

        let report = project.run(&[]);

        assert_skipped_by_policy(&report, case);
        assert_eq!(report.step("report")["decision"], "passed", "{case:?}");
        assert_eq!(project.count("report"), 2, "{case:?}");
    }
}

#[test]
fn terminal_output_does_not_call_a_policy_skip_satisfied() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(case, "", &lint_with("    prompt_on_rerun: true\n"));
        assert_ran(&project.run(&[]), "lint", case);
        assert!(project.run_as_text().contains("1 already satisfied"));
        project.edit("src/lib.rs", "pub fn second() {}\n");

        let output = project.run_as_text();

        assert!(output.contains(POLICY_REASON), "{case:?}: {output}");
        assert!(!output.contains("already satisfied"), "{case:?}: {output}");
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[test]
fn unfinished_run_turns_the_prompt_policy_off() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(case, "", &lint_with("    prompt_on_rerun: true\n"));
        assert_ran(&project.run(&[]), "lint", case);
        let results = project.state_file("step-results.json");
        let interrupted = std::fs::read_to_string(&results)
            .unwrap()
            .replace("\"outcome\": \"pass\"", "\"outcome\": \"running\"");
        std::fs::write(results, interrupted).unwrap();

        assert_ran_because(
            &project.run(&[]),
            "lint",
            "the last run in this folder was interrupted",
            case,
        );
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}
