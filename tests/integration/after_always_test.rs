//! End-to-end binary tests for `after_always` step teardown hooks.

use std::fs;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use bivvy::runner::run_lock::run_lock_path;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, init_git_project, parse_json_stdout};
#[cfg(unix)]
use crate::support::{spawn_bivvy_run, wait_until};

fn setup_project(config: &str) -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    fs::create_dir_all(project.join(".bivvy")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(project.join(".bivvy").join("config.yml"), config).unwrap();
    (temp, project, home)
}

#[cfg(unix)]
#[test]
fn after_always_runs_on_pass_fail_and_before_hook_failure_with_outcome_env() {
    let temp = TempDir::new().unwrap();
    let pass_out = temp.path().join("pass.txt");
    let fail_out = temp.path().join("fail.txt");
    let before_fail_out = temp.path().join("before-fail.txt");
    let skipped_main = temp.path().join("skipped-main.txt");

    let config = format!(
        r#"
app_name: after-always-demo
steps:
  pass-step:
    command: "true"
    after:
      - "printf '%s|%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" \"$BIVVY_STEP_EXIT_CODE\" > '{pass_out}'"
    after_always: true
    rerun_window: "0"
  fail-step:
    command: "echo 'step failed cleanly' >&2; exit 42"
    after:
      - "printf '%s|%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" \"$BIVVY_STEP_EXIT_CODE\" > '{fail_out}'"
    after_always: true
    rerun_window: "0"
  before-fail-step:
    before:
      - "echo 'before setup failed' >&2; exit 9"
    command: "touch '{skipped_main}'"
    after:
      - "printf '%s|%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" \"$BIVVY_STEP_EXIT_CODE\" > '{before_fail_out}'"
    after_always: true
    rerun_window: "0"
workflows:
  pass-wf:
    steps: [pass-step]
  fail-wf:
    steps: [fail-step]
  before-fail-wf:
    steps: [before-fail-step]
"#,
        pass_out = pass_out.display(),
        fail_out = fail_out.display(),
        before_fail_out = before_fail_out.display(),
        skipped_main = skipped_main.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let pass_res = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "pass-wf"])
        .output()
        .unwrap();
    assert_eq!(pass_res.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&pass_out).unwrap(), "passed|pass-step|0");

    let fail_res = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "fail-wf"])
        .output()
        .unwrap();
    assert_eq!(fail_res.status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(&fail_out).unwrap(),
        "failed|fail-step|42"
    );

    let before_res = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "before-fail-wf"])
        .output()
        .unwrap();
    assert_eq!(before_res.status.code(), Some(1));
    assert!(!skipped_main.exists());
    assert_eq!(
        fs::read_to_string(&before_fail_out).unwrap(),
        "failed|before-fail-step|"
    );
}

#[cfg(unix)]
#[test]
fn default_setting_keeps_skipping_after_hooks_on_failure_and_before_hook_failure() {
    let temp = TempDir::new().unwrap();
    let fail_marker = temp.path().join("fail-after.txt");
    let before_marker = temp.path().join("before-after.txt");

    let config = format!(
        r#"
app_name: after-default-demo
steps:
  fail-step:
    command: "exit 1"
    after:
      - "touch '{fail_marker}'"
    rerun_window: "0"
  before-fail-step:
    before:
      - "exit 1"
    command: "true"
    after:
      - "touch '{before_marker}'"
    rerun_window: "0"
workflows:
  fail-wf:
    steps: [fail-step]
  before-fail-wf:
    steps: [before-fail-step]
"#,
        fail_marker = fail_marker.display(),
        before_marker = before_marker.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let fail_res = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "fail-wf"])
        .output()
        .unwrap();
    assert_eq!(fail_res.status.code(), Some(1));
    assert!(!fail_marker.exists());

    let before_res = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "before-fail-wf"])
        .output()
        .unwrap();
    assert_eq!(before_res.status.code(), Some(1));
    assert!(!before_marker.exists());
}

