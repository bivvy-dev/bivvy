//! Tests for steps whose own conditions say whether their work is already done.

use std::fs;

use crate::reuse_project::{
    assert_ran, assert_ran_because, assert_satisfied, one_step, Case, ReuseProject, ALL_CASES,
};

fn work_with(fields: &str) -> String {
    one_step("work", fields)
}

fn assert_nothing_recorded(project: &ReuseProject, case: Case) {
    let saved = [".bivvy/projects", ".bivvy/repos"]
        .iter()
        .filter_map(|folder| fs::read_dir(project.home.join(folder)).ok())
        .flatten()
        .any(|entry| entry.unwrap().path().join("step-results.json").exists());
    assert!(!saved, "{case:?}");
}

const INPUT_SCOPES: [&str; 2] = ["", "input_files: [\"src/**\"]"];

#[test]
fn passing_check_without_history_skips() {
    for case in ALL_CASES {
        for scope in INPUT_SCOPES {
            let config = work_with(&format!(
                "command: \"{{count:work}}\"\ncheck: {{type: presence, target: Cargo.toml, kind: file}}\n{scope}"
            ));
            let project = ReuseProject::new(case, "", &config);

            assert_satisfied(&project.run(&[]), "work", case);
            project.edit("src/lib.rs", "pub fn second() {}\n");
            assert_satisfied(&project.run(&[]), "work", case);

            assert_eq!(project.count("work"), 0, "{case:?}");
            assert_nothing_recorded(&project, case);
        }
    }
}

#[test]
fn satisfied_when_presence_skips_without_history() {
    for case in ALL_CASES {
        for scope in INPUT_SCOPES {
            let config = work_with(&format!(
                "command: \"{{count:work}}\"\nsatisfied_when: [{{type: presence, target: Cargo.toml, kind: file}}]\n{scope}"
            ));
            let project = ReuseProject::new(case, "", &config);

            assert_satisfied(&project.run(&[]), "work", case);

            assert_eq!(project.count("work"), 0, "{case:?}");
            assert_nothing_recorded(&project, case);
        }
    }
}

#[test]
fn satisfied_when_file_presence_skips_without_record_or_extra_flag() {
    for case in ALL_CASES {
        let config = work_with(
            r#"
command: "{count:work}; printf 'KEY=value' > .env"
satisfied_when:
  - {type: presence, target: .env, kind: file}
"#,
        );
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&[]), "work", case);

        project.edit(".env", "KEY=edited");
        assert_satisfied(&project.run(&[]), "work", case);

        fs::remove_file(project.root.join(".env")).unwrap();
        assert_ran(&project.run(&[]), "work", case);
        assert_eq!(project.count("work"), 2, "{case:?}");
    }
}

#[test]
fn ordinary_passing_check_skips_without_history_in_both_modes() {
    for case in ALL_CASES {
        let config = work_with(
            r#"
command: "{count:work}"
check: {type: execution, command: "git --version"}
"#,
        );
        let project = ReuseProject::new(case, "", &config);

        assert_satisfied(&project.run(&[]), "work", case);
        project.edit("docs/guide.md", "# Second\n");
        assert_satisfied(&project.run(&[]), "work", case);

        assert_eq!(project.count("work"), 0, "{case:?}");
    }
}

#[test]
fn passing_authored_check_can_skip_without_record() {
    for case in ALL_CASES {
        let config = work_with(
            r#"
command: "{count:work}"
checks:
  - {type: presence, target: Cargo.toml, kind: file}
  - {type: execution, command: "git --version"}
"#,
        );
        let project = ReuseProject::new(case, "", &config);

        assert_satisfied(&project.run(&[]), "work", case);

        assert_eq!(project.count("work"), 0, "{case:?}");
        assert_nothing_recorded(&project, case);
    }
}

#[test]
fn command_check_is_satisfaction_evidence_not_a_recorded_pass() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}"
    check: {type: execution, command: "git --version"}
  test:
    command: "{count:test}"
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, test]
"#,
        );

        assert_satisfied(&project.run(&["--only", "lint"]), "lint", case);
        let report = project.run(&["--only", "test"]);

        assert_eq!(report.exit_code, Some(6), "{case:?}");
        assert_eq!(
            report.step("test")["block_reason"],
            "required_steps_not_passed",
            "{case:?}"
        );
        assert_nothing_recorded(&project, case);
    }
}

#[test]
fn any_group_passes_on_a_passing_branch() {
    for case in ALL_CASES {
        let config = work_with(
            r#"
command: "{count:work}"
check:
  type: any
  checks:
    - {type: presence, target: absent.txt, kind: file}
    - {type: presence, target: Cargo.toml, kind: file}
"#,
        );
        let project = ReuseProject::new(case, "", &config);

        assert_satisfied(&project.run(&[]), "work", case);
        assert_eq!(project.count("work"), 0, "{case:?}");
    }
}

#[test]
fn fresh_and_reuse_false_keep_independent_satisfaction_checks() {
    for case in ALL_CASES {
        for conditions in [
            "check: {type: presence, target: Cargo.toml, kind: file}",
            "satisfied_when: [{type: presence, target: Cargo.toml, kind: file}]",
        ] {
            let config = work_with(&format!(
                "command: \"{{count:work}}\"\nreuse_recorded_result: false\n{conditions}"
            ));
            let project = ReuseProject::new(case, "", &config);

            assert_satisfied(&project.run(&[]), "work", case);
            assert_satisfied(&project.run(&["--fresh"]), "work", case);
            assert_eq!(project.count("work"), 0, "{case:?}");
        }
    }
}

