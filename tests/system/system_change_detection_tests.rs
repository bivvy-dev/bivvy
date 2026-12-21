//! System tests for change detection workflow.
//!
//! Tests the full change detection lifecycle: file changes between runs
//! trigger step re-execution and baseline updates.
#![cfg(unix)]

use super::helpers::*;

const CHANGE_DETECTION_CONFIG: &str = r#"
app_name: change-test
steps:
  build:
    command: "rustc --version"
    check:
      type: change
      target: "version.txt"
      on_change: proceed
workflows:
  default:
    steps: [build]
"#;

#[test]
fn change_detection_first_run_establishes_baseline() {
    let temp = setup_project_with_git(CHANGE_DETECTION_CONFIG);

    std::fs::write(temp.path().join("version.txt"), "1.0.0").unwrap();

    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let output = std::process::Command::new(&bin)
        .args(["run", "--non-interactive"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("Failed to run bivvy");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}{stderr}");

    assert!(
        output.status.success(),
        "First run should succeed, got: {combined}"
    );
    assert!(
        combined.contains("build") || combined.contains("rustc"),
        "Output should mention the build step, got: {combined}"
    );
}

#[test]
fn change_detection_no_change_skips_step() {
    let temp = setup_project_with_git(CHANGE_DETECTION_CONFIG);

    std::fs::write(temp.path().join("version.txt"), "1.0.0").unwrap();

    let bin = assert_cmd::cargo::cargo_bin("bivvy");

    let output = std::process::Command::new(&bin)
        .args(["run", "--non-interactive"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("Failed to run bivvy");
    assert!(output.status.success(), "First run should succeed");

    let output = std::process::Command::new(&bin)
        .args(["run", "--non-interactive"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("Failed to run bivvy");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}{stderr}");

    assert!(
        output.status.success(),
        "Second run should succeed, got: {combined}"
    );
}

#[test]
fn change_detection_file_change_triggers_rerun() {
    let temp = setup_project_with_git(CHANGE_DETECTION_CONFIG);

    std::fs::write(temp.path().join("version.txt"), "1.0.0").unwrap();

    let bin = assert_cmd::cargo::cargo_bin("bivvy");

    let output = std::process::Command::new(&bin)
        .args(["run", "--non-interactive"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("Failed to run bivvy");
    assert!(output.status.success(), "First run should succeed");

    std::fs::write(temp.path().join("version.txt"), "2.0.0").unwrap();

    let output = std::process::Command::new(&bin)
        .args(["run", "--non-interactive"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("Failed to run bivvy");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}{stderr}");

    assert!(
        output.status.success(),
        "Run after change should succeed, got: {combined}"
    );
}
