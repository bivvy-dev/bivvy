//! Integration tests for `bivvy run --json`, blocked exit code 6, and
//! non-interactive guarantees.

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Child;
#[cfg(unix)]
use std::time::Duration;

use assert_cmd::Command;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, init_git_project, parse_json_stdout, run_git};
#[cfg(unix)]
use crate::support::{spawn_bivvy_run, wait_until};

const CI_ENV_VARS: &[&str] = &[
    "CI",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "CIRCLECI",
    "JENKINS_URL",
    "TRAVIS",
    "BUILDKITE",
    "TF_BUILD",
    "CODEBUILD_BUILD_ID",
    "BIVVY_ENV",
    "RUST_LOG",
];

const BASIC_PASS_CONFIG: &str = r#"
app_name: "JsonRunTest"

steps:
  check_repo:
    title: "Check repository"
    command: "git status --short"
    rerun_window: "0"

workflows:
  default:
    steps: [check_repo]
"#;

const REUSE_CONFIG: &str = r#"
app_name: "ReuseTest"

steps:
  already_present:
    title: "Already present"
    command: "git rev-parse --show-toplevel"
    check:
      type: presence
      target: "tracked.txt"
      kind: file

  cached_step:
    title: "Cached step"
    command: "git rev-parse --is-inside-work-tree"
    prompt_on_rerun: true

workflows:
  default:
    steps: [already_present, cached_step]
"#;

const BLOCKED_CASCADE_CONFIG: &str = r#"
app_name: "BlockedTest"

steps:
  gated:
    title: "Gated step"
    command: "git rev-parse HEAD > should-not-exist.txt"
    rerun_window: "0"
    precondition:
      type: presence
      target: "required-gate-marker.txt"
      kind: file

  downstream:
    title: "Downstream step"
    command: "git rev-parse HEAD > downstream-should-not-exist.txt"
    depends_on: [gated]
    rerun_window: "0"

workflows:
  default:
    steps: [gated, downstream]
"#;

const FAILED_AND_BLOCKED_CONFIG: &str = r#"
app_name: "FailedTest"

steps:
  broken:
    title: "Broken step"
    command: "git --no-such-flag-xyz"
    rerun_window: "0"

  dependent:
    title: "Dependent step"
    command: "git status --short"
    depends_on: [broken]
    rerun_window: "0"

workflows:
  default:
    steps: [broken, dependent]
"#;

#[cfg(unix)]
const TIMEOUT_CONFIG: &str = r#"
app_name: "TimeoutJsonTest"

steps:
  slow_step:
    title: "Slow step"
    command: "sleep 10"
    timeout: "400ms"
    rerun_window: "0"

workflows:
  default:
    steps: [slow_step]
"#;

const FILTER_CONFIG: &str = r#"
app_name: "FilterJsonTest"

steps:
  first:
    title: "First step"
    command: "git status --short"
    rerun_window: "0"

  skipped_root:
    title: "Skipped root"
    command: "git rev-parse HEAD"
    rerun_window: "0"

  skipped_child:
    title: "Skipped child"
    command: "git rev-parse HEAD"
    depends_on: [skipped_root]
    rerun_window: "0"

  ci_only:
    title: "CI only"
    command: "git rev-parse HEAD"
    only_environments: [ci]
    rerun_window: "0"

workflows:
  default:
    steps: [first, skipped_root, skipped_child, ci_only]
"#;

const SENSITIVE_AND_SECRETS_CONFIG: &str = r#"
app_name: "SecretsJsonTest"

settings:
  defaults:
    output: verbose

steps:
  secret_step:
    title: "Secret step"
    command: "sh -c 'git --version && printf \"tok=%s pwd=%s\n\" \"${MY_API_TOKEN}\" \"$PWD\" && printf \"err=%s\n\" \"${MY_API_TOKEN}\" >&2'"
    rerun_window: "0"

  sensitive_step:
    title: "Sensitive step"
    command: "git --version"
    sensitive: true
    rerun_window: "0"

workflows:
  default:
    steps: [secret_step, sensitive_step]
"#;

const NO_LOGGING_CONFIG: &str = r#"
app_name: "NoLogTest"

settings:
  logging: false

steps:
  version:
    title: "Check git version"
    command: "git --version"
    rerun_window: "0"

workflows:
  default:
    steps: [version]
"#;

const INTERACTIVE_HAZARDS_CONFIG: &str = r#"
app_name: "NoPromptTest"

steps:
  confirmed:
    title: "Needs confirm"
    command: "git --version"
    confirm: true
    rerun_window: "0"

  manual:
    title: "Manual step"
    command: "git --version"
    auto_run: false
    rerun_window: "0"

  sensitive_step:
    title: "Sensitive step"
    command: "git --version"
    sensitive: true
    rerun_window: "0"

  failing:
    title: "Failing step"
    command: "git --no-such-flag-xyz"
    rerun_window: "0"

