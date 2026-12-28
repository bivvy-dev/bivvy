//! Tests for change checks on the project folder, which compare a step's own inputs.

use std::fs;

use crate::reuse_project::{
    assert_ran, assert_ran_because, assert_reused, assert_satisfied, edit_in, one_step,
    ReuseProject, ALL_CASES, CHANGED_SINCE, FOLDER_CASES, INPUTS_CHANGED, NO_RESULT, TREE_CASES,
};

fn lint_comparing_its_inputs(fields: &str) -> String {
    one_step(
        "lint",
        &format!(
            "command: \"{{count:lint}}; test ! -f '{{outside}}fail'\"\ninput_files: [\"src/**\"]\n{fields}"
        ),
    )
}

#[test]
fn change_check_on_the_project_folder_uses_the_steps_input_scope() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &lint_comparing_its_inputs(""));
        let absolute = project.root.to_str().unwrap().to_string();
        for (target, runs_before) in [(".", 0), ("./", 3), (absolute.as_str(), 6)] {
            let check = format!("check: {{type: change, target: \"{target}\"}}");
            project.configure("", &lint_comparing_its_inputs(&check));
            project.edit("src/lib.rs", &format!("// {runs_before}\n"));
            assert_ran(&project.run(&[]), "lint", case);
            assert_satisfied(&project.run(&[]), "lint", case);

            project.edit("docs/guide.md", &format!("# {runs_before}\n"));
            assert_satisfied(&project.run(&[]), "lint", case);

            project.edit("src/lib.rs", "// edited\n");
            assert_ran_because(&project.run(&[]), "lint", INPUTS_CHANGED, case);
            assert_satisfied(&project.run(&[]), "lint", case);

            project.edit("src/lib.rs", &format!("// {runs_before}\n"));
            assert_ran_because(&project.run(&[]), "lint", INPUTS_CHANGED, case);
            assert_eq!(project.count("lint"), runs_before + 3, "{case:?} {target}");
        }
    }
}

#[test]
fn change_check_on_the_project_folder_uses_the_default_scope() {
    for case in ALL_CASES {
        let config = one_step(
            "lint",
            "command: \"{count:lint}\"\ncheck: {type: change, target: .}",
        );
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&[]), "lint", case);
        project.edit("dist/ignored.js", "ignored");
        assert_satisfied(&project.run(&[]), "lint", case);

        project.edit("anywhere/new.txt", "added");

        assert_ran_because(&project.run(&[]), "lint", INPUTS_CHANGED, case);
        assert_satisfied(&project.run(&[]), "lint", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn change_check_on_the_project_folder_compares_settings_when_files_are_left_out() {
    for case in ALL_CASES {
        let config = one_step(
            "lint",
            "command: \"{count:lint}\"\nresult_key: {env: [LINT_LEVEL], files: false}\ncheck: {type: change, target: .}",
        );
        let project = ReuseProject::new(case, "", &config);
        let basic = [("LINT_LEVEL", "basic")];
        assert_ran(&project.run_with_env(&[], &basic), "lint", case);

        project.edit("src/lib.rs", "pub fn second() {}\n");
        assert_satisfied(&project.run_with_env(&[], &basic), "lint", case);

        let strict = project.run_with_env(&[], &[("LINT_LEVEL", "strict")]);
        assert_ran_because(&strict, "lint", INPUTS_CHANGED, case);
    }
}

#[test]
fn change_check_on_the_project_folder_has_no_verdict_without_a_passing_local_run() {
    let config = lint_comparing_its_inputs("check: {type: change, target: .}");
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &config);
        assert_ran_because(&project.run(&[]), "lint", NO_RESULT, case);
        assert_satisfied(&project.run(&[]), "lint", case);

        project.set_flag("fail");
        let failed = project.run(&["--force", "lint"]);
        assert_eq!(failed.exit_code, Some(1), "{case:?}");
        project.clear_flag("fail");

        let reason = "failed seconds ago with the same inputs";
        assert_ran_because(&project.run(&[]), "lint", reason, case);
        assert_satisfied(&project.run(&[]), "lint", case);
    }
    for case in TREE_CASES {
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&[]), "lint", case);

        let worktree = project.add_worktree("feature");
        assert_reused(&project.run_in(&worktree, &[], &[]), "lint", case);
        edit_in(&worktree, "src/lib.rs", "pub fn second() {}\n");
        let report = project.run_in(&worktree, &[], &[]);
        assert_ran_because(&report, "lint", NO_RESULT, case);
        assert_satisfied(&project.run_in(&worktree, &[], &[]), "lint", case);
        assert_satisfied(&project.run(&[]), "lint", case);
    }
}

