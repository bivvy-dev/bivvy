//! End-to-end binary tests for worktree run locks, crash recovery, `bivvy cancel`,
//! and active-run reporting via `bivvy status`.

use std::fs;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(unix)]
use std::time::{Duration, Instant};

use bivvy::runner::run_lock::run_lock_path;
#[cfg(unix)]
use bivvy::runner::run_lock::{
    is_process_alive, kill_process_group, kill_process_immediate, signal_process_term, RunLockInfo,
};
#[cfg(unix)]
use bivvy::state::ProjectId;
#[cfg(unix)]
use bivvy::sys::FileLock;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, init_git_project, parse_json_stdout};
#[cfg(unix)]
use crate::support::{run_git, spawn_bivvy_run, wait_until};

#[cfg(unix)]
#[test]
fn locked_step_holds_worktree_lock_and_removes_it_on_completion() {
    let temp = TempDir::new().unwrap();
    let main_repo = temp.path().join("main");
    let worktree = temp.path().join("wt");
    let home = temp.path().join("home");
    fs::create_dir_all(&main_repo).unwrap();
    fs::create_dir_all(&home).unwrap();

    let ready_file = temp.path().join("ready");
    let release_file = temp.path().join("release");

    let config = format!(
        r#"
app_name: lock-demo
steps:
  gated-step:
    command: "touch '{ready}' && while [ ! -f '{release}' ]; do sleep 0.05; done"
    run_lock: true
    rerun_window: "0"
workflows:
  commit-check:
    steps: [gated-step]
"#,
        ready = ready_file.display(),
        release = release_file.display()
    );
    init_git_project(&main_repo, &home, &config);
    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "feature",
            worktree.to_str().unwrap(),
        ],
    );

    let expected_tree = run_git(&worktree, &home, &["write-tree"]);
    let worktree_lock = run_lock_path(&worktree);
    let main_lock = run_lock_path(&main_repo);
    assert_ne!(worktree_lock, main_lock);

    let mut run_child = spawn_bivvy_run(
        &worktree,
        &home,
        &["run", "--non-interactive", "-w", "commit-check"],
    );
    let run_pid = run_child.id();

    wait_until(Duration::from_secs(10), "ready file and lock file", || {
        ready_file.exists() && worktree_lock.exists()
    });

    assert!(!main_lock.exists());

    let lock_contents = fs::read_to_string(&worktree_lock).unwrap();
    let lock_info: RunLockInfo = serde_json::from_str(&lock_contents).unwrap();
    assert_eq!(lock_info.pid, run_pid);
    assert_eq!(lock_info.workflow, "commit-check");
    assert_eq!(lock_info.step, "gated-step");
    assert_eq!(lock_info.tree.as_deref(), Some(expected_tree.as_str()));

    let porcelain = run_git(&worktree, &home, &["status", "--porcelain"]);
    assert!(
        porcelain.is_empty(),
        "run lock must not dirty git status, got: {porcelain}"
    );

    let active_out = bivvy_cmd(&worktree, &home)
        .args(["status", "--active", "--json"])
        .output()
        .unwrap();
    assert!(active_out.status.success());
    let active_json = parse_json_stdout(&active_out);
    assert_eq!(active_json["active"], true);
    assert_eq!(active_json["pid"], run_pid);
    assert_eq!(active_json["workflow"], "commit-check");
    assert_eq!(active_json["step"], "gated-step");
    assert_eq!(active_json["tree"], expected_tree);

    let other_wf_out = bivvy_cmd(&worktree, &home)
        .args(["status", "--active", "-w", "other", "--json"])
        .output()
        .unwrap();
    assert!(other_wf_out.status.success());
    let other_wf_json = parse_json_stdout(&other_wf_out);
    assert_eq!(other_wf_json["active"], false);

    let full_status_out = bivvy_cmd(&worktree, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(full_status_out.status.success());
    let full_status = parse_json_stdout(&full_status_out);
    assert_eq!(full_status["active_run"]["pid"], run_pid);
    assert_eq!(full_status["active_run"]["step"], "gated-step");
    assert_eq!(full_status["active_run"]["tree"], expected_tree);

    let competing = bivvy_cmd(&worktree, &home)
        .args(["run", "--non-interactive", "-w", "commit-check"])
        .output()
        .unwrap();
    assert!(!competing.status.success());
    let competing_stderr = String::from_utf8_lossy(&competing.stderr);
    assert!(
        competing_stderr.contains("Another run is active"),
        "expected RunLocked error, got: {competing_stderr}"
    );

    let mid_status = parse_json_stdout(
        &bivvy_cmd(&worktree, &home)
            .args(["status", "--json"])
            .output()
            .unwrap(),
    );
    let mid_step = mid_status["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "gated-step")
        .unwrap();
    assert_eq!(
        mid_step["status"], "pending",
        "rejected RunLocked run must not overwrite step state as failed"
    );

    fs::write(&release_file, "go").unwrap();
    let status = run_child.wait().unwrap();
    assert!(status.success());
    assert!(!worktree_lock.exists());

    let after_out = bivvy_cmd(&worktree, &home)
        .args(["status", "--active", "--json"])
        .output()
        .unwrap();
    assert!(after_out.status.success());
    let after_json = parse_json_stdout(&after_out);
    assert_eq!(after_json["active"], false);

    let full_after = bivvy_cmd(&worktree, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    let full_after_json = parse_json_stdout(&full_after);
    assert!(full_after_json["active_run"].is_null());
}

#[cfg(unix)]
#[test]
fn workflow_override_enables_run_lock_on_step() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let ready_file = temp.path().join("ready");
    let release_file = temp.path().join("release");

    let config = format!(
        r#"
app_name: override-lock-demo
steps:
  gated-via-override:
    command: "touch '{ready}' && while [ ! -f '{release}' ]; do sleep 0.05; done"
    rerun_window: "0"
workflows:
  commit-check:
    steps: [gated-via-override]
    overrides:
      gated-via-override:
        run_lock: true
"#,
        ready = ready_file.display(),
        release = release_file.display()
    );
    init_git_project(&project, &home, &config);

    let lock_file = run_lock_path(&project);
    let mut run_child = spawn_bivvy_run(
        &project,
        &home,
        &["run", "--non-interactive", "-w", "commit-check"],
    );

    wait_until(Duration::from_secs(10), "override lock file", || {
        ready_file.exists() && lock_file.exists()
    });

    let active_out = bivvy_cmd(&project, &home)
        .args(["status", "--active", "--json"])
        .output()
        .unwrap();
    assert!(active_out.status.success());
    let active_json = parse_json_stdout(&active_out);
    assert_eq!(active_json["active"], true);
    assert_eq!(active_json["workflow"], "commit-check");
    assert_eq!(active_json["step"], "gated-via-override");

    fs::write(&release_file, "go").unwrap();
    assert!(run_child.wait().unwrap().success());
    assert!(!lock_file.exists());
}

#[cfg(unix)]
#[test]
fn unlocked_workflow_still_exits_on_sigterm() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let ready_file = temp.path().join("ready");
    let sleep_pid_file = temp.path().join("sleep.pid");

    let config = format!(
        r#"
app_name: unlocked-sigterm-demo
steps:
  long-unlocked:
    command: "sh -c 'sleep 30 & echo $! > \"{pid}\"; touch \"{ready}\"; wait'"
    rerun_window: "0"
workflows:
  default:
    steps: [long-unlocked]
"#,
        pid = sleep_pid_file.display(),
        ready = ready_file.display()
    );
    init_git_project(&project, &home, &config);

    let mut run_child = spawn_bivvy_run(&project, &home, &["run", "--non-interactive"]);
    wait_until(Duration::from_secs(10), "unlocked step started", || {
        ready_file.exists()
            && fs::read_to_string(&sleep_pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .is_some()
    });
    assert!(!run_lock_path(&project).exists());

    let sleep_pid: u32 = fs::read_to_string(&sleep_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    signal_process_term(run_child.id()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = run_child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = run_child.kill();
            let _ = run_child.wait();
            kill_process_immediate(sleep_pid);
            panic!("unlocked bivvy run ignored SIGTERM and did not exit promptly");
        }
        std::thread::sleep(Duration::from_millis(25));
    };

    kill_process_immediate(sleep_pid);
    assert_eq!(
        status.signal(),
        Some(libc::SIGTERM),
        "unlocked bivvy run should terminate via SIGTERM, got status: {status:?}"
    );
}

#[test]
fn locked_step_removes_lock_when_command_fails() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let config = r#"
app_name: fail-demo
steps:
  failing-step:
    command: "exit 1"
    run_lock: true
    rerun_window: "0"
workflows:
  commit-check:
    steps: [failing-step]
"#;
    init_git_project(&project, &home, config);

    bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "commit-check"])
        .assert()
        .failure();

    assert!(!run_lock_path(&project).exists());
    let out = bivvy_cmd(&project, &home)
        .args(["status", "--active", "--json"])
        .output()
        .unwrap();
    let json = parse_json_stdout(&out);
    assert_eq!(json["active"], false);
}