#[cfg(unix)]
#[test]
fn after_always_supports_global_and_workflow_defaults_with_precedence() {
    let temp = TempDir::new().unwrap();
    let global_ran = temp.path().join("global-ran.txt");
    let wf_disabled = temp.path().join("wf-disabled.txt");
    let step_disabled = temp.path().join("step-disabled.txt");
    let wf_override_enabled = temp.path().join("wf-override-enabled.txt");

    let config = format!(
        r#"
app_name: precedence-demo
settings:
  defaults:
    after_always: true
steps:
  inherits-default:
    command: "exit 1"
    after:
      - "touch '{global_ran}'"
    rerun_window: "0"
  inherits-in-disabled-wf:
    command: "exit 1"
    after:
      - "touch '{wf_disabled}'"
    rerun_window: "0"
  step-opts-out:
    command: "exit 1"
    after:
      - "touch '{step_disabled}'"
    after_always: false
    rerun_window: "0"
  step-overridden:
    command: "exit 1"
    after:
      - "touch '{wf_override_enabled}'"
    after_always: false
    rerun_window: "0"
workflows:
  global-wf:
    steps: [inherits-default, step-opts-out]
  wf-off:
    steps: [inherits-in-disabled-wf]
    settings:
      after_always: false
  wf-override:
    steps: [step-overridden]
    settings:
      after_always: false
    overrides:
      step-overridden:
        after_always: true
"#,
        global_ran = global_ran.display(),
        wf_disabled = wf_disabled.display(),
        step_disabled = step_disabled.display(),
        wf_override_enabled = wf_override_enabled.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let res_global = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "global-wf"])
        .output()
        .unwrap();
    assert_eq!(res_global.status.code(), Some(1));
    assert!(global_ran.exists());
    assert!(!step_disabled.exists());

    let res_wf_off = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "wf-off"])
        .output()
        .unwrap();
    assert_eq!(res_wf_off.status.code(), Some(1));
    assert!(!wf_disabled.exists());

    let res_override = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "wf-override"])
        .output()
        .unwrap();
    assert_eq!(res_override.status.code(), Some(1));
    assert!(wf_override_enabled.exists());
}

#[cfg(unix)]
#[test]
fn workflow_default_enables_after_always_when_global_default_is_off() {
    let temp = TempDir::new().unwrap();
    let wf_on_ran = temp.path().join("wf-on-ran.txt");
    let wf_off_skipped = temp.path().join("wf-off-skipped.txt");

    let config = format!(
        r#"
app_name: workflow-default-demo
steps:
  step-a:
    command: "exit 1"
    after:
      - "touch '{wf_on_ran}'"
    rerun_window: "0"
  step-b:
    command: "exit 1"
    after:
      - "touch '{wf_off_skipped}'"
    rerun_window: "0"
workflows:
  with-cleanup:
    steps: [step-a]
    settings:
      after_always: true
  default-wf:
    steps: [step-b]
"#,
        wf_on_ran = wf_on_ran.display(),
        wf_off_skipped = wf_off_skipped.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let on_res = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "with-cleanup"])
        .output()
        .unwrap();
    assert_eq!(on_res.status.code(), Some(1));
    assert!(wf_on_ran.exists());

    let off_res = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "default-wf"])
        .output()
        .unwrap();
    assert_eq!(off_res.status.code(), Some(1));
    assert!(!wf_off_skipped.exists());
}

#[cfg(unix)]
#[test]
fn after_hook_failure_is_reported_without_changing_step_result_or_hiding_error() {
    let temp = TempDir::new().unwrap();
    let second_after_fail = temp.path().join("second-fail.txt");
    let second_after_pass = temp.path().join("second-pass.txt");

    let config = format!(
        r#"
app_name: after-failure-reporting
settings:
  defaults:
    output: quiet
steps:
  failing-step:
    command: "echo 'PRIMARY_BUILD_FAILURE' >&2; exit 3"
    after:
      - "echo 'TEARDOWN_FAILED_ON_FAIL' >&2; exit 2"
      - "touch '{second_after_fail}'"
    after_always: true
    rerun_window: "0"
  passing-step:
    command: "echo 'BUILD_OK'"
    after:
      - "echo 'TEARDOWN_FAILED_ON_PASS' >&2; exit 2"
      - "touch '{second_after_pass}'"
    after_always: true
    rerun_window: "0"
workflows:
  fail-wf:
    steps: [failing-step]
  pass-wf:
    steps: [passing-step]
"#,
        second_after_fail = second_after_fail.display(),
        second_after_pass = second_after_pass.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let fail_res = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "fail-wf"])
        .output()
        .unwrap();
    assert_eq!(fail_res.status.code(), Some(1));
    let fail_stderr = String::from_utf8_lossy(&fail_res.stderr);
    assert!(
        fail_stderr.contains("PRIMARY_BUILD_FAILURE"),
        "expected step's own error in stderr, got:\n{fail_stderr}"
    );
    assert!(
        fail_stderr.contains("TEARDOWN_FAILED_ON_FAIL"),
        "expected after-hook error in stderr, got:\n{fail_stderr}"
    );
    assert!(second_after_fail.exists());

    let pass_res = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "pass-wf"])
        .output()
        .unwrap();
    assert_eq!(pass_res.status.code(), Some(0));
    let pass_stderr = String::from_utf8_lossy(&pass_res.stderr);
    assert!(
        pass_stderr.contains("TEARDOWN_FAILED_ON_PASS"),
        "expected after-hook error in stderr, got:\n{pass_stderr}"
    );
    assert!(second_after_pass.exists());
}

