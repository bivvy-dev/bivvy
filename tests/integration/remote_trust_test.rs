//! Every command asks before it downloads a remote URL.

use std::fs;
use std::path::Path;

use httpmock::prelude::*;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, combined_output, trusted_urls, write_project};

const SHARED_BASE: &str = r#"
steps:
  remote-lint:
    title: "Remote lint"
    command: "git --version"
    check:
      type: change
      target: tracked.txt
workflows:
  default:
    steps: [remote-lint]
  gate:
    steps: [remote-lint]
"#;

const SHARED_TEMPLATE: &str = r#"
name: shared-tool
description: "Shared tool from a template source"
category: shared
step:
  command: "git --version"
"#;

enum RemoteKind {
    Config,
    TemplateSource,
}

impl RemoteKind {
    fn label(&self) -> &'static str {
        match self {
            RemoteKind::Config => "config",
            RemoteKind::TemplateSource => "template source",
        }
    }

    fn path(&self) -> &'static str {
        match self {
            RemoteKind::Config => "/base.yml",
            RemoteKind::TemplateSource => "/templates.yml",
        }
    }

    fn body(&self) -> &'static str {
        match self {
            RemoteKind::Config => SHARED_BASE,
            RemoteKind::TemplateSource => SHARED_TEMPLATE,
        }
    }

    fn project_config(&self, url: &str) -> String {
        match self {
            RemoteKind::Config => format!("app_name: TrustRepo\nextends:\n  - url: \"{url}\"\n"),
            RemoteKind::TemplateSource => format!(
                r#"app_name: TrustRepo
template_sources:
  - url: "{url}"
steps:
  tool:
    template: shared-tool
    rerun_window: "0"
workflows:
  default:
    steps: [tool]
"#
            ),
        }
    }
}

fn write_project_with_tracked_file(project: &Path, config: &str) {
    write_project(project, config);
    fs::write(project.join("tracked.txt"), "initial\n").unwrap();
}

fn assert_command_asks_before_download(kind: RemoteKind, args: &[&str], expected_output: &str) {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path(kind.path());
        then.status(200).header("ETag", "\"v1\"").body(kind.body());
    });
    let url = server.url(kind.path());
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project_with_tracked_file(project.path(), &kind.project_config(&url));

    let refused = bivvy_cmd(project.path(), home.path())
        .args(args)
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();
    let expected_refusal = format!(
        "Untrusted remote {} URL: {url}. Use --trust to auto-approve or run interactively to confirm.",
        kind.label()
    );
    assert!(
        combined_output(&refused).contains(&expected_refusal),
        "{args:?}: expected refusal, got:\n{}",
        combined_output(&refused)
    );
    mock.assert_calls(0);
    assert!(!trusted_urls(home.path()).contains(&url));

    let trusted = bivvy_cmd(project.path(), home.path())
        .arg("--trust")
        .args(args)
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(
        combined_output(&trusted).contains(expected_output),
        "{args:?} --trust: expected {expected_output:?}, got:\n{}",
        combined_output(&trusted)
    );
    assert!(trusted_urls(home.path()).contains(&url));
    let calls_after_trust = mock.calls();
    assert!(
        calls_after_trust >= 1,
        "{args:?}: expected a download after --trust"
    );

    let reused = bivvy_cmd(project.path(), home.path())
        .args(args)
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(
        combined_output(&reused).contains(expected_output),
        "{args:?} after approval: expected {expected_output:?}, got:\n{}",
        combined_output(&reused)
    );
    assert!(mock.calls() > calls_after_trust);
}

#[test]
fn config_merged_asks_before_downloading_extends() {
    assert_command_asks_before_download(RemoteKind::Config, &["config", "--merged"], "remote-lint");
}

#[test]
fn lint_asks_before_downloading_template_sources() {
    assert_command_asks_before_download(RemoteKind::TemplateSource, &["lint"], "(project config)");
}

#[test]
fn lint_all_asks_before_downloading_extends() {
    assert_command_asks_before_download(RemoteKind::Config, &["lint", "--all"], "(project config)");
}

