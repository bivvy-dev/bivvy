//! Tests for when a recorded pass is reused and when the step runs again.

use std::fs;
#[cfg(unix)]
use std::time::Duration;

use chrono::TimeDelta;
use serde_json::Value;

#[cfg(unix)]
use crate::reuse_project::ForcedRun;
use crate::reuse_project::{
    assert_ran, assert_ran_because, assert_reused, edit_in, ReuseProject, ALL_CASES, CHANGED_SINCE,
    FOLDER_CASES, NO_RESULT, TREE_CASES,
};
use crate::support::{bivvy_cmd, combined_output};

const SOURCE_LINT: &str = r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
workflows:
  default:
    steps: [lint]
"#;

const DEFAULT_SCOPE_LINT: &str = r#"
steps:
  lint:
    command: "{count:lint}"
workflows:
  default:
    steps: [lint]
"#;

const LINT_THAT_CAN_FAIL: &str = r#"
steps:
  lint:
    command: "{count:lint}; test ! -f '{outside}fail'"
    input_files: ["src/**"]
workflows:
  default:
    steps: [lint]
"#;

fn recorded_outcomes(results: &Value, step: &str) -> Vec<String> {
    results["steps"][step]
        .as_object()
        .into_iter()
        .flat_map(|records| records.values())
        .map(|record| record["result"].as_str().unwrap().to_string())
        .collect()
}

fn last_run_outcome(results: &Value, step: &str) -> String {
    let folders = results["last_runs"][step].as_object().unwrap();
    assert_eq!(folders.len(), 1, "{results}");
    let last_run = folders.values().next().unwrap();
    last_run["outcome"].as_str().unwrap().to_string()
}

#[test]
fn lint_pass_is_reused_in_another_worktree() {
    for case in TREE_CASES {
        let project = ReuseProject::new(case, "", DEFAULT_SCOPE_LINT);
        assert_ran(&project.run(&[]), "lint", case);

        let worktree = project.add_worktree("feature");

        assert_reused(&project.run_in(&worktree, &[], &[]), "lint", case);
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[test]
fn folder_mode_keeps_results_of_worktrees_apart() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(case, "", DEFAULT_SCOPE_LINT);
        assert_ran(&project.run(&[]), "lint", case);

        let worktree = project.add_worktree("feature");

        assert_ran_because(
            &project.run_in(&worktree, &[], &[]),
            "lint",
            NO_RESULT,
            case,
        );
        assert_reused(&project.run_in(&worktree, &[], &[]), "lint", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn relevant_change_reruns() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", SOURCE_LINT);
        assert_ran(&project.run(&[]), "lint", case);

        project.edit("src/lib.rs", "pub fn second() {}\n");
        assert_ran_because(&project.run(&[]), "lint", CHANGED_SINCE, case);

        project.edit("src/added.rs", "pub fn added() {}\n");
        assert_ran_because(&project.run(&[]), "lint", CHANGED_SINCE, case);

        fs::remove_file(project.root.join("src/added.rs")).unwrap();
        assert_reused(&project.run(&[]), "lint", case);
        assert_eq!(project.count("lint"), 3, "{case:?}");
    }
}

#[test]
fn unrelated_change_does_not_rerun() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", SOURCE_LINT);
        assert_ran(&project.run(&[]), "lint", case);

        project.edit("docs/guide.md", "# Second\n");

        assert_reused(&project.run(&[]), "lint", case);
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[test]
fn changed_input_reruns_although_the_lock_file_is_unchanged() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  install:
    command: "{count:install}"
    input_files: ["package.json", "package-lock.json"]
workflows:
  default:
    steps: [install]
"#,
        );
        project.edit("package.json", "{}");
        project.edit("package-lock.json", "{}");
        assert_ran(&project.run(&[]), "install", case);

        project.edit("package.json", "{\"name\": \"demo\"}");

        assert_ran_because(&project.run(&[]), "install", CHANGED_SINCE, case);
        assert_eq!(project.count("install"), 2, "{case:?}");
    }
}

#[test]
fn changed_input_reruns_inside_the_rerun_window() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
    rerun_window: "4h"
workflows:
  default:
    steps: [lint]
