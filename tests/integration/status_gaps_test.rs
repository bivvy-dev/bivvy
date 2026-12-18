//! Integration tests for `bivvy status` — gaps not covered by cli_test.rs.
//!
//! Covers: status output with various project states, environment filtering,
//! step-specific status, and display details.
#![allow(deprecated)]

use predicates::prelude::*;
use std::fs;
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, init_git_project, parse_json_stdout, run_git};
#[cfg(unix)]
use crate::support::{spawn_bivvy_run, wait_until};

struct IsolatedProject {
    _temp: TempDir,
    root: PathBuf,
    home: PathBuf,
}

impl IsolatedProject {
    fn new(config: Option<&str>) -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("project");
        let home = temp.path().join("home");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&home).unwrap();
        if let Some(cfg) = config {
            let bivvy_dir = root.join(".bivvy");
            fs::create_dir_all(&bivvy_dir).unwrap();
            fs::write(bivvy_dir.join("config.yml"), cfg).unwrap();
        }
        Self {
            _temp: temp,
            root,
            home,
        }
    }

    fn cmd(&self) -> assert_cmd::Command {
        bivvy_cmd(&self.root, &self.home)
    }
}

fn setup_project(config: &str) -> IsolatedProject {
    IsolatedProject::new(Some(config))
}

#[test]
fn status_no_config_fails() -> Result<(), Box<dyn std::error::Error>> {
    let project = IsolatedProject::new(None);
    let mut cmd = project.cmd();
    cmd.arg("status");
    cmd.assert()
        .failure()
        .stderr(predicate::str::contains("No configuration found"));
    Ok(())
}

#[test]
fn status_shows_app_name() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: MyTestApp
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.arg("status");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("MyTestApp"));
    Ok(())
}

#[test]
fn status_shows_steps_section() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  install:
    command: npm install
  build:
    command: npm run build
workflows:
  default:
    steps: [install, build]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.arg("status");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Steps:"))
        .stdout(predicate::str::contains("install"))
        .stdout(predicate::str::contains("build"));
    Ok(())
}

#[test]
fn status_shows_environment_section() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.arg("status");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Environment:"));
    Ok(())
}

#[test]
fn status_with_env_flag_shows_specified_environment() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.args(["status", "--env", "staging"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("staging"));
    Ok(())
}

#[test]
fn status_skips_steps_not_in_environment() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  dev_only:
    command: echo dev
    only_environments: [development]
  always_run:
    command: echo always
workflows:
  default:
    steps: [dev_only, always_run]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.args(["status", "--env", "ci"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("skipped in ci"));
    Ok(())
}

#[test]
fn status_all_pending_shows_hint() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  a:
    command: echo a
  b:
    command: echo b
workflows:
  default:
    steps: [a, b]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.arg("status");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("bivvy run"));
    Ok(())
}

#[test]
fn status_after_run_shows_completed_steps() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
    let project = setup_project(config);

    let mut run_cmd = project.cmd();
    run_cmd.arg("run");
    run_cmd.assert().success();

    let mut status_cmd = project.cmd();
    status_cmd.arg("status");
    status_cmd
        .assert()
        .success()
        .stdout(predicate::str::contains("✓"));
    Ok(())
}

#[test]
fn status_step_flag_shows_single_step() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  install:
    command: echo install
  build:
    command: echo build
workflows:
  default:
    steps: [install, build]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.args(["status", "--step", "install"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("install"));
    Ok(())
}

#[test]
fn status_step_flag_unknown_step_fails() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.args(["status", "--step", "nonexistent"]);
    cmd.assert()
        .failure()
        .stderr(predicate::str::contains("Unknown step"));
    Ok(())
}

#[test]
fn status_shows_requirements_when_present() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  install_deps:
    command: bundle install
    requires:
      - ruby
workflows:
  default:
    steps: [install_deps]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.arg("status");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Requirements:"))
        .stdout(predicate::str::contains("ruby"));
    Ok(())
}

#[test]
fn status_no_requirements_section_when_none() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.arg("status");
    let output = cmd.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("Requirements:"),
        "Should not show Requirements section when no steps have requires"
    );
    Ok(())
}

#[test]
fn status_many_steps_all_listed() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: Test
steps:
  step_a:
    command: echo a
  step_b:
    command: echo b
  step_c:
    command: echo c
  step_d:
    command: echo d
workflows:
  default:
    steps: [step_a, step_b, step_c, step_d]
