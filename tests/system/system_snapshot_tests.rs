//! System tests for `bivvy snapshot` CLI.
//!
//! Tests the snapshot subcommands: capture, list, and delete.
//! Each test uses an isolated project with change checks configured.
#![cfg(unix)]

use super::helpers::*;

const CHANGE_CHECK_CONFIG: &str = r#"
app_name: snapshot-test
steps:
  build:
    command: "cargo --version"
    check:
      type: change
      target: "Cargo.toml"
workflows:
  default:
    steps: [build]
"#;

fn run_snapshot(project: &std::path::Path, args: &[&str]) -> (bool, String) {
    let home = project_test_home(project);
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let output = std::process::Command::new(bin)
        .args(args)
        .current_dir(project)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local").join("share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_STATE_HOME", home.join(".local").join("state"))
        .stdin(std::process::Stdio::null())
        .output()
        .expect("Failed to run bivvy snapshot");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    (output.status.success(), format!("{stdout}{stderr}"))
}

#[test]
fn snapshot_capture_and_list() {
    let temp = setup_project_with_git(CHANGE_CHECK_CONFIG);

    std::fs::write(
        temp.path().join("Cargo.toml"),
        "[package]\nname = \"test\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();

    let (ok, combined) = run_snapshot(temp.path(), &["snapshot", "baseline-v1"]);
    assert!(ok, "snapshot capture should succeed, got: {combined}");

    let (ok, combined) = run_snapshot(temp.path(), &["snapshot", "list"]);
    assert!(
        combined.contains("baseline-v1"),
        "snapshot list should show 'baseline-v1', got: {combined}"
    );
    assert!(ok);
}

#[test]
fn snapshot_delete() {
    let temp = setup_project_with_git(CHANGE_CHECK_CONFIG);

    std::fs::write(
        temp.path().join("Cargo.toml"),
        "[package]\nname = \"test\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();

    let (ok, combined) = run_snapshot(temp.path(), &["snapshot", "to-delete"]);
    assert!(ok, "snapshot capture should succeed, got: {combined}");

    let (ok, combined) = run_snapshot(temp.path(), &["snapshot", "delete", "to-delete"]);
    assert!(ok, "snapshot delete should succeed, got: {combined}");

    let (ok, combined) = run_snapshot(temp.path(), &["snapshot", "list"]);
    assert!(ok, "snapshot list should succeed, got: {combined}");
    assert!(
        !combined.contains("to-delete"),
        "deleted snapshot should not appear in list, got: {combined}"
    );
}

#[test]
fn snapshot_no_change_checks_shows_message() {
    let config = r#"
app_name: no-changes
steps:
  hello:
    command: "cargo --version"
    check:
      type: execution
      command: "cargo --version"
workflows:
  default:
    steps: [hello]
"#;
    let temp = setup_project_with_git(config);

    let (_ok, combined) = run_snapshot(temp.path(), &["snapshot", "test-snap"]);
    assert!(
        combined.contains("No change checks") || combined.contains("no change"),
        "Should indicate no change checks found, got: {combined}"
    );
}
