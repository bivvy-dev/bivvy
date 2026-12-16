//! End-to-end binary tests for step timeouts, no-output watchdog, and process tree cleanup.

use std::fs;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use bivvy::runner::run_lock::is_process_alive;
use tempfile::TempDir;

#[cfg(unix)]
use crate::support::wait_until;
use crate::support::{bivvy_cmd, init_git_project, parse_json_stdout};

#[cfg(unix)]
#[test]
fn step_past_timeout_is_stopped_kills_child_tree_and_records_failed_reason() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let child_pid_file = temp.path().join("child.pid");
    let grandchild_pid_file = temp.path().join("grandchild.pid");
    let downstream_marker = temp.path().join("downstream.ran");

    let config = format!(
        r#"
app_name: timeout-demo
steps:
  slow-step:
    command: "trap '' TERM; sh -c \"trap '' TERM; (trap '' TERM; exec sleep 30) & echo \\$! > '{grandchild}'; wait\" & echo $! > '{child}'; wait"
    timeout: "400ms"
    rerun_window: "0"
  downstream:
    command: "touch '{marker}'"
    depends_on: [slow-step]
    rerun_window: "0"
workflows:
  default:
    steps: [slow-step, downstream]
"#,
        child = child_pid_file.display(),
        grandchild = grandchild_pid_file.display(),
        marker = downstream_marker.display(),
    );
    init_git_project(&project, &home, &config);

    let started = Instant::now();
    let run_out = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(run_out.status.code(), Some(1));
    assert!(
        elapsed < Duration::from_secs(10),
        "timed-out step took too long: {elapsed:?}"
    );
    assert!(
        !downstream_marker.exists(),
        "dependent step must not run after timed-out dependency"
    );

    let combined_stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(
        combined_stderr.contains("timed out after 400ms"),
        "expected timeout reason in stderr, got:\n{combined_stderr}"
    );

    let child_pid: u32 = fs::read_to_string(&child_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let grandchild_pid: u32 = fs::read_to_string(&grandchild_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_until(
        Duration::from_secs(5),
        "child and grandchild processes to exit",
        || !is_process_alive(child_pid) && !is_process_alive(grandchild_pid),
    );

    let last_out = bivvy_cmd(&project, &home)
        .args(["last", "--json"])
        .output()
        .unwrap();
    assert!(last_out.status.success());
    let last_json = parse_json_stdout(&last_out);
    assert_eq!(last_json["success"], false);
    assert!(
        last_json["error"]
            .as_str()
            .unwrap_or("")
            .contains("timed out after 400ms"),
        "expected timeout reason in bivvy last --json, got: {last_json}"
    );
    let slow_step = last_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "slow-step")
        .unwrap();
    assert_eq!(slow_step["outcome"], "failed");
    assert!(
        slow_step["detail"]
            .as_str()
            .unwrap_or("")
            .contains("timed out after 400ms"),
        "expected step detail to record timeout reason, got: {slow_step}"
    );

    let status_out = bivvy_cmd(&project, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_json = parse_json_stdout(&status_out);
    let status_step = status_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "slow-step")
        .unwrap();
    assert_eq!(status_step["status"], "failed");
    assert!(
        status_step["error"]
            .as_str()
            .unwrap_or("")
            .contains("timed out after 400ms"),
        "expected persisted step error in status --json, got: {status_step}"
    );
}

#[cfg(unix)]
#[test]
fn step_past_no_output_watchdog_is_stopped_kills_tree_and_records_failed_reason() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let grandchild_pid_file = temp.path().join("silent_grandchild.pid");

    let config = format!(
        r#"
app_name: watchdog-demo
steps:
  hung-suite:
    command: "echo running tests; (exec sleep 30) & echo $! > '{grandchild}'; wait"
    timeout: "10s"
    no_output_timeout: "400ms"
    rerun_window: "0"
workflows:
  default:
    steps: [hung-suite]
"#,
        grandchild = grandchild_pid_file.display(),
    );
    init_git_project(&project, &home, &config);

    let started = Instant::now();
    let run_out = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(run_out.status.code(), Some(1));
    assert!(
        elapsed < Duration::from_secs(5),
        "watchdog should fire well before 10s wall-clock timeout, took {elapsed:?}"
    );

    let combined_stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(
        combined_stderr.contains("stopped after 400ms with no output"),
        "expected watchdog reason in stderr, got:\n{combined_stderr}"
    );

    let grandchild_pid: u32 = fs::read_to_string(&grandchild_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_until(
        Duration::from_secs(5),
        "watchdog grandchild to exit",
        || !is_process_alive(grandchild_pid),
    );

    let last_out = bivvy_cmd(&project, &home)
        .args(["last", "--json"])
        .output()
        .unwrap();
    assert!(last_out.status.success());
    let last_json = parse_json_stdout(&last_out);
    assert_eq!(last_json["success"], false);
    let step = last_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "hung-suite")
        .unwrap();
    assert_eq!(step["outcome"], "failed");
    assert!(
        step["detail"]
            .as_str()
            .unwrap_or("")
            .contains("stopped after 400ms with no output"),
        "expected watchdog reason in bivvy last --json, got: {step}"
    );

    let status_out = bivvy_cmd(&project, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_json = parse_json_stdout(&status_out);
    let status_step = status_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "hung-suite")
        .unwrap();
    assert_eq!(status_step["status"], "failed");
    assert!(
        status_step["error"]
            .as_str()
            .unwrap_or("")
            .contains("stopped after 400ms with no output"),
        "expected watchdog error in status --json, got: {status_step}"
    );
}

#[cfg(unix)]
#[test]
fn step_with_periodic_output_survives_watchdog_and_defaults_and_overrides_apply() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let config = r#"
app_name: watchdog-reset-demo
settings:
  defaults:
    timeout: "5s"
    no_output_timeout: "350ms"
steps:
  chatty:
    command: "for i in 1 2 3 4; do echo step-$i; sleep 0.12; done"
    rerun_window: "0"
  exempt:
    command: "sleep 0.5 && echo exempt-ok"
    no_output_timeout: "none"
    rerun_window: "0"
workflows:
  default:
    steps: [chatty, exempt]
  override-tight:
    steps: [exempt]
    overrides:
      exempt:
        no_output_timeout: "200ms"
"#;
    init_git_project(&project, &home, config);

    let default_out = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert!(
        default_out.status.success(),
        "chatty and exempt steps should succeed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&default_out.stdout),
        String::from_utf8_lossy(&default_out.stderr),
    );

    let override_out = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "override-tight"])
        .output()
        .unwrap();
    assert_eq!(override_out.status.code(), Some(1));
    let override_stderr = String::from_utf8_lossy(&override_out.stderr);
    assert!(
        override_stderr.contains("stopped after 200ms with no output"),
        "expected workflow override watchdog failure, got:\n{override_stderr}"
    );
}

#[test]
fn lint_reports_invalid_timeout_and_watchdog_values() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let config = r#"
app_name: invalid-timeout-demo
steps:
  bad:
    command: "true"
    timeout: "10mm"
    no_output_timeout: "abc"
workflows:
  default:
    steps: [bad]
"#;
    init_git_project(&project, &home, config);

    let lint_out = bivvy_cmd(&project, &home)
        .args(["lint", "--format", "json"])
        .output()
        .unwrap();
    assert!(!lint_out.status.success());
    let stdout = String::from_utf8_lossy(&lint_out.stdout);
    assert!(
        stdout.contains("timeout-format"),
        "expected timeout-format diagnostic in lint output, got:\n{stdout}"
    );
}
