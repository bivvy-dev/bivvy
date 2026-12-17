//! End-to-end binary tests for machine-wide run slots, crash release, weights,
//! wait reporting, and pre-run disk floor and system load checks.

use std::fs;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use bivvy::runner::{inspect_active_slots, system_load_average};
use tempfile::TempDir;

use crate::support::{bivvy_cmd, init_git_project, parse_json_stdout};
#[cfg(unix)]
use crate::support::{spawn_bivvy_run, wait_until};

#[cfg(unix)]
#[test]
fn concurrent_processes_across_repos_never_exceed_slot_budget() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo_a = temp.path().join("repo-a");
    let repo_b = temp.path().join("repo-b");
    let markers = temp.path().join("markers");
    fs::create_dir_all(home.join(".bivvy")).unwrap();
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&repo_b).unwrap();
    fs::create_dir_all(&markers).unwrap();

    fs::write(
        home.join(".bivvy").join("config.yml"),
        r#"
settings:
  run_slots:
    budget: 4
    wait_timeout: "20s"
"#,
    )
    .unwrap();

    let config_a = format!(
        r#"
app_name: repo-a
steps:
  heavy:
    command: "touch '{m}/heavy-w4' && sleep 0.25 && rm -f '{m}/heavy-w4'"
    slot_weight: all
    rerun_window: "0"
  medium-a:
    command: "touch '{m}/meda-w2' && sleep 0.25 && rm -f '{m}/meda-w2'"
    slot_weight: 2
    rerun_window: "0"
workflows:
  heavy:
    steps: [heavy]
  medium:
    steps: [medium-a]
"#,
        m = markers.display()
    );
    let config_b = format!(
        r#"
app_name: repo-b
steps:
  medium-b:
    command: "touch '{m}/medb-w2' && sleep 0.25 && rm -f '{m}/medb-w2'"
    slot_weight: 2
    rerun_window: "0"
  light-b:
    command: "touch '{m}/lightb-w1' && sleep 0.2 && rm -f '{m}/lightb-w1'"
    slot_weight: 1
    rerun_window: "0"
workflows:
  medium:
    steps: [medium-b]
  light:
    steps: [light-b]
"#,
        m = markers.display()
    );
    init_git_project(&repo_a, &home, &config_a);
    init_git_project(&repo_b, &home, &config_b);

    let stop_monitor = Arc::new(AtomicBool::new(false));
    let peak_marker_weight = Arc::new(AtomicU32::new(0));
    let peak_lock_slots = Arc::new(AtomicU32::new(0));
    let heavy_overlapped = Arc::new(AtomicBool::new(false));

    let mon_stop = Arc::clone(&stop_monitor);
    let mon_markers = markers.clone();
    let mon_slots_dir = home.join(".bivvy").join("slots");
    let mon_peak_weight = Arc::clone(&peak_marker_weight);
    let mon_peak_locks = Arc::clone(&peak_lock_slots);
    let mon_overlap = Arc::clone(&heavy_overlapped);

    let monitor = std::thread::spawn(move || {
        while !mon_stop.load(Ordering::SeqCst) {
            let mut active_names = Vec::new();
            let mut weight_sum = 0u32;
            if let Ok(entries) = fs::read_dir(&mon_markers) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let w = if name.ends_with("-w4") {
                        4
                    } else if name.ends_with("-w2") {
                        2
                    } else if name.ends_with("-w1") {
                        1
                    } else {
                        0
                    };
                    weight_sum += w;
                    active_names.push(name);
                }
            }
            mon_peak_weight.fetch_max(weight_sum, Ordering::SeqCst);
            if active_names.iter().any(|n| n == "heavy-w4") && active_names.len() > 1 {
                mon_overlap.store(true, Ordering::SeqCst);
            }
            if let Ok(locked) = inspect_active_slots(&mon_slots_dir, 4) {
                mon_peak_locks.fetch_max(locked.len() as u32, Ordering::SeqCst);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });

    let c1 = spawn_bivvy_run(&repo_a, &home, &["run", "--non-interactive", "-w", "heavy"]);
    let c2 = spawn_bivvy_run(
        &repo_a,
        &home,
        &["run", "--non-interactive", "-w", "medium"],
    );
    let c3 = spawn_bivvy_run(
        &repo_b,
        &home,
        &["run", "--non-interactive", "-w", "medium"],
    );
    let c4 = spawn_bivvy_run(&repo_b, &home, &["run", "--non-interactive", "-w", "light"]);

    for child in [c1, c2, c3, c4] {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "expected concurrent run to succeed, stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    stop_monitor.store(true, Ordering::SeqCst);
    monitor.join().unwrap();

    assert!(
        !heavy_overlapped.load(Ordering::SeqCst),
        "heavy step (weight=all) must never overlap with other running steps"
    );
    assert!(
        peak_marker_weight.load(Ordering::SeqCst) <= 4,
        "observed active marker weight {} exceeded budget 4",
        peak_marker_weight.load(Ordering::SeqCst)
    );
    assert!(
        peak_lock_slots.load(Ordering::SeqCst) <= 4,
        "observed locked slots {} exceeded budget 4",
        peak_lock_slots.load(Ordering::SeqCst)
    );
    assert!(
        inspect_active_slots(&home.join(".bivvy").join("slots"), 4)
            .unwrap()
            .is_empty(),
        "all slots must be released after processes exit"
    );
}

