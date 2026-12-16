//! End-to-end CLI and PTY tests for parallel workflow execution.

#![cfg(unix)]

use std::fs;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use assert_cmd::cargo::cargo_bin;
use expectrl::{Session, WaitStatus};
use tempfile::TempDir;

use crate::support::{bivvy_cmd, init_git_project, parse_json_stdout};

fn barrier_cmd(mine: &Path, peer: &Path, label: &str) -> String {
    format!(
        "touch '{mine}'; i=0; while [ ! -f '{peer}' ]; do i=$((i + 1)); if [ $i -ge 250 ]; then exit 1; fi; sleep 0.02; done; echo '{label} output line'",
        mine = mine.display(),
        peer = peer.display(),
        label = label
    )
}

fn read_available(fd: i32, accumulated: &mut Vec<u8>) {
    let mut buf = [0u8; 4096];
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return;
        }
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        loop {
            let n = libc::read(fd, buf.as_mut_ptr() as *mut _, buf.len());
            if n <= 0 {
                break;
            }
            accumulated.extend_from_slice(&buf[..n as usize]);
        }
        libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
    }
}

fn drain_pty_until_done(session: &Session, timeout: Duration) -> Vec<u8> {
    let fd = session.get_stream().as_raw_fd();
    let start = Instant::now();
    let mut accumulated = Vec::new();

    loop {
        if start.elapsed() > timeout {
            break;
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 150) };
        if ready > 0 && (pfd.revents & libc::POLLIN) != 0 {
            read_available(fd, &mut accumulated);
        }
        if (pfd.revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
            read_available(fd, &mut accumulated);
            break;
        }
        let view = String::from_utf8_lossy(&accumulated);
        if view.contains("bivvy status") {
            std::thread::sleep(Duration::from_millis(120));
            read_available(fd, &mut accumulated);
            break;
        }
    }

    accumulated
}

#[test]
fn non_interactive_parallel_attributes_output_and_summarizes_all_steps() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let a_started = temp.path().join("a.started");
    let b_started = temp.path().join("b.started");

    let config = format!(
        r#"
app_name: parallel-demo
settings:
  parallel: true
  max_parallel: 2
steps:
  alpha:
    command: "{a_cmd}"
    rerun_window: "0"
  beta:
    command: "{b_cmd}"
    rerun_window: "0"
workflows:
  default:
    steps: [alpha, beta]
"#,
        a_cmd = barrier_cmd(&a_started, &b_started, "alpha"),
        b_cmd = barrier_cmd(&b_started, &a_started, "beta"),
    );
    init_git_project(&project, &home, &config);

    let output = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive", "--verbose"])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit 0\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("[alpha] alpha output line"),
        "expected step-attributed output for alpha:\n{stdout}"
    );
    assert!(
        stdout.contains("[beta] beta output line"),
        "expected step-attributed output for beta:\n{stdout}"
    );
    assert!(
        stdout.contains("Summary") && stdout.contains("alpha") && stdout.contains("beta"),
        "expected summary listing both steps:\n{stdout}"
    );
}

