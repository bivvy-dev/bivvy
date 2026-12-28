//! Tests for which recorded passes meet a requirement.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use crate::reuse_project::ForcedRun;
use crate::reuse_project::{
    assert_ran, assert_ran_because, edit_in, ReuseProject, ALL_CASES, CHANGED_SINCE, FOLDER_CASES,
    NO_RESULT, TREE_CASES,
};

use super::{
    assert_blocked, follow, follow_in, no_valid_pass, FORCE_LINT, ONLY_LINT, STEP_LINT,
    TEST_NEEDS_LINT,
};

#[test]
fn force_and_force_all_do_not_bypass_requires_passed() {
    let attempts: [(&[&str], &str); 5] = [
        (&["--only", "test", "--force", "test"], ONLY_LINT),
        (&["--only", "test", "--force-all"], ONLY_LINT),
        (&["--step", "test", "--force", "test"], STEP_LINT),
        (&["--step", "test", "--force-all"], STEP_LINT),
        (&["--workflow", "release", "--force-all"], STEP_LINT),
    ];
    for case in ALL_CASES {
        for (args, command) in attempts {
            let project = ReuseProject::new(case, "", TEST_NEEDS_LINT);

            let reason = no_valid_pass("lint", NO_RESULT, command);
            let blocked = project.run(args);
            assert_blocked(&blocked, "test", &reason, case);
            assert_eq!(project.count("test"), 0, "{case:?} {args:?}");

            assert_ran(&follow(&project, &blocked, "test"), "lint", case);
            assert_ran(&project.run(args), "test", case);
            assert_eq!(project.count("test"), 1, "{case:?} {args:?}");
        }
    }
}

#[test]
fn force_in_the_step_or_the_workflow_does_not_bypass_requires_passed() {
    let step_force = TEST_NEEDS_LINT.replace(
        "requires_passed: [lint]",
        "requires_passed: [lint]\n    force: true",
    );
    let workflow_force = TEST_NEEDS_LINT.replace(
        "steps: [test, lint]",
        "steps: [test, lint]\n    force: [test]",
    );
    let included_workflow_force = TEST_NEEDS_LINT.replace(
        "steps: [test, lint]",
        "steps: [workflow: checks]\n  checks:\n    steps: [test, lint]\n    force: [test]",
    );
    for case in ALL_CASES {
        for config in [&step_force, &workflow_force, &included_workflow_force] {
            let project = ReuseProject::new(case, "", config);

            let reason = no_valid_pass("lint", NO_RESULT, ONLY_LINT);
            assert_blocked(&project.run(&["--only", "test"]), "test", &reason, case);
            assert_eq!(project.count("test"), 0, "{case:?}");

            assert_ran(&project.run(&["--only", "lint"]), "lint", case);
            for expected_runs in [1, 2] {
                assert_ran(&project.run(&["--only", "test"]), "test", case);
                assert_eq!(project.count("test"), expected_runs, "{case:?}");
            }
        }
    }
}

#[test]
fn step_flag_enforces_the_rule() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", TEST_NEEDS_LINT);

        let reason = no_valid_pass("lint", NO_RESULT, STEP_LINT);
        assert_blocked(&project.run(&["--step", "test"]), "test", &reason, case);
        assert_eq!(project.count("test"), 0, "{case:?}");

        let both = project.run(&["--step", "test,lint"]);
        assert_ran(&both, "lint", case);
        assert_ran(&both, "test", case);
    }
}

#[test]
fn required_step_outside_the_run_blocks_with_exit_6() {
    let runs_without_lint: [(&[&str], &str); 3] = [
        (&["--only", "test"], ONLY_LINT),
        (
            &["--skip", "lint", "--skip-behavior", "skip_only"],
            ONLY_LINT,
        ),
        (&["--workflow", "release"], STEP_LINT),
    ];
    for case in ALL_CASES {
        for (args, command) in runs_without_lint {
            let project = ReuseProject::new(case, "", TEST_NEEDS_LINT);

            let reason = no_valid_pass("lint", NO_RESULT, command);
            assert_blocked(&project.run(args), "test", &reason, case);
            assert_eq!(project.count("lint"), 0, "{case:?} {args:?}");
            assert_eq!(project.count("test"), 0, "{case:?} {args:?}");

            follow(&project, &project.run(args), "test");
            assert_ran(&project.run(args), "test", case);
        }
    }
}

#[test]
fn works_without_tree_mode() {
    for case in FOLDER_CASES {
        for project in [
            ReuseProject::new(case, "", TEST_NEEDS_LINT),
            ReuseProject::without_git(case, "", TEST_NEEDS_LINT),
        ] {
            let first = project.run(&[]);
            assert_ran(&first, "lint", case);
            assert_ran(&first, "test", case);

            project.edit("src/lib.rs", "pub fn second() {}\n");
            let reason = no_valid_pass("lint", CHANGED_SINCE, ONLY_LINT);
            assert_blocked(&project.run(&["--only", "test"]), "test", &reason, case);

            assert_ran(&project.run(&["--only", "lint"]), "lint", case);
            assert_ran(&project.run(&["--only", "test"]), "test", case);
            assert_eq!(project.count("test"), 2, "{case:?}");
        }
    }
}

