//! End-to-end CLI tests for cross-run step gating (`requires_passed`) and recorded-result reuse.

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use crate::support::{bivvy_cmd, init_git_project, parse_json_stdout, run_git};

fn read_run_count(path: &Path) -> usize {
    fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn find_step<'a>(report: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    report["steps"]
        .as_array()
        .expect("steps array")
        .iter()
        .find(|s| s["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("step '{name}' not found in report: {report}"))
}

fn init_gate_repo(repo: &Path, home: &Path, config: &str) {
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::create_dir_all(repo.join("docs")).unwrap();
    fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn v1() {}\n").unwrap();
    fs::write(repo.join("tests/unit.rs"), "pub fn t1() {}\n").unwrap();
    fs::write(repo.join("docs/guide.md"), "# Guide v1\n").unwrap();
    init_git_project(repo, home, config);
}

#[test]
fn requires_passed_refuses_in_only_and_full_runs_until_prerequisites_pass() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let lint_log = counts.join("lint.log");
    let review_log = counts.join("review.log");
    let test_log = counts.join("test.log");
    let fail_marker = temp.path().join("fail_lint");

    let config = format!(
        r#"
app_name: gate-demo
settings:
  state:
    mode: tree
steps:
  lint:
    command: "if [ -f '{fail}' ]; then exit 1; fi; printf 'run\n' >> '{lint}'"
    input_files:
      - "src/**"
    allow_failure: true
  review:
    command: "printf 'run\n' >> '{review}'"
    input_files:
      - "src/**"
      - "docs/**"
  test:
    command: "printf 'run\n' >> '{test}'"
    input_files:
      - "src/**"
      - "tests/**"
    requires_passed: [lint, review]
    reuse_recorded_result: true
workflows:
  default:
    steps: [lint, review, test]
"#,
        fail = fail_marker.display(),
        lint = lint_log.display(),
        review = review_log.display(),
        test = test_log.display(),
    );
    init_gate_repo(&repo, &home, &config);

    let blocked_both = bivvy_cmd(&repo, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(blocked_both.status.code(), Some(6));
    let json_both = parse_json_stdout(&blocked_both);
    assert_eq!(json_both["status"], "blocked");
    let test_step = find_step(&json_both, "test");
    assert_eq!(test_step["decision"], "blocked");
    assert_eq!(test_step["ran"], false);
    assert_eq!(test_step["block_reason"], "required_steps_not_passed");
    let reason = test_step["decision_reason"].as_str().unwrap();
    assert!(reason.contains("'lint'"), "reason: {reason}");
    assert!(reason.contains("'review'"), "reason: {reason}");
    assert_eq!(read_run_count(&test_log), 0);

    let run_lint = bivvy_cmd(&repo, &home)
        .args(["run", "--only", "lint", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(run_lint.status.code(), Some(0));
    assert_eq!(read_run_count(&lint_log), 1);

    let blocked_review_only = bivvy_cmd(&repo, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(blocked_review_only.status.code(), Some(6));
    let json_review_only = parse_json_stdout(&blocked_review_only);
    let reason_review = find_step(&json_review_only, "test")["decision_reason"]
        .as_str()
        .unwrap();
    assert!(
        !reason_review.contains("'lint'"),
        "lint already passed: {reason_review}"
    );
    assert!(
        reason_review.contains("'review'"),
        "reason: {reason_review}"
    );
    assert_eq!(read_run_count(&test_log), 0);

    let run_review = bivvy_cmd(&repo, &home)
        .args(["run", "--only", "review", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(run_review.status.code(), Some(0));
    assert_eq!(read_run_count(&review_log), 1);

    let run_test = bivvy_cmd(&repo, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(run_test.status.code(), Some(0));
    let json_test = parse_json_stdout(&run_test);
    assert_eq!(find_step(&json_test, "test")["ran"], true);
    assert_eq!(find_step(&json_test, "test")["decision"], "passed");
    assert_eq!(read_run_count(&test_log), 1);

    let reuse_test = bivvy_cmd(&repo, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(reuse_test.status.code(), Some(0));
    let json_reuse = parse_json_stdout(&reuse_test);
    assert_eq!(find_step(&json_reuse, "test")["ran"], false);
    assert_eq!(
        find_step(&json_reuse, "test")["decision"],
        "reused_recorded_result"
    );
    assert_eq!(read_run_count(&test_log), 1);

    fs::write(repo.join("src/lib.rs"), "pub fn broken() {}\n").unwrap();
    fs::write(&fail_marker, "1").unwrap();
    let full_fail = bivvy_cmd(&repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(full_fail.status.code(), Some(1));
    let json_full_fail = parse_json_stdout(&full_fail);
    assert_eq!(find_step(&json_full_fail, "lint")["decision"], "failed");
    assert_eq!(find_step(&json_full_fail, "review")["decision"], "passed");
    let blocked_in_full = find_step(&json_full_fail, "test");
    assert_eq!(blocked_in_full["decision"], "blocked");
    assert_eq!(blocked_in_full["ran"], false);
    assert_eq!(blocked_in_full["block_reason"], "required_steps_not_passed");
    assert!(blocked_in_full["decision_reason"]
        .as_str()
        .unwrap()
        .contains("'lint'"));
    assert_eq!(read_run_count(&test_log), 1);
}

#[test]
fn hard_requires_passed_is_not_bypassable_with_force_or_skip_while_soft_allows_force() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let hard_log = counts.join("hard.log");
    let forced_step_log = counts.join("forced_step.log");
    let soft_log = counts.join("soft.log");

    let config = format!(
        r#"
app_name: hard-soft-demo
settings:
  state:
    mode: tree
steps:
  lint:
    command: "true"
    input_files: ["src/**"]
  hard-test:
    command: "printf 'run\n' >> '{hard}'"
    requires_passed:
      steps: [lint]
      hard: true
  forced-hard-test:
    command: "printf 'run\n' >> '{forced}'"
    force: true
    requires_passed: [lint]
  soft-test:
    command: "printf 'run\n' >> '{soft}'"
    requires_passed:
      steps: [lint]
      hard: false
workflows:
  default:
    steps: [lint, hard-test, forced-hard-test, soft-test]
"#,
        hard = hard_log.display(),
        forced = forced_step_log.display(),
        soft = soft_log.display(),
    );
    init_gate_repo(&repo, &home, &config);

    let force_single = bivvy_cmd(&repo, &home)
        .args([
            "run",
            "--only",
            "hard-test",
            "--force",
            "hard-test",
            "--non-interactive",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(force_single.status.code(), Some(6));
    let json_force_single = parse_json_stdout(&force_single);
    assert_eq!(
        find_step(&json_force_single, "hard-test")["decision"],
        "blocked"
    );
    assert_eq!(read_run_count(&hard_log), 0);

    let force_all = bivvy_cmd(&repo, &home)
        .args([
            "run",
            "--only",
            "hard-test",
            "--force-all",
            "--non-interactive",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(force_all.status.code(), Some(6));
    assert_eq!(read_run_count(&hard_log), 0);

    let yaml_force = bivvy_cmd(&repo, &home)
        .args([
            "run",
            "--only",
            "forced-hard-test",
            "--non-interactive",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(yaml_force.status.code(), Some(6));
    assert_eq!(read_run_count(&forced_step_log), 0);

    let skip_only = bivvy_cmd(&repo, &home)
        .args([
            "run",
            "--skip",
            "lint",
            "--skip-behavior",
            "skip_only",
            "--non-interactive",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(skip_only.status.code(), Some(6));
    assert_eq!(read_run_count(&hard_log), 0);
    assert_eq!(read_run_count(&forced_step_log), 0);
    assert_eq!(read_run_count(&soft_log), 0);

    let soft_forced = bivvy_cmd(&repo, &home)
        .args([
            "run",
            "--only",
            "soft-test",
            "--force",
            "soft-test",
            "--non-interactive",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(soft_forced.status.code(), Some(0));
    let json_soft = parse_json_stdout(&soft_forced);
    assert_eq!(find_step(&json_soft, "soft-test")["ran"], true);
    assert_eq!(read_run_count(&soft_log), 1);
}

#[test]
fn edit_invalidates_pass_only_when_it_changes_that_steps_inputs() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let main_repo = temp.path().join("repo-main");
    let wt_feat = temp.path().join("wt-feat");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&main_repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let lint_log = counts.join("lint.log");
    let docs_log = counts.join("docs.log");
    let test_log = counts.join("test.log");

    let config = format!(
        r#"
app_name: inputs-demo
settings:
  state:
    mode: tree
    baseline_branch: main
steps:
  lint:
    command: "printf 'run\n' >> '{lint}'"
    input_files:
      - "src/**"
  docs-check:
    command: "printf 'run\n' >> '{docs}'"
    input_files:
      - "docs/**"
  test:
    command: "printf 'run\n' >> '{test}'"
    input_files:
      - "src/**"
      - "tests/**"
    requires_passed: [lint]
    reuse_recorded_result: true
workflows:
  default:
    steps: [lint, docs-check, test]
"#,
        lint = lint_log.display(),
        docs = docs_log.display(),
        test = test_log.display(),
    );
    init_gate_repo(&main_repo, &home, &config);

    let main_run = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(main_run.status.code(), Some(0));
    assert_eq!(read_run_count(&lint_log), 1);
    assert_eq!(read_run_count(&docs_log), 1);
    assert_eq!(read_run_count(&test_log), 1);

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "feat",
            wt_feat.to_str().unwrap(),
            "main",
        ],
    );

    fs::write(wt_feat.join("docs/guide.md"), "# Guide v2\n").unwrap();
    let test_after_docs = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(test_after_docs.status.code(), Some(0));
    let json_docs_test = parse_json_stdout(&test_after_docs);
    assert_eq!(find_step(&json_docs_test, "test")["ran"], false);
    assert_eq!(
        find_step(&json_docs_test, "test")["decision"],
        "reused_recorded_result"
    );
    assert_eq!(read_run_count(&test_log), 1);

    let docs_after_docs = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--only", "docs-check", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(docs_after_docs.status.code(), Some(0));
    assert_eq!(read_run_count(&docs_log), 2);

    fs::write(wt_feat.join("tests/unit.rs"), "pub fn t2() {}\n").unwrap();
    let test_after_test_edit = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(test_after_test_edit.status.code(), Some(0));
    let json_test_edit = parse_json_stdout(&test_after_test_edit);
    assert_eq!(find_step(&json_test_edit, "test")["ran"], true);
    assert_eq!(read_run_count(&test_log), 2);

    fs::write(wt_feat.join("src/lib.rs"), "pub fn v2() {}\n").unwrap();
    let test_after_src_edit = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(test_after_src_edit.status.code(), Some(6));
    let json_src_blocked = parse_json_stdout(&test_after_src_edit);
    assert_eq!(find_step(&json_src_blocked, "test")["decision"], "blocked");
    assert!(find_step(&json_src_blocked, "test")["decision_reason"]
        .as_str()
        .unwrap()
        .contains("'lint'"));
    assert_eq!(read_run_count(&test_log), 2);

    let lint_on_feat = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--only", "lint", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(lint_on_feat.status.code(), Some(0));
    assert_eq!(read_run_count(&lint_log), 2);

    fs::write(wt_feat.join("docs/guide.md"), "# Guide v3\n").unwrap();
    let test_after_feat_docs_edit = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(test_after_feat_docs_edit.status.code(), Some(0));
    let json_feat_test = parse_json_stdout(&test_after_feat_docs_edit);
    assert_eq!(find_step(&json_feat_test, "test")["ran"], true);
    assert_eq!(read_run_count(&test_log), 3);

    fs::write(wt_feat.join("docs/guide.md"), "# Guide v4\n").unwrap();
    let test_reused_after_feat_docs_edit = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(test_reused_after_feat_docs_edit.status.code(), Some(0));
    let json_feat_reused = parse_json_stdout(&test_reused_after_feat_docs_edit);
    assert_eq!(find_step(&json_feat_reused, "test")["ran"], false);
    assert_eq!(
        find_step(&json_feat_reused, "test")["decision"],
        "reused_recorded_result"
    );
    assert_eq!(read_run_count(&test_log), 3);
}

#[test]
fn reuse_recorded_result_false_reruns_while_still_recording_for_downstream_gate() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let lint_log = counts.join("lint.log");
    let test_log = counts.join("test.log");

    let config = format!(
        r#"
app_name: reuse-toggle-demo
settings:
  state:
    mode: tree
  defaults:
    reuse_recorded_result: false
steps:
  lint:
    command: "printf 'run\n' >> '{lint}'"
    input_files: ["src/**"]
  test:
    command: "printf 'run\n' >> '{test}'"
    input_files: ["src/**"]
    requires_passed: [lint]
    reuse_recorded_result: true
workflows:
  default:
    steps: [lint, test]
"#,
        lint = lint_log.display(),
        test = test_log.display(),
    );
    init_gate_repo(&repo, &home, &config);

    let first_lint = bivvy_cmd(&repo, &home)
        .args(["run", "--only", "lint", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(first_lint.status.code(), Some(0));
    assert_eq!(read_run_count(&lint_log), 1);

    let second_lint = bivvy_cmd(&repo, &home)
        .args(["run", "--only", "lint", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(second_lint.status.code(), Some(0));
    let json_second_lint = parse_json_stdout(&second_lint);
    assert_eq!(find_step(&json_second_lint, "lint")["ran"], true);
    assert_eq!(read_run_count(&lint_log), 2);

    let first_test = bivvy_cmd(&repo, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(first_test.status.code(), Some(0));
    assert_eq!(read_run_count(&test_log), 1);

    let second_test = bivvy_cmd(&repo, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(second_test.status.code(), Some(0));
    let json_second_test = parse_json_stdout(&second_test);
    assert_eq!(find_step(&json_second_test, "test")["ran"], false);
    assert_eq!(
        find_step(&json_second_test, "test")["decision"],
        "reused_recorded_result"
    );
    assert_eq!(read_run_count(&test_log), 1);
}

#[test]
fn parallel_full_run_orders_requires_passed_and_blocks_on_failure() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let order_log = counts.join("order.log");
    let fail_marker = temp.path().join("fail_lint");

    let config = format!(
        r#"
app_name: parallel-gate-demo
settings:
  parallel: true
  max_parallel: 4
  state:
    mode: tree
steps:
  lint:
    command: "if [ -f '{fail}' ]; then exit 1; fi; printf 'lint\n' >> '{order}'"
    input_files: ["src/**"]
  test:
    command: "printf 'test\n' >> '{order}'"
    input_files: ["src/**"]
    requires_passed: [lint]
workflows:
  default:
    steps: [test, lint]
"#,
        fail = fail_marker.display(),
        order = order_log.display(),
    );
    init_gate_repo(&repo, &home, &config);

    let pass_run = bivvy_cmd(&repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(pass_run.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&order_log).unwrap(), "lint\ntest\n");

    fs::write(repo.join("src/lib.rs"), "pub fn broken() {}\n").unwrap();
    fs::write(&fail_marker, "1").unwrap();

    let fail_run = bivvy_cmd(&repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(fail_run.status.code(), Some(1));
    let json_fail = parse_json_stdout(&fail_run);
    assert_eq!(find_step(&json_fail, "lint")["decision"], "failed");
    assert_eq!(find_step(&json_fail, "test")["decision"], "blocked");
    assert_eq!(
        find_step(&json_fail, "test")["block_reason"],
        "required_steps_not_passed"
    );
    assert_eq!(fs::read_to_string(&order_log).unwrap(), "lint\ntest\n");
}

#[test]
fn default_config_without_gate_is_unchanged_and_misconfigured_gates_fail_closed() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo_default = temp.path().join("repo-default");
    let repo_folder_gate = temp.path().join("repo-folder-gate");
    let repo_invalid = temp.path().join("repo-invalid");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo_default).unwrap();
    fs::create_dir_all(&repo_folder_gate).unwrap();
    fs::create_dir_all(&repo_invalid).unwrap();

    let default_log = temp.path().join("default.log");
    let default_cfg = format!(
        r#"
app_name: default-demo
steps:
  lint:
    command: "exit 1"
  test:
    command: "printf 'ran\n' >> '{log}'"
    depends_on: [lint]
workflows:
  default:
    steps: [lint, test]
"#,
        log = default_log.display()
    );
    init_gate_repo(&repo_default, &home, &default_cfg);

    let default_only = bivvy_cmd(&repo_default, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(default_only.status.code(), Some(0));
    assert_eq!(read_run_count(&default_log), 1);

    let folder_gate_cfg = r#"
app_name: folder-gate-demo
steps:
  lint:
    command: "true"
  test:
    command: "true"
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, test]
"#;
    init_gate_repo(&repo_folder_gate, &home, folder_gate_cfg);

    let folder_gate_run = bivvy_cmd(&repo_folder_gate, &home)
        .args(["run", "--only", "test", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(folder_gate_run.status.code(), Some(6));
    let folder_gate_json = parse_json_stdout(&folder_gate_run);
    let reason = find_step(&folder_gate_json, "test")["decision_reason"]
        .as_str()
        .unwrap();
    assert!(reason.contains("'lint'"), "reason: {reason}");
    assert!(
        reason.contains("settings.state.mode: tree"),
        "reason: {reason}"
    );

    let invalid_cfg = r#"
app_name: invalid-gate-demo
settings:
  state:
    mode: tree
steps:
  test:
    command: "true"
    requires_passed: [missing-step]
workflows:
  default:
    steps: [test]
"#;
    init_gate_repo(&repo_invalid, &home, invalid_cfg);

    let invalid_run = bivvy_cmd(&repo_invalid, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(invalid_run.status.code(), Some(2));
}