#[cfg(unix)]
#[test]
fn sigint_interrupt_runs_after_hooks_when_after_always_enabled() {
    let temp = TempDir::new().unwrap();
    let ready_file = temp.path().join("ready");
    let after_file = temp.path().join("after-cancelled.txt");

    let config = format!(
        r#"
app_name: sigint-demo
steps:
  long-step:
    command: "touch '{ready}' && sleep 30"
    after:
      - "printf '%s|%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" \"$BIVVY_STEP_EXIT_CODE\" > '{after_file}'"
    after_always: true
    rerun_window: "0"
workflows:
  default:
    steps: [long-step]
"#,
        ready = ready_file.display(),
        after_file = after_file.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let child = spawn_bivvy_run(&project, &home, &["run", "--non-interactive"]);
    let child_pid = child.id();

    wait_until(Duration::from_secs(10), "ready file", || {
        ready_file.exists()
    });

    let rc = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGINT) };
    assert_eq!(rc, 0);

    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(130),
        "expected exit code 130 after SIGINT, got {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(&after_file).unwrap(),
        "cancelled|long-step|"
    );

    let status_out = bivvy_cmd(&project, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    let status_json = parse_json_stdout(&status_out);
    let step_entry = status_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "long-step")
        .unwrap();
    assert_eq!(step_entry["status"], "cancelled");
}

#[cfg(unix)]
#[test]
fn sigint_interrupt_reports_after_hook_failure_while_keeping_exit_code_130() {
    let temp = TempDir::new().unwrap();
    let ready_file = temp.path().join("ready");
    let after_ran = temp.path().join("after-ran.txt");

    let config = format!(
        r#"
app_name: sigint-after-fail
steps:
  long-step:
    command: "touch '{ready}' && sleep 30"
    after:
      - "echo 'INTERRUPT_TEARDOWN_ERROR' >&2; exit 2"
      - "touch '{after_ran}'"
    after_always: true
    rerun_window: "0"
workflows:
  default:
    steps: [long-step]
"#,
        ready = ready_file.display(),
        after_ran = after_ran.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let child = spawn_bivvy_run(&project, &home, &["run", "--non-interactive"]);
    let child_pid = child.id();

    wait_until(Duration::from_secs(10), "ready file", || {
        ready_file.exists()
    });

    let rc = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGINT) };
    assert_eq!(rc, 0);

    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("INTERRUPT_TEARDOWN_ERROR"),
        "expected after-hook error in stderr, got:\n{stderr}"
    );
    assert!(after_ran.exists());
}

#[cfg(unix)]
#[test]
fn sigint_interrupt_skips_after_hooks_when_after_always_is_default() {
    let temp = TempDir::new().unwrap();
    let ready_file = temp.path().join("ready");
    let after_marker = temp.path().join("after-should-not-run.txt");

    let config = format!(
        r#"
app_name: sigint-default-demo
steps:
  long-step:
    command: "touch '{ready}' && sleep 30"
    after:
      - "touch '{after_marker}'"
    rerun_window: "0"
workflows:
  default:
    steps: [long-step]
"#,
        ready = ready_file.display(),
        after_marker = after_marker.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let child = spawn_bivvy_run(&project, &home, &["run", "--non-interactive"]);
    let child_pid = child.id();

    wait_until(Duration::from_secs(10), "ready file", || {
        ready_file.exists()
    });

    let rc = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGINT) };
    assert_eq!(rc, 0);

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.signal() == Some(libc::SIGINT) || output.status.code() == Some(130),
        "expected SIGINT termination, got {:?}",
        output.status
    );
    assert!(!after_marker.exists());
}