#[test]
fn non_interactive_parallel_enforces_max_parallel_and_join_order() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let probe_dir = temp.path().join("probe");
    fs::create_dir_all(&probe_dir).unwrap();
    let probe_script = probe_dir.join("probe.sh");
    let join_marker = temp.path().join("join.ran");

    let script_body = format!(
        "#!/bin/sh\n\
         LOCK='{d}/lock'\n\
         ACTIVE='{d}/active'\n\
         MAX='{d}/max'\n\
         DONE='{d}/done'\n\
         while ! mkdir \"$LOCK\" 2>/dev/null; do sleep 0.005; done\n\
         cur=$(cat \"$ACTIVE\" 2>/dev/null || echo 0)\n\
         cur=$((cur + 1))\n\
         echo \"$cur\" > \"$ACTIVE\"\n\
         mx=$(cat \"$MAX\" 2>/dev/null || echo 0)\n\
         if [ \"$cur\" -gt \"$mx\" ]; then echo \"$cur\" > \"$MAX\"; fi\n\
         rmdir \"$LOCK\"\n\
         i=0\n\
         while [ \"$(cat \"$MAX\" 2>/dev/null || echo 0)\" -lt 2 ] && [ $i -lt 150 ]; do i=$((i + 1)); sleep 0.02; done\n\
         sleep 0.05\n\
         while ! mkdir \"$LOCK\" 2>/dev/null; do sleep 0.005; done\n\
         cur=$(cat \"$ACTIVE\" 2>/dev/null || echo 1)\n\
         cur=$((cur - 1))\n\
         echo \"$cur\" > \"$ACTIVE\"\n\
         echo ok >> \"$DONE\"\n\
         rmdir \"$LOCK\"\n",
        d = probe_dir.display()
    );
    fs::write(&probe_script, script_body).unwrap();

    let config = format!(
        r#"
app_name: parallel-cap
settings:
  parallel: true
  max_parallel: 2
steps:
  w1:
    command: "sh '{script}'"
    rerun_window: "0"
  w2:
    command: "sh '{script}'"
    rerun_window: "0"
  w3:
    command: "sh '{script}'"
    rerun_window: "0"
  w4:
    command: "sh '{script}'"
    rerun_window: "0"
  join:
    command: "test $(wc -l < '{d}/done') -eq 4 && touch '{join}'"
    depends_on: [w1, w2, w3, w4]
    rerun_window: "0"
workflows:
  default:
    steps: [w1, w2, w3, w4, join]
"#,
        script = probe_script.display(),
        d = probe_dir.display(),
        join = join_marker.display(),
    );
    init_git_project(&project, &home, &config);

    let output = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit 0\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(join_marker.exists(), "join step must run after w1..w4");
    let peak: usize = fs::read_to_string(probe_dir.join("max"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(peak, 2, "expected max concurrency of 2, observed {peak}");
}

#[test]
fn non_interactive_parallel_isolates_failure_and_precondition_and_records_last() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let healthy_marker = temp.path().join("healthy.ran");
    let blocked_fail_marker = temp.path().join("blocked_fail.ran");
    let blocked_pre_marker = temp.path().join("blocked_pre.ran");

    let config = format!(
        r#"
app_name: parallel-fail
settings:
  parallel: true
  max_parallel: 4
steps:
  broken:
    command: "echo failure-detail >&2; exit 1"
    rerun_window: "0"
  blocked_by_broken:
    command: "touch '{bf}'"
    depends_on: [broken]
    rerun_window: "0"
  guarded:
    command: "exit 0"
    precondition:
      type: presence
      target: "missing/file.txt"
    rerun_window: "0"
  blocked_by_guarded:
    command: "touch '{bp}'"
    depends_on: [guarded]
    rerun_window: "0"
  healthy:
    command: "touch '{ok}'"
    rerun_window: "0"
workflows:
  default:
    steps: [broken, blocked_by_broken, guarded, blocked_by_guarded, healthy]
"#,
        bf = blocked_fail_marker.display(),
        bp = blocked_pre_marker.display(),
        ok = healthy_marker.display(),
    );
    init_git_project(&project, &home, &config);

    let output = bivvy_cmd(&project, &home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "expected exit 1\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(healthy_marker.exists(), "independent step must still run");
    assert!(
        !blocked_fail_marker.exists(),
        "dependent of failed step must not run"
    );
    assert!(
        !blocked_pre_marker.exists(),
        "dependent of failed precondition must not run"
    );
    assert!(
        stderr.contains("[broken]"),
        "expected failure attributed to broken:\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("Summary") && stdout.contains("healthy") && stdout.contains("broken"),
        "expected summary with step results:\nstdout:\n{stdout}"
    );

    let last_out = bivvy_cmd(&project, &home)
        .args(["last", "--json"])
        .output()
        .unwrap();
    assert_eq!(last_out.status.code(), Some(0));
    let json = parse_json_stdout(&last_out);
    let steps = json["steps"].as_array().unwrap();
    let outcome_of = |name: &str| {
        steps
            .iter()
            .find(|s| s["name"].as_str() == Some(name))
            .and_then(|s| s["outcome"].as_str())
    };
    assert_eq!(outcome_of("broken"), Some("failed"));
    assert_eq!(outcome_of("blocked_by_broken"), Some("blocked"));
    assert_eq!(outcome_of("guarded"), Some("blocked"));
    assert_eq!(outcome_of("blocked_by_guarded"), Some("blocked"));
    assert_eq!(outcome_of("healthy"), Some("completed"));
}

#[test]
fn interactive_pty_parallel_runs_concurrently_and_renders_clean_summary() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    let a_started = temp.path().join("pty_a.started");
    let b_started = temp.path().join("pty_b.started");
    let final_marker = temp.path().join("pty_final.ran");

    let config = format!(
        r#"
app_name: ParallelPty
settings:
  parallel: true
  max_parallel: 2
steps:
  alpha:
    command: "{a_cmd}"
    rerun_window: "0"
  beta:
    command: "{b_cmd}"
    rerun_window: "0"
  final_step:
    command: "touch '{fin}'"
    depends_on: [alpha, beta]
    rerun_window: "0"
workflows:
  default:
    steps: [alpha, beta, final_step]
"#,
        a_cmd = barrier_cmd(&a_started, &b_started, "alpha"),
        b_cmd = barrier_cmd(&b_started, &a_started, "beta"),
        fin = final_marker.display(),
    );
    init_git_project(&project, &home, &config);

    let bin = cargo_bin("bivvy");
    let mut cmd = Command::new(bin);
    cmd.args(["run"]);
    cmd.current_dir(&project);
    cmd.env("HOME", &home);
    cmd.env("XDG_CONFIG_HOME", home.join(".config"));
    cmd.env("XDG_DATA_HOME", home.join(".local/share"));
    cmd.env("XDG_CACHE_HOME", home.join(".cache"));
    cmd.env("XDG_STATE_HOME", home.join(".local/state"));
    cmd.env("BIVVY_NO_UPDATE_CHECK", "1");
    cmd.env("TERM", "xterm-256color");
    for ci_var in [
        "CI",
        "GITHUB_ACTIONS",
        "GITLAB_CI",
        "CIRCLECI",
        "JENKINS_URL",
        "TRAVIS",
        "BUILDKITE",
        "TF_BUILD",
        "NO_COLOR",
    ] {
        cmd.env_remove(ci_var);
    }

    let mut session = Session::spawn(cmd).expect("failed to spawn interactive bivvy");
    session.set_expect_timeout(Some(Duration::from_secs(30)));
    let bytes = drain_pty_until_done(&session, Duration::from_secs(30));
    let status = session
        .get_process()
        .wait()
        .expect("failed waiting for interactive bivvy exit");

    let mut parser = vt100::Parser::new(30, 100, 0);
    parser.process(&bytes);
    let screen = parser.screen().contents();

    assert_eq!(
        status,
        WaitStatus::Exited(session.get_process().pid(), 0),
        "expected interactive bivvy run to exit 0\nscreen:\n{screen}"
    );
    assert!(
        final_marker.exists(),
        "final step must run after alpha & beta\nscreen:\n{screen}"
    );
    assert!(
        screen.contains("Summary")
            && screen.contains("alpha")
            && screen.contains("beta")
            && screen.contains("final_step"),
        "expected interactive summary listing every step:\n{screen}"
    );
    assert!(
        !screen.contains("Running `"),
        "expected spinners cleared cleanly with no stale Running lines:\n{screen}"
    );
}
