//! Integration tests for `bivvy run` gap coverage.
//!
//! These tests cover CLI-level behavior for flags and features not
//! exercised by the existing `cli_test.rs` suite: step filtering,
//! force re-run, resume, non-interactive mode, skip behavior,
//! dependency ordering, circular dependency detection, and CI
//! auto-detection.
#![allow(deprecated)]

use predicates::prelude::*;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, combined_output};

struct IsolatedProject {
    _temp: TempDir,
    root: PathBuf,
    home: PathBuf,
}

impl IsolatedProject {
    fn cmd(&self) -> assert_cmd::Command {
        bivvy_cmd(&self.root, &self.home)
    }
}

fn setup_project(config: &str) -> IsolatedProject {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("project");
    let home = temp.path().join("home");
    let bivvy_dir = root.join(".bivvy");
    fs::create_dir_all(&bivvy_dir).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(bivvy_dir.join("config.yml"), config).unwrap();
    IsolatedProject {
        _temp: temp,
        root,
        home,
    }
}

const MULTI_STEP_CONFIG: &str = r#"
app_name: MultiStep
steps:
  alpha:
    command: echo alpha-output
  beta:
    command: echo beta-output
  gamma:
    command: echo gamma-output
workflows:
  default:
    steps: [alpha, beta, gamma]
"#;

#[test]
fn run_only_single_step() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(MULTI_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--only", "beta"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("beta"))
        .stdout(predicate::str::contains("1 run"));
    Ok(())
}

#[test]
fn run_only_multiple_steps() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(MULTI_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--only", "alpha,gamma"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("2 run"));
    Ok(())
}

#[test]
fn run_skip_single_step() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(MULTI_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--skip", "beta"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("2 run"));
    Ok(())
}

#[test]
fn run_skip_multiple_steps() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(MULTI_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--skip", "alpha,gamma"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("1 run"));
    Ok(())
}

const COMPLETED_STEP_CONFIG: &str = r#"
app_name: ForceTest
steps:
  already_done:
    command: echo forced-run
    check:
      type: execution
      command: "exit 0"
workflows:
  default:
    steps: [already_done]
"#;

#[test]
fn run_force_reruns_completed_step() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(COMPLETED_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--force", "already_done"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("1 run"));
    Ok(())
}

#[test]
fn run_without_force_skips_completed_step() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(COMPLETED_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Satisfied"))
        .stdout(predicate::str::contains("1 already satisfied"))
        .stdout(predicate::str::contains("forced-run").not());
    Ok(())
}

#[test]
fn run_resume_flag_accepted() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(MULTI_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--resume"]);
    cmd.assert().success();
    Ok(())
}

#[test]
fn run_save_preferences_flag_accepted() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(MULTI_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--save-preferences"]);
    cmd.assert().success();
    Ok(())
}

#[test]
fn run_non_interactive_flag_accepted() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(MULTI_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--non-interactive"]);
    cmd.assert().success();
    Ok(())
}

#[test]
fn run_non_interactive_skips_completed_without_prompt() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(COMPLETED_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--non-interactive"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Satisfied"))
        .stdout(predicate::str::contains("1 already satisfied"))
        .stdout(predicate::str::contains("forced-run").not());
    Ok(())
}

const DEPENDENCY_CHAIN_CONFIG: &str = r#"
app_name: DepChain
steps:
  first:
    command: echo first-output
  second:
    command: echo second-output
    depends_on: [first]
  third:
    command: echo third-output
    depends_on: [second]
workflows:
  default:
    steps: [first, second, third]
"#;

#[test]
fn skip_behavior_skip_with_dependents() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(DEPENDENCY_CHAIN_CONFIG);
    let mut cmd = project.cmd();
    cmd.args([
        "run",
        "--skip",
        "first",
        "--skip-behavior",
        "skip_with_dependents",
    ]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("0 run"));
    Ok(())
}

#[test]
fn skip_behavior_skip_only() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(DEPENDENCY_CHAIN_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--skip", "first", "--skip-behavior", "skip_only"]);
    cmd.assert().success();
    Ok(())
}