#[cfg(unix)]
#[test]
fn bivvy_cancel_runs_after_hooks_for_locked_step_with_after_always() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let ready_file = temp.path().join("ready");
    let after_file = temp.path().join("cancel-after.txt");
    let lock_path = run_lock_path(&project);

    let config = format!(
        r#"
app_name: cancel-after-demo
steps:
  gated-step:
    command: "touch '{ready}' && sleep 30"
    after:
      - "printf '%s|%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" \"$BIVVY_STEP_EXIT_CODE\" > '{after_file}'"
    run_lock: true
    after_always: true
    rerun_window: "0"
workflows:
  commit-check:
    steps: [gated-step]
"#,
        ready = ready_file.display(),
        after_file = after_file.display(),
    );
    init_git_project(&project, &home, &config);

    let run_child = spawn_bivvy_run(
        &project,
        &home,
        &["run", "--non-interactive", "-w", "commit-check"],
    );

    wait_until(Duration::from_secs(10), "ready file and lock", || {
        ready_file.exists() && run_lock_path(&project).exists()
    });

    let cancel_out = bivvy_cmd(&project, &home)
        .args(["cancel", "--json"])
        .output()
        .unwrap();
    assert!(
        cancel_out.status.success(),
        "bivvy cancel failed: {}",
        String::from_utf8_lossy(&cancel_out.stderr)
    );

    let run_out = run_child.wait_with_output().unwrap();
    assert_eq!(
        run_out.status.code(),
        Some(130),
        "expected cancelled run to exit 130, got {:?}\nstdout:\n{}\nstderr:\n{}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert!(!lock_path.exists());
    assert_eq!(
        fs::read_to_string(&after_file).unwrap(),
        "cancelled|gated-step|"
    );

    let status_out = bivvy_cmd(&project, &home)
        .args(["status", "--json", "-w", "commit-check"])
        .output()
        .unwrap();
    let status_json = parse_json_stdout(&status_out);
    let step_entry = status_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "gated-step")
        .unwrap();
    assert_eq!(step_entry["status"], "cancelled");
}

#[cfg(unix)]
#[test]
fn bivvy_cancel_during_before_hook_runs_after_hooks_when_after_always_enabled() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let before_ready = temp.path().join("before-ready");
    let main_marker = temp.path().join("main-ran");
    let after_file = temp.path().join("cancel-before-after.txt");

    let config = format!(
        r#"
app_name: cancel-before-after-demo
steps:
  gated-step:
    before:
      - "touch '{before_ready}' && sleep 30"
    command: "touch '{main_marker}'"
    after:
      - "printf '%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" > '{after_file}'"
    run_lock: true
    after_always: true
    rerun_window: "0"
workflows:
  commit-check:
    steps: [gated-step]
"#,
        before_ready = before_ready.display(),
        main_marker = main_marker.display(),
        after_file = after_file.display(),
    );
    init_git_project(&project, &home, &config);

    let run_child = spawn_bivvy_run(
        &project,
        &home,
        &["run", "--non-interactive", "-w", "commit-check"],
    );

    wait_until(Duration::from_secs(10), "before ready and lock", || {
        before_ready.exists() && run_lock_path(&project).exists()
    });

    let cancel_out = bivvy_cmd(&project, &home)
        .args(["cancel"])
        .output()
        .unwrap();
    assert!(
        cancel_out.status.success(),
        "bivvy cancel failed: {}",
        String::from_utf8_lossy(&cancel_out.stderr)
    );

    let run_out = run_child.wait_with_output().unwrap();
    assert_eq!(run_out.status.code(), Some(130));
    assert!(!main_marker.exists());
    assert_eq!(
        fs::read_to_string(&after_file).unwrap(),
        "cancelled|gated-step"
    );
}

#[cfg(unix)]
#[test]
fn sigint_during_after_always_hook_stops_teardown_and_cancels_workflow() {
    let temp = TempDir::new().unwrap();
    let after_ready = temp.path().join("after-ready");
    let second_after = temp.path().join("second-after");
    let next_step_ran = temp.path().join("next-step-ran");

    let config = format!(
        r#"
app_name: sigint-during-after-pass
steps:
  first-step:
    command: "true"
    after:
      - "touch '{after_ready}' && sleep 30"
      - "touch '{second_after}'"
    after_always: true
    rerun_window: "0"
  next-step:
    command: "touch '{next_step_ran}'"
    rerun_window: "0"
workflows:
  default:
    steps: [first-step, next-step]
"#,
        after_ready = after_ready.display(),
        second_after = second_after.display(),
        next_step_ran = next_step_ran.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let child = spawn_bivvy_run(&project, &home, &["run", "--non-interactive"]);
    let child_pid = child.id();

    wait_until(Duration::from_secs(10), "after hook ready", || {
        after_ready.exists()
    });

    let rc = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGINT) };
    assert_eq!(rc, 0);

    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(130),
        "expected exit code 130 when interrupted during after hook, got {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!second_after.exists());
    assert!(!next_step_ran.exists());

    let status_out = bivvy_cmd(&project, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    let status_json = parse_json_stdout(&status_out);
    let step_entry = status_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "first-step")
        .unwrap();
    assert_eq!(step_entry["status"], "cancelled");
}