"#,
        );
        assert_ran(&project.run(&[]), "lint", case);

        project.edit("src/lib.rs", "pub fn second() {}\n");

        assert_ran_because(&project.run(&[]), "lint", CHANGED_SINCE, case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn default_input_change_reruns_inside_window_in_local_mode() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(case, "", DEFAULT_SCOPE_LINT);
        assert_ran(&project.run(&[]), "lint", case);

        project.edit("docs/guide.md", "# Second\n");

        assert_ran_because(&project.run(&[]), "lint", CHANGED_SINCE, case);
        assert_reused(&project.run(&[]), "lint", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn lint_with_a_change_check_reuses_a_pass_in_another_worktree() {
    for case in TREE_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
    check: {type: change, target: src/lib.rs}
workflows:
  default:
    steps: [lint]
"#,
        );
        assert_ran(&project.run(&[]), "lint", case);

        let worktree = project.add_worktree("feature");

        assert_reused(&project.run_in(&worktree, &[], &[]), "lint", case);
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[test]
fn absent_alternative_file_does_not_force_a_run() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  install:
    command: "{count:install}"
    input_files: ["package-lock.json", "yarn.lock"]
workflows:
  default:
    steps: [install]
"#,
        );
        project.edit("package-lock.json", "{}");
        assert_ran(&project.run(&[]), "install", case);

        assert_reused(&project.run(&[]), "install", case);

        project.edit("yarn.lock", "# lock\n");
        assert_ran_because(&project.run(&[]), "install", CHANGED_SINCE, case);
        assert_eq!(project.count("install"), 2, "{case:?}");
    }
}

#[test]
fn outcome_only_step_reuses_valid_pass() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", DEFAULT_SCOPE_LINT);

        assert_ran_because(&project.run(&[]), "lint", NO_RESULT, case);
        assert_reused(&project.run(&[]), "lint", case);

        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[test]
fn fresh_and_reuse_false_ignore_recorded_passes() {
    let ignored = "recorded results are not being used";
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", SOURCE_LINT);
        assert_ran(&project.run(&[]), "lint", case);
        assert_ran_because(&project.run(&["--fresh"]), "lint", ignored, case);
        assert_reused(&project.run(&[]), "lint", case);

        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
    reuse_recorded_result: false
workflows:
  default:
    steps: [lint]
"#,
        );
        assert_ran(&project.run(&[]), "lint", case);
        assert_ran_because(&project.run(&[]), "lint", ignored, case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn reuse_true_changes_nothing() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
    reuse_recorded_result: true
workflows:
  default:
    steps: [lint]
"#,
        );
        assert_ran(&project.run(&[]), "lint", case);
        assert_reused(&project.run(&[]), "lint", case);

        project.edit("src/lib.rs", "pub fn second() {}\n");
        assert_ran(&project.run(&[]), "lint", case);
    }
}

#[test]
fn global_state_key_change_invalidates_default_fingerprint() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "  state:\n    mode: {mode}\n    key:\n      env: [BUILD_PROFILE]",
            DEFAULT_SCOPE_LINT,
        );
        let debug = [("BUILD_PROFILE", "debug")];
        assert_ran(&project.run_with_env(&[], &debug), "lint", case);
        assert_reused(&project.run_with_env(&[], &debug), "lint", case);

        let release = project.run_with_env(&[], &[("BUILD_PROFILE", "release")]);

        assert_ran_because(&release, "lint", CHANGED_SINCE, case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn default_unknown_fingerprint_cannot_reuse_old_window() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "  state:\n    mode: {mode}\n    key:\n      commands: [\"cat '{outside}version'\"]",
            DEFAULT_SCOPE_LINT,
        );
        fs::write(project.outside("version"), "1.0").unwrap();
        assert_ran(&project.run(&[]), "lint", case);
        assert_reused(&project.run(&[]), "lint", case);

        project.clear_flag("version");

        for expected_runs in [2, 3] {
            let report = project.run(&[]);
            assert_ran(&report, "lint", case);
            assert!(
                report.reason("lint").contains("cat '"),
                "{case:?}: {}",
                report.reason("lint")
            );
            assert_eq!(project.count("lint"), expected_runs, "{case:?}");
        }
    }
}