#[cfg(unix)]
#[test]
fn stale_lock_from_crashed_process_is_detected_and_ignored() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let ready_file = temp.path().join("ready");
    let done_file = temp.path().join("done");

    let config = format!(
        r#"
app_name: crash-demo
steps:
  slow:
    command: "touch '{ready}' && sleep 30"
    run_lock: true
    rerun_window: "0"
  fast:
    command: "touch '{done}'"
    run_lock: true
    rerun_window: "0"
workflows:
  slow-wf:
    steps: [slow]
  fast-wf:
    steps: [fast]
"#,
        ready = ready_file.display(),
        done = done_file.display()
    );
    init_git_project(&project, &home, &config);

    let lock_file = run_lock_path(&project);
    let mut run_child = spawn_bivvy_run(
        &project,
        &home,
        &["run", "--non-interactive", "-w", "slow-wf"],
    );

    wait_until(Duration::from_secs(10), "lock file with child_pgid", || {
        ready_file.exists()
            && fs::read_to_string(&lock_file)
                .ok()
                .and_then(|s| serde_json::from_str::<RunLockInfo>(&s).ok())
                .is_some_and(|info| info.child_pgid.is_some())
    });

    let crashed_info: RunLockInfo =
        serde_json::from_str(&fs::read_to_string(&lock_file).unwrap()).unwrap();

    run_child.kill().unwrap();
    let _ = run_child.wait();
    if let Some(pgid) = crashed_info.child_pgid {
        kill_process_group(pgid);
    }

    assert!(lock_file.exists(), "SIGKILL should leave stale lock file");

    let active_out = bivvy_cmd(&project, &home)
        .args(["status", "--active", "--json"])
        .output()
        .unwrap();
    assert!(active_out.status.success());
    let active_json = parse_json_stdout(&active_out);
    assert_eq!(active_json["active"], false);

    bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "fast-wf"])
        .assert()
        .success();

    assert!(done_file.exists());
    assert!(!lock_file.exists());
}