#[test]
fn workflow_and_environment_overrides_can_change_the_required_steps() {
    let workflow = TEST_NEEDS_LINT.replace(
        "steps: [test]\n",
        "steps: [test]\n    overrides:\n      test:\n        requires_passed: []\n",
    );
    let environment = TEST_NEEDS_LINT.replace(
        "requires_passed: [lint]",
        "requires_passed: [lint]\n    environments: {ci: {requires_passed: []}}",
    );
    for case in ALL_CASES {
        for (config, without_requirement) in [
            (&workflow, ["--workflow", "release"]),
            (&environment, ["--env", "ci"]),
        ] {
            let project = ReuseProject::new(case, "", config);

            let reason = no_valid_pass("lint", NO_RESULT, ONLY_LINT);
            assert_blocked(&project.run(&["--only", "test"]), "test", &reason, case);
            let mut args = without_requirement.to_vec();
            args.extend(["--only", "test"]);
            assert_ran(&project.run(&args), "test", case);
            assert_eq!(project.count("lint"), 0, "{case:?}");
        }
    }
}

#[test]
fn required_step_with_alternative_file_names_does_not_block() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            &TEST_NEEDS_LINT.replacen(
                "input_files: [\"src/**\"]",
                "input_files: [\"package-lock.json\", \"yarn.lock\"]",
                1,
            ),
        );
        project.edit("package-lock.json", "{}");
        assert_ran(&project.run(&["--only", "lint"]), "lint", case);

        assert_ran(&project.run(&["--only", "test"]), "test", case);

        project.edit("yarn.lock", "# lock\n");
        let reason = no_valid_pass("lint", CHANGED_SINCE, ONLY_LINT);
        assert_blocked(&project.run(&["--only", "test"]), "test", &reason, case);
    }
}

#[test]
fn valid_outcome_pass_in_another_worktree_does_not_rerun() {
    for conditions in [
        "input_files:",
        "check: {type: presence, target: Cargo.toml, kind: file}\n    input_files:",
    ] {
        for case in TREE_CASES {
            let config = TEST_NEEDS_LINT.replacen("input_files:", conditions, 1);
            let project = ReuseProject::new(case, "", &config);
            assert_ran(&project.run(&["--force", "lint"]), "lint", case);
            let worktree = project.add_worktree("feature");
            edit_in(&worktree, "docs/guide.md", "# Other\n");

            let alone = project.run_in(&worktree, &["--only", "test", "--force", "test"], &[]);
            let both = project.run_in(&worktree, &["--force", "test"], &[]);

            assert_ran(&alone, "test", case);
            assert_ran(&both, "test", case);
            assert_eq!(both.step("lint")["ran"], false, "{case:?}");
            assert_eq!(project.count("lint"), 1, "{case:?}");
        }
    }
}

#[test]
fn pass_from_another_worktree_with_missing_output_blocks() {
    let config = TEST_NEEDS_LINT.replacen(
        "command: \"{count:lint}\"",
        "command: \"{count:lint}; mkdir -p dist; touch dist/report.txt\"\n    check: {type: presence, target: dist/report.txt, kind: file}",
        1,
    );
    for case in TREE_CASES {
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&["--only", "lint"]), "lint", case);
        let worktree = project.add_worktree("feature");

        let alone = project.run_in(&worktree, &["--only", "test"], &[]);
        let missing = "check failed: \u{2717} dist/report.txt not found";
        assert_blocked(
            &alone,
            "test",
            &no_valid_pass("lint", missing, ONLY_LINT),
            case,
        );
        assert_eq!(project.count("test"), 0, "{case:?}");

        let both = project.run_in(&worktree, &[], &[]);
        assert_ran(&both, "lint", case);
        assert_ran(&both, "test", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");

        fs::remove_dir_all(worktree.join("dist")).unwrap();
        assert_ran(
            &follow_in(&project, &worktree, &alone, "test"),
            "lint",
            case,
        );
    }
}

#[test]
fn required_output_dependent_step_with_unverified_local_state_runs_here() {
    let config = TEST_NEEDS_LINT.replacen(
        "command: \"{count:lint}\"",
        r#"command: "{count:lint}; mkdir -p dist; printf 'built' > dist/report.txt"
    checks:
      - {type: presence, target: dist/report.txt, kind: file}
      - {type: change, target: src/lib.rs}"#,
        1,
    );
    for case in TREE_CASES {
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&["--only", "lint"]), "lint", case);
        let worktree = project.add_worktree("feature");
        edit_in(&worktree, "dist/report.txt", "copied");

        let not_run_here = "the step has not run in this folder";
        assert_blocked(
            &project.run_in(&worktree, &["--only", "test"], &[]),
            "test",
            &no_valid_pass("lint", not_run_here, ONLY_LINT),
            case,
        );

        let both = project.run_in(&worktree, &[], &[]);
        assert_ran(&both, "lint", case);
        assert_ran(&both, "test", case);
        let report = fs::read_to_string(worktree.join("dist/report.txt")).unwrap();
        assert_eq!(report, "built", "{case:?}");
    }
}

