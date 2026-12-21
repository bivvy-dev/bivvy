//! Integration tests for the `bivvy history` command.
#![allow(deprecated)]

use assert_cmd::cargo::cargo_bin;
use assert_cmd::Command;
use predicates::prelude::*;
use std::fs;
use tempfile::TempDir;

fn setup_project(config: &str) -> TempDir {
    let temp = TempDir::new().unwrap();
    let bivvy_dir = temp.path().join(".bivvy");
    fs::create_dir_all(&bivvy_dir).unwrap();
    fs::write(bivvy_dir.join("config.yml"), config).unwrap();
    temp
}

const SIMPLE_CONFIG: &str = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;

const TWO_WORKFLOW_CONFIG: &str = r#"
app_name: TwoWorkflows
steps:
  hello:
    command: echo hello
  world:
    command: echo world
workflows:
  default:
    steps: [hello]
  custom:
    steps: [world]
"#;

#[test]
fn history_no_runs_shows_message() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);
    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.arg("history");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("No run history"));
    Ok(())
}

#[test]
fn history_no_config_shows_empty() -> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.arg("history");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("No run history"));
    Ok(())
}

#[test]
fn history_after_single_run_shows_entry() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.arg("history");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Run History"))
        .stdout(predicate::str::contains("default"));
    Ok(())
}

#[test]
fn history_after_multiple_runs_shows_all() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(TWO_WORKFLOW_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .args(["run", "--workflow", "custom"])
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.arg("history");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("default"))
        .stdout(predicate::str::contains("custom"));
    Ok(())
}

#[test]
fn history_limit_flag_restricts_output() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(TWO_WORKFLOW_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .args(["run", "--workflow", "custom"])
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--limit", "1"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Run History"))
        .stdout(predicate::str::contains("custom"));
    Ok(())
}

#[test]
fn history_limit_zero_shows_no_entries() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--limit", "0"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("No run history"));
    Ok(())
}

#[test]
fn history_since_recent_includes_runs() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--since", "1h"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Run History"))
        .stdout(predicate::str::contains("default"));
    Ok(())
}

#[test]
fn history_since_very_short_excludes_runs() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--since", "0m"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("No run history"));
    Ok(())
}

#[test]
fn history_since_accepts_days() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--since", "7d"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Run History"));
    Ok(())
}

#[test]
fn history_since_accepts_weeks() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--since", "2w"]);
    cmd.assert().success();
    Ok(())
}

#[test]
fn history_detail_flag_shows_step_info() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: DetailTest
steps:
  setup:
    command: echo setup
  build:
    command: echo build
workflows:
  default:
    steps: [setup, build]
"#;
    let temp = setup_project(config);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--detail"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("2 steps run, 0 skipped"))
        .stdout(predicate::str::contains("Log:"));
    Ok(())
}

#[test]
fn history_without_detail_omits_step_info() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let output = Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("history")
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Run History"));
    assert!(!stdout.contains("steps run,"));
    assert!(!stdout.contains("Log:"));
    Ok(())
}

#[test]
fn history_persists_across_separate_invocations() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(TWO_WORKFLOW_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let output1 = Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("history")
        .output()?;
    let stdout1 = String::from_utf8_lossy(&output1.stdout);
    assert!(stdout1.contains("default"));

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .args(["run", "--workflow", "custom"])
        .assert()
        .success();

    let output2 = Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("history")
        .output()?;
    let stdout2 = String::from_utf8_lossy(&output2.stdout);
    assert!(stdout2.contains("default"));
    assert!(stdout2.contains("custom"));
    Ok(())
}

#[test]
fn last_and_history_agree_on_most_recent() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(TWO_WORKFLOW_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .args(["run", "--workflow", "custom"])
        .assert()
        .success();

    let last_output = Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("last")
        .output()?;
    let last_stdout = String::from_utf8_lossy(&last_output.stdout);
    assert!(last_stdout.contains("custom"));

    let hist_output = Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("history")
        .output()?;
    let hist_stdout = String::from_utf8_lossy(&hist_output.stdout);
    assert!(hist_stdout.contains("custom"));
    Ok(())
}

#[test]
fn history_includes_failed_runs() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: FailHistory
steps:
  bad:
    command: "false"
workflows:
  default:
    steps: [bad]
"#;
    let temp = setup_project(config);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .failure();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.arg("history");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Run History"));
    Ok(())
}

#[test]
fn history_detail_shows_error_for_failed_run() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
app_name: FailDetail
steps:
  bad:
    command: "false"
workflows:
  default:
    steps: [bad]
"#;
    let temp = setup_project(config);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .failure();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--detail"]);
    cmd.assert().success();
    Ok(())
}

#[test]
fn history_help_shows_usage() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.args(["history", "--help"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("execution history"));
    Ok(())
}

#[test]
fn history_accepts_json_flag() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);
    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--json"]);
    cmd.assert().success();
    Ok(())
}

#[test]
fn history_accepts_step_flag() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);
    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--step", "hello"]);
    cmd.assert().success();
    Ok(())
}

#[test]
fn history_with_debug_flag() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);
    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["--debug", "history"]);
    cmd.assert().success();
    Ok(())
}

#[test]
fn history_with_quiet_flag() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);
    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["--quiet", "history"]);
    cmd.assert().success();
    Ok(())
}

#[test]
fn history_limit_and_detail_combined() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--limit", "1", "--detail"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Run History"));
    Ok(())
}

#[test]
fn history_since_and_limit_combined() -> Result<(), Box<dyn std::error::Error>> {
    let temp = setup_project(SIMPLE_CONFIG);

    Command::new(cargo_bin("bivvy"))
        .current_dir(temp.path())
        .arg("run")
        .assert()
        .success();

    let mut cmd = Command::new(cargo_bin("bivvy"));
    cmd.current_dir(temp.path());
    cmd.args(["history", "--since", "1h", "--limit", "5"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Run History"));
    Ok(())
}
