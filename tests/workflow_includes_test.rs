//! End-to-end CLI integration tests for workflow inclusion (`workflow: <name>`).

use assert_cmd::Command;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn bivvy_cmd(project: &Path, home: &Path) -> Command {
    let mut cmd = Command::cargo_bin("bivvy").unwrap();
    cmd.current_dir(project)
        .env("HOME", home)
        .env("NO_COLOR", "1")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("CLICOLOR")
        .env("BIVVY_NO_UPDATE_CHECK", "1");
    cmd
}

fn setup_project(config: &str) -> (TempDir, TempDir) {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let bivvy_dir = project.path().join(".bivvy");
    fs::create_dir_all(&bivvy_dir).unwrap();
    fs::write(bivvy_dir.join("config.yml"), config).unwrap();
    (project, home)
}

#[test]
fn run_executes_included_workflow_and_standalone_included_workflow() {
    let (project, home) = setup_project(
        r#"
app_name: heff
steps:
  fmt:
    command: "printf 'fmt\n' >> run.log"
  test-core:
    command: "printf 'test-core\n' >> run.log"
  test-cli:
    command: "printf 'test-cli\n' >> run.log"
  lint:
    command: "printf 'lint\n' >> run.log"
workflows:
  rust-tests:
    steps:
      - test-core
      - test-cli
  commit-gate:
    steps:
      - fmt
      - workflow: rust-tests
      - lint
"#,
    );

    bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive", "-w", "commit-gate"])
        .assert()
        .success();

    let gate_log = fs::read_to_string(project.path().join("run.log")).unwrap();
    let gate_lines: Vec<&str> = gate_log.lines().collect();
    assert_eq!(gate_lines, vec!["fmt", "test-core", "test-cli", "lint"]);

    // Included workflow remains runnable on its own.
    fs::remove_file(project.path().join("run.log")).unwrap();
    bivvy_cmd(project.path(), home.path())
        .args([
            "run",
            "--non-interactive",
            "--force-all",
            "-w",
            "rust-tests",
        ])
        .assert()
        .success();

    let standalone_log = fs::read_to_string(project.path().join("run.log")).unwrap();
    let standalone_lines: Vec<&str> = standalone_log.lines().collect();
    assert_eq!(standalone_lines, vec!["test-core", "test-cli"]);
}

#[test]
fn run_supports_deep_nesting_and_cross_workflow_dependencies_and_skips() {
    let (project, home) = setup_project(
        r#"
app_name: deep-demo
steps:
  step-4:
    command: "printf 'step-4\n' >> order.log"
  step-3:
    command: "printf 'step-3\n' >> order.log"
    depends_on: [step-4]
  step-2:
    command: "printf 'step-2\n' >> order.log"
    depends_on: [step-3]
  step-1:
    command: "printf 'step-1\n' >> order.log"
    depends_on: [step-2]
workflows:
  w4:
    steps: [step-4]
  w3:
    steps: [step-3, { workflow: w4 }]
  w2:
    steps: [step-2, { workflow: w3 }]
  w1:
    steps: [step-1, { workflow: w2 }]
"#,
    );

    bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive", "-w", "w1"])
        .assert()
        .success();

    let log = fs::read_to_string(project.path().join("order.log")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines, vec!["step-4", "step-3", "step-2", "step-1"]);

    // Skipping an included workflow step cascades across the unified graph.
    fs::remove_file(project.path().join("order.log")).unwrap();
    bivvy_cmd(project.path(), home.path())
        .args([
            "run",
            "--non-interactive",
            "--force-all",
            "-w",
            "w1",
            "--skip",
            "step-3",
        ])
        .assert()
        .success();

    let skipped_log = fs::read_to_string(project.path().join("order.log")).unwrap();
    let skipped_lines: Vec<&str> = skipped_log.lines().collect();
    assert_eq!(skipped_lines, vec!["step-4"]);
}

#[test]
fn run_deduplicates_step_reached_via_multiple_included_workflows() {
    let (project, home) = setup_project(
        r#"
app_name: diamond
steps:
  shared:
    command: "printf 'shared\n' >> diamond.log"
  left-only:
    command: "printf 'left-only\n' >> diamond.log"
  right-only:
    command: "printf 'right-only\n' >> diamond.log"
workflows:
  common:
    steps: [shared]
  left:
    steps:
      - workflow: common
      - left-only
  right:
    steps:
      - workflow: common
      - right-only
  gate:
    steps:
      - workflow: left
      - workflow: right
      - shared
"#,
    );

    bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive", "-w", "gate"])
        .assert()
        .success();

    let log = fs::read_to_string(project.path().join("diamond.log")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines, vec!["shared", "left-only", "right-only"]);
}