#[test]
fn project_folder_check_runs_while_its_inputs_cannot_be_read() {
    for case in ALL_CASES {
        for (conditions, prefix) in [
            ("check: {type: change, target: .}", ""),
            (
                "satisfied_when: [{type: change, target: .}]",
                "satisfied_when gave no verdict: ",
            ),
        ] {
            let project = ReuseProject::new(
                case,
                "  state:\n    mode: {mode}\n    key:\n      commands: [\"cat '{outside}version'\"]",
                &lint_comparing_its_inputs(conditions),
            );
            fs::write(project.outside("version"), "1.0").unwrap();
            assert_ran(&project.run(&[]), "lint", case);
            assert_satisfied(&project.run(&[]), "lint", case);

            project.clear_flag("version");

            for expected_runs in [2, 3] {
                let report = project.run(&[]);
                assert_ran(&report, "lint", case);
                let reason = report.reason("lint");
                assert!(reason.starts_with(prefix), "{case:?}: {reason}");
                assert!(reason.contains("cat '"), "{case:?}: {reason}");
                assert_eq!(project.count("lint"), expected_runs, "{case:?}");
            }
        }
    }
}

#[test]
fn project_folder_check_supports_on_change() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            &lint_comparing_its_inputs("check: {type: change, target: ., on_change: fail}"),
        );
        assert_ran(&project.run(&[]), "lint", case);
        assert_satisfied(&project.run(&[]), "lint", case);
        project.edit("src/lib.rs", "pub fn second() {}\n");
        let reason = "check failed: \u{2717} the step's inputs changed unexpectedly";
        assert_ran_because(&project.run(&[]), "lint", reason, case);

        let project = ReuseProject::new(
            case,
            "",
            &lint_comparing_its_inputs(
                "check: {type: change, target: ., on_change: require, require_step: deps}",
            ),
        );
        assert_ran(&project.run(&[]), "lint", case);
        assert_reused(&project.run(&[]), "lint", case);
        project.edit("src/lib.rs", "pub fn second() {}\n");
        assert_ran_because(&project.run(&[]), "lint", CHANGED_SINCE, case);
    }
}

#[test]
fn project_folder_check_works_in_satisfied_when_and_groups() {
    for case in ALL_CASES {
        for (conditions, reason) in [
            (
                "satisfied_when: [{type: change, target: .}]",
                "satisfied_when failed: \u{25B3} the step's inputs changed - step will run",
            ),
            (
                "check: {type: any, checks: [{type: change, target: .}, {type: change, target: ., on_change: fail}]}",
                "check failed: \u{25B3} the step's inputs changed - step will run, \u{2717} the step's inputs changed unexpectedly",
            ),
            (
                "check: {type: all, checks: [{type: presence, target: Cargo.toml, kind: file}, {type: change, target: .}]}",
                INPUTS_CHANGED,
            ),
        ] {
            let project = ReuseProject::new(case, "", &lint_comparing_its_inputs(conditions));
            assert_ran(&project.run(&[]), "lint", case);
            assert_satisfied(&project.run(&[]), "lint", case);

            project.edit("src/lib.rs", "pub fn second() {}\n");

            assert_ran_because(&project.run(&[]), "lint", reason, case);
            assert_satisfied(&project.run(&[]), "lint", case);
        }
    }
}

