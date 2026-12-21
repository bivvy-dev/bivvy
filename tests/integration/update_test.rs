//! Integration tests for `bivvy update` and background auto-update.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::time::Duration;

use assert_cmd::Command;
use bivvy::updates::VERSION;
use httpmock::prelude::*;
use tempfile::TempDir;

use crate::support::{combined_output, isolate_bivvy_environment};

const HOMEBREW_FORMULA_URL: &str =
    "https://raw.githubusercontent.com/bivvy-dev/bivvy/main/dist/homebrew/bivvy.rb";

fn update_cmd(binary: &Path, workdir: &Path, home: &Path) -> Command {
    let mut cmd = StdCommand::new(binary);
    cmd.current_dir(workdir);
    isolate_bivvy_environment(&mut cmd, home);
    cmd.env_remove("BIVVY_NO_UPDATE_CHECK")
        .env_remove("BIVVY_INSTALL_DIR")
        .env_remove("BIVVY_INSTALL_SCRIPT_URL")
        .env_remove("BIVVY_UPDATE_URL")
        .env_remove("BIVVY_UPDATE_FALLBACK_URL")
        .env_remove("BIVVY_UPDATE_TIMEOUT_MS")
        .env_remove("CARGO_HOME")
        .env_remove("HOMEBREW_PREFIX")
        .env_remove("HOMEBREW_CELLAR")
        .env_remove("GEM_HOME")
        .env_remove("GEM_PATH");
    Command::from_std(cmd)
}

fn bivvy_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bivvy"))
}

fn place_bivvy_binary(dest: &Path) {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let src = bivvy_binary_path();
    if fs::hard_link(&src, dest).is_err() {
        fs::copy(&src, dest).unwrap();
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

#[cfg(unix)]
fn create_recording_shim(bin_dir: &Path, name: &str, record_file: &Path) {
    fs::create_dir_all(bin_dir).unwrap();
    let shim_path = bin_dir.join(name);
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$0\" > \"{}\"\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\" >> \"{}\"; done\n",
        record_file.display(),
        record_file.display()
    );
    fs::write(&shim_path, script).unwrap();
    make_executable(&shim_path);
}

#[cfg(unix)]
fn create_failing_shim(bin_dir: &Path, name: &str, exit_code: i32) {
    fs::create_dir_all(bin_dir).unwrap();
    let shim_path = bin_dir.join(name);
    fs::write(&shim_path, format!("#!/bin/sh\nexit {exit_code}\n")).unwrap();
    make_executable(&shim_path);
}

#[cfg(unix)]
fn mock_recording_install_script<'a>(
    server: &'a MockServer,
    path: &'a str,
    record_file: &Path,
) -> httpmock::Mock<'a> {
    let script_body = format!(
        "#!/bin/sh\nprintf 'DIR=%s\\nVER=%s\\n' \"$BIVVY_INSTALL_DIR\" \"$BIVVY_VERSION\" > \"{}\"\n",
        record_file.display()
    );
    server.mock(move |when, then| {
        when.method(GET).path(path);
        then.status(200).body(script_body);
    })
}

#[cfg(unix)]
fn assert_recorded_curl_env(record_file: &Path, install_dir: &Path, expected_version: &str) {
    let recorded = fs::read_to_string(record_file).unwrap();
    let canonical_dir = fs::canonicalize(install_dir).unwrap();
    assert!(
        recorded.contains(&format!("DIR={}", canonical_dir.display()))
            || recorded.contains(&format!("DIR={}", install_dir.display())),
        "expected install dir in recorded env, got:\n{recorded}"
    );
    assert!(
        recorded.contains(&format!("VER={expected_version}")),
        "got:\n{recorded}"
    );
}

#[test]
fn update_check_succeeds_on_redirect_when_update_available() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .args(["update", "--check"])
        .assert()
        .success()
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(
        text.contains(&format!("Current version: {}", VERSION)),
        "got:\n{text}"
    );
    assert!(text.contains("Install method: manual"), "got:\n{text}");
    assert!(
        text.contains("Auto-update: not available for manual installs (enabled in config)"),
        "got:\n{text}"
    );
    assert!(
        text.contains(&format!("New version available: {} -> 99.0.0", VERSION)),
        "got:\n{text}"
    );
    assert!(
        text.contains("Release: https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0"),
        "got:\n{text}"
    );
    mock.assert_calls(1);
}