#[test]
fn run_enforces_env_and_force_precedence_and_scoping() {
    let (project, home) = setup_project(
        r#"
app_name: precedence-demo
settings:
  env:
    FROM_GLOBAL: global
    SHARED: global
steps:
  outer-step:
    command: "printf '%s|%s|%s|%s\n' \"$FROM_GLOBAL\" \"$INNER_VAR\" \"$SHARED\" \"$OUTER_VAR\" > outer.env"
    check:
      type: presence
      target: already_done.flag
  inner-step:
    command: "printf '%s|%s|%s|%s\n' \"$FROM_GLOBAL\" \"$INNER_VAR\" \"$SHARED\" \"$OUTER_VAR\" > inner.env"
    check:
      type: presence
      target: already_done.flag
workflows:
  inner:
    steps: [inner-step]
    force_all: true
    env_file: .env.inner
    env:
      INNER_VAR: inner_env
      SHARED: inner_env
  outer:
    steps:
      - outer-step
      - workflow: inner
    env:
      OUTER_VAR: outer_env
      SHARED: outer_env
"#,
    );

    fs::write(project.path().join(".env.inner"), "INNER_VAR=inner_file\n").unwrap();
    fs::write(project.path().join("already_done.flag"), "done").unwrap();

    bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive", "-w", "outer"])
        .assert()
        .success();

    // outer-step's presence check passed and outer did not set force_all, so it did not run.
    assert!(!project.path().join("outer.env").exists());
    // inner-step ran because inner has force_all: true, and got outer's SHARED + inner's INNER_VAR.
    let inner_env = fs::read_to_string(project.path().join("inner.env")).unwrap();
    assert_eq!(inner_env.trim(), "global|inner_env|outer_env|outer_env");

    // Re-running with --force-all executes outer-step without leaking INNER_VAR into it.
    bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive", "--force-all", "-w", "outer"])
        .assert()
        .success();

    let outer_env = fs::read_to_string(project.path().join("outer.env")).unwrap();
    assert_eq!(outer_env.trim(), "global||outer_env|outer_env");
}