#[test]
fn newer_failure_is_not_bypassed_after_an_unrelated_change() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", LINT_THAT_CAN_FAIL);
        assert_ran(&project.run(&[]), "lint", case);

        project.set_flag("fail");
        assert_eq!(project.run(&["--force", "lint"]).exit_code, Some(1));
        project.clear_flag("fail");
        project.edit("docs/guide.md", "# Second\n");

        assert_ran_because(
            &project.run(&[]),
            "lint",
            "failed seconds ago with the same inputs",
            case,
        );
        assert_eq!(project.count("lint"), 3, "{case:?}");
    }
}

#[test]
fn failure_in_another_worktree_with_the_same_inputs_reruns_here() {
    for case in TREE_CASES {
        let project = ReuseProject::new(case, "", LINT_THAT_CAN_FAIL);
        assert_ran(&project.run(&[]), "lint", case);
        let worktree = project.add_worktree("feature");
        edit_in(&worktree, "docs/guide.md", "# Other\n");

        project.set_flag("fail");
        let failed = project.run_in(&worktree, &["--force", "lint"], &[]);
        assert_eq!(failed.exit_code, Some(1), "{case:?}");
        project.clear_flag("fail");

        assert_ran_because(
            &project.run(&[]),
            "lint",
            "failed seconds ago with the same inputs",
            case,
        );
    }
}

#[test]
fn inputs_changed_during_the_run_are_not_recorded_as_a_pass() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  install:
    command: "{count:install}; printf 'locked' > package-lock.json"
    input_files: ["package-lock.json"]
workflows:
  default:
    steps: [install]
"#,
        );
        project.edit("package-lock.json", "old");

        assert_ran(&project.run(&[]), "install", case);
        assert_eq!(
            recorded_outcomes(&project.saved_results(), "install"),
            Vec::<String>::new(),
            "{case:?}"
        );
        assert_ran(&project.run(&[]), "install", case);
        assert_reused(&project.run(&[]), "install", case);
        assert_eq!(project.count("install"), 2, "{case:?}");
    }
}

#[test]
fn deleted_output_with_a_presence_check_reruns() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  build:
    command: "{count:build}; mkdir -p dist; printf 'app' > dist/app.js"
    check: {type: presence, target: dist/app.js, kind: file}
workflows:
  default:
    steps: [build]
"#,
        );
        assert_ran(&project.run(&[]), "build", case);
        fs::remove_file(project.root.join("dist/app.js")).unwrap();

        assert_ran(&project.run(&[]), "build", case);
        assert!(project.root.join("dist/app.js").exists(), "{case:?}");
        assert_eq!(project.count("build"), 2, "{case:?}");
    }
}

const INSTALL_WITH_INTEGRITY_CHECK: &str = r#"
steps:
  install:
    command: "{count:install}; mkdir -p node_modules; test ! -f '{outside}fail' && printf 'complete' > node_modules/.state"
    input_files: ["src/**"]
    check: {type: execution, command: "grep -q complete node_modules/.state"}
workflows:
  default:
    steps: [install]
"#;

#[test]
fn failed_install_with_unsuitable_output_reruns_even_after_unrelated_edit() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", INSTALL_WITH_INTEGRITY_CHECK);
        project.set_flag("fail");
        assert_eq!(project.run(&[]).exit_code, Some(1), "{case:?}");
        assert!(project.root.join("node_modules").is_dir(), "{case:?}");
        project.clear_flag("fail");
        project.edit("docs/guide.md", "# Second\n");

        assert_ran(&project.run(&[]), "install", case);
        assert_eq!(project.count("install"), 2, "{case:?}");
    }
}

#[test]
fn replaced_or_stale_artifact_reruns_when_suitability_required() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", INSTALL_WITH_INTEGRITY_CHECK);
        assert_ran(&project.run(&[]), "install", case);
        project.edit("node_modules/.state", "stale");

        assert_ran(&project.run(&[]), "install", case);
        assert_eq!(project.read("node_modules/.state"), "complete", "{case:?}");
    }
}

#[test]
fn verified_shared_artifact_avoids_unnecessary_local_rerun() {
    for case in TREE_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  build:
    command: "{count:build}; printf 'verified' > '{outside}artifact'"
    check: {type: execution, command: "grep -q verified '{outside}artifact'"}
workflows:
  default:
    steps: [build]
"#,
        );
        assert_ran(&project.run(&[]), "build", case);
        let worktree = project.add_worktree("feature");

        let report = project.run_in(&worktree, &[], &[]);

        assert_eq!(report.step("build")["ran"], false, "{case:?}");
        assert_eq!(project.count("build"), 1, "{case:?}");
    }
}