"#;
    let project = setup_project(config);
    let mut cmd = project.cmd();
    cmd.arg("status");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("step_a"))
        .stdout(predicate::str::contains("step_b"))
        .stdout(predicate::str::contains("step_c"))
        .stdout(predicate::str::contains("step_d"));
    Ok(())
}

#[test]
fn status_order_is_stable_across_runs_and_matches_workflow_order() {
    let config = r#"
app_name: StableOrder
steps:
  zeta:
    command: "rustc --version"
  alpha:
    command: "rustc --version"
  middle:
    command: "rustc --version"
  beta:
    command: "rustc --version"
  commit-only:
    command: "rustc --version"
workflows:
  default:
    steps: [zeta, alpha, middle, beta]
  commit:
    steps: [commit-only]
"#;
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("proj");
    let home = temp.path().join("home");
    fs::create_dir_all(project.join(".bivvy")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(project.join(".bivvy/config.yml"), config).unwrap();

    let expected = ["zeta", "alpha", "middle", "beta"];
    let mut previous_human: Option<String> = None;

    for _ in 0..4 {
        let out = bivvy_cmd(&project, &home).arg("status").output().unwrap();
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(stdout.contains("Workflow: default"), "got:\n{stdout}");
        assert!(stdout.contains("Other workflows: commit"), "got:\n{stdout}");
        assert!(!stdout.contains("commit-only"), "got:\n{stdout}");

        if let Some(ref prev) = previous_human {
            assert_eq!(prev, &stdout, "human status output changed between runs");
        }
        previous_human = Some(stdout);

        let json_out = bivvy_cmd(&project, &home)
            .args(["status", "--json"])
            .output()
            .unwrap();
        assert!(json_out.status.success());
        let parsed = parse_json_stdout(&json_out);
        let names: Vec<&str> = parsed["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, expected);
    }
}

#[test]
fn status_rerun_hint_for_non_default_workflow_actually_reruns_failed_steps() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("proj");
    let home = temp.path().join("home");
    fs::create_dir_all(project.join(".bivvy")).unwrap();
    fs::create_dir_all(&home).unwrap();
    let gate_file = temp.path().join("allow_pass");

    let gate_cmd = if cfg!(windows) {
        format!("if not exist \"{}\" exit /b 1", gate_file.display())
    } else {
        format!("test -f '{}'", gate_file.display())
    };
    let config = format!(
        r#"
app_name: HintVerify
steps:
  dev-setup:
    command: "rustc --version"
  lint-check:
    command: "{gate_cmd}"
    rerun_window: "0"
  build-check:
    command: "{gate_cmd}"
    rerun_window: "0"
workflows:
  default:
    steps: [dev-setup]
  commit:
    steps: [lint-check, build-check]
"#
    );
    fs::write(project.join(".bivvy/config.yml"), config).unwrap();

    let fail_run = bivvy_cmd(&project, &home)
        .args(["run", "-w", "commit", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(fail_run.status.code(), Some(1));
    let fail_stdout = String::from_utf8_lossy(&fail_run.stdout);
    assert!(
        fail_stdout.contains("bivvy run -w commit --only=lint-check,build-check"),
        "expected run failure hint to include -w commit, got:\n{fail_stdout}"
    );

    let status_out = bivvy_cmd(&project, &home)
        .args(["status", "commit"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_stdout = String::from_utf8_lossy(&status_out.stdout);
    let expected_cmd = "bivvy run -w commit --only=lint-check,build-check";
    assert!(
        status_stdout.contains(expected_cmd),
        "expected working re-run hint `{expected_cmd}`, got:\n{status_stdout}"
    );

    fs::write(&gate_file, "ok").unwrap();

    let rerun_out = bivvy_cmd(&project, &home)
        .args([
            "run",
            "-w",
            "commit",
            "--only=lint-check,build-check",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert!(
        rerun_out.status.success(),
        "suggested re-run command failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&rerun_out.stdout),
        String::from_utf8_lossy(&rerun_out.stderr)
    );
    let rerun_stdout = String::from_utf8_lossy(&rerun_out.stdout);
    assert!(
        rerun_stdout.contains("2 run"),
        "expected suggested command to run both failed steps, got:\n{rerun_stdout}"
    );

    let after_json = parse_json_stdout(
        &bivvy_cmd(&project, &home)
            .args(["status", "commit", "--json"])
            .output()
            .unwrap(),
    );
    for step in after_json["steps"].as_array().unwrap() {
        assert_eq!(step["status"], "success", "expected success for {step}");
    }
}

#[test]
fn status_reflects_satisfied_steps_and_updates_last_activity() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("proj");
    let home = temp.path().join("home");
    fs::create_dir_all(project.join(".bivvy")).unwrap();
    fs::create_dir_all(&home).unwrap();

    let config = r#"
app_name: SatisfiedStatus
steps:
  clippy:
    command: "rustc --version"
    check:
      type: execution
      command: "rustc --version"
      validation: success
  rustfmt:
    command: "rustc --version"
    check:
      type: execution
      command: "rustc --version"
      validation: success
workflows:
  default:
    steps: [clippy, rustfmt]
"#;
    fs::write(project.join(".bivvy/config.yml"), config).unwrap();

    let first_run = bivvy_cmd(&project, &home)
        .args(["run", "--only=clippy", "--non-interactive"])
        .output()
        .unwrap();
    assert!(first_run.status.success());

    let first_status_human = bivvy_cmd(&project, &home).arg("status").output().unwrap();
    assert!(first_status_human.status.success());
    let human_stdout = String::from_utf8_lossy(&first_status_human.stdout);
    assert!(
        human_stdout.contains("Last activity:"),
        "expected Last activity after satisfied run:\n{human_stdout}"
    );
    assert!(
        human_stdout
            .lines()
            .any(|l| l.contains("✓") && l.contains("clippy")),
        "expected clippy to show ✓:\n{human_stdout}"
    );

    let first_json = parse_json_stdout(
        &bivvy_cmd(&project, &home)
            .args(["status", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(first_json["steps"][0]["name"], "clippy");
    assert_eq!(first_json["steps"][0]["status"], "success");
    assert_eq!(first_json["steps"][1]["name"], "rustfmt");
    assert_eq!(first_json["steps"][1]["status"], "pending");
    let first_activity =
        chrono::DateTime::parse_from_rfc3339(first_json["last_activity"].as_str().unwrap())
            .unwrap();

    std::thread::sleep(std::time::Duration::from_millis(20));

    let second_run = bivvy_cmd(&project, &home)
        .args(["run", "--only=rustfmt", "--non-interactive"])
        .output()
        .unwrap();
    assert!(second_run.status.success());

    let second_json = parse_json_stdout(
        &bivvy_cmd(&project, &home)
            .args(["status", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(second_json["steps"][0]["status"], "success");
    assert_eq!(second_json["steps"][1]["status"], "success");
    let second_activity =
        chrono::DateTime::parse_from_rfc3339(second_json["last_activity"].as_str().unwrap())
            .unwrap();
    assert!(
        second_activity > first_activity,
        "expected last_activity to advance: first={first_activity}, second={second_activity}"
    );
}

#[cfg(unix)]
#[test]
fn status_reflects_completed_and_satisfied_steps_after_interrupted_run() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("proj");
    let home = temp.path().join("home");
    fs::create_dir_all(project.join(".bivvy")).unwrap();
    fs::create_dir_all(&home).unwrap();
    let slow_started = temp.path().join("slow_started");

    let config = format!(
        r#"
app_name: InterruptedRun
steps:
  sat-step:
    command: "rustc --version"
    check:
      type: execution
      command: "rustc --version"
      validation: success
  done-step:
    command: "rustc --version"
    rerun_window: "0"
  slow-step:
    command: "touch '{ready}' && sleep 30"
    depends_on: [done-step]
    rerun_window: "0"
workflows:
  default:
    steps: [sat-step, done-step, slow-step]
"#,
        ready = slow_started.display()
    );
    fs::write(project.join(".bivvy/config.yml"), config).unwrap();

    let mut child = spawn_bivvy_run(&project, &home, &["run", "--non-interactive"]);
    let child_pid = child.id();

    wait_until(Duration::from_secs(10), "slow-step to start", || {
        slow_started.exists()
    });

    let rc = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGINT) };
    assert_eq!(rc, 0);
    let _ = child.wait();

    let status_json = parse_json_stdout(
        &bivvy_cmd(&project, &home)
            .args(["status", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(status_json["steps"][0]["name"], "sat-step");
    assert_eq!(status_json["steps"][0]["status"], "success");
    assert_eq!(status_json["steps"][1]["name"], "done-step");
    assert_eq!(status_json["steps"][1]["status"], "success");
    assert!(status_json["last_activity"].is_string());
}

#[test]
fn status_and_run_work_in_git_worktree_folder_and_tree_modes() {
    let temp = TempDir::new().unwrap();
    let main_repo = temp.path().join("main");
    let worktree = temp.path().join("worktrees").join("run-wt");
    let home = temp.path().join("home");
    fs::create_dir_all(&main_repo).unwrap();
    fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    fs::create_dir_all(&home).unwrap();

    let config = r#"
app_name: WorktreeDemo
steps:
  check-step:
    command: "rustc --version"
    check:
      type: execution
      command: "rustc --version"
      validation: success
  exec-step:
    command: "rustc --version"
    rerun_window: "0"
workflows:
  default:
    steps: [check-step, exec-step]
"#;
    init_git_project(&main_repo, &home, config);
    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "wt-branch",
            worktree.to_str().unwrap(),
        ],
    );

    let wt_run = bivvy_cmd(&worktree, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert!(wt_run.status.success());

    let wt_status = parse_json_stdout(
        &bivvy_cmd(&worktree, &home)
            .args(["status", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(wt_status["steps"][0]["status"], "success");
    assert_eq!(wt_status["steps"][1]["status"], "success");
    assert!(wt_status["last_activity"].is_string());

    let main_status = parse_json_stdout(
        &bivvy_cmd(&main_repo, &home)
            .args(["status", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(main_status["steps"][0]["status"], "pending");
    assert_eq!(main_status["steps"][1]["status"], "pending");

    let local_tree_cfg = "settings:\n  state:\n    mode: tree\n";
    fs::write(worktree.join(".bivvy/config.local.yml"), local_tree_cfg).unwrap();
    fs::write(main_repo.join(".bivvy/config.local.yml"), local_tree_cfg).unwrap();

    let wt_tree_run = bivvy_cmd(&worktree, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert!(wt_tree_run.status.success());

    let wt_tree_status = parse_json_stdout(
        &bivvy_cmd(&worktree, &home)
            .args(["status", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(wt_tree_status["steps"][0]["status"], "success");
    assert_eq!(wt_tree_status["steps"][1]["status"], "success");

    let main_tree_status = parse_json_stdout(
        &bivvy_cmd(&main_repo, &home)
            .args(["status", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(main_tree_status["steps"][0]["status"], "success");
    assert_eq!(main_tree_status["steps"][1]["status"], "success");
}

#[test]
fn status_other_workflows_shows_failed_count_for_split_workflow_files() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("proj");
    let home = temp.path().join("home");
    let workflows_dir = project.join(".bivvy").join("workflows");
    fs::create_dir_all(&workflows_dir).unwrap();
    fs::create_dir_all(&home).unwrap();

    fs::write(
        project.join(".bivvy/config.yml"),
        r#"
app_name: SplitStatusDemo
steps:
  setup:
    command: "rustc --version"
workflows:
  default:
    steps: [setup]
"#,
    )
    .unwrap();

    let fail_cmd = if cfg!(windows) { "exit /b 1" } else { "exit 1" };
    fs::write(
        workflows_dir.join("rust-tests.yml"),
        format!(
            r#"
description: "Split test suite"
steps:
  split-lint:
    command: "{fail_cmd}"
    rerun_window: "0"
  split-pass:
    command: "rustc --version"
    rerun_window: "0"
workflow:
  steps: [split-pass, split-lint]
"#
        ),
    )
    .unwrap();

    let fail_run = bivvy_cmd(&project, &home)
        .args(["run", "-w", "rust-tests", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(fail_run.status.code(), Some(1));

    let default_status = bivvy_cmd(&project, &home).arg("status").output().unwrap();
    assert!(default_status.status.success());
    let default_stdout = String::from_utf8_lossy(&default_status.stdout);
    assert!(
        default_stdout.contains("Workflow: default"),
        "got:\n{default_stdout}"
    );
    assert!(
        default_stdout.contains("Other workflows: rust-tests (1 failed)"),
        "expected split workflow failure count in Other workflows, got:\n{default_stdout}"
    );

    let split_status = bivvy_cmd(&project, &home)
        .args(["status", "rust-tests"])
        .output()
        .unwrap();
    assert!(split_status.status.success());
    let split_stdout = String::from_utf8_lossy(&split_status.stdout);
    assert!(
        split_stdout.contains("Workflow: rust-tests"),
        "got:\n{split_stdout}"
    );
    assert!(
        split_stdout.contains("bivvy run -w rust-tests --only=split-lint"),
        "expected working re-run hint for split workflow, got:\n{split_stdout}"
    );
}

#[test]
fn status_reflects_parallel_run_satisfied_succeeded_and_failed_steps() {
    let fail_cmd = if cfg!(windows) { "exit /b 1" } else { "exit 1" };
    let config = format!(
        r#"
app_name: ParallelStatusDemo
settings:
  parallel: true
  max_parallel: 3
steps:
  sat-step:
    command: "rustc --version"
    check:
      type: execution
      command: "rustc --version"
      validation: success
  ok-step:
    command: "rustc --version"
    rerun_window: "0"
  fail-step:
    command: "{fail_cmd}"
    depends_on: [sat-step, ok-step]
    rerun_window: "0"
workflows:
  default:
    steps: [sat-step, ok-step, fail-step]
"#
    );
    let project = setup_project(&config);

    let run = project
        .cmd()
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(
        run.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr),
    );

    let status_out = project.cmd().args(["status", "--json"]).output().unwrap();
    assert!(status_out.status.success());
    let status_json = parse_json_stdout(&status_out);

    assert_eq!(status_json["workflow"]["name"], "default");
    assert_eq!(status_json["steps"][0]["name"], "sat-step");
    assert_eq!(status_json["steps"][0]["status"], "success");
    assert_eq!(status_json["steps"][1]["name"], "ok-step");
    assert_eq!(status_json["steps"][1]["status"], "success");
    assert_eq!(status_json["steps"][2]["name"], "fail-step");
    assert_eq!(status_json["steps"][2]["status"], "failed");
    let last_activity = status_json["last_activity"]
        .as_str()
        .expect("expected last_activity timestamp after parallel run");
    chrono::DateTime::parse_from_rfc3339(last_activity)
        .expect("last_activity should be valid RFC3339");
}

fn normalize_status_output(raw: &str) -> String {
    let stripped = console::strip_ansi_codes(raw);
    let last_activity_re = regex::Regex::new(r"(?m)^(\s*Last activity:\s+).+$").unwrap();
    let step_rel_time_re = regex::Regex::new(
        r"(?m)^(\s+[✓✗⊘◌◐]\s+\S+\s+)(?:just now|yesterday|\d+\s+(?:seconds?|minutes?|hours?|days?|months?|years?)\s+ago)$",
    )
    .unwrap();
    let step_dur_re =
        regex::Regex::new(r"(?m)^(\s+[✓✗⊘◌◐]\s+\S+\s+)\d+(?:\.\d+)?(?:ms|s|m)$").unwrap();

    let trimmed = stripped
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    let with_activity = last_activity_re.replace_all(&trimmed, "${1}<time>");
    let with_rel_time = step_rel_time_re.replace_all(&with_activity, "${1}<time>");
    step_dur_re
        .replace_all(&with_rel_time, "${1}<dur>")
        .into_owned()
}

#[test]
fn status_layout_snapshot_default_workflow() {
    let config = r#"
app_name: LayoutDemo
steps:
  rust-check:
    command: "rustc --version"
    check:
      type: execution
      command: "rustc --version"
      validation: success
  deps:
    command: "rustc --version"
    rerun_window: "0"
  build:
    command: "rustc --version"
    rerun_window: "0"
  package:
    command: "rustc --version"
    rerun_window: "0"
workflows:
  default:
    steps: [rust-check, deps, build]
  release:
    steps: [package]
"#;
    let project = setup_project(config);

    let run = project
        .cmd()
        .args(["run", "--only=rust-check,deps", "--non-interactive"])
        .output()
        .unwrap();
    assert!(run.status.success());

    let out = project.cmd().arg("status").output().unwrap();
    assert!(out.status.success());
    let rendered = normalize_status_output(&String::from_utf8_lossy(&out.stdout));
    insta::assert_snapshot!("status_layout_snapshot_default_workflow", rendered);
}

#[test]
fn status_layout_snapshot_named_workflow() {
    let config = r#"
app_name: LayoutDemo
steps:
  setup:
    command: "rustc --version"
    rerun_window: "0"
  lint:
    command: "rustc --version"
    rerun_window: "0"
  test-suite:
    command: "rustc --version"
    rerun_window: "0"
workflows:
  default:
    steps: [setup]
  ci:
    steps: [lint, test-suite]
"#;
    let project = setup_project(config);

    let run = project
        .cmd()
        .args(["run", "-w", "ci", "--only=lint", "--non-interactive"])
        .output()
        .unwrap();
    assert!(run.status.success());

    let out = project.cmd().args(["status", "-w", "ci"]).output().unwrap();
    assert!(out.status.success());
    let rendered = normalize_status_output(&String::from_utf8_lossy(&out.stdout));
    insta::assert_snapshot!("status_layout_snapshot_named_workflow", rendered);
}

#[test]
fn status_layout_snapshot_failed_steps_rerun_hint() {
    let fail_cmd = if cfg!(windows) { "exit /b 1" } else { "exit 1" };
    let config = format!(
        r#"
app_name: LayoutDemo
steps:
  setup:
    command: "rustc --version"
    rerun_window: "0"
  format-check:
    command: "rustc --version"
    rerun_window: "0"
  lint-check:
    command: "{fail_cmd}"
    rerun_window: "0"
  build-check:
    command: "{fail_cmd}"
    rerun_window: "0"
  release-build:
    command: "rustc --version"
    rerun_window: "0"
workflows:
  default:
    steps: [setup]
  commit:
    steps: [format-check, lint-check, build-check, release-build]
"#
    );
    let project = setup_project(&config);

    let first = project
        .cmd()
        .args([
            "run",
            "-w",
            "commit",
            "--only=format-check,lint-check",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1));

    let second = project
        .cmd()
        .args([
            "run",
            "-w",
            "commit",
            "--only=build-check",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert_eq!(second.status.code(), Some(1));

    let out = project
        .cmd()
        .args(["status", "-w", "commit"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let rendered = normalize_status_output(&String::from_utf8_lossy(&out.stdout));
    insta::assert_snapshot!("status_layout_snapshot_failed_steps_rerun_hint", rendered);
}

#[test]
fn status_layout_snapshot_other_workflows_split_failed_counts() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("proj");
    let home = temp.path().join("home");
    let workflows_dir = project.join(".bivvy").join("workflows");
    fs::create_dir_all(&workflows_dir).unwrap();
    fs::create_dir_all(&home).unwrap();

    fs::write(
        project.join(".bivvy/config.yml"),
        r#"
app_name: LayoutDemo
steps:
  setup:
    command: "rustc --version"
    rerun_window: "0"
workflows:
  default:
    steps: [setup]
"#,
    )
    .unwrap();

    let fail_cmd = if cfg!(windows) { "exit /b 1" } else { "exit 1" };
    fs::write(
        workflows_dir.join("rust-tests.yml"),
        format!(
            r#"
description: "Split test suite"
steps:
  unit-pass:
    command: "rustc --version"
    rerun_window: "0"
  unit-fail:
    command: "{fail_cmd}"
    rerun_window: "0"
workflow:
  steps: [unit-pass, unit-fail]
"#
        ),
    )
    .unwrap();

    fs::write(
        workflows_dir.join("release.yml"),
        r#"
description: "Release workflow"
steps:
  package:
    command: "rustc --version"
    rerun_window: "0"
workflow:
  steps: [package]
"#,
    )
    .unwrap();

    let default_run = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert!(default_run.status.success());

    let split_run = bivvy_cmd(&project, &home)
        .args(["run", "-w", "rust-tests", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(split_run.status.code(), Some(1));

    let out = bivvy_cmd(&project, &home).arg("status").output().unwrap();
    assert!(out.status.success());
    let rendered = normalize_status_output(&String::from_utf8_lossy(&out.stdout));
    insta::assert_snapshot!(
        "status_layout_snapshot_other_workflows_split_failed_counts",
        rendered
    );
}

#[test]
fn status_layout_snapshot_multiple_workflows_and_other_steps() {
    let fail_cmd = if cfg!(windows) { "exit /b 1" } else { "exit 1" };
    let config = format!(
        r#"
app_name: LayoutDemo
steps:
  lint:
    command: "{fail_cmd}"
    rerun_window: "0"
  test:
    command: "rustc --version"
    rerun_window: "0"
  package:
    command: "rustc --version"
    rerun_window: "0"
  orphan-tool:
    command: "rustc --version"
    rerun_window: "0"
workflows:
  ci:
    steps: [lint, test]
  release:
    steps: [package]
"#
    );
    let project = setup_project(&config);

    let ci_run = project
        .cmd()
        .args(["run", "-w", "ci", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(ci_run.status.code(), Some(1));

    let out = project.cmd().arg("status").output().unwrap();
    assert!(out.status.success());
    let rendered = normalize_status_output(&String::from_utf8_lossy(&out.stdout));
    insta::assert_snapshot!(
        "status_layout_snapshot_multiple_workflows_and_other_steps",
        rendered
    );
}