workflows:
  default:
    steps: [confirmed, manual, sensitive_step, failing]
"#;

#[cfg(unix)]
struct ChildGuard {
    child: Option<Child>,
    release_file: Option<PathBuf>,
}

#[cfg(unix)]
impl ChildGuard {
    fn new(child: Child, release_file: Option<PathBuf>) -> Self {
        Self {
            child: Some(child),
            release_file,
        }
    }

    fn wait_mut(&mut self) -> std::process::ExitStatus {
        self.child
            .take()
            .expect("child already waited")
            .wait()
            .expect("wait on child")
    }
}

#[cfg(unix)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(ref path) = self.release_file {
            let _ = fs::write(path, "stop");
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn isolated_bivvy_cmd(project: &Path, home: &Path) -> Command {
    let mut cmd = bivvy_cmd(project, home);
    for var in CI_ENV_VARS {
        cmd.env_remove(var);
    }
    cmd
}

fn setup_git_workspace(config: &str) -> (TempDir, PathBuf, PathBuf) {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    init_git_project(&project, &home, config);
    (temp, project, home)
}

fn step_by_name<'a>(json: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    json["steps"]
        .as_array()
        .expect("steps array")
        .iter()
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("step '{name}' not found in {json:#}"))
}

fn assert_empty_stderr(output: &std::process::Output) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.trim().is_empty(),
        "expected empty stderr for --json run, got:\n{stderr}"
    );
}

#[test]
fn run_json_reports_passed_step_tree_id_and_log_path() {
    let (_temp, project, home) = setup_git_workspace(BASIC_PASS_CONFIG);
    let expected_tree = run_git(&project, &home, &["write-tree"]);

    let output = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    assert_empty_stderr(&output);
    let json = parse_json_stdout(&output);

    assert_eq!(json["_schema_version"], 1);
    assert_eq!(json["command"], "run");
    assert_eq!(json["status"], "completed");
    assert_eq!(json["exit_code"], 0);
    assert_eq!(json["workflow"], "default");
    assert_eq!(json["tree_id"], expected_tree);
    assert_eq!(json["total_steps"], 1);
    assert_eq!(json["executed_steps"], 1);
    assert_eq!(json["skipped_steps"], 0);
    assert_eq!(json["failed_steps"], 0);
    assert_eq!(json["blocked_steps"], 0);
    assert!(json["resume_token"].is_null());
    assert_eq!(json["config_hash"].as_str().unwrap().len(), 64);

    let started = json["started_at"].as_str().unwrap();
    let finished = json["finished_at"].as_str().unwrap();
    assert!(started.ends_with('Z') && started.contains('.'));
    assert!(finished.ends_with('Z') && finished.contains('.'));

    let log_path = json["log_path"]
        .as_str()
        .expect("log_path should be present when logging is enabled");
    assert!(
        Path::new(log_path).exists(),
        "log file at {log_path} must exist on disk"
    );
    let log_content = fs::read_to_string(log_path).unwrap();
    assert!(log_content.contains("\"type\":\"session_ended\""));

    let step = step_by_name(&json, "check_repo");
    assert_eq!(step["status"], "completed");
    assert_eq!(step["decision"], "passed");
    assert_eq!(step["ran"], true);
    assert_eq!(step["planned_action"], "run");
    assert!(step["skip_reason"].is_null());
    assert!(step["block_reason"].is_null());
    assert_eq!(step["exit_code"], 0);
    assert_eq!(step["attempts"], 1);
    assert!(step["started_at"].as_str().unwrap().ends_with('Z'));
    assert!(step["output"]["stdout"].is_string());
    assert!(step["output"]["stderr"].is_string());
}

#[test]
fn run_json_reports_reused_recorded_result_for_check_and_rerun_window() {
    let (_temp, project, home) = setup_git_workspace(REUSE_CONFIG);

    let first = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(0));
    assert_empty_stderr(&first);
    let first_json = parse_json_stdout(&first);

    let present_first = step_by_name(&first_json, "already_present");
    assert_eq!(present_first["status"], "skipped");
    assert_eq!(present_first["decision"], "reused_recorded_result");
    assert_eq!(present_first["ran"], false);
    assert_eq!(present_first["planned_action"], "skip_completed");
    assert_eq!(present_first["skip_reason"], "completed");
    assert!(present_first["block_reason"].is_null());
    assert_eq!(present_first["attempts"], 0);
    assert!(present_first["output"].is_null());

    let cached_first = step_by_name(&first_json, "cached_step");
    assert_eq!(cached_first["decision"], "passed");
    assert_eq!(cached_first["ran"], true);

    let second = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(second.status.code(), Some(0));
    assert_empty_stderr(&second);
    let second_json = parse_json_stdout(&second);
    assert_eq!(second_json["executed_steps"], 0);
    assert_eq!(second_json["skipped_steps"], 2);

    let cached_second = step_by_name(&second_json, "cached_step");
    assert_eq!(cached_second["status"], "skipped");
    assert_eq!(cached_second["decision"], "reused_recorded_result");
    assert_eq!(cached_second["ran"], false);
    assert_eq!(cached_second["planned_action"], "skip_completed");
    assert_eq!(cached_second["skip_reason"], "completed");
}