#[test]
fn history_fallback_needs_a_passing_run_here_when_the_check_names_an_output() {
    for case in TREE_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  build:
    command: "{count:build}; mkdir -p dist; printf 'app' > dist/app.js"
    input_files: ["src/**"]
    checks:
      - {type: presence, target: dist/app.js, kind: file}
      - {type: change, target: src/lib.rs}
workflows:
  default:
    steps: [build]
"#,
        );
        assert_ran(&project.run(&[]), "build", case);
        let worktree = project.add_worktree("feature");
        edit_in(&worktree, "dist/app.js", "copied");

        assert_ran_because(
            &project.run_in(&worktree, &[], &[]),
            "build",
            "the step has not run in this folder",
            case,
        );
        assert_eq!(project.count("build"), 2, "{case:?}");
    }
}

#[test]
fn project_without_git_reuses_a_pass_and_enforces_requires_passed() {
    for case in ALL_CASES {
        let project = ReuseProject::without_git(case, "", SOURCE_LINT);
        assert_ran(&project.run(&[]), "lint", case);
        assert_reused(&project.run(&[]), "lint", case);
        project.edit("src/lib.rs", "pub fn second() {}\n");
        assert_ran(&project.run(&[]), "lint", case);
    }

    for case in ALL_CASES {
        let project = ReuseProject::without_git(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
  test:
    command: "{count:test}"
    input_files: ["src/**"]
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, test]
"#,
        );
        let blocked = project.run(&["--only", "test"]);
        assert_eq!(blocked.exit_code, Some(6), "{case:?}");
        assert_eq!(
            blocked.step("test")["block_reason"],
            "required_steps_not_passed"
        );

        assert_ran(&project.run(&["--only", "lint"]), "lint", case);
        assert_ran(&project.run(&["--only", "test"]), "test", case);
    }
}

#[test]
fn local_run_state_persisted_before_mutating_hooks() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  install:
    command: "{count:install}"
    before: ["cp \"$HOME\"/.bivvy/*/*/step-results.json '{outside}during-hook.json'"]
workflows:
  default:
    steps: [install]
"#,
        );
        let report = project.run(&[]);
        assert_ran(&report, "install", case);

        let during_hook = fs::read_to_string(project.outside("during-hook.json")).unwrap();
        let during_hook: Value = serde_json::from_str(&during_hook).unwrap();

        assert_eq!(last_run_outcome(&during_hook, "install"), "running");
        assert_eq!(
            last_run_outcome(&project.saved_results(), "install"),
            "pass"
        );
    }
}

#[cfg(unix)]
const INSTALL_THAT_CAN_WAIT: &str = r#"
steps:
  install:
    command: "{count:install}; if [ -f '{outside}wait' ]; then touch '{outside}started'; i=0; while [ -f '{outside}wait' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; fi"
    input_files: ["src/**"]
    run_lock: true
workflows:
  default:
    steps: [install]
"#;

#[cfg(unix)]
#[test]
fn cancelled_install_reruns() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", INSTALL_THAT_CAN_WAIT);
        assert_ran(&project.run(&[]), "install", case);

        let mut install = ForcedRun::start(&project, "install");
        install.signal(libc::SIGINT);
        install.wait();
        drop(install);

        assert_eq!(
            last_run_outcome(&project.saved_results(), "install"),
            "cancelled",
            "{case:?}"
        );
        assert_ran_because(
            &project.run(&[]),
            "install",
            "the last run in this folder was cancelled",
            case,
        );
        assert_reused(&project.run(&[]), "install", case);
    }
}

#[cfg(unix)]
#[test]
fn killed_install_reruns() {
    for case in ALL_CASES {
        let config = INSTALL_THAT_CAN_WAIT.replace("run_lock: true", "run_lock: false");
        let project = ReuseProject::new(case, "", &config);
        assert_ran(&project.run(&[]), "install", case);

        let mut install = ForcedRun::start(&project, "install");
        install.signal(libc::SIGKILL);
        install.wait();
        drop(install);

        assert_ran_because(
            &project.run(&[]),
            "install",
            "the last run in this folder was interrupted",
            case,
        );
        assert_reused(&project.run(&[]), "install", case);
    }
}