#[cfg(unix)]
#[test]
fn sigint_during_after_always_hook_on_failed_step_stops_teardown_and_cancels() {
    let temp = TempDir::new().unwrap();
    let after_ready = temp.path().join("after-fail-ready");
    let next_step_ran = temp.path().join("next-step-ran");

    let config = format!(
        r#"
app_name: sigint-during-after-fail
steps:
  failing-step:
    command: "exit 1"
    allow_failure: true
    after:
      - "touch '{after_ready}' && sleep 30"
    after_always: true
    rerun_window: "0"
  next-step:
    command: "touch '{next_step_ran}'"
    rerun_window: "0"
workflows:
  default:
    steps: [failing-step, next-step]
"#,
        after_ready = after_ready.display(),
        next_step_ran = next_step_ran.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let child = spawn_bivvy_run(&project, &home, &["run", "--non-interactive"]);
    let child_pid = child.id();

    wait_until(Duration::from_secs(10), "after hook ready", || {
        after_ready.exists()
    });

    let rc = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGINT) };
    assert_eq!(rc, 0);

    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    assert!(!next_step_ran.exists());
}

#[cfg(unix)]
#[test]
fn second_sigint_stops_hung_post_cancel_teardown_hook() {
    let temp = TempDir::new().unwrap();
    let cmd_ready = temp.path().join("cmd-ready");
    let after_ready = temp.path().join("after-ready");
    let second_after = temp.path().join("second-after");

    let config = format!(
        r#"
app_name: second-sigint-teardown
steps:
  long-step:
    command: "touch '{cmd_ready}' && sleep 30"
    after:
      - "touch '{after_ready}' && sleep 30"
      - "touch '{second_after}'"
    after_always: true
    rerun_window: "0"
workflows:
  default:
    steps: [long-step]
"#,
        cmd_ready = cmd_ready.display(),
        after_ready = after_ready.display(),
        second_after = second_after.display(),
    );
    let (_proj_temp, project, home) = setup_project(&config);

    let child = spawn_bivvy_run(&project, &home, &["run", "--non-interactive"]);
    let child_pid = child.id();

    wait_until(Duration::from_secs(10), "command ready", || {
        cmd_ready.exists()
    });
    assert_eq!(
        unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGINT) },
        0
    );

    wait_until(Duration::from_secs(10), "teardown ready", || {
        after_ready.exists()
    });
    assert_eq!(
        unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGINT) },
        0
    );

    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    assert!(!second_after.exists());
}

#[cfg(unix)]
#[test]
fn bivvy_cancel_waits_for_slow_teardown_longer_than_5s_while_holding_lock() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let ready_file = temp.path().join("ready");
    let teardown_started = temp.path().join("teardown-started");
    let teardown_done = temp.path().join("teardown-done.txt");
    let lock_path = run_lock_path(&project);

    let config = format!(
        r#"
app_name: slow-cancel-teardown
steps:
  gated-step:
    command: "touch '{ready}' && sleep 30"
    after:
      - "touch '{teardown_started}' && sleep 6 && printf '%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" > '{teardown_done}'"
    run_lock: true
    after_always: true
    rerun_window: "0"
workflows:
  commit-check:
    steps: [gated-step]
"#,
        ready = ready_file.display(),
        teardown_started = teardown_started.display(),
        teardown_done = teardown_done.display(),
    );
    init_git_project(&project, &home, &config);

    let run_child = spawn_bivvy_run(
        &project,
        &home,
        &["run", "--non-interactive", "-w", "commit-check"],
    );

    wait_until(Duration::from_secs(10), "ready file and lock", || {
        ready_file.exists() && run_lock_path(&project).exists()
    });

    let cancel_child = spawn_bivvy_run(&project, &home, &["cancel", "--json"]);

    wait_until(Duration::from_secs(10), "teardown started", || {
        teardown_started.exists()
    });

    assert!(
        run_lock_path(&project).exists(),
        "run lock must remain held while post-cancel teardown hooks execute"
    );
    let overlapping_run = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "commit-check"])
        .output()
        .unwrap();
    assert!(
        !overlapping_run.status.success(),
        "concurrent run must be rejected while post-cancel teardown holds lock"
    );

    let cancel_out = cancel_child.wait_with_output().unwrap();
    assert!(
        cancel_out.status.success(),
        "bivvy cancel failed: {}",
        String::from_utf8_lossy(&cancel_out.stderr)
    );

    let run_out = run_child.wait_with_output().unwrap();
    assert_eq!(
        run_out.status.code(),
        Some(130),
        "expected cancelled run to exit 130 after slow teardown, got {:?}\nstdout:\n{}\nstderr:\n{}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert!(!lock_path.exists());
    assert_eq!(
        fs::read_to_string(&teardown_done).unwrap(),
        "cancelled|gated-step"
    );
}