#[test]
fn run_json_and_human_exit_6_for_blocked_precondition_and_cascade() {
    let (_temp, project, home) = setup_git_workspace(BLOCKED_CASCADE_CONFIG);

    let json_out = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        json_out.status.code(),
        Some(6),
        "blocked step must exit with code 6, stderr: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    assert_empty_stderr(&json_out);
    assert!(!project.join("should-not-exist.txt").exists());
    assert!(!project.join("downstream-should-not-exist.txt").exists());

    let json = parse_json_stdout(&json_out);
    assert_eq!(json["status"], "blocked");
    assert_eq!(json["exit_code"], 6);
    assert_eq!(json["executed_steps"], 0);
    assert_eq!(json["failed_steps"], 0);
    assert_eq!(json["blocked_steps"], 2);

    let gated = step_by_name(&json, "gated");
    assert_eq!(gated["status"], "blocked");
    assert_eq!(gated["decision"], "blocked");
    assert_eq!(gated["ran"], false);
    assert_eq!(gated["planned_action"], "block");
    assert_eq!(gated["block_reason"], "precondition_failed");
    assert!(gated["decision_reason"]
        .as_str()
        .unwrap()
        .contains("precondition failed"));
    assert!(gated["output"].is_null());

    let downstream = step_by_name(&json, "downstream");
    assert_eq!(downstream["status"], "blocked");
    assert_eq!(downstream["decision"], "blocked");
    assert_eq!(downstream["ran"], false);
    assert_eq!(downstream["block_reason"], "dependency_unsatisfied");
    assert!(downstream["decision_reason"]
        .as_str()
        .unwrap()
        .contains("gated"));

    let human_out = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(human_out.status.code(), Some(6));
    let human_stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(
        human_stdout.contains("Blocked (precondition failed"),
        "expected precondition blocked line in human output, got:\n{human_stdout}"
    );
    assert!(
        human_stdout.contains("One or more steps were blocked"),
        "expected blocked hint in human output, got:\n{human_stdout}"
    );
}

#[test]
fn run_json_failed_step_exits_1_distinct_from_blocked_and_blocks_dependent() {
    let (_temp, project, home) = setup_git_workspace(FAILED_AND_BLOCKED_CONFIG);

    let output = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_empty_stderr(&output);

    let json = parse_json_stdout(&output);
    assert_eq!(json["status"], "failed");
    assert_eq!(json["exit_code"], 1);
    assert_eq!(json["executed_steps"], 1);
    assert_eq!(json["failed_steps"], 1);
    assert_eq!(json["blocked_steps"], 1);

    let broken = step_by_name(&json, "broken");
    assert_eq!(broken["status"], "failed");
    assert_eq!(broken["decision"], "failed");
    assert_eq!(broken["ran"], true);
    assert!(broken["block_reason"].is_null());
    assert_ne!(broken["exit_code"], 0);
    assert!(!broken["output"]["stderr"].as_str().unwrap().is_empty());

    let dependent = step_by_name(&json, "dependent");
    assert_eq!(dependent["status"], "blocked");
    assert_eq!(dependent["decision"], "blocked");
    assert_eq!(dependent["ran"], false);
    assert_eq!(dependent["block_reason"], "dependency_failed");
    assert!(dependent["decision_reason"]
        .as_str()
        .unwrap()
        .contains("broken"));
}

#[cfg(unix)]
#[test]
fn run_json_timeout_reports_timed_out_status_and_exit_1() {
    let (_temp, project, home) = setup_git_workspace(TIMEOUT_CONFIG);

    let output = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_empty_stderr(&output);

    let json = parse_json_stdout(&output);
    assert_eq!(json["status"], "failed");
    assert_eq!(json["exit_code"], 1);

    let slow = step_by_name(&json, "slow_step");
    assert_eq!(slow["status"], "timed_out");
    assert_eq!(slow["decision"], "failed");
    assert_eq!(slow["ran"], true);
    assert!(slow["exit_code"].is_null());
}