#[cfg(unix)]
#[test]
fn cancel_command_stops_whole_process_tree_and_records_cancelled() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let grandchild_pid_file = temp.path().join("grandchild.pid");
    let after_marker = temp.path().join("after_ran");
    let next_marker = temp.path().join("next_ran");

    let config = format!(
        r#"
app_name: cancel-demo
steps:
  test-suite:
    command: "sh -c 'sleep 60 & echo $! > \"{gc}\"; wait'"
    run_lock: true
    rerun_window: "0"
    check:
      type: change
      target: tracked.txt
      on_change: proceed
    after:
      - "touch '{after}'"
  next-step:
    command: "touch '{next}'"
    depends_on: [test-suite]
workflows:
  commit-check:
    steps: [test-suite, next-step]
"#,
        gc = grandchild_pid_file.display(),
        after = after_marker.display(),
        next = next_marker.display()
    );
    init_git_project(&project, &home, &config);

    let expected_tree = run_git(&project, &home, &["write-tree"]);
    let lock_file = run_lock_path(&project);

    let run_child = spawn_bivvy_run(
        &project,
        &home,
        &["run", "--non-interactive", "-w", "commit-check"],
    );

    wait_until(
        Duration::from_secs(10),
        "grandchild pid and active lock",
        || {
            grandchild_pid_file.exists()
                && fs::read_to_string(&grandchild_pid_file)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .is_some()
                && fs::read_to_string(&lock_file)
                    .ok()
                    .and_then(|s| serde_json::from_str::<RunLockInfo>(&s).ok())
                    .is_some_and(|info| info.child_pid.is_some())
        },
    );

    let grandchild_pid: u32 = fs::read_to_string(&grandchild_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(is_process_alive(grandchild_pid));

    let mismatch_out = bivvy_cmd(&project, &home)
        .args(["cancel", "-w", "wrong-workflow", "--json"])
        .output()
        .unwrap();
    assert!(mismatch_out.status.success());
    let mismatch_json = parse_json_stdout(&mismatch_out);
    assert_eq!(mismatch_json["cancelled"], false);
    assert_eq!(mismatch_json["reason"], "workflow_mismatch");
    assert!(is_process_alive(grandchild_pid));

    let cancel_out = bivvy_cmd(&project, &home)
        .args(["cancel", "-w", "commit-check", "--json"])
        .output()
        .unwrap();
    assert!(cancel_out.status.success());
    let cancel_json = parse_json_stdout(&cancel_out);
    assert_eq!(cancel_json["cancelled"], true);
    assert_eq!(cancel_json["workflow"], "commit-check");
    assert_eq!(cancel_json["step"], "test-suite");
    assert_eq!(cancel_json["tree"], expected_tree);

    let run_output = run_child.wait_with_output().unwrap();
    assert_eq!(run_output.status.code(), Some(130));

    wait_until(Duration::from_secs(5), "grandchild termination", || {
        !is_process_alive(grandchild_pid)
    });
    assert!(!lock_file.exists());
    assert!(!after_marker.exists());
    assert!(!next_marker.exists());

    let active_out = bivvy_cmd(&project, &home)
        .args(["status", "--active", "--json"])
        .output()
        .unwrap();
    let active_json = parse_json_stdout(&active_out);
    assert_eq!(active_json["active"], false);

    let status_out = bivvy_cmd(&project, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_json = parse_json_stdout(&status_out);
    assert!(status_json["active_run"].is_null());
    let test_step = status_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "test-suite")
        .unwrap();
    assert_eq!(test_step["status"], "cancelled");

    let last_out = bivvy_cmd(&project, &home)
        .args(["last", "--json"])
        .output()
        .unwrap();
    assert!(last_out.status.success());
    let last_json = parse_json_stdout(&last_out);
    assert_eq!(last_json["workflow"], "commit-check");
    assert_eq!(last_json["success"], false);
    assert_eq!(last_json["cancelled"], true);
    assert!(last_json.get("error").is_none());
    let last_step = last_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "test-suite")
        .unwrap();
    assert_eq!(last_step["outcome"], "cancelled");

    let history_out = bivvy_cmd(&project, &home)
        .args(["history", "--json"])
        .output()
        .unwrap();
    assert!(history_out.status.success());
    let history_json = parse_json_stdout(&history_out);
    let latest_run = &history_json.as_array().unwrap()[0];
    assert_eq!(latest_run["workflow"], "commit-check");
    assert_eq!(latest_run["success"], false);
    assert_eq!(latest_run["cancelled"], true);

    let rerun_marker = temp.path().join("rerun_executed");
    let rerun_config = format!(
        r#"
app_name: cancel-demo
steps:
  test-suite:
    command: "touch '{rerun}'"
    run_lock: true
    rerun_window: "4h"
    check:
      type: change
      target: tracked.txt
      on_change: proceed
workflows:
  commit-check:
    steps: [test-suite]
"#,
        rerun = rerun_marker.display()
    );
    fs::write(project.join(".bivvy/config.yml"), rerun_config).unwrap();

    bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "commit-check"])
        .assert()
        .success();
    assert!(
        rerun_marker.exists(),
        "cancelled run must not satisfy change checks or rerun window"
    );
}