#[cfg(unix)]
#[test]
fn run_refused_by_the_run_lock_leaves_the_running_step_recorded() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", INSTALL_THAT_CAN_WAIT);
        let mut install = ForcedRun::start(&project, "install");
        let running = project.saved_results()["last_runs"].clone();

        let refused = bivvy_cmd(&project.root, &project.home)
            .args(["run", "--non-interactive", "--force", "install"])
            .timeout(Duration::from_secs(20))
            .output()
            .unwrap();

        assert_eq!(refused.status.code(), Some(6), "{case:?}");
        assert_eq!(project.saved_results()["last_runs"], running, "{case:?}");
        project.clear_flag("wait");
        assert!(install.wait().success(), "{case:?}");
        assert_eq!(
            last_run_outcome(&project.saved_results(), "install"),
            "pass",
            "{case:?}"
        );
    }
}

#[test]
fn step_does_not_run_when_its_start_cannot_be_saved() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}"
    before: ["{count:hook}"]
    input_files: ["src/**"]
workflows:
  default:
    steps: [lint]
"#,
        );
        assert_ran(&project.run(&[]), "lint", case);
        let results = project.state_file("step-results.json");
        fs::remove_file(&results).unwrap();
        fs::create_dir(&results).unwrap();

        let report = project.run(&[]);

        assert_eq!(report.exit_code, Some(1), "{case:?}");
        assert_eq!(report.step("lint")["decision"], "failed", "{case:?}");
        assert!(
            report.reason("lint").starts_with(&format!(
                "Could not save step results to {}",
                results.display()
            )),
            "{case:?}: {}",
            report.reason("lint")
        );
        assert_eq!(project.count("lint"), 1, "{case:?}");
        assert_eq!(project.count("hook"), 1, "{case:?}");
    }
}

#[test]
fn unsaved_failure_is_reported_and_an_older_pass_is_not_used() {
    for case in TREE_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}; if [ -f '{outside}fail' ]; then for f in \"$HOME\"/.bivvy/*/*/step-results.lock; do rm -f \"$f\"; mkdir \"$f\"; done; exit 1; fi"
    input_files: ["src/**"]
    allow_failure: true
  test:
    command: "{count:test}"
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, test]
"#,
        );
        assert_ran(&project.run(&["--only", "lint"]), "lint", case);
        project.set_flag("fail");

        let report = project.run(&["--force", "lint"]);

        assert_eq!(
            recorded_outcomes(&project.saved_results(), "lint"),
            ["pass"],
            "{case:?}"
        );
        assert!(
            report.stderr.contains("Could not save step results to"),
            "{case:?}: {}",
            report.stderr
        );
        assert_eq!(report.step("lint")["decision"], "failed", "{case:?}");
        assert_eq!(
            report.step("test")["block_reason"],
            "required_steps_not_passed",
            "{case:?}"
        );
        assert_eq!(project.count("test"), 0, "{case:?}");
    }
}

#[test]
fn saved_satisfaction_record_does_not_skip_a_changed_step() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", SOURCE_LINT);
        assert_ran(&project.run(&[]), "lint", case);
        let now = chrono::Utc::now().to_rfc3339();
        let record = serde_json::json!({
            "lint": {
                "satisfied": true,
                "source": "ExecutionHistory",
                "recorded_at": now,
                "evidence": {"HistoricalRun": {"ran_at": now, "exit_code": 0}},
            }
        });
        let file = project
            .state_file("step-results.json")
            .with_file_name("satisfaction.json");
        fs::write(file, record.to_string()).unwrap();

        project.edit("src/lib.rs", "pub fn second() {}\n");

        assert_ran_because(&project.run(&[]), "lint", CHANGED_SINCE, case);
    }
}

#[test]
fn baseline_branch_setting_loads_and_changes_nothing() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "  state:\n    mode: {mode}\n    baseline_branch: trunk",
            SOURCE_LINT,
        );
        assert_ran(&project.run(&[]), "lint", case);
        assert_reused(&project.run(&[]), "lint", case);

        project.edit("src/lib.rs", "pub fn second() {}\n");
        assert_ran_because(&project.run(&[]), "lint", CHANGED_SINCE, case);
    }
}