#[cfg(unix)]
#[test]
fn run_json_blocked_by_active_run_lock_exits_6_and_preserves_state() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let release_file = temp.path().join("release");
    let started_file = temp.path().join("started");
    let config = format!(
        r#"
app_name: "RunLockJsonTest"

steps:
  locked_step:
    title: "Locked step"
    run_lock: true
    rerun_window: "0"
    command: "touch '{}' && while [ ! -f '{}' ]; do sleep 0.05; done"

workflows:
  gate:
    steps: [locked_step]
"#,
        started_file.display(),
        release_file.display()
    );
    init_git_project(&project, &home, &config);
    let expected_tree = run_git(&project, &home, &["write-tree"]);

    let mut holder = ChildGuard::new(
        spawn_bivvy_run(&project, &home, &["run", "--non-interactive", "-w", "gate"]),
        Some(release_file.clone()),
    );
    wait_until(Duration::from_secs(10), "locked step to start", || {
        started_file.exists()
    });

    let competing = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json", "-w", "gate"])
        .output()
        .unwrap();

    assert_eq!(
        competing.status.code(),
        Some(6),
        "run blocked by worktree lock must exit 6, stderr: {}",
        String::from_utf8_lossy(&competing.stderr)
    );
    assert_empty_stderr(&competing);

    let json = parse_json_stdout(&competing);
    assert_eq!(json["status"], "blocked");
    assert_eq!(json["exit_code"], 6);
    assert_eq!(json["tree_id"], expected_tree);
    assert!(json["log_path"].is_string());
    assert_eq!(json["blocked_steps"], 1);
    assert_eq!(json["failed_steps"], 0);

    let step = step_by_name(&json, "locked_step");
    assert_eq!(step["status"], "blocked");
    assert_eq!(step["decision"], "blocked");
    assert_eq!(step["ran"], false);
    assert_eq!(step["block_reason"], "run_locked");
    assert!(step["decision_reason"]
        .as_str()
        .unwrap()
        .contains("Another run is active"));

    let status_out = isolated_bivvy_cmd(&project, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_json = parse_json_stdout(&status_out);
    let locked_status = status_json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "locked_step")
        .unwrap();
    assert_eq!(locked_status["status"], "pending");

    fs::write(&release_file, "go").unwrap();
    let holder_status = holder.wait_mut();
    assert!(holder_status.success());
}

#[cfg(unix)]
#[test]
fn run_json_cancelled_exits_130_and_marks_remaining_pending() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let started_file = temp.path().join("cancel_started");
    let config = format!(
        r#"
app_name: "CancelJsonTest"

steps:
  long_step:
    title: "Long step"
    run_lock: true
    rerun_window: "0"
    command: "touch '{}' && sleep 30"

  after_step:
    title: "After step"
    rerun_window: "0"
    command: "git status --short"

workflows:
  gate:
    steps: [long_step, after_step]
"#,
        started_file.display()
    );
    init_git_project(&project, &home, &config);

    let child = spawn_bivvy_run(&project, &home, &["run", "--json", "-w", "gate"]);
    let mut guard = ChildGuard::new(child, None);
    wait_until(Duration::from_secs(10), "long_step to start", || {
        started_file.exists()
    });

    let cancel_out = isolated_bivvy_cmd(&project, &home)
        .args(["cancel", "-w", "gate", "--json"])
        .output()
        .unwrap();
    assert!(cancel_out.status.success());

    let run_output = guard
        .child
        .take()
        .expect("child handle")
        .wait_with_output()
        .expect("wait_with_output on cancelled run");
    assert_eq!(run_output.status.code(), Some(130));
    assert_empty_stderr(&run_output);

    let json = parse_json_stdout(&run_output);
    assert_eq!(json["status"], "interrupted");
    assert_eq!(json["exit_code"], 130);
    assert_eq!(json["total_steps"], 2);

    let long_step = step_by_name(&json, "long_step");
    assert_eq!(long_step["status"], "cancelled");
    assert_eq!(long_step["decision"], "cancelled");
    assert_eq!(long_step["ran"], true);

    let after_step = step_by_name(&json, "after_step");
    assert_eq!(after_step["status"], "pending");
    assert_eq!(after_step["decision"], "skipped");
    assert_eq!(after_step["ran"], false);
}