#[test]
fn explicit_always_run_not_equivalent_to_removing_checks() {
    for case in ALL_CASES {
        let without_checks = ReuseProject::new(case, "", &work_with("command: \"{count:work}\""));
        without_checks.run(&[]);
        without_checks.run(&[]);
        assert_eq!(without_checks.count("work"), 1, "{case:?}");

        let config = work_with(
            r#"
command: "{count:work}"
check: {type: presence, target: Cargo.toml, kind: file}
force: true
"#,
        );
        let forced = ReuseProject::new(case, "", &config);
        for expected_runs in [1, 2] {
            assert_ran_because(&forced.run(&[]), "work", "forced", case);
            assert_eq!(forced.count("work"), expected_runs, "{case:?}");
        }
    }
}

#[test]
fn tool_version_in_satisfied_when_skips_after_a_source_edit_without_a_record() {
    for case in ALL_CASES {
        let config = work_with(
            r#"
command: "{count:work}"
satisfied_when:
  - {type: execution, command: "git --version"}
"#,
        );
        let project = ReuseProject::new(case, "", &config);
        project.edit("src/lib.rs", "pub fn second() {}\n");

        assert_satisfied(&project.run(&[]), "work", case);

        assert_eq!(project.count("work"), 0, "{case:?}");
        assert_nothing_recorded(&project, case);
    }
}

#[test]
fn indeterminate_satisfied_when_does_not_fall_through_to_history() {
    for case in ALL_CASES {
        let config = work_with(
            r#"
command: "{count:work}"
check: {type: presence, target: Cargo.toml, kind: file}
satisfied_when:
  - {type: change, target: absent.txt}
"#,
        );
        let project = ReuseProject::new(case, "", &config);

        for expected_runs in [1, 2] {
            let report = project.run(&[]);
            assert_ran(&report, "work", case);
            assert!(
                report
                    .reason("work")
                    .starts_with("satisfied_when gave no verdict: "),
                "{case:?}: {}",
                report.reason("work")
            );
            assert_eq!(project.count("work"), expected_runs, "{case:?}");
        }
    }
}

#[test]
fn satisfied_when_presence_and_integrity_conditions_all_pass() {
    for case in ALL_CASES {
        let config = work_with(
            r#"
command: "{count:work}; mkdir -p node_modules; printf 'complete' > node_modules/.state"
satisfied_when:
  - {type: presence, target: node_modules, kind: file}
  - {type: execution, command: "grep -q complete node_modules/.state"}
"#,
        );
        let project = ReuseProject::new(case, "", &config);
        project.edit("node_modules/.state", "partial");
        assert_ran(&project.run(&[]), "work", case);

        assert_satisfied(&project.run(&[]), "work", case);
        assert_eq!(project.count("work"), 1, "{case:?}");
    }
}

#[test]
fn satisfied_when_ref_and_nested_all_any_use_existing_evaluator() {
    for case in ALL_CASES {
        let config = work_with(
            r#"
command: "{count:work}"
check: {type: presence, name: manifest, target: Cargo.toml, kind: file}
satisfied_when:
  - ref: manifest
  - type: any
    checks:
      - {type: presence, target: absent.txt, kind: file}
      - type: all
        checks:
          - {type: presence, target: Cargo.toml, kind: file}
          - {type: presence, target: ready.txt, kind: file}
"#,
        );
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&[]), "work", case);

        project.edit("ready.txt", "");

        assert_satisfied(&project.run(&[]), "work", case);
        assert_eq!(project.count("work"), 1, "{case:?}");
    }
}

#[test]
fn failing_satisfied_when_does_not_fall_through_to_passing_check() {
    for case in ALL_CASES {
        let config = work_with(
            r#"
command: "{count:work}"
check: {type: presence, target: Cargo.toml, kind: file}
satisfied_when:
  - {type: presence, target: absent.txt, kind: file}
"#,
        );
        let project = ReuseProject::new(case, "", &config);

        for expected_runs in [1, 2] {
            assert_ran_because(
                &project.run(&[]),
                "work",
                "satisfied_when failed: \u{2717} absent.txt not found",
                case,
            );
            assert_eq!(project.count("work"), expected_runs, "{case:?}");
        }
    }
}

#[test]
fn output_dependent_template_declares_actual_freshness() {
    for case in ALL_CASES {
        let config = work_with(
            r#"
command: "{count:work}; mkdir -p dist; cp src/lib.rs dist/app.js"
check: {type: execution, command: "cmp -s src/lib.rs dist/app.js"}
"#,
        );
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&[]), "work", case);
        assert_satisfied(&project.run(&[]), "work", case);

        project.edit("src/lib.rs", "pub fn second() {}\n");
        assert_ran(&project.run(&[]), "work", case);
        assert_satisfied(&project.run(&[]), "work", case);

        fs::remove_file(project.root.join("dist/app.js")).unwrap();
        assert_ran(&project.run(&[]), "work", case);
        assert_eq!(project.count("work"), 3, "{case:?}");
    }
}