pub fn results_from_version_1_12(saved: &Value, step: &str) -> Value {
    let now = chrono::Utc::now().to_rfc3339();
    let records = saved["steps"][step].as_object().unwrap();
    let trees: serde_json::Map<String, Value> = records
        .keys()
        .map(|fingerprint| {
            let entry = serde_json::json!({
                "outcome": "passed",
                "recorded_at": now,
                "duration_ms": 5,
                "exit_code": 0,
            });
            (fingerprint.clone(), entry)
        })
        .collect();
    assert_eq!(trees.len(), 1);
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    serde_json::json!({
        "version": 1,
        "scopes": {
            step: {"key": {"step": step, "platform": platform}, "trees": trees},
        },
    })
}

#[test]
fn results_saved_by_earlier_versions_are_not_used() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", SOURCE_LINT);
        assert_ran(&project.run(&[]), "lint", case);
        let results = project.state_file("step-results.json");
        let earlier = results_from_version_1_12(&project.saved_results(), "lint");
        fs::write(results.with_file_name("results.json"), earlier.to_string()).unwrap();
        fs::remove_file(results).unwrap();

        assert_ran_because(&project.run(&[]), "lint", NO_RESULT, case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
    }
}

#[test]
fn step_that_requires_a_tool_without_a_readable_version_reuses_a_pass() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
requirements:
  present-tool:
    check: {type: command_succeeds, command: "git --version"}
steps:
  lint:
    command: "{count:lint}"
    requires: [present-tool]
workflows:
  default:
    steps: [lint]
"#,
        );
        assert_ran(&project.run(&[]), "lint", case);
        assert_reused(&project.run(&[]), "lint", case);
    }
}

#[test]
fn aged_pass_with_the_same_inputs_is_described_by_its_age() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", SOURCE_LINT);
        assert_ran(&project.run(&[]), "lint", case);
        project.age_results(TimeDelta::hours(3));

        let report = project.run(&[]);

        assert_eq!(report.step("lint")["ran"], false, "{case:?}");
        assert_eq!(
            report.reason("lint"),
            "passed 3 hours ago with the same inputs",
            "{case:?}"
        );
    }
}

#[test]
fn step_is_compared_after_the_steps_it_depends_on_have_run() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  generate:
    command: "cp '{outside}source' src/gen.rs"
    force: true
  build:
    command: "{count:build}"
    input_files: ["src/**"]
    depends_on: [generate]
workflows:
  default:
    steps: [generate, build]
"#,
        );
        fs::write(project.outside("source"), "first").unwrap();
        assert_ran(&project.run(&[]), "build", case);
        assert_reused(&project.run(&[]), "build", case);

        fs::write(project.outside("source"), "second").unwrap();

        assert_ran_because(&project.run(&[]), "build", CHANGED_SINCE, case);
        assert_reused(&project.run(&[]), "build", case);
        assert_eq!(project.count("build"), 2, "{case:?}");
    }
}

#[test]
fn last_attempt_of_a_retried_step_is_the_recorded_one() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  install:
    command: "{count:install}; if [ ! -f '{outside}tried' ]; then touch '{outside}tried'; exit 1; fi"
    input_files: ["src/**"]
    retry: 1
workflows:
  default:
    steps: [install]
"#,
        );

        assert_ran(&project.run(&[]), "install", case);

        let saved = project.saved_results();
        assert_eq!(last_run_outcome(&saved, "install"), "pass", "{case:?}");
        assert_eq!(recorded_outcomes(&saved, "install"), ["pass"], "{case:?}");
        assert_reused(&project.run(&[]), "install", case);
        assert_eq!(project.count("install"), 2, "{case:?}");
    }
}

#[test]
fn retried_step_is_recorded_for_the_inputs_its_last_attempt_started_with() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  install:
    command: "{count:install}; if [ ! -f '{outside}tried' ]; then touch '{outside}tried'; printf 'fixed' > src/lib.rs; exit 1; fi"
    input_files: ["src/**"]
    retry: 1
workflows:
  default:
    steps: [install]