#[test]
fn run_json_reports_skipped_and_dry_run_steps() {
    let (_temp, project, home) = setup_git_workspace(FILTER_CONFIG);

    let output = isolated_bivvy_cmd(&project, &home)
        .args([
            "run",
            "--json",
            "--env",
            "development",
            "--skip",
            "skipped_root",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_empty_stderr(&output);

    let json = parse_json_stdout(&output);
    assert_eq!(json["status"], "completed");
    assert_eq!(json["executed_steps"], 1);
    assert_eq!(json["skipped_steps"], 3);

    assert_eq!(step_by_name(&json, "first")["decision"], "passed");

    let explicit = step_by_name(&json, "skipped_root");
    assert_eq!(explicit["decision"], "skipped");
    assert_eq!(explicit["planned_action"], "skip_explicit");
    assert_eq!(explicit["skip_reason"], "skip_flag");

    let dep_skip = step_by_name(&json, "skipped_child");
    assert_eq!(dep_skip["decision"], "skipped");
    assert_eq!(dep_skip["planned_action"], "skip_dependency");
    assert_eq!(dep_skip["skip_reason"], "dependency_skipped");

    let env_skip = step_by_name(&json, "ci_only");
    assert_eq!(env_skip["decision"], "skipped");
    assert_eq!(env_skip["planned_action"], "skip_environment");
    assert_eq!(env_skip["skip_reason"], "environment");

    let dry = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json", "--env", "development", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(0));
    assert_empty_stderr(&dry);
    let dry_json = parse_json_stdout(&dry);
    assert_eq!(dry_json["executed_steps"], 0);
    let dry_first = step_by_name(&dry_json, "first");
    assert_eq!(dry_first["status"], "pending");
    assert_eq!(dry_first["decision"], "dry_run");
    assert_eq!(dry_first["ran"], false);
}

#[test]
fn run_json_emits_null_tree_id_and_log_path_when_unavailable() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("plain-dir");
    let home = temp.path().join("home");
    fs::create_dir_all(project.join(".bivvy")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(project.join(".bivvy/config.yml"), NO_LOGGING_CONFIG).unwrap();

    let output = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_empty_stderr(&output);

    let json = parse_json_stdout(&output);
    let obj = json.as_object().unwrap();
    assert!(obj.contains_key("tree_id") && obj["tree_id"].is_null());
    assert!(obj.contains_key("log_path") && obj["log_path"].is_null());
}

#[test]
fn run_json_masks_secrets_redacts_sensitive_and_overrides_verbose_and_quiet() {
    let (_temp, project, home) = setup_git_workspace(SENSITIVE_AND_SECRETS_CONFIG);
    let canonical_project = project.canonicalize().unwrap_or_else(|_| project.clone());

    for extra_flag in ["--verbose", "--quiet", "--debug"] {
        let output = isolated_bivvy_cmd(&project, &home)
            .env("MY_API_TOKEN", "synthetic_token_987654")
            .args(["run", "--json", extra_flag])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert_empty_stderr(&output);

        let json = parse_json_stdout(&output);
        let secret_step = step_by_name(&json, "secret_step");
        let cmd_text = secret_step["command"].as_str().unwrap();
        assert!(!cmd_text.contains("synthetic_token_987654"));

        let stdout_text = secret_step["output"]["stdout"].as_str().unwrap();
        assert!(!stdout_text.contains("synthetic_token_987654"));
        assert!(stdout_text.contains("tok=***"));
        assert!(
            stdout_text.contains(&canonical_project.display().to_string())
                || stdout_text.contains(&project.display().to_string()),
            "expected PWD path to remain unmasked in stdout, got: {stdout_text}"
        );

        let stderr_text = secret_step["output"]["stderr"].as_str().unwrap();
        assert!(!stderr_text.contains("synthetic_token_987654"));
        assert!(stderr_text.contains("err=***"));

        let sensitive = step_by_name(&json, "sensitive_step");
        assert_eq!(sensitive["command"], "[SENSITIVE]");
        assert!(sensitive["output"].is_null());
    }
}

#[test]
fn run_json_pre_run_errors_emit_json_on_stderr_and_exit_2() {
    let empty_temp = TempDir::new().unwrap();
    let empty_project = empty_temp.path().join("empty");
    let empty_home = empty_temp.path().join("home");
    fs::create_dir_all(&empty_project).unwrap();
    fs::create_dir_all(&empty_home).unwrap();

    let missing = isolated_bivvy_cmd(&empty_project, &empty_home)
        .args(["run", "--json", "--debug"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing.stdout).trim().is_empty());
    let missing_err: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&missing.stderr)).unwrap();
    assert_eq!(missing_err["_schema_version"], 1);
    assert_eq!(missing_err["error"], true);
    assert_eq!(missing_err["code"], 2);
    assert_eq!(missing_err["kind"], "config");

    let (_wf_temp, wf_project, wf_home) = setup_git_workspace(BASIC_PASS_CONFIG);
    let unknown_wf = isolated_bivvy_cmd(&wf_project, &wf_home)
        .args(["run", "--json", "-w", "nonexistent_wf"])
        .output()
        .unwrap();
    assert_eq!(unknown_wf.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unknown_wf.stdout)
        .trim()
        .is_empty());
    let wf_err: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&unknown_wf.stderr)).unwrap();
    assert_eq!(wf_err["error"], true);
    assert_eq!(wf_err["code"], 2);
    assert_eq!(wf_err["kind"], "config");
    assert!(wf_err["message"]
        .as_str()
        .unwrap()
        .contains("nonexistent_wf"));

    let bad_temp = TempDir::new().unwrap();
    let bad_project = bad_temp.path().join("bad-yaml");
    let bad_home = bad_temp.path().join("home");
    fs::create_dir_all(bad_project.join(".bivvy")).unwrap();
    fs::create_dir_all(&bad_home).unwrap();
    fs::write(bad_project.join(".bivvy/config.yml"), "steps: [unclosed").unwrap();

    let bad_yaml = isolated_bivvy_cmd(&bad_project, &bad_home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(bad_yaml.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_yaml.stdout).trim().is_empty());
    let yaml_err: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&bad_yaml.stderr)).unwrap();
    assert_eq!(yaml_err["error"], true);
    assert_eq!(yaml_err["code"], 2);
    assert_eq!(yaml_err["kind"], "config");

    let status_bad_yaml = isolated_bivvy_cmd(&bad_project, &bad_home)
        .args(["status"])
        .output()
        .unwrap();
    assert_eq!(status_bad_yaml.status.code(), Some(2));
    assert!(
        !String::from_utf8_lossy(&status_bad_yaml.stderr)
            .trim()
            .is_empty(),
        "expected config parse error on stderr for non-run subcommand"
    );

    let tpl_temp = TempDir::new().unwrap();
    let tpl_project = tpl_temp.path().join("bad-template");
    let tpl_home = tpl_temp.path().join("home");
    fs::create_dir_all(tpl_project.join(".bivvy")).unwrap();
    fs::create_dir_all(&tpl_home).unwrap();
    fs::write(
        tpl_project.join(".bivvy/config.yml"),
        r#"
app_name: "BadTemplateTest"
steps:
  missing_tpl:
    template: "bivvy_nonexistent_template_xyz"
workflows:
  default:
    steps: [missing_tpl]
"#,
    )
    .unwrap();

    let bad_tpl = isolated_bivvy_cmd(&tpl_project, &tpl_home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(bad_tpl.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&bad_tpl.stdout).trim().is_empty());
    let tpl_err: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&bad_tpl.stderr)).unwrap();
    assert_eq!(tpl_err["error"], true);
    assert_eq!(tpl_err["code"], 5);
    assert_eq!(tpl_err["kind"], "template");

    let untrusted_temp = TempDir::new().unwrap();
    let untrusted_project = untrusted_temp.path().join("untrusted-extends");
    let untrusted_home = untrusted_temp.path().join("home");
    fs::create_dir_all(untrusted_project.join(".bivvy")).unwrap();
    fs::create_dir_all(&untrusted_home).unwrap();
    fs::write(
        untrusted_project.join(".bivvy/config.yml"),
        r#"
app_name: "UntrustedExtendsTest"
extends:
  - url: "https://example.invalid/base.yml"
steps:
  check_repo:
    command: "git --version"
workflows:
  default:
    steps: [check_repo]
"#,
    )
    .unwrap();

    let untrusted = isolated_bivvy_cmd(&untrusted_project, &untrusted_home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(untrusted.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&untrusted.stdout).trim().is_empty());
    let untrusted_err: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&untrusted.stderr)).unwrap();
    assert_eq!(untrusted_err["error"], true);
    assert_eq!(untrusted_err["code"], 2);
    assert_eq!(untrusted_err["kind"], "config");
    assert!(untrusted_err["message"]
        .as_str()
        .unwrap()
        .contains("Untrusted remote config URL"));
}