#[test]
fn list_asks_before_downloading_extends() {
    assert_command_asks_before_download(RemoteKind::Config, &["list"], "remote-lint");
}

#[test]
fn status_asks_before_downloading_extends() {
    assert_command_asks_before_download(RemoteKind::Config, &["status"], "remote-lint");
}

#[test]
fn templates_asks_before_downloading_template_sources() {
    assert_command_asks_before_download(RemoteKind::TemplateSource, &["templates"], "shared-tool");
}

#[test]
fn add_asks_before_downloading_template_sources() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/templates.yml");
        then.status(200).body(SHARED_TEMPLATE);
    });
    let url = server.url("/templates.yml");
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!(
            "app_name: TrustRepo\ntemplate_sources:\n  - url: \"{url}\"\nsteps:\n  hello:\n    command: git status\nworkflows:\n  default:\n    steps: [hello]\n"
        ),
    );

    let refused = bivvy_cmd(project.path(), home.path())
        .args(["add", "shared-tool"])
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();
    assert!(combined_output(&refused).contains(&format!(
        "Untrusted remote template source URL: {url}. Use --trust to auto-approve or run interactively to confirm."
    )));
    mock.assert_calls(0);

    bivvy_cmd(project.path(), home.path())
        .args(["--trust", "add", "shared-tool"])
        .assert()
        .success();
    assert!(trusted_urls(home.path()).contains(&url));

    bivvy_cmd(project.path(), home.path())
        .args(["add", "shared-tool", "--as", "second-tool"])
        .assert()
        .success();

    let written = fs::read_to_string(project.path().join(".bivvy/config.yml")).unwrap();
    assert!(
        written.contains("  shared-tool:\n    template: shared-tool\n"),
        "got:\n{written}"
    );
    assert!(
        written.contains("  second-tool:\n    template: shared-tool\n"),
        "got:\n{written}"
    );
    mock.assert_calls(2);
}

#[test]
fn snapshot_workflow_asks_before_downloading_extends() {
    assert_command_asks_before_download(
        RemoteKind::Config,
        &["snapshot", "baseline", "--workflow", "gate"],
        "Captured snapshot 'baseline'",
    );
}

#[test]
fn run_asks_before_downloading_template_sources() {
    assert_command_asks_before_download(
        RemoteKind::TemplateSource,
        &["run", "--non-interactive"],
        "git version",
    );
}

#[test]
fn run_outside_a_terminal_refuses_unapproved_extends_without_asking() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path(RemoteKind::Config.path());
        then.status(200).body(RemoteKind::Config.body());
    });
    let url = server.url(RemoteKind::Config.path());
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project_with_tracked_file(project.path(), &RemoteKind::Config.project_config(&url));

    let output = bivvy_cmd(project.path(), home.path())
        .arg("run")
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();

    let combined = combined_output(&output);
    assert!(
        combined.contains(&format!(
            "Untrusted remote config URL: {url}. Use --trust to auto-approve or run interactively to confirm."
        )),
        "got:\n{combined}"
    );
    assert!(!combined.contains("rejected by user"), "got:\n{combined}");
    mock.assert_calls(0);
    assert!(!trusted_urls(home.path()).contains(&url));
}

#[test]
fn run_json_reports_untrusted_template_source_as_config_error() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET).path("/templates.yml");
        then.status(200).body(SHARED_TEMPLATE);
    });
    let url = server.url("/templates.yml");
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &RemoteKind::TemplateSource.project_config(&url),
    );

    let output = bivvy_cmd(project.path(), home.path())
        .args(["run", "--json"])
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();

    let report: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&output.stderr).trim()).unwrap();
    assert_eq!(report["error"], true);
    assert_eq!(report["code"], 2);
    assert_eq!(report["kind"], "config");
    assert_eq!(
        report["message"],
        format!("Untrusted remote template source URL: {url}. Use --trust to auto-approve or run interactively to confirm.")
    );
    mock.assert_calls(0);
}