#[test]
fn update_check_reports_already_on_latest_version() {
    let server = MockServer::start();
    let body =
        format!(r#"{{"crate":{{"max_stable_version":"{VERSION}","max_version":"{VERSION}"}}}}"#);
    let mock = server.mock(|when, then| {
        when.method(GET).path("/api/v1/crates/bivvy");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(body);
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/api/v1/crates/bivvy"))
        .args(["update", "--check"])
        .assert()
        .success()
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(
        text.contains("You're on the latest version."),
        "got:\n{text}"
    );
    mock.assert_calls(1);
}

#[test]
fn update_check_falls_back_when_primary_hits_rate_limit_403() {
    let server = MockServer::start();
    let primary = server.mock(|when, then| {
        when.method(GET).path("/github-api");
        then.status(403)
            .header("X-RateLimit-Remaining", "0")
            .body(r#"{"message":"API rate limit exceeded for 203.0.113.10"}"#);
    });
    let fallback = server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/github-api"))
        .env("BIVVY_UPDATE_FALLBACK_URL", server.url("/releases/latest"))
        .args(["update", "--check"])
        .assert()
        .success()
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(
        text.contains(&format!("New version available: {} -> 99.0.0", VERSION)),
        "got:\n{text}"
    );
    primary.assert_calls(1);
    fallback.assert_calls(1);
}

#[test]
fn update_check_reports_rate_limit_403_actionably_without_tag_name_error() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/rate-limited");
        then.status(403)
            .header("X-RateLimit-Remaining", "0")
            .body(r#"{"message":"API rate limit exceeded for 203.0.113.10"}"#);
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/rate-limited"))
        .args(["update", "--check"])
        .assert()
        .failure()
        .code(1)
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(
        text.contains("Failed to check for updates:"),
        "got:\n{text}"
    );
    assert!(text.contains("Rate limit exceeded"), "got:\n{text}");
    assert!(!text.contains("No tag_name in response"), "got:\n{text}");
    mock.assert_calls(1);
}

#[test]
fn update_check_reports_5xx_error_actionably() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/server-error");
        then.status(503).body("Service Unavailable");
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/server-error"))
        .args(["update", "--check"])
        .assert()
        .failure()
        .code(1)
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(
        text.contains("Failed to check for updates:"),
        "got:\n{text}"
    );
    assert!(text.contains("HTTP 503"), "got:\n{text}");
    assert!(!text.contains("No tag_name in response"), "got:\n{text}");
    mock.assert_calls(1);
}

#[test]
fn update_check_reports_invalid_json_actionably() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/bad-json");
        then.status(200)
            .header("Content-Type", "application/json")
            .body("{not valid json");
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/bad-json"))
        .args(["update", "--check"])
        .assert()
        .failure()
        .code(1)
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(
        text.contains("Failed to check for updates:"),
        "got:\n{text}"
    );
    assert!(text.contains("Received invalid JSON"), "got:\n{text}");
    assert!(!text.contains("No tag_name in response"), "got:\n{text}");
    mock.assert_calls(1);
}

#[test]
fn update_check_reports_network_timeout_actionably() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/slow");
        then.status(200)
            .delay(Duration::from_millis(600))
            .body(r#"{"tag_name":"99.0.0"}"#);
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/slow"))
        .env("BIVVY_UPDATE_TIMEOUT_MS", "150")
        .args(["update", "--check"])
        .assert()
        .failure()
        .code(1)
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(
        text.contains("Failed to check for updates:"),
        "got:\n{text}"
    );
    assert!(text.contains("timed out"), "got:\n{text}");
    mock.assert_calls(1);
}

#[test]
fn update_manual_install_prints_exact_manual_command() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let manual_bin = project.path().join("custom-bin").join("bivvy");
    place_bivvy_binary(&manual_bin);

    let output = update_cmd(&manual_bin, project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .arg("update")
        .assert()
        .success()
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(text.contains("Install method: manual"), "got:\n{text}");
    assert!(
        text.contains("Automatic updates are not supported for manual installs."),
        "got:\n{text}"
    );
    assert!(text.contains("To update manually, run:"), "got:\n{text}");
    assert!(
        text.contains("curl -fsSL https://bivvy.dev/install | sh"),
        "got:\n{text}"
    );
}

#[test]
#[cfg(unix)]
fn update_executes_curl_installer_into_same_directory() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let install_dir = home.path().join(".local").join("bin");
    let curl_bin = install_dir.join("bivvy");
    place_bivvy_binary(&curl_bin);

    let record_file = project.path().join("curl-env.txt");
    let script_mock = mock_recording_install_script(&server, "/install", &record_file);

    let output = update_cmd(&curl_bin, project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .env("BIVVY_INSTALL_SCRIPT_URL", server.url("/install"))
        .arg("update")
        .assert()
        .success()
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(text.contains("Install method: curl"), "got:\n{text}");
    assert!(text.contains("Auto-update: enabled"), "got:\n{text}");
    assert!(text.contains("Update complete!"), "got:\n{text}");
    script_mock.assert_calls(1);
    assert_recorded_curl_env(&record_file, &install_dir, "99.0.0");
}

#[test]
#[cfg(unix)]
fn update_executes_homebrew_formula_url_command() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let prefix = project.path().join("homebrew");
    let brew_bivvy = prefix
        .join("Cellar")
        .join("bivvy")
        .join("1.12.0")
        .join("bin")
        .join("bivvy");
    place_bivvy_binary(&brew_bivvy);

    let shim_dir = project.path().join("shims");
    let record_file = project.path().join("brew-args.txt");
    create_recording_shim(&shim_dir, "brew", &record_file);

    let output = update_cmd(&brew_bivvy, project.path(), home.path())
        .env("HOMEBREW_PREFIX", &prefix)
        .env("PATH", &shim_dir)
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .arg("update")
        .assert()
        .success()
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(text.contains("Install method: homebrew"), "got:\n{text}");
    assert!(text.contains("Auto-update: enabled"), "got:\n{text}");
    assert!(text.contains("Update complete!"), "got:\n{text}");

    let recorded = fs::read_to_string(&record_file).unwrap();
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(&lines[1..], &["install", "--force", HOMEBREW_FORMULA_URL]);
}

#[test]
#[cfg(unix)]
fn update_executes_cargo_gem_and_pip_commands() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let cases: [(&str, &str, &str, &[&str]); 3] = [
        (
            "cargo",
            ".cargo/bin/bivvy",
            "cargo",
            &["install", "bivvy", "--force"],
        ),
        (
            "gem",
            ".rbenv/versions/3.3.0/lib/ruby/gems/3.3.0/gems/bivvy-1.12.0/exe/bivvy-bin",
            "gem",
            &["update", "bivvy"],
        ),
        (
            "pip",
            ".venv/lib/python3.11/site-packages/bivvy/bin/bivvy",
            "pip",
            &["install", "--upgrade", "bivvy"],
        ),
    ];

    for (method_name, rel_path, program, expected_args) in cases {
        let project = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let binary = home.path().join(rel_path);
        place_bivvy_binary(&binary);

        let shim_dir = project.path().join("shims");
        let record_file = project.path().join("recorded-args.txt");
        create_recording_shim(&shim_dir, program, &record_file);

        let output = update_cmd(&binary, project.path(), home.path())
            .env("PATH", &shim_dir)
            .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
            .arg("update")
            .assert()
            .success()
            .get_output()
            .clone();

        let text = combined_output(&output);
        assert!(
            text.contains(&format!("Install method: {}", method_name)),
            "method {method_name} got:\n{text}"
        );
        assert!(text.contains("Auto-update: enabled"), "got:\n{text}");
        assert!(text.contains("Update complete!"), "got:\n{text}");

        let recorded = fs::read_to_string(&record_file).unwrap();
        let lines: Vec<&str> = recorded.lines().collect();
        assert_eq!(&lines[1..], expected_args, "method {method_name}");
    }
}