#[test]
fn run_json_unmet_requirement_exits_6_with_requirement_not_met() {
    let config = r#"
app_name: "RequirementBlockedTest"

requirements:
  missing_tool_xyz:
    check:
      type: command_succeeds
      command: "command -v bivvy_nonexistent_tool_xyz_98765"

steps:
  needs_tool:
    title: "Needs missing tool"
    command: "git --version"
    requires: [missing_tool_xyz]
    rerun_window: "0"

workflows:
  default:
    steps: [needs_tool]
"#;
    let (_temp, project, home) = setup_git_workspace(config);

    let output = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6));
    assert_empty_stderr(&output);

    let json = parse_json_stdout(&output);
    assert_eq!(json["status"], "blocked");
    assert_eq!(json["exit_code"], 6);
    assert_eq!(json["blocked_steps"], 1);

    let step = step_by_name(&json, "needs_tool");
    assert_eq!(step["status"], "blocked");
    assert_eq!(step["decision"], "blocked");
    assert_eq!(step["ran"], false);
    assert_eq!(step["block_reason"], "requirement_not_met");
}

#[test]
fn run_json_masks_env_file_secrets_on_skipped_steps() {
    let config = r#"
app_name: "EnvFileMaskTest"

steps:
  skipped_with_secret:
    title: "Skipped with secret"
    command: "git --version # ${FILE_API_TOKEN}"
    env_file: ".env.secret"
    rerun_window: "0"

workflows:
  default:
    steps: [skipped_with_secret]
"#;
    let (_temp, project, home) = setup_git_workspace(config);
    fs::write(
        project.join(".env.secret"),
        "FILE_API_TOKEN=synthetic_file_secret_4242\n",
    )
    .unwrap();

    let output = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json", "--skip", "skipped_with_secret"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_empty_stderr(&output);

    let json = parse_json_stdout(&output);
    let step = step_by_name(&json, "skipped_with_secret");
    let command = step["command"].as_str().unwrap();
    assert!(!command.contains("synthetic_file_secret_4242"));
    assert!(command.contains("***"));
}