#[test]
fn named_project_folder_check_compares_the_scope_of_the_step_that_wrote_it() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  generate:
    command: "{count:generate}"
    input_files: ["src/**"]
    check: {type: change, name: inputs, target: .}
  publish:
    command: "{count:publish}"
    input_files: ["docs/**"]
    depends_on: [generate]
    satisfied_when: [{ref: generate.inputs}]
workflows:
  default:
    steps: [generate, publish]
"#,
        );
        assert_ran(&project.run(&[]), "publish", case);
        let unchanged = project.run(&[]);
        assert_satisfied(&unchanged, "generate", case);
        assert_satisfied(&unchanged, "publish", case);

        project.edit("docs/guide.md", "# Second\n");
        assert_satisfied(&project.run(&[]), "publish", case);

        project.edit("src/lib.rs", "pub fn second() {}\n");
        let changed = project.run(&[]);
        assert_ran(&changed, "generate", case);
        let reason = "satisfied_when failed: 'generate.inputs' failed";
        assert_ran_because(&changed, "publish", reason, case);
    }
}

#[test]
fn project_folder_check_works_as_a_precondition() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &lint_comparing_its_inputs(""));
        let guarded = lint_comparing_its_inputs("precondition: {type: change, target: .}");
        project.configure("", &guarded);
        let blocked = project.run(&[]);
        assert_eq!(blocked.exit_code, Some(6), "{case:?}");

        project.configure("", &lint_comparing_its_inputs(""));
        assert_ran(&project.run(&[]), "lint", case);
        project.configure("", &guarded);
        assert_ran(&project.run(&["--force", "lint"]), "lint", case);

        project.edit("src/lib.rs", "pub fn second() {}\n");
        let blocked = project.run(&["--force", "lint"]);
        assert_eq!(blocked.exit_code, Some(6), "{case:?}");
        assert_eq!(
            blocked.step("lint")["block_reason"],
            "precondition_failed",
            "{case:?}"
        );
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn project_folder_check_is_kept_with_fresh() {
    for case in ALL_CASES {
        let config = lint_comparing_its_inputs("check: {type: change, target: .}");
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&[]), "lint", case);

        assert_satisfied(&project.run(&["--fresh"]), "lint", case);
    }
}

#[test]
fn setting_that_cannot_apply_to_the_project_folder_is_a_config_error() {
    let case = FOLDER_CASES[0];
    let project = ReuseProject::new(case, "", &lint_comparing_its_inputs(""));
    let absolute = project.root.to_str().unwrap().to_string();
    for (setting, value) in [
        ("baseline", "first_run"),
        ("baseline_snapshot", "before"),
        ("baseline_git", "main"),
        ("scope", "workflow"),
        ("size_limit", "10"),
    ] {
        for target in [".", "./", &absolute] {
            let check =
                format!("check: {{type: change, target: \"{target}\", {setting}: {value}}}");
            project.configure("", &lint_comparing_its_inputs(&check));
            let message = format!(
                "Step 'lint' check compares the step's own inputs with its last run in this folder (target '.'), so it can't use {setting}"
            );

            let (exit_code, printed) = project.bivvy(&["run", "--non-interactive"]);
            assert_eq!(exit_code, Some(2), "{check}: {printed}");
            assert!(printed.contains(&message), "{check}: {printed}");

            let (exit_code, printed) = project.bivvy(&["lint"]);
            assert_eq!(exit_code, Some(1), "{check}: {printed}");
            assert!(printed.contains(setting), "{check}: {printed}");
        }
    }
    assert_eq!(project.count("lint"), 0);
}

#[test]
fn snapshot_says_that_the_project_folder_has_none() {
    let config = lint_comparing_its_inputs("check: {type: change, target: .}");
    let project = ReuseProject::new(FOLDER_CASES[0], "", &config);

    let (exit_code, printed) = project.bivvy(&["snapshot", "before"]);

    assert_eq!(exit_code, Some(0), "{printed}");
    assert!(
        printed.contains("Step 'lint' compares '.' with its last run, so it has no snapshot."),
        "{printed}"
    );
    let (_, listed) = project.bivvy(&["snapshot", "list"]);
    assert!(listed.contains("No named snapshots."), "{listed}");
}
