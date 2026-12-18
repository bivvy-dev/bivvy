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

use crate::support::bivvy_cmd;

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