#[test]
fn run_json_failing_sensitive_step_redacts_command_and_decision_reason() {
    let config = r#"
app_name: "SensitiveFailTest"

steps:
  secret_fail:
    title: "Secret failure"
    command: "bivvy_sensitive_missing_bin_marker --flag ${DEPLOY_API_SECRET}"
    sensitive: true
    allow_failure: false
    env:
      DEPLOY_API_SECRET: "synthetic-sensitive-fail-value"
    rerun_window: "0"

workflows:
  default:
    steps: [secret_fail]
"#;
    let (_temp, project, home) = setup_git_workspace(config);

    let output = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_empty_stderr(&output);

    let json = parse_json_stdout(&output);
    assert_eq!(json["status"], "failed");
    assert_eq!(json["exit_code"], 1);

    let step = step_by_name(&json, "secret_fail");
    assert_eq!(step["status"], "failed");
    assert_eq!(step["command"], "[SENSITIVE]");
    assert!(step["output"].is_null());
    let reason = step["decision_reason"].as_str().unwrap();
    assert!(!reason.contains("bivvy_sensitive_missing_bin_marker"));
    assert!(!reason.contains("synthetic-sensitive-fail-value"));
}

#[cfg(unix)]
#[test]
fn pty_runs_never_prompt_with_json_or_non_interactive() {
    let bin = assert_cmd::cargo::cargo_bin("bivvy");

    for flag in ["--json", "--non-interactive"] {
        let (_temp, project, home) = setup_git_workspace(INTERACTIVE_HAZARDS_CONFIG);
        let mut cmd = std::process::Command::new(&bin);
        cmd.args(["run", flag])
            .current_dir(&project)
            .env("HOME", &home)
            .env("NO_COLOR", "1")
            .env("BIVVY_NO_UPDATE_CHECK", "1")
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_STATE_HOME", home.join(".local/state"));
        for var in CI_ENV_VARS {
            cmd.env_remove(var);
        }

        let mut session = expectrl::Session::spawn(cmd).expect("spawn bivvy in PTY");
        session.set_expect_timeout(Some(Duration::from_secs(15)));

        let captures = session
            .expect(expectrl::Eof)
            .expect("PTY run must reach EOF within timeout without prompting");
        let text = String::from_utf8_lossy(captures.as_bytes());
        let status = session.get_process().wait().expect("wait on PTY child");

        assert!(
            !text.contains("Continue?"),
            "unexpected sensitive prompt in PTY with {flag}: {text}"
        );
        assert!(
            !text.contains("Run Needs confirm?"),
            "unexpected confirm prompt in PTY with {flag}: {text}"
        );
        assert!(
            !text.contains("Run Manual step?"),
            "unexpected auto_run prompt in PTY with {flag}: {text}"
        );
        assert!(
            !text.contains("What would you like to do"),
            "unexpected recovery menu in PTY with {flag}: {text}"
        );
        assert_eq!(
            status,
            expectrl::WaitStatus::Exited(session.get_process().pid(), 1),
            "expected exit code 1 for failing step with {flag}, output: {text}"
        );

        if flag == "--json" {
            let parsed: serde_json::Value = serde_json::from_str(text.trim()).unwrap_or_else(|e| {
                panic!("expected valid JSON in PTY stdout ({e}), got:\n{text}")
            });
            assert_eq!(parsed["status"], "failed");
            assert_eq!(parsed["exit_code"], 1);
            assert_eq!(step_by_name(&parsed, "confirmed")["decision"], "passed");
            assert_eq!(step_by_name(&parsed, "manual")["decision"], "passed");
            assert_eq!(
                step_by_name(&parsed, "sensitive_step")["decision"],
                "passed"
            );
            assert_eq!(step_by_name(&parsed, "failing")["decision"], "failed");
        } else {
            assert!(
                text.contains("Needs confirm"),
                "expected confirmed step title in --non-interactive PTY output: {text}"
            );
            assert!(
                text.contains("Failing step"),
                "expected failing step title in --non-interactive PTY output: {text}"
            );
        }
    }
}