#[cfg(unix)]
#[test]
fn killed_process_releases_slots_without_manual_cleanup() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();

    let ready_file = temp.path().join("holder-ready");
    let after_file = temp.path().join("second-ran");

    let config = format!(
        r#"
app_name: crash-release
settings:
  run_slots:
    budget: 4
    wait_timeout: "5s"
steps:
  holder:
    command: "touch '{ready}' && sleep 30"
    slot_weight: all
    rerun_window: "0"
  recovery:
    command: "touch '{after}'"
    slot_weight: 4
    rerun_window: "0"
workflows:
  hold:
    steps: [holder]
  recover:
    steps: [recovery]
"#,
        ready = ready_file.display(),
        after = after_file.display()
    );
    init_git_project(&project, &home, &config);

    let mut holder = spawn_bivvy_run(&project, &home, &["run", "--non-interactive", "-w", "hold"]);
    let holder_pid = holder.id();
    let slots_dir = home.join(".bivvy").join("slots");

    wait_until(
        Duration::from_secs(10),
        "holder to claim all 4 slots",
        || {
            ready_file.exists()
                && inspect_active_slots(&slots_dir, 4)
                    .map(|slots| {
                        slots.len() == 4
                            && slots
                                .iter()
                                .all(|(_, info)| info.as_ref().is_some_and(|i| i.pid == holder_pid))
                    })
                    .unwrap_or(false)
        },
    );

    holder.kill().expect("failed to SIGKILL holder process");
    let _ = holder.wait();

    let second = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "recover"])
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "second process should immediately acquire slots released by SIGKILL:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&second.stdout),
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(after_file.exists());
    assert!(inspect_active_slots(&slots_dir, 4).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn waiting_step_reports_reason_and_times_out_with_exit_6_and_json_contract() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();

    let ready_file = temp.path().join("ready");
    let release_file = temp.path().join("release");
    let waiter_ran = temp.path().join("waiter-ran");
    let timeout_ran = temp.path().join("timeout-ran");

    let config = format!(
        r#"
app_name: wait-demo
settings:
  run_slots:
    budget: 4
    wait_timeout: "15s"
steps:
  heavy-suite:
    command: "touch '{ready}' && while [ ! -f '{release}' ]; do sleep 0.05; done"
    slot_weight: 4
    rerun_window: "0"
  queued-suite:
    command: "printf 'queued-step-ran\n' && touch '{waiter}'"
    slot_weight: 4
    rerun_window: "0"
workflows:
  hold:
    steps: [heavy-suite]
  queued:
    steps: [queued-suite]
"#,
        ready = ready_file.display(),
        release = release_file.display(),
        waiter = waiter_ran.display()
    );
    init_git_project(&project, &home, &config);

    let short_timeout_config = temp.path().join("short-timeout.yml");
    fs::write(
        &short_timeout_config,
        format!(
            r#"
app_name: timeout-demo
settings:
  run_slots:
    budget: 4
    wait_timeout: "150ms"
steps:
  short-wait:
    command: "touch '{ran}'"
    slot_weight: 4
    rerun_window: "0"
workflows:
  default:
    steps: [short-wait]
"#,
            ran = timeout_ran.display()
        ),
    )
    .unwrap();

    let mut holder = spawn_bivvy_run(&project, &home, &["run", "--non-interactive", "-w", "hold"]);
    let holder_pid = holder.id();
    let slots_dir = home.join(".bivvy").join("slots");

    wait_until(
        Duration::from_secs(10),
        "holder to acquire all 4 slots",
        || {
            ready_file.exists()
                && inspect_active_slots(&slots_dir, 4)
                    .map(|slots| slots.len() == 4)
                    .unwrap_or(false)
        },
    );

    let timed_out_human = bivvy_cmd(&project, &home)
        .args([
            "--config",
            short_timeout_config.to_str().unwrap(),
            "run",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert_eq!(timed_out_human.status.code(), Some(6));
    let human_stdout = String::from_utf8_lossy(&timed_out_human.stdout);
    let human_stderr = String::from_utf8_lossy(&timed_out_human.stderr);
    assert!(
        human_stdout.contains("Waiting for 4/4 run slots"),
        "expected waiting report on stdout, got:\n{human_stdout}"
    );
    assert!(
        human_stdout.contains("heavy-suite"),
        "expected holder step name in waiting report, got:\n{human_stdout}"
    );
    assert!(
        !human_stdout.contains("Running `"),
        "timed-out step must not claim it started running, got:\n{human_stdout}"
    );
    assert!(
        human_stderr.contains("timed out") && human_stderr.contains("heavy-suite"),
        "expected timeout error naming holder on stderr, got:\n{human_stderr}"
    );
    assert!(!timeout_ran.exists());

    let timed_out_json = bivvy_cmd(&project, &home)
        .args([
            "--config",
            short_timeout_config.to_str().unwrap(),
            "run",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(timed_out_json.status.code(), Some(6));
    let json = parse_json_stdout(&timed_out_json);
    assert_eq!(json["status"], "blocked");
    assert_eq!(json["exit_code"], 6);
    assert_eq!(json["steps"][0]["decision"], "blocked");
    assert_eq!(json["steps"][0]["block_reason"], "slot_unavailable");
    assert_eq!(json["steps"][0]["ran"], false);
    assert!(json["steps"][0]["decision_reason"]
        .as_str()
        .unwrap()
        .contains("heavy-suite"));
    let log_path = json["log_path"].as_str().unwrap();
    let log_content = fs::read_to_string(log_path).unwrap();
    assert!(
        log_content.contains("\"type\":\"step_waiting\"") && log_content.contains("heavy-suite"),
        "expected step_waiting event in JSONL log on timeout, got:\n{log_content}"
    );

    let waiter = spawn_bivvy_run(&project, &home, &["run", "--json", "-w", "queued"]);
    let logs_dir = home.join(".bivvy").join("logs");
    wait_until(
        Duration::from_secs(10),
        "waiter to register and log step_waiting in real time",
        || {
            let queued = fs::read_dir(slots_dir.join("waiters"))
                .map(|mut rd| rd.next().is_some())
                .unwrap_or(false);
            let logged_live = fs::read_dir(&logs_dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| fs::read_to_string(e.path()).ok())
                .any(|content| {
                    content.contains("\"name\":\"queued-suite\"")
                        && content.contains("\"type\":\"step_waiting\"")
                });
            queued && logged_live
        },
    );

    fs::write(&release_file, "go").unwrap();
    let holder_status = holder.wait().unwrap();
    assert!(holder_status.success());

    let waiter_out = waiter.wait_with_output().unwrap();
    assert!(
        waiter_out.status.success(),
        "waiter should succeed after holder releases slots:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&waiter_out.stdout),
        String::from_utf8_lossy(&waiter_out.stderr)
    );
    let waiter_json = parse_json_stdout(&waiter_out);
    let waiter_log_path = waiter_json["log_path"].as_str().unwrap();
    let waiter_log = fs::read_to_string(waiter_log_path).unwrap();
    let waiting_pos = waiter_log
        .find("\"type\":\"step_waiting\"")
        .expect("expected step_waiting in waiter JSONL log");
    let output_pos = waiter_log
        .find("\"type\":\"step_output\"")
        .expect("expected step_output in waiter JSONL log");
    let completed_pos = waiter_log
        .find("\"type\":\"step_completed\"")
        .expect("expected step_completed in waiter JSONL log");
    assert!(
        waiting_pos < output_pos && output_pos < completed_pos,
        "expected step_waiting before step_output and step_completed in JSONL log:\n{waiter_log}"
    );
    assert!(
        waiter_log.contains(&format!("pid {holder_pid}")),
        "expected holder pid {holder_pid} in waiting log entry, got:\n{waiter_log}"
    );
    assert!(waiter_ran.exists());
}

#[test]
fn disk_floor_check_passes_refuses_and_delays_as_configured() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();

    let ran_pass = temp.path().join("disk-pass");
    let ran_refuse = temp.path().join("disk-refuse");
    let ran_delay = temp.path().join("disk-delay");

    let config_pass = format!(
        r#"
app_name: disk-pass
settings:
  run_slots:
    disk:
      min_free: "1B"
      action: refuse
steps:
  check:
    command: "touch '{ran}'"
    rerun_window: "0"
workflows:
  default:
    steps: [check]
"#,
        ran = ran_pass.display()
    );
    init_git_project(&project, &home, &config_pass);

    let pass_out = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert!(pass_out.status.success());
    assert!(ran_pass.exists());

    let refuse_cfg = temp.path().join("disk-refuse.yml");
    fs::write(
        &refuse_cfg,
        format!(
            r#"
app_name: disk-refuse
settings:
  run_slots:
    disk:
      min_free: "999999TiB"
      action: refuse
steps:
  build:
    command: "touch '{ran}'"
    rerun_window: "0"
workflows:
  default:
    steps: [build]
"#,
            ran = ran_refuse.display()
        ),
    )
    .unwrap();

    let refuse_out = bivvy_cmd(&project, &home)
        .args([
            "--config",
            refuse_cfg.to_str().unwrap(),
            "run",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert_eq!(refuse_out.status.code(), Some(6));
    let refuse_stderr = String::from_utf8_lossy(&refuse_out.stderr);
    assert!(
        refuse_stderr.contains("free disk space"),
        "expected disk floor refusal message, got:\n{refuse_stderr}"
    );
    assert!(!ran_refuse.exists());

    let refuse_json_out = bivvy_cmd(&project, &home)
        .args(["--config", refuse_cfg.to_str().unwrap(), "run", "--json"])
        .output()
        .unwrap();
    assert_eq!(refuse_json_out.status.code(), Some(6));
    let refuse_json = parse_json_stdout(&refuse_json_out);
    assert_eq!(refuse_json["status"], "blocked");
    assert_eq!(refuse_json["steps"][0]["block_reason"], "slot_unavailable");

    let delay_cfg = temp.path().join("disk-delay.yml");
    fs::write(
        &delay_cfg,
        format!(
            r#"
app_name: disk-delay
settings:
  run_slots:
    wait_timeout: "150ms"
    disk:
      min_free: "999999TiB"
      action: delay
steps:
  build:
    command: "touch '{ran}'"
    rerun_window: "0"
workflows:
  default:
    steps: [build]
"#,
            ran = ran_delay.display()
        ),
    )
    .unwrap();

    let delay_out = bivvy_cmd(&project, &home)
        .args([
            "--config",
            delay_cfg.to_str().unwrap(),
            "run",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert_eq!(delay_out.status.code(), Some(6));
    let delay_stdout = String::from_utf8_lossy(&delay_out.stdout);
    let delay_stderr = String::from_utf8_lossy(&delay_out.stderr);
    assert!(
        delay_stdout.contains("Waiting for free disk space"),
        "expected waiting message for disk delay, got:\n{delay_stdout}"
    );
    assert!(
        delay_stderr.contains("timed out") && delay_stderr.contains("free disk space"),
        "expected disk delay timeout message, got:\n{delay_stderr}"
    );
    assert!(!ran_delay.exists());
}

#[cfg(unix)]
#[test]
fn load_limit_check_passes_refuses_and_delays_as_configured() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();

    let ran_pass = temp.path().join("load-pass");
    let ran_refuse = temp.path().join("load-refuse");
    let ran_delay = temp.path().join("load-delay");

    let config_pass = format!(
        r#"
app_name: load-pass
settings:
  run_slots:
    load:
      max: 1000000.0
      action: refuse
steps:
  check:
    command: "touch '{ran}'"
    rerun_window: "0"
workflows:
  default:
    steps: [check]
"#,
        ran = ran_pass.display()
    );
    init_git_project(&project, &home, &config_pass);

    let pass_out = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert!(pass_out.status.success());
    assert!(ran_pass.exists());

    let current_load = system_load_average().unwrap();
    if current_load <= 0.0001 {
        return;
    }
    let low_limit = (current_load * 0.1).max(0.0001);

    let refuse_cfg = temp.path().join("load-refuse.yml");
    fs::write(
        &refuse_cfg,
        format!(
            r#"
app_name: load-refuse
settings:
  run_slots:
    load:
      max: {low_limit:.6}
      action: refuse
steps:
  test:
    command: "touch '{ran}'"
    rerun_window: "0"
workflows:
  default:
    steps: [test]
"#,
            ran = ran_refuse.display()
        ),
    )
    .unwrap();

    let refuse_out = bivvy_cmd(&project, &home)
        .args([
            "--config",
            refuse_cfg.to_str().unwrap(),
            "run",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert_eq!(refuse_out.status.code(), Some(6));
    let refuse_stderr = String::from_utf8_lossy(&refuse_out.stderr);
    assert!(
        refuse_stderr.contains("system load average"),
        "expected load limit refusal message, got:\n{refuse_stderr}"
    );
    assert!(!ran_refuse.exists());

    let delay_cfg = temp.path().join("load-delay.yml");
    fs::write(
        &delay_cfg,
        format!(
            r#"
app_name: load-delay
settings:
  run_slots:
    wait_timeout: "150ms"
    load:
      max: {low_limit:.6}
      action: delay
steps:
  test:
    command: "touch '{ran}'"
    rerun_window: "0"
workflows:
  default:
    steps: [test]
"#,
            ran = ran_delay.display()
        ),
    )
    .unwrap();

    let delay_out = bivvy_cmd(&project, &home)
        .args([
            "--config",
            delay_cfg.to_str().unwrap(),
            "run",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert_eq!(delay_out.status.code(), Some(6));
    let delay_stdout = String::from_utf8_lossy(&delay_out.stdout);
    let delay_stderr = String::from_utf8_lossy(&delay_out.stderr);
    assert!(
        delay_stdout.contains("Waiting for system load to drop"),
        "expected waiting message for load delay, got:\n{delay_stdout}"
    );
    assert!(
        delay_stderr.contains("timed out") && delay_stderr.contains("system load"),
        "expected load delay timeout message, got:\n{delay_stderr}"
    );
    assert!(!ran_delay.exists());
}

#[test]
fn invalid_run_slots_config_exits_with_code_2_and_lint_reports_error() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();

    let bad_config = r#"
app_name: bad-slots
settings:
  run_slots:
    budget: 0
    wait_timeout: "not-a-duration"
    disk:
      min_free: "badsize"
    load:
      max: -2.0
steps:
  check:
    command: "true"
workflows:
  default:
    steps: [check]
"#;
    init_git_project(&project, &home, bad_config);

    let run_out = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(run_out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(stderr.contains("budget"), "got:\n{stderr}");

    let lint_out = bivvy_cmd(&project, &home).args(["lint"]).output().unwrap();
    assert!(!lint_out.status.success());
    let lint_stdout = String::from_utf8_lossy(&lint_out.stdout);
    assert!(
        lint_stdout.contains("run-slots"),
        "expected run-slots lint rule diagnostic, got:\n{lint_stdout}"
    );
}

#[cfg(unix)]
#[test]
fn zero_weight_clamped_weight_and_parallel_workflow_respect_budget() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    let markers = temp.path().join("markers");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&markers).unwrap();

    let ready_file = temp.path().join("ready");
    let release_file = temp.path().join("release");
    let zero_ran = temp.path().join("zero-ran");
    let clamped_ran = temp.path().join("clamped-ran");

    let config = format!(
        r#"
app_name: weight-and-parallel
settings:
  parallel: true
  max_parallel: 4
  run_slots:
    budget: 2
    wait_timeout: "15s"
steps:
  hold-all:
    command: "touch '{ready}' && while [ ! -f '{release}' ]; do sleep 0.05; done"
    slot_weight: all
    rerun_window: "0"
  exempt:
    command: "touch '{zero}'"
    slot_weight: 0
    rerun_window: "0"
  oversized:
    command: "touch '{clamped}'"
    slot_weight: 10
    rerun_window: "0"
  par-a:
    command: "touch '{m}/par-a' && sleep 0.2 && rm -f '{m}/par-a'"
    slot_weight: 1
    rerun_window: "0"
  par-b:
    command: "touch '{m}/par-b' && sleep 0.2 && rm -f '{m}/par-b'"
    slot_weight: 1
    rerun_window: "0"
  par-c:
    command: "touch '{m}/par-c' && sleep 0.2 && rm -f '{m}/par-c'"
    slot_weight: 1
    rerun_window: "0"
workflows:
  hold:
    steps: [hold-all]
  exempt:
    steps: [exempt]
  clamped:
    steps: [oversized]
  parallel-capped:
    steps: [par-a, par-b, par-c]
"#,
        ready = ready_file.display(),
        release = release_file.display(),
        zero = zero_ran.display(),
        clamped = clamped_ran.display(),
        m = markers.display()
    );
    init_git_project(&project, &home, &config);

    let mut holder = spawn_bivvy_run(&project, &home, &["run", "--non-interactive", "-w", "hold"]);
    let slots_dir = home.join(".bivvy").join("slots");
    wait_until(
        Duration::from_secs(10),
        "holder to acquire all 2 slots",
        || {
            ready_file.exists()
                && inspect_active_slots(&slots_dir, 2)
                    .map(|s| s.len() == 2)
                    .unwrap_or(false)
        },
    );

    let exempt_out = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "exempt"])
        .output()
        .unwrap();
    assert!(
        exempt_out.status.success(),
        "slot_weight: 0 step must run immediately while all slots are held:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&exempt_out.stdout),
        String::from_utf8_lossy(&exempt_out.stderr)
    );
    assert!(zero_ran.exists());

    fs::write(&release_file, "go").unwrap();
    assert!(holder.wait().unwrap().success());

    let clamped_out = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "clamped"])
        .output()
        .unwrap();
    assert!(
        clamped_out.status.success(),
        "oversized slot_weight should clamp to budget instead of deadlocking:\nstderr:\n{}",
        String::from_utf8_lossy(&clamped_out.stderr)
    );
    assert!(clamped_ran.exists());

    let stop = Arc::new(AtomicBool::new(false));
    let peak_parallel = Arc::new(AtomicU32::new(0));
    let mon_stop = Arc::clone(&stop);
    let mon_peak = Arc::clone(&peak_parallel);
    let mon_markers = markers.clone();
    let monitor = std::thread::spawn(move || {
        while !mon_stop.load(Ordering::SeqCst) {
            let count = fs::read_dir(&mon_markers)
                .map(|rd| rd.flatten().count() as u32)
                .unwrap_or(0);
            mon_peak.fetch_max(count, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(10));
        }
    });

    let par_out = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "-w", "parallel-capped"])
        .output()
        .unwrap();
    stop.store(true, Ordering::SeqCst);
    monitor.join().unwrap();

    assert!(
        par_out.status.success(),
        "parallel workflow with run slots failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&par_out.stdout),
        String::from_utf8_lossy(&par_out.stderr)
    );
    assert!(
        peak_parallel.load(Ordering::SeqCst) <= 2,
        "parallel workflow exceeded slot budget 2: observed {} concurrent steps",
        peak_parallel.load(Ordering::SeqCst)
    );
}

#[cfg(unix)]
#[test]
fn parallel_workflow_waiting_and_timeout_emit_step_waiting_and_exit_6() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();

    let ready_file = temp.path().join("holder-ready");
    let release_file = temp.path().join("holder-release");
    let par_one_ran = temp.path().join("par-one-ran");
    let par_two_ran = temp.path().join("par-two-ran");

    let hold_config = format!(
        r#"
app_name: parallel-hold
settings:
  run_slots:
    budget: 2
    wait_timeout: "15s"
steps:
  busy-holder:
    command: "touch '{ready}' && while [ ! -f '{release}' ]; do sleep 0.05; done"
    slot_weight: all
    rerun_window: "0"
workflows:
  hold:
    steps: [busy-holder]
"#,
        ready = ready_file.display(),
        release = release_file.display()
    );
    init_git_project(&project, &home, &hold_config);

    let parallel_timeout_cfg = temp.path().join("parallel-timeout.yml");
    fs::write(
        &parallel_timeout_cfg,
        format!(
            r#"
app_name: parallel-timeout
settings:
  parallel: true
  max_parallel: 4
  run_slots:
    budget: 2
    wait_timeout: "150ms"
steps:
  par-one:
    command: "touch '{one}'"
    slot_weight: 1
    rerun_window: "0"
  par-two:
    command: "touch '{two}'"
    slot_weight: 1
    rerun_window: "0"
workflows:
  default:
    steps: [par-one, par-two]
"#,
            one = par_one_ran.display(),
            two = par_two_ran.display()
        ),
    )
    .unwrap();

    let mut holder = spawn_bivvy_run(&project, &home, &["run", "--non-interactive", "-w", "hold"]);
    let slots_dir = home.join(".bivvy").join("slots");
    wait_until(
        Duration::from_secs(10),
        "holder to acquire all 2 slots",
        || {
            ready_file.exists()
                && inspect_active_slots(&slots_dir, 2)
                    .map(|s| s.len() == 2)
                    .unwrap_or(false)
        },
    );

    let human_out = bivvy_cmd(&project, &home)
        .args([
            "--config",
            parallel_timeout_cfg.to_str().unwrap(),
            "run",
            "--non-interactive",
        ])
        .output()
        .unwrap();
    assert_eq!(human_out.status.code(), Some(6));
    let human_stdout = String::from_utf8_lossy(&human_out.stdout);
    let human_stderr = String::from_utf8_lossy(&human_out.stderr);
    assert!(
        human_stdout.contains("Waiting for 1/2 run slot") && human_stdout.contains("busy-holder"),
        "expected parallel waiting line naming holder on stdout, got:\n{human_stdout}"
    );
    assert!(
        human_stderr.contains("timed out") && human_stderr.contains("busy-holder"),
        "expected parallel timeout error on stderr, got:\n{human_stderr}"
    );
    assert!(!par_one_ran.exists());
    assert!(!par_two_ran.exists());

    let json_out = bivvy_cmd(&project, &home)
        .args([
            "--config",
            parallel_timeout_cfg.to_str().unwrap(),
            "run",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(json_out.status.code(), Some(6));
    let json = parse_json_stdout(&json_out);
    assert_eq!(json["status"], "blocked");
    assert_eq!(json["exit_code"], 6);
    let steps = json["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    for step in steps {
        assert_eq!(step["decision"], "blocked");
        assert_eq!(step["block_reason"], "slot_unavailable");
        assert_eq!(step["ran"], false);
    }

    let log_path = json["log_path"].as_str().unwrap();
    let log_content = fs::read_to_string(log_path).unwrap();
    assert!(
        log_content.contains("\"type\":\"step_waiting\"")
            && (log_content.contains("\"name\":\"par-one\"")
                || log_content.contains("\"name\":\"par-two\"")),
        "expected step_waiting event from parallel worker in JSONL log, got:\n{log_content}"
    );

    fs::write(&release_file, "go").unwrap();
    assert!(holder.wait().unwrap().success());
    assert!(!par_one_ran.exists());
    assert!(!par_two_ran.exists());
}

#[cfg(unix)]
#[test]
fn slot_weight_precedence_env_and_workflow_overrides_control_waiting() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();

    let ready_file = temp.path().join("holder-ready");
    let release_file = temp.path().join("holder-release");
    let ran_default = temp.path().join("ran-default");
    let ran_env = temp.path().join("ran-env");
    let ran_wf = temp.path().join("ran-wf");

    let hold_config = format!(
        r#"
app_name: precedence-hold
settings:
  run_slots:
    budget: 2
    wait_timeout: "15s"
steps:
  holder:
    command: "touch '{ready}' && while [ ! -f '{release}' ]; do sleep 0.05; done"
    slot_weight: all
    rerun_window: "0"
workflows:
  hold:
    steps: [holder]
"#,
        ready = ready_file.display(),
        release = release_file.display()
    );
    init_git_project(&project, &home, &hold_config);

    let test_config = temp.path().join("precedence.yml");
    fs::write(
        &test_config,
        format!(
            r#"
app_name: precedence-test
settings:
  defaults:
    slot_weight: 2
  run_slots:
    budget: 2
    wait_timeout: "0s"
  environments:
    exempt_env: {{}}
steps:
  from-default:
    command: "touch '{ran_default}'"
    rerun_window: "0"
  env-exempt:
    command: "touch '{ran_env}'"
    slot_weight: 2
    rerun_window: "0"
    environments:
      exempt_env:
        slot_weight: 0
  wf-exempt:
    command: "touch '{ran_wf}'"
    slot_weight: 2
    rerun_window: "0"
workflows:
  check-default:
    steps: [from-default]
  check-env:
    steps: [env-exempt]
  check-wf:
    steps: [wf-exempt]
    overrides:
      wf-exempt:
        slot_weight: 0
"#,
            ran_default = ran_default.display(),
            ran_env = ran_env.display(),
            ran_wf = ran_wf.display()
        ),
    )
    .unwrap();

    let mut holder = spawn_bivvy_run(&project, &home, &["run", "--non-interactive", "-w", "hold"]);
    let slots_dir = home.join(".bivvy").join("slots");
    wait_until(
        Duration::from_secs(10),
        "holder to acquire all 2 slots",
        || {
            ready_file.exists()
                && inspect_active_slots(&slots_dir, 2)
                    .map(|s| s.len() == 2)
                    .unwrap_or(false)
        },
    );

    let default_out = bivvy_cmd(&project, &home)
        .args([
            "--config",
            test_config.to_str().unwrap(),
            "run",
            "--non-interactive",
            "-w",
            "check-default",
        ])
        .output()
        .unwrap();
    assert_eq!(default_out.status.code(), Some(6));
    assert!(!ran_default.exists());

    let env_blocked_out = bivvy_cmd(&project, &home)
        .args([
            "--config",
            test_config.to_str().unwrap(),
            "run",
            "--non-interactive",
            "-w",
            "check-env",
        ])
        .output()
        .unwrap();
    assert_eq!(env_blocked_out.status.code(), Some(6));
    assert!(!ran_env.exists());

    let env_ok_out = bivvy_cmd(&project, &home)
        .args([
            "--config",
            test_config.to_str().unwrap(),
            "run",
            "--non-interactive",
            "-e",
            "exempt_env",
            "-w",
            "check-env",
        ])
        .output()
        .unwrap();
    assert!(
        env_ok_out.status.success(),
        "environment override slot_weight: 0 should bypass held slots:\nstderr:\n{}",
        String::from_utf8_lossy(&env_ok_out.stderr)
    );
    assert!(ran_env.exists());

    let wf_ok_out = bivvy_cmd(&project, &home)
        .args([
            "--config",
            test_config.to_str().unwrap(),
            "run",
            "--non-interactive",
            "-w",
            "check-wf",
        ])
        .output()
        .unwrap();
    assert!(
        wf_ok_out.status.success(),
        "workflow override slot_weight: 0 should bypass held slots:\nstderr:\n{}",
        String::from_utf8_lossy(&wf_ok_out.stderr)
    );
    assert!(ran_wf.exists());

    fs::write(&release_file, "go").unwrap();
    assert!(holder.wait().unwrap().success());
}