#[cfg(unix)]
#[test]
fn second_bivvy_cancel_stops_hung_post_cancel_teardown_hook() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let ready_file = temp.path().join("ready");
    let teardown_started = temp.path().join("teardown-started");
    let second_after = temp.path().join("second-after");
    let third_after = temp.path().join("third-after");
    let fourth_after = temp.path().join("fourth-after");
    let lock_path = run_lock_path(&project);

    let config = format!(
        r#"
app_name: second-cancel-teardown
steps:
  gated-step:
    command: "touch '{ready}' && sleep 30"
    after:
      - "touch '{teardown_started}' && sleep 30"
      - "touch '{second_after}'"
      - "touch '{third_after}'"
      - "touch '{fourth_after}'"
    run_lock: true
    after_always: true
    rerun_window: "0"
workflows:
  commit-check:
    steps: [gated-step]
"#,
        ready = ready_file.display(),
        teardown_started = teardown_started.display(),
        second_after = second_after.display(),
        third_after = third_after.display(),
        fourth_after = fourth_after.display(),
    );
    init_git_project(&project, &home, &config);

    let run_child = spawn_bivvy_run(
        &project,
        &home,
        &["run", "--non-interactive", "-w", "commit-check"],
    );

    wait_until(Duration::from_secs(10), "ready file and lock", || {
        ready_file.exists() && run_lock_path(&project).exists()
    });

    let first_cancel = spawn_bivvy_run(&project, &home, &["cancel"]);

    wait_until(Duration::from_secs(10), "teardown started", || {
        teardown_started.exists()
    });

    let second_cancel = bivvy_cmd(&project, &home)
        .args(["cancel"])
        .output()
        .unwrap();
    assert!(
        second_cancel.status.success(),
        "second bivvy cancel failed: {}",
        String::from_utf8_lossy(&second_cancel.stderr)
    );

    let first_cancel_out = first_cancel.wait_with_output().unwrap();
    assert!(
        first_cancel_out.status.success(),
        "first bivvy cancel failed: {}",
        String::from_utf8_lossy(&first_cancel_out.stderr)
    );

    let run_out = run_child.wait_with_output().unwrap();
    assert_eq!(run_out.status.code(), Some(130));
    assert!(!second_after.exists());
    assert!(!third_after.exists());
    assert!(!fourth_after.exists());
    assert!(!lock_path.exists());
}

#[cfg(unix)]
#[test]
fn after_hook_failure_masks_custom_secret_env_from_config() {
    let config = r#"
app_name: custom-secret-mask-demo
settings:
  secret_env:
    - MY_CUSTOM_CRED
steps:
  masked-step:
    command: "true"
    env:
      MY_CUSTOM_CRED: "fake-custom-cred-987"
    after:
      - "echo \"cred=$MY_CUSTOM_CRED\" >&2; exit 1"
    after_always: true
    rerun_window: "0"
workflows:
  default:
    steps: [masked-step]
"#;
    let (_proj_temp, project, home) = setup_project(config);

    let res = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(res.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&res.stderr);
    assert!(
        stderr.contains("[REDACTED]"),
        "expected [REDACTED] in stderr, got:\n{stderr}"
    );
    assert!(
        !stderr.contains("fake-custom-cred-987"),
        "custom secret leaked to stderr:\n{stderr}"
    );
}