#[test]
fn skip_behavior_run_anyway() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(DEPENDENCY_CHAIN_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--skip", "first", "--skip-behavior", "run_anyway"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("3 run"));
    Ok(())
}

#[test]
fn dependency_order_respected() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: DepOrder
steps:
  setup_db:
    command: echo setup-db-done
  migrate:
    command: echo migrate-done
    depends_on: [setup_db]
  seed:
    command: echo seed-done
    depends_on: [migrate]
workflows:
  default:
    steps: [seed, migrate, setup_db]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.args(["run"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("3 run"));
    Ok(())
}

#[test]
fn diamond_dependency_works() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Diamond
steps:
  base:
    command: echo base
  left:
    command: echo left
    depends_on: [base]
  right:
    command: echo right
    depends_on: [base]
  final_step:
    command: echo final
    depends_on: [left, right]
workflows:
  default:
    steps: [base, left, right, final_step]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.args(["run"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("4 run"));
    Ok(())
}

#[test]
fn circular_dependency_errors() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Circular
steps:
  a:
    command: echo a
    depends_on: [b]
  b:
    command: echo b
    depends_on: [a]
workflows:
  default:
    steps: [a, b]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.args(["run"]);
    cmd.assert()
        .failure()
        .stderr(predicate::str::contains("Circular dependency"));
    Ok(())
}

#[test]
fn three_way_circular_dependency_errors() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: TriCircle
steps:
  a:
    command: echo a
    depends_on: [c]
  b:
    command: echo b
    depends_on: [a]
  c:
    command: echo c
    depends_on: [b]
workflows:
  default:
    steps: [a, b, c]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.args(["run"]);
    cmd.assert()
        .failure()
        .stderr(predicate::str::contains("Circular dependency"));
    Ok(())
}

#[test]
fn ci_env_var_auto_detects_ci_environment() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: CIAutoDetect
steps:
  hello:
    command: echo hello
  ci_step:
    command: echo ci-only
    only_environments: [ci]
workflows:
  default:
    steps: [hello, ci_step]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.env("CI", "true");
    cmd.args(["run"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("ci_step"))
        .stdout(predicate::str::contains("2 run"));
    Ok(())
}

#[test]
fn no_ci_env_var_skips_ci_only_steps() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: NoCIDetect
steps:
  hello:
    command: echo hello
  ci_step:
    command: echo ci-only
    only_environments: [ci]
workflows:
  default:
    steps: [hello, ci_step]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.env_remove("DOCKER_CONTAINER");
    cmd.args(["run", "--env", "development"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("1 run"));
    Ok(())
}

#[test]
fn dry_run_with_only_flag() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(MULTI_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--dry-run", "--only", "alpha"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("dry-run mode"));
    Ok(())
}

#[test]
fn dry_run_with_skip_flag() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(MULTI_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--dry-run", "--skip", "beta"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("dry-run mode"));
    Ok(())
}

#[test]
fn force_and_non_interactive_together() -> Result<(), Box<dyn std::error::Error>> {
    let project = setup_project(COMPLETED_STEP_CONFIG);
    let mut cmd = project.cmd();
    cmd.args(["run", "--force", "already_done", "--non-interactive"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("1 run"));
    Ok(())
}

#[test]
fn failed_step_blocks_dependents() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: FailBlocks
steps:
  broken:
    command: "exit 1"
  after_broken:
    command: echo should-not-run
    depends_on: [broken]
workflows:
  default:
    steps: [broken, after_broken]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.args(["run", "--non-interactive"]);
    cmd.assert().failure();
    Ok(())
}

