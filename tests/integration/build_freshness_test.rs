//! Tests for a build that is skipped only while its output is there and current.

use std::fs;

#[cfg(unix)]
use crate::reuse_project::ForcedRun;
use crate::reuse_project::{
    assert_ran_because, assert_satisfied, edit_in, Case, ReuseProject, ALL_CASES, INPUTS_CHANGED,
    NO_RESULT, TREE_CASES,
};

const BUILD: &str = r#"
steps:
  build:
    command: "{count:build}; if [ -f '{outside}wait' ]; then touch '{outside}started'; i=0; while [ -f '{outside}wait' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; fi; test ! -f '{outside}fail' && mkdir -p dist && cat src/lib.rs lib/util.js > dist/app.js"
    input_files: ["!dist/**"]
    run_lock: false
    checks:
      - {type: presence, target: dist/app.js, kind: file}
      - {type: change, target: "."}
workflows:
  default:
    steps: [build]
"#;
const OUTPUT: &str = "dist/app.js";
const OUTPUT_MISSING: &str = "check failed: \u{2717} dist/app.js not found";

/// A built project whose output folder is not in `.gitignore`.
fn built_project(case: Case) -> ReuseProject {
    let project = ReuseProject::new(case, "", BUILD);
    project.edit(".gitignore", "node_modules/\n");
    project.edit("lib/util.js", "first\n");
    project.git(&["add", "."]);
    project.git(&["commit", "-m", "Add util"]);
    assert_ran_because(&project.run(&[]), "build", OUTPUT_MISSING, case);
    assert!(project.root.join(OUTPUT).exists());
    project
}

#[test]
fn unchanged_build_is_skipped() {
    for case in ALL_CASES {
        let project = built_project(case);

        assert_satisfied(&project.run(&[]), "build", case);
        project.edit("dist/extra.js", "not an input");
        assert_satisfied(&project.run(&[]), "build", case);
        project.git(&["commit", "--allow-empty", "-m", "Change no file"]);
        assert_satisfied(&project.run(&[]), "build", case);

        assert_eq!(project.count("build"), 1, "{case:?}");
    }
}

#[test]
fn build_runs_after_an_edit_in_a_folder_nobody_listed() {
    for case in ALL_CASES {
        let project = built_project(case);

        project.edit("lib/util.js", "second\n");
        assert_ran_because(&project.run(&[]), "build", INPUTS_CHANGED, case);
        assert!(project.read(OUTPUT).contains("second"), "{case:?}");
        assert_satisfied(&project.run(&[]), "build", case);

        project.edit("assets/new.txt", "added");
        assert_ran_because(&project.run(&[]), "build", INPUTS_CHANGED, case);
        assert_satisfied(&project.run(&[]), "build", case);
        assert_eq!(project.count("build"), 3, "{case:?}");
    }
}

#[test]
fn build_runs_when_its_output_is_missing() {
    for case in ALL_CASES {
        let project = built_project(case);

        fs::remove_file(project.root.join(OUTPUT)).unwrap();

        assert_ran_because(&project.run(&[]), "build", OUTPUT_MISSING, case);
        assert!(project.root.join(OUTPUT).exists(), "{case:?}");
        assert_satisfied(&project.run(&[]), "build", case);
    }
}

#[test]
fn build_runs_in_a_new_worktree() {
    for case in ALL_CASES {
        let project = built_project(case);

        let worktree = project.add_worktree("feature");
        assert!(!worktree.join(OUTPUT).exists());
        let report = project.run_in(&worktree, &[], &[]);
        assert_ran_because(&report, "build", OUTPUT_MISSING, case);
        assert!(worktree.join(OUTPUT).exists(), "{case:?}");
        assert_satisfied(&project.run_in(&worktree, &[], &[]), "build", case);

        let copied = project.add_worktree("copied");
        edit_in(&copied, OUTPUT, "copied from somewhere");
        let reason = if TREE_CASES.iter().any(|tree| tree.mode == case.mode) {
            "the step has not run in this folder"
        } else {
            NO_RESULT
        };
        let report = project.run_in(&copied, &[], &[]);
        assert_ran_because(&report, "build", reason, case);
        assert_eq!(project.count("build"), 3, "{case:?}");
    }
}

#[test]
fn build_runs_again_after_it_failed() {
    for case in ALL_CASES {
        let project = built_project(case);
        project.edit("lib/util.js", "second\n");
        project.set_flag("fail");
        assert_eq!(project.run(&[]).exit_code, Some(1), "{case:?}");
        project.clear_flag("fail");

        let reason = "failed seconds ago with the same inputs";
        assert_ran_because(&project.run(&[]), "build", reason, case);
        assert!(project.read(OUTPUT).contains("second"), "{case:?}");
        assert_satisfied(&project.run(&[]), "build", case);
    }
}

#[cfg(unix)]
#[test]
fn build_runs_again_after_it_was_killed() {
    for case in ALL_CASES {
        let project = built_project(case);

        ForcedRun::start(&project, "build").kill();

        let reason = "the last run in this folder was interrupted";
        assert_ran_because(&project.run(&[]), "build", reason, case);
        assert_satisfied(&project.run(&[]), "build", case);
        assert_eq!(project.count("build"), 3, "{case:?}");
    }
}

#[test]
fn build_runs_after_a_failed_edit_is_reverted() {
    for case in ALL_CASES {
        let project = built_project(case);
        project.edit("lib/util.js", "broken\n");
        project.set_flag("fail");
        assert_eq!(project.run(&[]).exit_code, Some(1), "{case:?}");
        project.clear_flag("fail");

        project.edit("lib/util.js", "first\n");

        let reason = "the last run in this folder failed";
        assert_ran_because(&project.run(&[]), "build", reason, case);
        assert_satisfied(&project.run(&[]), "build", case);
        assert_eq!(project.count("build"), 3, "{case:?}");
    }
}