#[test]
#[cfg(unix)]
fn update_executes_venv_python_for_unactivated_pip_venv() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let venv = home.path().join(".venv");
    let binary = venv
        .join("lib")
        .join("python3.11")
        .join("site-packages")
        .join("bivvy")
        .join("bin")
        .join("bivvy");
    place_bivvy_binary(&binary);

    let record_file = project.path().join("venv-python-args.txt");
    create_recording_shim(&venv.join("bin"), "python", &record_file);

    let empty_path = project.path().join("empty-path");
    fs::create_dir_all(&empty_path).unwrap();

    let output = update_cmd(&binary, project.path(), home.path())
        .env("PATH", &empty_path)
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .arg("update")
        .assert()
        .success()
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(text.contains("Install method: pip"), "got:\n{text}");
    assert!(text.contains("Update complete!"), "got:\n{text}");

    let recorded = fs::read_to_string(&record_file).unwrap();
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(&lines[1..], &["-m", "pip", "install", "--upgrade", "bivvy"]);
}

#[test]
#[cfg(unix)]
fn background_auto_update_uses_fixed_version_check_and_install_command() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let cargo_bin = home.path().join(".cargo").join("bin").join("bivvy");
    place_bivvy_binary(&cargo_bin);

    let shim_dir = project.path().join("shims");
    let record_file = project.path().join("bg-cargo-args.txt");
    create_recording_shim(&shim_dir, "cargo", &record_file);

    update_cmd(&cargo_bin, project.path(), home.path())
        .env_remove("BIVVY_NO_UPDATE_CHECK")
        .env("BIVVY_SELF_UPDATE_BG", "1")
        .env("PATH", &shim_dir)
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .assert()
        .success();

    mock.assert_calls(1);
    let recorded = fs::read_to_string(&record_file).unwrap();
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(&lines[1..], &["install", "bivvy", "--force"]);
}

