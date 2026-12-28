//! Remote URL prompts in a real terminal.
#![cfg(unix)]

use std::path::Path;
use std::process::Command as StdCommand;
use std::time::Duration;

use expectrl::{Eof, Session, WaitStatus};
use httpmock::prelude::*;
use tempfile::TempDir;

use crate::support::{isolate_bivvy_environment, trusted_urls, write_project};

const SHARED_TEMPLATE: &str = r#"
name: shared-tool
description: "Shared tool from a template source"
category: shared
step:
  command: "git --version"
"#;

const SHARED_BASE: &str = r#"
steps:
  remote-lint:
    command: "git --version"
workflows:
  default:
    steps: [remote-lint]
"#;

fn spawn_in_terminal(project: &Path, home: &Path, args: &[&str]) -> Session {
    spawn_in_terminal_with_env(project, home, args, &[])
}

fn spawn_in_terminal_with_env(
    project: &Path,
    home: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Session {
    let mut cmd = StdCommand::new(assert_cmd::cargo::cargo_bin("bivvy"));
    cmd.args(args).current_dir(project);
    isolate_bivvy_environment(&mut cmd, home);
    cmd.envs(env.iter().copied());
    let mut session = Session::spawn(cmd).expect("spawn bivvy in a terminal");
    session.set_expect_timeout(Some(Duration::from_secs(20)));
    session
}

fn finish(session: &mut Session) -> (String, WaitStatus) {
    let rest = session
        .expect(Eof)
        .expect("bivvy must exit before the timeout");
    let text = String::from_utf8_lossy(rest.as_bytes()).to_string();
    let status = session.get_process().wait().expect("wait for bivvy");
    (text, status)
}

fn template_source_project(server: &MockServer) -> (TempDir, String) {
    let project = TempDir::new().unwrap();
    let url = server.url("/templates.yml");
    write_project(
        project.path(),
        &format!("app_name: Prompted\ntemplate_sources:\n  - url: \"{url}\"\n"),
    );
    (project, url)
}

fn extends_project(server: &MockServer) -> (TempDir, String) {
    let project = TempDir::new().unwrap();
    let url = server.url("/base.yml");
    write_project(
        project.path(),
        &format!("app_name: Prompted\nextends:\n  - url: \"{url}\"\n"),
    );
    (project, url)
}

#[test]
fn templates_prompt_yes_lists_remote_template_and_saves_url() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/templates.yml");
        then.status(200).body(SHARED_TEMPLATE);
    });
    let (project, url) = template_source_project(&server);
    let home = TempDir::new().unwrap();

    let mut session = spawn_in_terminal(project.path(), home.path(), &["templates"]);
    session
        .expect(format!("Trust remote template source from {url}?").as_str())
        .expect("trust prompt for the template source");
    mock.assert_calls(0);
    session.send("y").unwrap();
    let (text, status) = finish(&mut session);

    assert!(text.contains("shared-tool"), "got:\n{text}");
    assert_eq!(status, WaitStatus::Exited(session.get_process().pid(), 0));
    assert!(trusted_urls(home.path()).contains(&url));
    mock.assert_calls(1);
}

#[test]
fn templates_prompt_no_refuses_with_exit_2() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/templates.yml");
        then.status(200).body(SHARED_TEMPLATE);
    });
    let (project, url) = template_source_project(&server);
    let home = TempDir::new().unwrap();

    let mut session = spawn_in_terminal(project.path(), home.path(), &["templates"]);
    session
        .expect(format!("Trust remote template source from {url}?").as_str())
        .expect("trust prompt for the template source");
    session.send("n").unwrap();
    let (text, status) = finish(&mut session);

    assert!(
        text.contains(&format!(
            "Untrusted remote template source URL rejected by user: {url}"
        )),
        "got:\n{text}"
    );
    assert_eq!(status, WaitStatus::Exited(session.get_process().pid(), 2));
    assert!(!trusted_urls(home.path()).contains(&url));
    mock.assert_calls(0);
}

#[test]
fn status_prompt_yes_downloads_extends_and_saves_url() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/base.yml");
        then.status(200).body(SHARED_BASE);
    });
    let (project, url) = extends_project(&server);
    let home = TempDir::new().unwrap();

    let mut session = spawn_in_terminal(project.path(), home.path(), &["status"]);
    session
        .expect(format!("Trust remote config from {url}?").as_str())
        .expect("trust prompt for the extends URL");
    session.send("y").unwrap();
    let (text, status) = finish(&mut session);

    assert!(text.contains("remote-lint"), "got:\n{text}");
    assert_eq!(status, WaitStatus::Exited(session.get_process().pid(), 0));
    assert!(trusted_urls(home.path()).contains(&url));
    assert!(mock.calls() >= 1);
}