#[test]
fn verified_shared_output_and_valid_pass_satisfy_requirement() {
    let config = TEST_NEEDS_LINT.replacen(
        "command: \"{count:lint}\"",
        r#"command: "{count:lint}; printf 'verified' > '{outside}artifact'"
    check: {type: execution, command: "grep -q verified '{outside}artifact'"}"#,
        1,
    );
    for case in TREE_CASES {
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&["--only", "lint"]), "lint", case);
        let worktree = project.add_worktree("feature");

        let report = project.run_in(&worktree, &["--only", "test"], &[]);

        assert_ran(&report, "test", case);
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[cfg(unix)]
#[test]
fn unfinished_local_execution_cannot_certify_required_output() {
    let config = TEST_NEEDS_LINT.replacen(
        "command: \"{count:lint}\"",
        r#"command: "{count:lint}; mkdir -p dist; touch dist/report.txt; if [ -f '{outside}wait' ]; then touch '{outside}started'; i=0; while [ -f '{outside}wait' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; fi"
    check: {type: presence, target: dist/report.txt, kind: file}"#,
        1,
    );
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &config);
        let first = project.run(&[]);
        assert_ran(&first, "lint", case);
        assert_ran(&first, "test", case);

        ForcedRun::start(&project, "lint").kill();
        assert!(project.root.join("dist/report.txt").exists(), "{case:?}");

        let interrupted = "the last run in this folder was interrupted";
        let reason = no_valid_pass("lint", interrupted, FORCE_LINT);
        let alone = project.run(&["--only", "test", "--force", "test"]);
        assert_blocked(&alone, "test", &reason, case);

        let both = project.run(&["--force", "test"]);
        assert_ran_because(
            &both,
            "lint",
            &format!("a later step needs it to have passed: {interrupted}"),
            case,
        );
        assert_ran(&both, "test", case);
        assert_eq!(project.count("lint"), 3, "{case:?}");

        ForcedRun::start(&project, "lint").kill();
        assert_ran(&follow(&project, &alone, "test"), "lint", case);
        let forced = project.run(&["--only", "test", "--force", "test"]);
        assert_ran(&forced, "test", case);
    }
}

fn saved_state(home: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut folders: Vec<PathBuf> = ["projects", "repos"]
        .iter()
        .map(|scope| home.join(".bivvy").join(scope))
        .filter(|folder| folder.exists())
        .collect();
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let content = fs::read(&path).unwrap();
                files.insert(path, content);
            }
        }
    }
    files
}

#[test]
fn dry_run_reports_the_block_and_writes_nothing() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", TEST_NEEDS_LINT);

        let both = project.run(&["--dry-run"]);
        assert_eq!(both.exit_code, Some(0), "{case:?}: {}", both.stderr);
        for step in ["lint", "test"] {
            assert_eq!(both.step(step)["decision"], "dry_run", "{case:?}");
        }
        assert_eq!(saved_state(&project.home), BTreeMap::new(), "{case:?}");

        assert_ran(&project.run(&["--only", "lint"]), "lint", case);
        let allowed = project.run(&["--dry-run", "--only", "test"]);
        assert_eq!(allowed.exit_code, Some(0), "{case:?}");
        assert_eq!(allowed.step("test")["decision"], "dry_run", "{case:?}");

        project.edit("src/lib.rs", "pub fn second() {}\n");
        let before = saved_state(&project.home);
        assert_blocked(
            &project.run(&["--dry-run", "--only", "test"]),
            "test",
            &no_valid_pass("lint", CHANGED_SINCE, ONLY_LINT),
            case,
        );
        assert_eq!(saved_state(&project.home), before, "{case:?}");
        assert_eq!(project.count("lint"), 1, "{case:?}");
        assert_eq!(project.count("test"), 0, "{case:?}");
    }
}

#[test]
fn required_step_satisfied_by_a_named_check_is_evaluated_outside_the_run() {
    let config = TEST_NEEDS_LINT.replacen(
        "command: \"{count:lint}\"",
        r#"command: "{count:lint}; mkdir -p dist; touch dist/report.txt"
    check: {type: presence, name: reported, target: dist/report.txt, kind: file}
    satisfied_when: [{ref: reported}, {ref: lint.reported}]"#,
        1,
    );
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&["--only", "lint"]), "lint", case);
        assert_ran(&project.run(&["--only", "test"]), "test", case);

        fs::remove_file(project.root.join("dist/report.txt")).unwrap();
        assert_blocked(
            &project.run(&["--only", "test"]),
            "test",
            &no_valid_pass(
                "lint",
                "satisfied_when failed: 'reported' failed, 'lint.reported' failed",
                ONLY_LINT,
            ),
            case,
        );
    }
}