#[test]
fn update_check_reports_connection_refused_actionably() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
        .env(
            "BIVVY_UPDATE_URL",
            format!("http://127.0.0.1:{port}/releases/latest"),
        )
        .args(["update", "--check"])
        .assert()
        .failure()
        .code(1)
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(
        text.contains("Failed to check for updates:"),
        "got:\n{text}"
    );
    assert!(text.contains("Could not reach"), "got:\n{text}");
}

#[test]
#[cfg(unix)]
fn update_status_shows_disabled_config_for_manual_and_curl_installs() {
    let server = MockServer::start();
    let body = format!(r#"{{"crate":{{"max_stable_version":"{VERSION}"}}}}"#);
    server.mock(|when, then| {
        when.method(GET).path("/latest");
        then.status(200).body(body);
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    fs::create_dir_all(home.path().join(".bivvy")).unwrap();
    fs::write(
        home.path().join(".bivvy").join("config.yml"),
        "settings:\n  auto_update: false\n",
    )
    .unwrap();

    let manual_output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/latest"))
        .args(["update", "--check"])
        .assert()
        .success()
        .get_output()
        .clone();
    let manual_text = combined_output(&manual_output);
    assert!(
        manual_text.contains("Auto-update: disabled (not available for manual installs)"),
        "got:\n{manual_text}"
    );

    let curl_bin = home.path().join(".local").join("bin").join("bivvy");
    place_bivvy_binary(&curl_bin);
    let curl_output = update_cmd(&curl_bin, project.path(), home.path())
        .env("BIVVY_UPDATE_URL", server.url("/latest"))
        .args(["update", "--check"])
        .assert()
        .success()
        .get_output()
        .clone();
    let curl_text = combined_output(&curl_output);
    assert!(
        curl_text.contains("Install method: curl"),
        "got:\n{curl_text}"
    );
    assert!(
        curl_text.contains("Auto-update: disabled\n"),
        "got:\n{curl_text}"
    );

    let env_disabled_output = update_cmd(&curl_bin, project.path(), home.path())
        .env("BIVVY_NO_UPDATE_CHECK", "1")
        .env("BIVVY_UPDATE_URL", server.url("/latest"))
        .args(["update", "--check"])
        .assert()
        .success()
        .get_output()
        .clone();
    let env_disabled_text = combined_output(&env_disabled_output);
    assert!(
        env_disabled_text.contains("Auto-update: disabled (BIVVY_NO_UPDATE_CHECK is set)"),
        "got:\n{env_disabled_text}"
    );
}

#[test]
#[cfg(unix)]
fn update_exits_with_code_1_when_installer_fails_or_is_missing() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let cargo_bin = home.path().join(".cargo").join("bin").join("bivvy");
    place_bivvy_binary(&cargo_bin);

    let fail_shim_dir = project.path().join("fail-shims");
    create_failing_shim(&fail_shim_dir, "cargo", 7);

    let fail_output = update_cmd(&cargo_bin, project.path(), home.path())
        .env("PATH", &fail_shim_dir)
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .arg("update")
        .assert()
        .failure()
        .code(1)
        .get_output()
        .clone();
    let fail_text = combined_output(&fail_output);
    assert!(
        fail_text.contains("Update failed (exit code 7)."),
        "got:\n{fail_text}"
    );

    let empty_dir = project.path().join("empty-path");
    fs::create_dir_all(&empty_dir).unwrap();
    let missing_output = update_cmd(&cargo_bin, project.path(), home.path())
        .env("PATH", &empty_dir)
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .arg("update")
        .assert()
        .failure()
        .code(1)
        .get_output()
        .clone();
    let missing_text = combined_output(&missing_output);
    assert!(
        missing_text.contains("Failed to run cargo:"),
        "got:\n{missing_text}"
    );
    assert!(
        missing_text.contains("Run manually: cargo install bivvy --force"),
        "got:\n{missing_text}"
    );
}

#[test]
#[cfg(unix)]
fn background_check_logs_fetch_errors_with_debug_flag() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/broken");
        then.status(503).body("Service Unavailable");
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
        .env_remove("BIVVY_NO_UPDATE_CHECK")
        .env("BIVVY_UPDATE_URL", server.url("/broken"))
        .args(["--debug", "schema"])
        .assert()
        .success()
        .get_output()
        .clone();

    let text = combined_output(&output);
    assert!(
        text.contains("Background update check failed:") && text.contains("HTTP 503"),
        "expected debug log of fetch failure, got:\n{text}"
    );
    mock.assert_calls(1);
}

#[test]
#[cfg(unix)]
fn background_auto_update_works_for_homebrew_and_curl() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let prefix = project.path().join("homebrew");
    let brew_bivvy = prefix
        .join("Cellar")
        .join("bivvy")
        .join("1.12.0")
        .join("bin")
        .join("bivvy");
    place_bivvy_binary(&brew_bivvy);

    let shim_dir = project.path().join("shims");
    let record_file = project.path().join("bg-brew.txt");
    create_recording_shim(&shim_dir, "brew", &record_file);

    update_cmd(&brew_bivvy, project.path(), home.path())
        .env("BIVVY_SELF_UPDATE_BG", "1")
        .env("HOMEBREW_PREFIX", &prefix)
        .env("PATH", &shim_dir)
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .assert()
        .success();

    let recorded = fs::read_to_string(&record_file).unwrap();
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(&lines[1..], &["install", "--force", HOMEBREW_FORMULA_URL]);

    let curl_home = TempDir::new().unwrap();
    let curl_dir = curl_home.path().join(".local").join("bin");
    let curl_bin = curl_dir.join("bivvy");
    place_bivvy_binary(&curl_bin);

    let curl_record = project.path().join("bg-curl.txt");
    let script_mock = mock_recording_install_script(&server, "/bg-install", &curl_record);

    update_cmd(&curl_bin, project.path(), curl_home.path())
        .env("BIVVY_SELF_UPDATE_BG", "1")
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .env("BIVVY_INSTALL_SCRIPT_URL", server.url("/bg-install"))
        .assert()
        .success();

    script_mock.assert_calls(1);
    assert_recorded_curl_env(&curl_record, &curl_dir, "99.0.0");
}

