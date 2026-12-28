//! Shared helpers for integration tests.

use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;
#[cfg(unix)]
use std::process::{Child, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant};

use assert_cmd::Command;

const AMBIENT_ENV_DETECT_VARS: &[&str] = &[
    "CI",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "CIRCLECI",
    "JENKINS_URL",
    "BUILDKITE",
    "TRAVIS",
    "TF_BUILD",
    "CODESPACES",
    "GITPOD_WORKSPACE_ID",
    "DOCKER_CONTAINER",
];

const PROXY_ENV_VARS: &[&str] = &[
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
];

pub fn isolate_bivvy_environment(cmd: &mut StdCommand, home: &Path) {
    cmd.env("HOME", home)
        .env("NO_COLOR", "1")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("CLICOLOR")
        .env("BIVVY_NO_UPDATE_CHECK", "1")
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_STATE_HOME", home.join(".local/state"));
    for var in AMBIENT_ENV_DETECT_VARS.iter().chain(PROXY_ENV_VARS) {
        cmd.env_remove(var);
    }
}

pub fn bivvy_cmd(project: &Path, home: &Path) -> Command {
    let mut cmd = StdCommand::new(assert_cmd::cargo::cargo_bin("bivvy"));
    cmd.current_dir(project);
    isolate_bivvy_environment(&mut cmd, home);
    Command::from_std(cmd)
}

#[cfg(unix)]
pub fn spawn_bivvy_run(project: &Path, home: &Path, args: &[&str]) -> Child {
    spawn_bivvy_run_with_env(project, home, args, &[])
}

#[cfg(unix)]
pub fn spawn_bivvy_run_with_env(
    project: &Path,
    home: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Child {
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let mut cmd = StdCommand::new(bin);
    cmd.args(args)
        .current_dir(project)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    isolate_bivvy_environment(&mut cmd, home);
    cmd.envs(env.iter().copied());
    cmd.spawn().expect("failed to spawn bivvy")
}

pub fn write_project(project: &Path, config: &str) {
    let bivvy_dir = project.join(".bivvy");
    fs::create_dir_all(&bivvy_dir).unwrap();
    fs::write(bivvy_dir.join("config.yml"), config).unwrap();
}

pub fn combined_output(output: &std::process::Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

pub fn trusted_urls(home: &Path) -> String {
    fs::read_to_string(home.join(".bivvy").join("trusted_urls.yml")).unwrap_or_default()
}

pub fn run_git(dir: &Path, home: &Path, args: &[&str]) -> String {
    let output = StdCommand::new("git")
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git failed to execute");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub fn init_git_project(project: &Path, home: &Path, config: &str) {
    run_git(project, home, &["init", "--initial-branch=main"]);
    run_git(project, home, &["config", "user.email", "test@example.com"]);
    run_git(project, home, &["config", "user.name", "Test"]);
    run_git(project, home, &["config", "commit.gpgsign", "false"]);
    let bivvy_dir = project.join(".bivvy");
    fs::create_dir_all(&bivvy_dir).unwrap();
    fs::write(bivvy_dir.join("config.yml"), config).unwrap();
    fs::write(project.join("tracked.txt"), "initial\n").unwrap();
    run_git(project, home, &["add", "."]);
    run_git(project, home, &["commit", "-m", "Initial commit"]);
}

#[cfg(unix)]
pub fn wait_until(timeout: Duration, description: &str, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out after {:?} waiting for {}", timeout, description);
}

pub fn parse_json_stdout(output: &std::process::Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!(
            "expected valid JSON on stdout ({err}):\nstdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

pub fn serve_once(path: &str, body: &str, etag: &str) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        etag,
        body
    );
    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    return;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return,
            }
        }
    });
    (format!("http://127.0.0.1:{port}{path}"), handle)
}