#[test]
fn run_only_step_in_other_workflow_errors_and_suggests_workflow() {
    let config = r#"
app_name: OnlyValidation
steps:
  alpha:
    command: "rustc --version"
  lint-check:
    command: "rustc --version"
  doc-tests:
    command: "rustc --version"
workflows:
  default:
    steps: [alpha]
  commit:
    steps: [lint-check, doc-tests]
"#;
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("proj");
    let home = temp.path().join("home");
    fs::create_dir_all(project.join(".bivvy")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(project.join(".bivvy/config.yml"), config).unwrap();

    let out = bivvy_cmd(&project, &home)
        .args(["run", "--only=lint-check", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("lint-check"), "stderr:\n{stderr}");
    assert!(stderr.contains("default"), "stderr:\n{stderr}");
    assert!(
        stderr.contains("bivvy run -w commit --only=lint-check"),
        "expected workflow suggestion in stderr:\n{stderr}"
    );
}

#[test]
fn run_only_mixed_valid_and_other_workflow_steps_errors() {
    let config = r#"
app_name: OnlyValidation
steps:
  alpha:
    command: "rustc --version"
  lint-check:
    command: "rustc --version"
  doc-tests:
    command: "rustc --version"
workflows:
  default:
    steps: [alpha]
  commit:
    steps: [lint-check, doc-tests]
"#;
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("proj");
    let home = temp.path().join("home");
    fs::create_dir_all(project.join(".bivvy")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(project.join(".bivvy/config.yml"), config).unwrap();

    let out = bivvy_cmd(&project, &home)
        .args([
            "run",
            "--only=alpha,doc-tests,lint-check",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(
            "Steps 'doc-tests', 'lint-check' are not in workflow 'default'. Found in other workflows: 'doc-tests' (commit), 'lint-check' (commit). Available steps in 'default': alpha."
        ),
        "stderr:\n{stderr}"
    );
}

#[test]
fn run_only_unknown_step_errors_in_human_and_json() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("proj");
    let home = temp.path().join("home");
    fs::create_dir_all(project.join(".bivvy")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(project.join(".bivvy/config.yml"), MULTI_STEP_CONFIG).unwrap();

    let human = bivvy_cmd(&project, &home)
        .args(["run", "--only=ghost-step", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(2));
    let human_stderr = String::from_utf8_lossy(&human.stderr);
    assert!(
        human_stderr.contains("ghost-step"),
        "stderr:\n{human_stderr}"
    );
    assert!(human_stderr.contains("default"), "stderr:\n{human_stderr}");

    let json_out = bivvy_cmd(&project, &home)
        .args(["run", "--only=ghost-step", "--json"])
        .output()
        .unwrap();
    assert_eq!(json_out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&json_out.stdout).trim().is_empty());
    let parsed: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&json_out.stderr)).unwrap();
    assert_eq!(parsed["error"], true);
    assert_eq!(parsed["code"], 2);
    assert_eq!(parsed["kind"], "config");
    assert!(parsed["message"].as_str().unwrap().contains("ghost-step"));
}

const NO_WORKFLOW_STEPS_CONFIG: &str = r#"
app_name: DirectSteps
steps:
  install_deps:
    command: "rustc --version > install_deps.marker"
    rerun_window: "0"
  migrate_db:
    command: "rustc --version > migrate_db.marker"
    rerun_window: "0"
  seed_db:
    command: "rustc --version > seed_db.marker"
    rerun_window: "0"
"#;

#[test]
fn run_step_single_without_workflow() {
    let project = setup_project(NO_WORKFLOW_STEPS_CONFIG);
    let out = project
        .cmd()
        .args(["run", "--step", "install_deps", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("install_deps"), "stdout:\n{stdout}");
    assert!(stdout.contains("1 run"), "stdout:\n{stdout}");
    assert!(
        !stdout.contains("default workflow"),
        "step run header should not display default workflow:\n{stdout}"
    );
    assert!(project.root.join("install_deps.marker").exists());
    assert!(!project.root.join("migrate_db.marker").exists());
    assert!(!project.root.join("seed_db.marker").exists());
}

#[test]
fn run_step_short_comma_separated_without_workflow() {
    let project = setup_project(NO_WORKFLOW_STEPS_CONFIG);
    let out = project
        .cmd()
        .args(["run", "-s", "install_deps,migrate_db", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("install_deps"), "stdout:\n{stdout}");
    assert!(stdout.contains("migrate_db"), "stdout:\n{stdout}");
    assert!(stdout.contains("2 run"), "stdout:\n{stdout}");
    assert!(project.root.join("install_deps.marker").exists());
    assert!(project.root.join("migrate_db.marker").exists());
    assert!(!project.root.join("seed_db.marker").exists());
}

#[test]
fn run_step_ignores_unselected_dependencies_and_orders_selected() {
    let config = r#"
app_name: StepDeps
steps:
  install_deps:
    command: "rustc --version > install_deps.marker"
    rerun_window: "0"
  migrate_db:
    command: "rustc --version > migrate_db.marker"
    depends_on: [install_deps]
    rerun_window: "0"
"#;
    let project_single = setup_project(config);
    let single_out = project_single
        .cmd()
        .args(["run", "--step", "migrate_db", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        single_out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&single_out.stderr)
    );
    let single_json: serde_json::Value =
        serde_json::from_slice(&single_out.stdout).expect("valid JSON report");
    assert!(single_json["workflow"].is_null());
    let single_names: Vec<&str> = single_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(single_names, vec!["migrate_db"]);
    assert!(project_single.root.join("migrate_db.marker").exists());
    assert!(!project_single.root.join("install_deps.marker").exists());

    let project_pair = setup_project(config);
    let pair_out = project_pair
        .cmd()
        .args(["run", "-s", "migrate_db,install_deps", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        pair_out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&pair_out.stderr)
    );
    let pair_json: serde_json::Value =
        serde_json::from_slice(&pair_out.stdout).expect("valid JSON report");
    assert!(pair_json["workflow"].is_null());
    let pair_names: Vec<&str> = pair_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(pair_names, vec!["install_deps", "migrate_db"]);
    assert!(project_pair.root.join("install_deps.marker").exists());
    assert!(project_pair.root.join("migrate_db.marker").exists());
}

#[test]
fn run_step_does_not_inherit_default_workflow_env_or_force() {
    let echo_cmd = if cfg!(windows) {
        "echo global=%GLOBAL_STEP_VAR% leak=%LEAKED_WORKFLOW_VAR%"
    } else {
        "echo global=$GLOBAL_STEP_VAR leak=$LEAKED_WORKFLOW_VAR"
    };
    let config = format!(
        r#"
app_name: NoWorkflowLeak
settings:
  env:
    GLOBAL_STEP_VAR: "from-global"
steps:
  already_done:
    command: "rustc --version > forced.marker"
    check:
      type: execution
      command: "rustc --version"
  check_env:
    command: "{echo_cmd}"
    rerun_window: "0"
workflows:
  default:
    steps: [already_done, check_env]
    force_all: true
    env:
      LEAKED_WORKFLOW_VAR: "from-default"
"#
    );
    let project = setup_project(&config);
    let out = project
        .cmd()
        .args(["run", "-s", "already_done,check_env", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON report");
    assert!(report["workflow"].is_null());
    assert_eq!(report["steps"][0]["name"], "already_done");
    assert_eq!(report["steps"][0]["ran"], false);
    assert!(!project.root.join("forced.marker").exists());
    assert_eq!(report["steps"][1]["name"], "check_env");
    assert_eq!(report["steps"][1]["ran"], true);
    let env_stdout = report["steps"][1]["output"]["stdout"].as_str().unwrap();
    assert!(
        env_stdout.contains("global=from-global"),
        "expected global env var to expand in --step run: {env_stdout}"
    );
    assert!(
        !env_stdout.contains("from-default"),
        "default workflow env leaked into --step run: {env_stdout}"
    );
}

#[test]
fn run_step_conflicts_with_workflow_flag() {
    let project = setup_project(MULTI_STEP_CONFIG);

    let long_out = project
        .cmd()
        .args(["run", "--step", "alpha", "--workflow", "default"])
        .output()
        .unwrap();
    assert_eq!(long_out.status.code(), Some(2));
    let long_stderr = String::from_utf8_lossy(&long_out.stderr);
    assert!(long_stderr.contains("--step"), "stderr:\n{long_stderr}");
    assert!(long_stderr.contains("--workflow"), "stderr:\n{long_stderr}");

    let short_out = project
        .cmd()
        .args(["run", "-s", "alpha", "-w", "default"])
        .output()
        .unwrap();
    assert_eq!(short_out.status.code(), Some(2));
    let short_stderr = String::from_utf8_lossy(&short_out.stderr);
    assert!(short_stderr.contains("--step"), "stderr:\n{short_stderr}");
    assert!(
        short_stderr.contains("--workflow"),
        "stderr:\n{short_stderr}"
    );
}

#[test]
fn run_step_unknown_step_errors_in_human_and_json() {
    let project = setup_project(NO_WORKFLOW_STEPS_CONFIG);

    let human = project
        .cmd()
        .args(["run", "--step", "ghost_step", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(2));
    let human_stderr = String::from_utf8_lossy(&human.stderr);
    assert!(
        human_stderr.contains("Unknown step: ghost_step"),
        "stderr:\n{human_stderr}"
    );
    assert!(
        human_stderr.contains("install_deps"),
        "stderr:\n{human_stderr}"
    );

    let json_out = project
        .cmd()
        .args(["run", "-s", "install_deps,ghost_step", "--json"])
        .output()
        .unwrap();
    assert_eq!(json_out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&json_out.stdout).trim().is_empty());
    let parsed: serde_json::Value =
        serde_json::from_slice(&json_out.stderr).expect("valid JSON error");
    assert_eq!(parsed["error"], true);
    assert_eq!(parsed["code"], 2);
    assert_eq!(parsed["kind"], "config");
    assert!(parsed["message"]
        .as_str()
        .unwrap()
        .contains("Unknown step: ghost_step"));
    assert!(!project.root.join("install_deps.marker").exists());
}

#[test]
fn run_step_empty_or_trailing_comma_errors_before_running() {
    let project = setup_project(NO_WORKFLOW_STEPS_CONFIG);

    for args in [
        vec!["run", "--step", "", "--non-interactive"],
        vec!["run", "-s", "install_deps,", "--non-interactive"],
    ] {
        let out = project.cmd().args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "args={args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("--step"),
            "expected actionable --step error for {args:?}, stderr:\n{stderr}"
        );
        assert!(!project.root.join("install_deps.marker").exists());
    }
}

#[test]
fn run_step_parallel_execution_without_workflow() {
    let config = r#"
app_name: ParallelSteps
settings:
  parallel: true
steps:
  install_deps:
    command: "rustc --version > install_deps.marker"
    rerun_window: "0"
  migrate_db:
    command: "rustc --version > migrate_db.marker"
    rerun_window: "0"
  seed_db:
    command: "rustc --version > seed_db.marker"
    rerun_window: "0"
"#;
    let project = setup_project(config);
    let out = project
        .cmd()
        .args(["run", "-s", "install_deps,migrate_db", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON report");
    assert!(report["workflow"].is_null());
    let names: Vec<&str> = report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["install_deps", "migrate_db"]);
    assert!(project.root.join("install_deps.marker").exists());
    assert!(project.root.join("migrate_db.marker").exists());
    assert!(!project.root.join("seed_db.marker").exists());
}

#[test]
fn run_step_with_only_filters_selected_steps_without_workflow_error() {
    let project = setup_project(NO_WORKFLOW_STEPS_CONFIG);
    let out = project
        .cmd()
        .args([
            "run",
            "-s",
            "install_deps,migrate_db",
            "--only",
            "migrate_db",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON report");
    assert!(report["workflow"].is_null());
    let names: Vec<&str> = report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["migrate_db"]);
    assert!(!project.root.join("install_deps.marker").exists());
    assert!(project.root.join("migrate_db.marker").exists());
}

#[test]
fn run_step_with_unknown_only_errors_with_exit_2() {
    let project = setup_project(NO_WORKFLOW_STEPS_CONFIG);

    let human = project
        .cmd()
        .args([
            "run",
            "-s",
            "install_deps",
            "--only",
            "typo",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(2));
    let human_stderr = String::from_utf8_lossy(&human.stderr);
    assert!(human_stderr.contains("typo"), "stderr:\n{human_stderr}");
    assert!(
        human_stderr.contains("install_deps"),
        "stderr:\n{human_stderr}"
    );
    assert!(!project.root.join("install_deps.marker").exists());

    let json_out = project
        .cmd()
        .args(["run", "-s", "install_deps", "--only", "typo", "--json"])
        .output()
        .unwrap();
    assert_eq!(json_out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&json_out.stdout).trim().is_empty());
    let parsed: serde_json::Value =
        serde_json::from_slice(&json_out.stderr).expect("valid JSON error");
    assert_eq!(parsed["error"], true);
    assert_eq!(parsed["code"], 2);
    assert_eq!(parsed["kind"], "config");
    assert!(parsed["message"].as_str().unwrap().contains("typo"));
    assert!(parsed["message"].as_str().unwrap().contains("install_deps"));
    assert!(!project.root.join("install_deps.marker").exists());
}

#[test]
fn run_step_loads_split_step_file_and_ignores_broken_workflow_file() {
    let project = setup_project("app_name: SplitSteps\n");
    let steps_dir = project.root.join(".bivvy/steps");
    let workflows_dir = project.root.join(".bivvy/workflows");
    fs::create_dir_all(&steps_dir).unwrap();
    fs::create_dir_all(&workflows_dir).unwrap();
    fs::write(
        steps_dir.join("split_step.yml"),
        "command: \"rustc --version > split.marker\"\nrerun_window: \"0\"\n",
    )
    .unwrap();
    fs::write(
        workflows_dir.join("broken.yml"),
        "this: is: not: valid: yaml: at all",
    )
    .unwrap();

    let out = project
        .cmd()
        .args(["run", "--step", "split_step", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(project.root.join("split.marker").exists());
}

#[test]
fn run_step_failed_step_hint_suggests_step_flag() {
    let config = r#"
app_name: FailStepHint
steps:
  broken:
    command: "git --no-such-flag-xyz"
    rerun_window: "0"
"#;
    let project = setup_project(config);
    let out = project
        .cmd()
        .args(["run", "--step", "broken", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("bivvy run --step broken"),
        "expected step retry hint in stdout:\n{stdout}"
    );
}

#[test]
fn run_help_documents_step_flag() {
    let project = setup_project(NO_WORKFLOW_STEPS_CONFIG);
    let out = project.cmd().args(["run", "--help"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("-s, --step <STEP>"),
        "expected -s, --step <STEP> in run --help:\n{stdout}"
    );
    insta::assert_snapshot!("run_help", stdout);
}

fn prompting_project(vars: &str, step: &str) -> IsolatedProject {
    let project = setup_project(&format!(
        "app_name: Prompting\n{vars}steps:\n  deploy: {step}\nworkflows:\n  default:\n    steps: [deploy]\n"
    ));
    let templates = project.root.join(".bivvy/templates/steps");
    fs::create_dir_all(&templates).unwrap();
    fs::write(
        templates.join("ask.yml"),
        "name: ask\ndescription: Ask\ncategory: common\ninputs:\n  target: {description: Where, type: string, required: true, prompt: {question: Where, type: input}}\nstep: {command: 'git check-ref-format \"refs/heads/${target}\"'}\n",
    )
    .unwrap();
    project
}

#[test]
fn unanswered_prompt_names_only_the_ways_that_provide_a_value() {
    let own = "{command: 'git check-ref-format \"refs/heads/${target}\"', prompts: [{key: target, question: Where, type: input}]}";
    let with_default = own.replace("type: input", "type: input, default: main");
    let message = "Prompt 'target' requires a value in non-interactive mode. Give the prompt a default, or set target under vars. If a template asks for it, set target under the step's inputs.";
    for flag in ["--non-interactive", "--json"] {
        for step in [own, "{template: ask}"] {
            let project = prompting_project("", step);
            let output = project
                .cmd()
                .args(["run", flag])
                .env("TARGET", "main")
                .output()
                .unwrap();
            let printed = combined_output(&output);
            let printed = printed.split_whitespace().collect::<Vec<_>>().join(" ");
            assert_eq!(output.status.code(), Some(1), "{flag} {step}: {printed}");
            assert!(printed.contains(message), "{flag} {step}: {printed}");
        }
        for (vars, step) in [
            ("", with_default.as_str()),
            ("vars: {target: main}\n", own),
            ("vars: {target: main}\n", "{template: ask}"),
            ("", "{template: ask, inputs: {target: main}}"),
        ] {
            let project = prompting_project(vars, step);
            project.cmd().args(["run", flag]).assert().success();
        }
    }
}