#[test]
#[cfg(unix)]
fn pip_wrapper_redownloads_binary_when_package_version_changes() {
    let temp = TempDir::new().unwrap();
    let repo_pip_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("dist")
        .join("pip");
    let script = r#"
import io, sys, tarfile
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, sys.argv[1])
import bivvy

def make_tar(content: bytes) -> io.BytesIO:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        info = tarfile.TarInfo("bivvy")
        info.size = len(content)
        tf.addfile(info, io.BytesIO(content))
    buf.seek(0)
    return buf

tmp_dir = Path(sys.argv[2])
bivvy.BINARY_DIR = tmp_dir
bivvy.BINARY_PATH = tmp_dir / "bivvy"
bivvy.VERSION_PATH = tmp_dir / ".version"

bivvy.__version__ = "1.12.0"
with patch("urllib.request.urlopen", return_value=make_tar(b"v1")):
    assert bivvy.ensure_binary().read_bytes() == b"v1"
    assert bivvy.VERSION_PATH.read_text(encoding="utf-8") == "1.12.0"

with patch("urllib.request.urlopen", side_effect=AssertionError("unexpected download")):
    assert bivvy.ensure_binary().read_bytes() == b"v1"

bivvy.__version__ = "1.13.0"
with patch("urllib.request.urlopen", return_value=make_tar(b"v2")):
    assert bivvy.ensure_binary().read_bytes() == b"v2"
    assert bivvy.VERSION_PATH.read_text(encoding="utf-8") == "1.13.0"

bivvy.VERSION_PATH.unlink()
with patch("urllib.request.urlopen", return_value=make_tar(b"v3")):
    assert bivvy.ensure_binary().read_bytes() == b"v3"
    assert bivvy.VERSION_PATH.read_text(encoding="utf-8") == "1.13.0"