#[test]
fn lint_and_run_report_workflow_cycles_and_unknown_includes() {
    let (cycle_proj, home) = setup_project(
        r#"
app_name: cycle-demo
steps:
  s1:
    command: "true"
workflows:
  a:
    steps:
      - s1
      - workflow: b
  b:
    steps:
      - workflow: a
"#,
    );

    let lint_out = bivvy_cmd(cycle_proj.path(), home.path())
        .args(["lint", "--format", "json"])
        .output()
        .unwrap();
    assert!(!lint_out.status.success());
    let lint_json: serde_json::Value = serde_json::from_slice(&lint_out.stdout).unwrap();
    let diags = lint_json["diagnostics"].as_array().unwrap();
    assert!(
        diags.iter().any(|d| d["rule_id"] == "workflow-cycle"),
        "expected workflow-cycle diagnostic, got: {lint_json}"
    );

    let run_out = bivvy_cmd(cycle_proj.path(), home.path())
        .args(["run", "--non-interactive", "-w", "a"])
        .output()
        .unwrap();
    assert!(!run_out.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert!(
        combined.contains("Circular workflow inclusion"),
        "expected cycle error, got: {combined}"
    );

    let (unknown_proj, home2) = setup_project(
        r#"
app_name: unknown-demo
steps:
  s1:
    command: "true"
workflows:
  gate:
    steps:
      - s1
      - workflow: nonexistent
"#,
    );

    let lint_unknown = bivvy_cmd(unknown_proj.path(), home2.path())
        .args(["lint", "--format", "json"])
        .output()
        .unwrap();
    assert!(!lint_unknown.status.success());
    let unknown_json: serde_json::Value = serde_json::from_slice(&lint_unknown.stdout).unwrap();
    let unknown_diags = unknown_json["diagnostics"].as_array().unwrap();
    assert!(
        unknown_diags
            .iter()
            .any(|d| d["rule_id"] == "unknown-included-workflow"),
        "expected unknown-included-workflow diagnostic, got: {unknown_json}"
    );

    let run_unknown = bivvy_cmd(unknown_proj.path(), home2.path())
        .args(["run", "--non-interactive", "-w", "gate"])
        .output()
        .unwrap();
    assert!(!run_unknown.status.success());
}

#[test]
fn list_and_status_show_nested_workflows_in_text_and_json() {
    let (project, home) = setup_project(
        r#"
app_name: nesting-ui
steps:
  fmt:
    command: "true"
  build:
    command: "true"
  test-core:
    command: "true"
  lint:
    command: "true"
workflows:
  common:
    steps: [build]
  rust-tests:
    steps:
      - workflow: common
      - test-core
  commit-gate:
    description: "Commit gate"
    steps:
      - fmt
      - workflow: rust-tests
      - lint
"#,
    );

    // Run once so status reflects completed steps.
    bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive", "-w", "commit-gate"])
        .assert()
        .success();

    // bivvy list (human)
    let list_text = bivvy_cmd(project.path(), home.path())
        .args(["list"])
        .output()
        .unwrap();
    assert!(list_text.status.success());
    let list_stdout = String::from_utf8_lossy(&list_text.stdout);
    assert!(
        list_stdout.contains("workflow: rust-tests"),
        "{list_stdout}"
    );
    assert!(list_stdout.contains("workflow: common"), "{list_stdout}");

    // bivvy list --json
    let list_json_out = bivvy_cmd(project.path(), home.path())
        .args(["list", "--json"])
        .output()
        .unwrap();
    assert!(list_json_out.status.success());
    let list_json: serde_json::Value = serde_json::from_slice(&list_json_out.stdout).unwrap();
    let gate = list_json["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["name"] == "commit-gate")
        .unwrap();
    assert_eq!(gate["steps"][1]["workflow"], "rust-tests");
    assert_eq!(gate["includes"][0]["name"], "rust-tests");
    assert_eq!(gate["includes"][0]["includes"][0]["name"], "common");
    assert_eq!(gate["includes"][0]["includes"][0]["steps"][0], "build");

    // bivvy status commit-gate (human)
    let status_wf_out = bivvy_cmd(project.path(), home.path())
        .args(["status", "commit-gate"])
        .output()
        .unwrap();
    assert!(status_wf_out.status.success());
    let status_wf_stdout = String::from_utf8_lossy(&status_wf_out.stdout);
    assert!(
        status_wf_stdout.contains("Workflow: commit-gate"),
        "{status_wf_stdout}"
    );
    assert!(
        status_wf_stdout.contains("workflow: rust-tests"),
        "{status_wf_stdout}"
    );
    assert!(
        status_wf_stdout.contains("workflow: common"),
        "{status_wf_stdout}"
    );

    // bivvy status commit-gate --json
    let status_wf_json_out = bivvy_cmd(project.path(), home.path())
        .args(["status", "commit-gate", "--json"])
        .output()
        .unwrap();
    assert!(status_wf_json_out.status.success());
    let status_wf_json: serde_json::Value =
        serde_json::from_slice(&status_wf_json_out.stdout).unwrap();
    assert_eq!(status_wf_json["workflow"]["name"], "commit-gate");
    assert_eq!(
        status_wf_json["workflow"]["steps"][1]["workflow"],
        "rust-tests"
    );
    assert_eq!(
        status_wf_json["workflow"]["steps"][1]["steps"][0]["workflow"],
        "common"
    );
    assert_eq!(
        status_wf_json["workflow"]["steps"][1]["steps"][0]["steps"][0]["name"],
        "build"
    );
    assert_eq!(
        status_wf_json["workflow"]["steps"][1]["steps"][0]["steps"][0]["status"],
        "success"
    );

    // bivvy status --json (no workflow argument)
    let status_all_json_out = bivvy_cmd(project.path(), home.path())
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(status_all_json_out.status.success());
    let status_all_json: serde_json::Value =
        serde_json::from_slice(&status_all_json_out.stdout).unwrap();
    let status_wfs = status_all_json["workflows"].as_array().unwrap();
    assert!(status_wfs.iter().any(|w| w["name"] == "commit-gate"));
}

#[test]
fn split_workflow_files_can_include_each_other() {
    let (project, home) = setup_project("app_name: split-includes\n");
    let workflows_dir = project.path().join(".bivvy").join("workflows");
    fs::create_dir_all(&workflows_dir).unwrap();

    fs::write(
        workflows_dir.join("rust-tests.yml"),
        r#"
description: "Rust tests"
steps:
  test-core:
    command: "printf 'test-core\n' >> split.log"
workflow:
  steps:
    - test-core
"#,
    )
    .unwrap();

    fs::write(
        workflows_dir.join("commit-gate.yml"),
        r#"
description: "Commit gate"
steps:
  fmt:
    command: "printf 'fmt\n' >> split.log"
workflow:
  steps:
    - fmt
    - workflow: rust-tests
"#,
    )
    .unwrap();

    bivvy_cmd(project.path(), home.path())
        .args(["lint", "commit-gate"])
        .assert()
        .success();

    bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive", "-w", "commit-gate"])
        .assert()
        .success();

    let log = fs::read_to_string(project.path().join("split.log")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines, vec!["fmt", "test-core"]);
}