#[cfg(unix)]
#[test]
fn cancel_force_kills_unresponsive_holder_and_records_cancelled() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let grandchild_pid_file = temp.path().join("grandchild.pid");
    let config = format!(
        r#"
app_name: unresponsive-demo
steps:
  stubborn:
    command: "sh -c 'sleep 60 & echo $! > \"{gc}\"; wait'"
    run_lock: true
    rerun_window: "0"
workflows:
  commit-check:
    steps: [stubborn]
"#,
        gc = grandchild_pid_file.display()
    );
    init_git_project(&project, &home, &config);

    let subdir = project.join("nested").join("sub");
    fs::create_dir_all(&subdir).unwrap();

    let lock_file = run_lock_path(&project);
    let mut run_child = spawn_bivvy_run(
        &project,
        &home,
        &["run", "--non-interactive", "-w", "commit-check"],
    );
    let run_pid = run_child.id();

    wait_until(
        Duration::from_secs(10),
        "grandchild pid and active OS-locked run",
        || {
            grandchild_pid_file.exists()
                && fs::read_to_string(&grandchild_pid_file)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .is_some()
                && fs::read_to_string(&lock_file)
                    .ok()
                    .and_then(|s| serde_json::from_str::<RunLockInfo>(&s).ok())
                    .is_some_and(|info| info.child_pid.is_some())
        },
    );

    let grandchild_pid: u32 = fs::read_to_string(&grandchild_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(is_process_alive(grandchild_pid));

    let stop_rc = unsafe { libc::kill(run_pid as libc::pid_t, libc::SIGSTOP) };
    assert_eq!(stop_rc, 0, "failed to freeze holder with SIGSTOP");

    let cancel_out = bivvy_cmd(&subdir, &home)
        .args(["cancel", "-w", "commit-check", "--json"])
        .output()
        .unwrap();
    assert!(cancel_out.status.success());
    let cancel_json = parse_json_stdout(&cancel_out);
    assert_eq!(cancel_json["cancelled"], true);

    let run_status = run_child.wait().unwrap();
    assert_eq!(
        run_status.signal(),
        Some(libc::SIGKILL),
        "unresponsive OS-lock holder should be escalated to SIGKILL"
    );
    wait_until(Duration::from_secs(5), "grandchild termination", || {
        !is_process_alive(grandchild_pid)
    });
    assert!(!lock_file.exists());

    let status_out = bivvy_cmd(&project, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    let status_json = parse_json_stdout(&status_out);
    let step = status_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "stubborn")
        .unwrap();
    assert_eq!(step["status"], "cancelled");

    let last_out = bivvy_cmd(&project, &home)
        .args(["last", "--json"])
        .output()
        .unwrap();
    let last_json = parse_json_stdout(&last_out);
    assert_eq!(last_json["success"], false);
    assert_eq!(last_json["cancelled"], true);
}