"#;

    let output = StdCommand::new("python3")
        .arg("-B")
        .arg("-c")
        .arg(script)
        .arg(&repo_pip_dir)
        .arg(temp.path())
        .output()
        .expect("python3 should be available to test pip wrapper");
    assert!(
        output.status.success(),
        "pip wrapper test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[cfg(unix)]
fn env_flag_controls_background_check_notice_and_auto_update() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let cargo_bin = home.path().join(".cargo").join("bin").join("bivvy");
    place_bivvy_binary(&cargo_bin);

    let shim_dir = project.path().join("shims");
    let record_file = project.path().join("cargo-called.txt");
    create_recording_shim(&shim_dir, "cargo", &record_file);

    let disabled_output = update_cmd(&cargo_bin, project.path(), home.path())
        .env("BIVVY_NO_UPDATE_CHECK", "1")
        .env("PATH", &shim_dir)
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .args(["--debug", "schema"])
        .assert()
        .success()
        .get_output()
        .clone();
    let disabled_text = combined_output(&disabled_output);
    assert!(
        !disabled_text.contains("Update available:"),
        "got:\n{disabled_text}"
    );
    mock.assert_calls(0);

    update_cmd(&cargo_bin, project.path(), home.path())
        .env("BIVVY_NO_UPDATE_CHECK", "1")
        .env("BIVVY_SELF_UPDATE_BG", "1")
        .env("PATH", &shim_dir)
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .assert()
        .success();
    mock.assert_calls(0);
    assert!(!record_file.exists());

    for falsy_value in ["0", "false"] {
        let fresh_home = TempDir::new().unwrap();
        let enabled_output = update_cmd(&bivvy_binary_path(), project.path(), fresh_home.path())
            .env("BIVVY_NO_UPDATE_CHECK", falsy_value)
            .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
            .args(["--debug", "schema"])
            .assert()
            .success()
            .get_output()
            .clone();
        let enabled_text = combined_output(&enabled_output);
        assert!(
            enabled_text.contains(&format!("Update available: {} -> 99.0.0", VERSION)),
            "value {falsy_value} got:\n{enabled_text}"
        );
    }
    mock.assert_calls(2);
}

#[test]
#[cfg(unix)]
fn update_command_suppresses_trailing_notice_and_background_spawn() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/releases/latest");
        then.status(302).header(
            "Location",
            "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
        );
    });

    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let cargo_bin = home.path().join(".cargo").join("bin").join("bivvy");
    place_bivvy_binary(&cargo_bin);

    let shim_dir = project.path().join("shims");
    let record_file = project.path().join("bg-cargo-spawned.txt");
    create_recording_shim(&shim_dir, "cargo", &record_file);

    let output = update_cmd(&cargo_bin, project.path(), home.path())
        .env("PATH", &shim_dir)
        .env("BIVVY_UPDATE_URL", server.url("/releases/latest"))
        .args(["update", "--check"])
        .assert()
        .success()
        .get_output()
        .clone();

    std::thread::sleep(Duration::from_millis(200));

    let text = combined_output(&output);
    assert_eq!(
        text.matches("New version available:").count(),
        1,
        "got:\n{text}"
    );
    assert!(!text.contains("Update available:"), "got:\n{text}");
    mock.assert_calls(1);
    assert!(
        !record_file.exists(),
        "background update should not have been spawned after `bivvy update --check`"
    );
}

#[test]
fn update_enable_auto_update_handles_null_system_config() {
    for initial_yaml in ["# Default Bivvy global configuration\n", "~\n", ""] {
        let project = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let config_dir = home.path().join(".bivvy");
        fs::create_dir_all(&config_dir).unwrap();
        let config_path = config_dir.join("config.yml");
        fs::write(&config_path, initial_yaml).unwrap();

        let output = update_cmd(&bivvy_binary_path(), project.path(), home.path())
            .args(["update", "--enable-auto-update"])
            .assert()
            .success()
            .get_output()
            .clone();

        let text = combined_output(&output);
        assert!(
            text.contains("Automatic background updates enabled."),
            "initial {initial_yaml:?} got:\n{text}"
        );

        let updated = fs::read_to_string(&config_path).unwrap();
        let parsed: serde_yaml::Value = serde_yaml::from_str(&updated).unwrap();
        assert_eq!(
            parsed["settings"]["auto_update"].as_bool(),
            Some(true),
            "initial {initial_yaml:?} wrote:\n{updated}"
        );
    }
}