"#,
        );

        assert_ran(&project.run(&[]), "install", case);
        assert_eq!(project.count("install"), 2, "{case:?}");

        assert_reused(&project.run(&[]), "install", case);
        assert_eq!(project.count("install"), 2, "{case:?}");

        project.edit("src/lib.rs", "pub fn first() {}\n");
        let reason = "failed seconds ago with the same inputs";
        assert_ran_because(&project.run(&[]), "install", reason, case);
    }
}

#[test]
fn unsaved_result_is_reported_when_the_run_stops_with_an_error() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "for f in \"$HOME\"/.bivvy/*/*/step-results.lock; do rm -f \"$f\"; mkdir \"$f\"; done"
  deploy:
    command: "{count:deploy}"
    depends_on: [lint]
    prompts:
      - {key: target, question: "Where?", type: input}
workflows:
  default:
    steps: [lint, deploy]
"#,
        );
        for args in [&["run", "--non-interactive"][..], &["run", "--json"]] {
            let output = bivvy_cmd(&project.root, &project.home)
                .args(args)
                .output()
                .unwrap();

            let printed = combined_output(&output);
            assert_eq!(output.status.code(), Some(1), "{case:?}: {printed}");
            assert!(
                printed.contains("Prompt 'target' requires a value in non-interactive mode. "),
                "{case:?}: {printed}"
            );
            assert!(
                printed.contains("Step 'lint': Could not save step results to"),
                "{case:?}: {printed}"
            );
            let lock = project.state_file("step-results.json");
            fs::remove_dir(lock.with_extension("lock")).unwrap();
        }
        assert_eq!(project.count("deploy"), 0, "{case:?}");
    }
}

#[test]
fn steps_that_run_at_the_same_time_keep_their_own_results() {
    for case in ALL_CASES.into_iter().filter(|case| case.parallel) {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  passes:
    command: "{count:passes}; touch '{outside}a'; i=0; while [ ! -f '{outside}b' ]; do sleep 0.05; i=$((i+1)); [ $i -lt 200 ] || exit 3; done"
    input_files: ["src/**"]
  fails:
    command: "{count:fails}; touch '{outside}b'; i=0; while [ ! -f '{outside}a' ]; do sleep 0.05; i=$((i+1)); [ $i -lt 200 ] || exit 3; done; test ! -f '{outside}fail'"
    input_files: ["src/**"]
workflows:
  default:
    steps: [passes, fails]
"#,
        );
        project.set_flag("fail");

        assert_eq!(project.run(&[]).exit_code, Some(1), "{case:?}");

        let saved = project.saved_results();
        for (step, outcome) in [("passes", "pass"), ("fails", "fail")] {
            assert_eq!(recorded_outcomes(&saved, step), [outcome], "{case:?}");
            assert_eq!(last_run_outcome(&saved, step), outcome, "{case:?}");
        }
        project.clear_flag("fail");
        let report = project.run(&[]);
        assert_reused(&report, "passes", case);
        assert_ran(&report, "fails", case);
        assert_eq!(project.count("passes"), 1, "{case:?}");
    }
}

#[test]
fn dry_run_leaves_recorded_results_alone() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", SOURCE_LINT);
        assert_ran(&project.run(&[]), "lint", case);
        let before = project.saved_results();

        let report = project.run(&["--dry-run", "--force", "lint"]);

        assert_eq!(report.step("lint")["decision"], "dry_run", "{case:?}");
        assert_eq!(project.saved_results(), before, "{case:?}");
        assert_reused(&project.run(&[]), "lint", case);
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[test]
fn prompt_default_counts_as_the_answer_when_nobody_can_be_asked() {
    for case in ALL_CASES {
        let config = |default: &str| {
            format!(
                r#"
steps:
  deploy:
    command: "{{count:deploy}}; test -n '${{target}}'"
    input_files: ["src/**"]
    prompts:
      - {{key: target, question: "Where?", type: input, default: {default}}}
workflows:
  default:
    steps: [deploy]
"#
            )
        };
        let project = ReuseProject::new(case, "", &config("staging"));
        assert_ran(&project.run(&[]), "deploy", case);
        assert_reused(&project.run(&[]), "deploy", case);

        project.configure("", &config("production"));

        assert_ran_because(&project.run(&[]), "deploy", CHANGED_SINCE, case);
        assert_eq!(project.count("deploy"), 2, "{case:?}");
    }
}