#[cfg(unix)]
#[test]
fn cancel_allows_slow_post_cancel_cleanup_to_exit_130_without_sigkill() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let ready_file = temp.path().join("ready");
    let config = format!(
        r#"
app_name: slow-cleanup-demo
steps:
  slow-step:
    command: "touch '{ready}' && sleep 60"
    run_lock: true
    rerun_window: "0"
workflows:
  commit-check:
    steps: [slow-step]
"#,
        ready = ready_file.display()
    );
    init_git_project(&project, &home, &config);

    let lock_file = run_lock_path(&project);
    let project_id = ProjectId::from_path(&project).unwrap();
    let state_lock_path = home
        .join(".bivvy")
        .join("projects")
        .join(project_id.hash())
        .join("state.lock");

    let mut run_child = spawn_bivvy_run(
        &project,
        &home,
        &["run", "--non-interactive", "-w", "commit-check"],
    );

    wait_until(
        Duration::from_secs(10),
        "ready file and active lock with child pid",
        || {
            ready_file.exists()
                && fs::read_to_string(&lock_file)
                    .ok()
                    .and_then(|s| serde_json::from_str::<RunLockInfo>(&s).ok())
                    .is_some_and(|info| info.child_pid.is_some())
        },
    );

    let state_lock = FileLock::lock_exclusive(&state_lock_path).unwrap();
    let lock_file_for_thread = lock_file.clone();
    let delay_thread = std::thread::spawn(move || {
        let _guard = state_lock;
        let deadline = Instant::now() + Duration::from_secs(10);
        while lock_file_for_thread.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        std::thread::sleep(Duration::from_millis(800));
    });

    let cancel_out = bivvy_cmd(&project, &home)
        .args(["cancel", "-w", "commit-check", "--json"])
        .output()
        .unwrap();
    delay_thread.join().unwrap();

    assert!(cancel_out.status.success());
    let cancel_json = parse_json_stdout(&cancel_out);
    assert_eq!(cancel_json["cancelled"], true);

    let run_status = run_child.wait().unwrap();
    assert_eq!(
        run_status.code(),
        Some(130),
        "responsive holder with slow post-cancel cleanup should exit 130 instead of being SIGKILLed"
    );
    assert!(!lock_file.exists());

    let status_out = bivvy_cmd(&project, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    let status_json = parse_json_stdout(&status_out);
    let step = status_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "slow-step")
        .unwrap();
    assert_eq!(step["status"], "cancelled");

    let last_out = bivvy_cmd(&project, &home)
        .args(["last", "--json"])
        .output()
        .unwrap();
    let last_json = parse_json_stdout(&last_out);
    assert_eq!(last_json["success"], false);
    assert_eq!(last_json["cancelled"], true);
}

#[test]
fn status_active_works_without_config_file() {
    let temp = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let out = bivvy_cmd(temp.path(), home.path())
        .args(["status", "--active", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let json = parse_json_stdout(&out);
    assert_eq!(json["active"], false);

    let human_out = bivvy_cmd(temp.path(), home.path())
        .args(["status", "--active"])
        .output()
        .unwrap();
    assert!(human_out.status.success());
    assert!(String::from_utf8_lossy(&human_out.stdout).contains("No active run."));
}