#[test]
fn run_json_parallel_reports_step_decisions_and_exits_6_when_blocked() {
    let config = r#"
app_name: "ParallelJsonBlockedTest"

settings:
  parallel: true
  max_parallel: 4

steps:
  healthy:
    title: "Healthy step"
    command: "git --version"
    rerun_window: "0"
  guarded:
    title: "Guarded step"
    command: "git --version"
    precondition:
      type: presence
      target: "missing/file.txt"
    rerun_window: "0"
  blocked_by_guarded:
    title: "Blocked dependent"
    command: "git --version"
    depends_on: [guarded]
    rerun_window: "0"
  explicitly_skipped:
    title: "Explicitly skipped"
    command: "git --version"
    rerun_window: "0"

workflows:
  default:
    steps: [healthy, guarded, blocked_by_guarded, explicitly_skipped]
"#;
    let (_temp, project, home) = setup_git_workspace(config);

    let output = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json", "--skip", "explicitly_skipped"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6));
    assert_empty_stderr(&output);

    let json = parse_json_stdout(&output);
    assert_eq!(json["status"], "blocked");
    assert_eq!(json["exit_code"], 6);
    assert_eq!(json["total_steps"], 4);
    assert_eq!(json["executed_steps"], 1);
    assert_eq!(json["blocked_steps"], 2);
    assert_eq!(json["skipped_steps"], 1);
    assert_eq!(json["failed_steps"], 0);

    assert_eq!(step_by_name(&json, "healthy")["decision"], "passed");
    assert_eq!(step_by_name(&json, "guarded")["decision"], "blocked");
    assert_eq!(
        step_by_name(&json, "guarded")["block_reason"],
        "precondition_failed"
    );
    assert_eq!(
        step_by_name(&json, "blocked_by_guarded")["decision"],
        "blocked"
    );
    assert_eq!(
        step_by_name(&json, "blocked_by_guarded")["block_reason"],
        "dependency_unsatisfied"
    );
    assert_eq!(
        step_by_name(&json, "explicitly_skipped")["decision"],
        "skipped"
    );
}

#[cfg(unix)]
#[test]
fn run_json_parallel_run_lock_exits_6_and_marks_unreached_pending() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("repo");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let release_file = temp.path().join("release");
    let started_file = temp.path().join("started");
    let config = format!(
        r#"
app_name: "ParallelRunLockJsonTest"

settings:
  parallel: true
  max_parallel: 2

steps:
  locked_step:
    title: "Locked step"
    run_lock: true
    rerun_window: "0"
    command: "touch '{}' && while [ ! -f '{}' ]; do sleep 0.05; done"
  after_locked:
    title: "After locked"
    depends_on: [locked_step]
    rerun_window: "0"
    command: "git --version"

workflows:
  gate:
    steps: [locked_step, after_locked]
"#,
        started_file.display(),
        release_file.display()
    );
    init_git_project(&project, &home, &config);

    let mut holder = ChildGuard::new(
        spawn_bivvy_run(&project, &home, &["run", "--non-interactive", "-w", "gate"]),
        Some(release_file.clone()),
    );
    wait_until(
        Duration::from_secs(10),
        "parallel locked step to start",
        || started_file.exists(),
    );

    let competing = isolated_bivvy_cmd(&project, &home)
        .args(["run", "--json", "-w", "gate"])
        .output()
        .unwrap();

    assert_eq!(
        competing.status.code(),
        Some(6),
        "parallel run blocked by worktree lock must exit 6, stderr: {}",
        String::from_utf8_lossy(&competing.stderr)
    );
    assert_empty_stderr(&competing);

    let json = parse_json_stdout(&competing);
    assert_eq!(json["status"], "blocked");
    assert_eq!(json["exit_code"], 6);
    assert_eq!(json["blocked_steps"], 1);
    assert_eq!(json["skipped_steps"], 1);
    assert_eq!(json["failed_steps"], 0);

    let locked = step_by_name(&json, "locked_step");
    assert_eq!(locked["status"], "blocked");
    assert_eq!(locked["decision"], "blocked");
    assert_eq!(locked["ran"], false);
    assert_eq!(locked["block_reason"], "run_locked");

    let unreached = step_by_name(&json, "after_locked");
    assert_eq!(unreached["status"], "pending");
    assert_eq!(unreached["decision"], "skipped");
    assert_eq!(unreached["ran"], false);
    assert_eq!(unreached["skip_reason"], "not_reached");

    fs::write(&release_file, "done").unwrap();
    let holder_status = holder.wait_mut();
    assert!(holder_status.success(), "holder run should finish cleanly");
}