#[test]
fn list_prompt_no_exits_2() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/base.yml");
        then.status(200).body(SHARED_BASE);
    });
    let (project, url) = extends_project(&server);
    let home = TempDir::new().unwrap();

    let mut session = spawn_in_terminal(project.path(), home.path(), &["list"]);
    session
        .expect(format!("Trust remote config from {url}?").as_str())
        .expect("trust prompt for the extends URL");
    session.send("n").unwrap();
    let (text, status) = finish(&mut session);

    assert!(
        text.contains(&format!(
            "Untrusted remote config URL rejected by user: {url}"
        )),
        "got:\n{text}"
    );
    assert_eq!(status, WaitStatus::Exited(session.get_process().pid(), 2));
    mock.assert_calls(0);
}

#[test]
fn environment_variable_cannot_trust_a_url() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/base.yml");
        then.status(200).body(SHARED_BASE);
    });
    let (project, url) = extends_project(&server);
    let home = TempDir::new().unwrap();
    let variable = format!("TRUST_URL_{}", url.to_uppercase());

    let mut session = spawn_in_terminal_with_env(
        project.path(),
        home.path(),
        &["list"],
        &[(variable.as_str(), "yes")],
    );
    let (text, status) = finish(&mut session);

    assert!(
        text.contains(&format!(
            "Untrusted remote config URL rejected by user: {url}"
        )),
        "got:\n{text}"
    );
    assert_eq!(status, WaitStatus::Exited(session.get_process().pid(), 2));
    mock.assert_calls(0);
    assert!(!trusted_urls(home.path()).contains(&url));
}

#[test]
fn config_merged_json_never_prompts_in_terminal() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/base.yml");
        then.status(200).body(SHARED_BASE);
    });
    let (project, url) = extends_project(&server);
    let home = TempDir::new().unwrap();

    let mut session = spawn_in_terminal(
        project.path(),
        home.path(),
        &["config", "--merged", "--json"],
    );
    let (text, status) = finish(&mut session);

    assert!(!text.contains("Trust remote config from"), "got:\n{text}");
    assert!(
        text.contains(&format!(
            "Untrusted remote config URL: {url}. Use --trust to auto-approve or run interactively to confirm."
        )),
        "got:\n{text}"
    );
    assert_eq!(status, WaitStatus::Exited(session.get_process().pid(), 2));
    mock.assert_calls(0);
}

fn assert_run_in_terminal_refuses_unapproved_extends_without_asking(
    args: &[&str],
    env: &[(&str, &str)],
) {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/base.yml");
        then.status(200).body(SHARED_BASE);
    });
    let (project, url) = extends_project(&server);
    let home = TempDir::new().unwrap();

    let mut session = spawn_in_terminal_with_env(project.path(), home.path(), args, env);
    let (text, status) = finish(&mut session);

    assert!(
        !text.contains("Trust remote config from"),
        "{args:?}: got:\n{text}"
    );
    assert!(
        text.contains(&format!(
            "Untrusted remote config URL: {url}. Use --trust to auto-approve or run interactively to confirm."
        )),
        "{args:?}: got:\n{text}"
    );
    assert_eq!(status, WaitStatus::Exited(session.get_process().pid(), 2));
    mock.assert_calls(0);
    assert!(!trusted_urls(home.path()).contains(&url));
}

#[test]
fn run_in_detected_ci_refuses_unapproved_extends_in_terminal_without_asking() {
    assert_run_in_terminal_refuses_unapproved_extends_without_asking(&["run"], &[("CI", "true")]);
}

#[test]
fn run_non_interactive_refuses_unapproved_extends_in_terminal_without_asking() {
    assert_run_in_terminal_refuses_unapproved_extends_without_asking(
        &["run", "--non-interactive"],
        &[],
    );
}

#[test]
fn lint_json_never_prompts_for_template_source_in_terminal() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/templates.yml");
        then.status(200).body(SHARED_TEMPLATE);
    });
    let (project, url) = template_source_project(&server);
    let home = TempDir::new().unwrap();

    let mut session = spawn_in_terminal(project.path(), home.path(), &["lint", "--format", "json"]);
    let (text, status) = finish(&mut session);

    assert!(
        !text.contains("Trust remote template source from"),
        "got:\n{text}"
    );
    assert!(
        text.contains(&format!(
            "Untrusted remote template source URL: {url}. Use --trust to auto-approve or run interactively to confirm."
        )),
        "got:\n{text}"
    );
    assert_eq!(status, WaitStatus::Exited(session.get_process().pid(), 2));
    mock.assert_calls(0);
    assert!(!trusted_urls(home.path()).contains(&url));
}
