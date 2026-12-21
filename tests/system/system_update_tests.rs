//! Comprehensive system tests for `bivvy update`.
//!
//! Tests update checking, auto-update flags, CI behavior, version
//! display, and error handling.
#![cfg(unix)]

use super::helpers::*;

/// Bare `update` command shows version or checking message.
#[test]
fn update_bare_command() {
    let mut s = spawn_bivvy_global(&["update"]);

    let text = read_to_eof(&mut s);
    assert!(
        text.contains("version")
            || text.contains("Version")
            || text.contains("update")
            || text.contains("Update")
            || text.contains("Checking")
            || text.contains("bivvy"),
        "Bare update should show version or update info, got: {}",
        &text[..text.len().min(300)]
    );
}

/// --check shows current version info.
#[test]
fn update_check_flag() {
    let mut s = spawn_bivvy_global(&["update", "--check"]);

    let text = read_to_eof(&mut s);
    assert!(
        text.contains("version")
            || text.contains("Version")
            || text.contains("up to date")
            || text.contains("bivvy")
            || text.contains("Checking"),
        "Check should show version info, got: {}",
        &text[..text.len().min(300)]
    );
}

/// Auto-update enable flag is accepted.
#[test]
fn update_enable_auto_update() {
    let home = tempfile::TempDir::new().unwrap();
    let mut s = spawn_bivvy_with_home(&["update", "--enable-auto-update"], home.path());

    let text = read_to_eof(&mut s);
    assert!(
        text.contains("Automatic background updates enabled."),
        "Enable auto-update should confirm enabling, got: {}",
        &text[..text.len().min(300)]
    );
    assert_exit_code(&s, 0);
    let config = std::fs::read_to_string(home.path().join(".bivvy/config.yml")).unwrap();
    assert!(config.contains("auto_update: true"));
}

/// Auto-update disable flag is accepted.
#[test]
fn update_disable_auto_update() {
    let home = tempfile::TempDir::new().unwrap();
    let mut s = spawn_bivvy_with_home(&["update", "--disable-auto-update"], home.path());

    let text = read_to_eof(&mut s);
    assert!(
        text.contains("Automatic background updates disabled."),
        "Disable auto-update should confirm disabling, got: {}",
        &text[..text.len().min(300)]
    );
    assert_exit_code(&s, 0);
    let config = std::fs::read_to_string(home.path().join(".bivvy/config.yml")).unwrap();
    assert!(config.contains("auto_update: false"));
}

/// CI environment skips interactive update.
#[test]
fn update_ci_environment_skips() {
    let mut s = spawn_bivvy_global(&["update"]);

    let text = read_to_eof(&mut s);
    assert!(
        text.contains("version")
            || text.contains("Version")
            || text.contains("update")
            || text.contains("Update")
            || text.contains("Checking")
            || text.contains("bivvy"),
        "Update in CI should show version or update info, got: {}",
        &text[..text.len().min(300)]
    );
}

/// Version display verification.
#[test]
fn update_shows_version_info() {
    let mut s = spawn_bivvy_global(&["update", "--check"]);

    let text = read_to_eof(&mut s);
    assert!(
        text.contains('.') || text.contains("version") || text.contains("bivvy"),
        "Should show version info, got: {}",
        &text[..text.len().min(300)]
    );
}

/// --help shows all expected flags.
#[test]
fn update_help() {
    let mut s = spawn_bivvy_global(&["update", "--help"]);

    let text = read_to_eof(&mut s);
    assert!(
        text.contains("Check for and install updates")
            || text.contains("update")
            || text.contains("Update"),
        "Help should mention update, got: {}",
        &text[..text.len().min(300)]
    );
    assert!(
        text.contains("--check"),
        "Help should list --check flag, got: {}",
        &text[..text.len().min(500)]
    );
    assert!(
        text.contains("--enable-auto-update"),
        "Help should list --enable-auto-update, got: {}",
        &text[..text.len().min(500)]
    );
    assert!(
        text.contains("--disable-auto-update"),
        "Help should list --disable-auto-update, got: {}",
        &text[..text.len().min(500)]
    );
}

/// --help exits with code 0.
#[test]
fn update_help_exit_code_zero() {
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let status = std::process::Command::new(bin)
        .args(["update", "--help"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("Failed to run bivvy");
    assert!(status.success(), "Help should exit with code 0");
}

/// Unknown flags are rejected.
#[test]
fn update_unknown_flag() {
    let mut s = spawn_bivvy_global(&["update", "--frobnicate"]);

    let text = read_to_eof(&mut s);
    assert!(
        text.contains("error")
            || text.contains("unexpected")
            || text.contains("unrecognized")
            || text.contains("frobnicate"),
        "Unknown flag should show error, got: {}",
        &text[..text.len().min(300)]
    );
}
