//! Remote URL settings that Bivvy refuses before downloading anything.

use std::fs;
use std::path::Path;

use httpmock::prelude::*;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, combined_output, trusted_urls, write_project};

fn run_refusal(project: &Path, home: &Path) -> String {
    let output = bivvy_cmd(project, home)
        .args(["run", "--non-interactive", "--trust"])
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();
    combined_output(&output)
}

#[test]
fn lint_json_reports_remote_source_rules() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        r#"
app_name: LintRemote
extends:
  - url: ftp://example.com/base.yml
scripts:
  gate.sh:
    url: http://example.com/gate.sh
    auth:
      type: bearer
      token_env: GITHUB_TOKEN
  "../escape.sh":
    url: https://example.com/escape.sh
template_sources:
  - url: https://example.com/templates.yml
    auth:
      type: bearer
      token_env: ""
steps:
  hello:
    command: git status
workflows:
  default:
    steps: [hello]
"#,
    );

    let output = bivvy_cmd(project.path(), home.path())
        .args(["--trust", "lint", "--format", "json"])
        .assert()
        .failure()
        .code(1)
        .get_output()
        .clone();
    let stdout = String::from_utf8_lossy(&output.stdout);

    for id in [
        "invalid-script",
        "invalid-extends-url",
        "insecure-auth-url",
        "invalid-auth",
    ] {
        assert!(
            stdout.contains(&format!("\"{id}\"")),
            "missing {id} in:\n{stdout}"
        );
    }
    assert!(stdout.contains(
        "Script 'gate.sh': Refusing to send auth headers over insecure HTTP: http://example.com/gate.sh. Use HTTPS instead"
    ));
}

#[test]
fn lint_all_reports_bad_extends_without_downloading() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET);
        then.status(200).body("app_name: Remote\n");
    });
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!(
            "app_name: LintAll\nextends:\n  - url: \"{}\"\n  - url: http://169.254.169.254/latest/meta-data/\nsteps:\n  hello:\n    command: git status\n",
            server.url("/base.yml")
        ),
    );

    let output = bivvy_cmd(project.path(), home.path())
        .args(["--trust", "lint", "--all", "--format", "json"])
        .assert()
        .failure()
        .code(1)
        .get_output()
        .clone();
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(stdout.contains("\"invalid-extends-url\""), "got:\n{stdout}");
    assert!(stdout.contains(
        "Extends URL must not reference cloud metadata addresses: http://169.254.169.254/latest/meta-data/"
    ));
    mock.assert_calls(0);
}

#[test]
fn run_refuses_auth_over_plain_http_before_any_download() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET);
        then.status(200).body("never served");
    });
    let base_url = server.url("/base.yml");
    let script_url = server.url("/gate.sh");
    let templates_url = server.url("/templates.yml");
    let cases = [
        (
            format!("app_name: A\nextends:\n  - url: \"{base_url}\"\n    auth:\n      type: bearer\n      token_env: GITHUB_TOKEN\n"),
            format!("Invalid configuration: Refusing to send auth headers over insecure HTTP: {base_url}. Use HTTPS instead"),
        ),
        (
            format!("app_name: B\nscripts:\n  gate.sh:\n    url: \"{script_url}\"\n    auth:\n      type: bearer\n      token_env: GITHUB_TOKEN\nsteps:\n  hello:\n    command: git status\nworkflows:\n  default:\n    steps: [hello]\n"),
            format!("Invalid configuration: Script 'gate.sh': Refusing to send auth headers over insecure HTTP: {script_url}. Use HTTPS instead"),
        ),
        (
            format!("app_name: C\ntemplate_sources:\n  - url: \"{templates_url}\"\n    auth:\n      type: bearer\n      token_env: GITHUB_TOKEN\nsteps:\n  hello:\n    command: git status\nworkflows:\n  default:\n    steps: [hello]\n"),
            format!("Invalid configuration: Refusing to send auth headers over insecure HTTP: {templates_url}. Use HTTPS instead"),
        ),
    ];

    for (config, expected) in cases {
        let project = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        write_project(project.path(), &config);

        let output = run_refusal(project.path(), home.path());

        assert!(
            output.contains(&expected),
            "expected {expected:?}, got:\n{output}"
        );
    }
    mock.assert_calls(0);
}

#[test]
fn run_with_config_file_refuses_auth_over_plain_http_before_any_download() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET);
        then.status(200).body("never served");
    });
    let base_url = server.url("/base.yml");
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    fs::write(
        project.path().join("custom.yml"),
        format!("app_name: Custom\nextends:\n  - url: \"{base_url}\"\n    auth:\n      type: bearer\n      token_env: GITHUB_TOKEN\n"),
    )
    .unwrap();

    let output = bivvy_cmd(project.path(), home.path())
        .args([
            "run",
            "--config",
            "custom.yml",
            "--non-interactive",
            "--trust",
        ])
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();

    let expected = format!(
        "Invalid configuration: Refusing to send auth headers over insecure HTTP: {base_url}. Use HTTPS instead"
    );
    assert!(
        combined_output(&output).contains(&expected),
        "expected {expected:?}, got:\n{}",
        combined_output(&output)
    );
    mock.assert_calls(0);
}

#[test]
fn run_json_reports_remote_source_problem_as_config_error() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        "app_name: J\nscripts:\n  gate.sh:\n    url: ftp://example.com/gate.sh\nsteps:\n  hello:\n    command: git status\nworkflows:\n  default:\n    steps: [hello]\n",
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
    assert_eq!(report["code"], 2);
    assert_eq!(report["kind"], "config");
    assert_eq!(
        report["message"],
        "Invalid configuration: Script 'gate.sh' URL must be HTTP/HTTPS: ftp://example.com/gate.sh"
    );
}

#[test]
fn run_refuses_invalid_script_from_remote_base_before_script_download() {
    let server = MockServer::start();
    let script_url = server.url("/escape.sh");
    let script_mock = server.mock(|when, then| {
        when.method(GET).path("/escape.sh");
        then.status(200).body("#!/bin/sh\necho SHOULD_NOT_RUN\n");
    });
    let base_mock = server.mock(|when, then| {
        when.method(GET).path("/base.yml");
        then.status(200).body(format!(
            "scripts:\n  \"../escape.sh\":\n    url: \"{script_url}\"\nsteps:\n  hello:\n    command: git status\nworkflows:\n  default:\n    steps: [hello]\n"
        ));
    });
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!(
            "app_name: RemoteBase\nextends:\n  - url: \"{}\"\n",
            server.url("/base.yml")
        ),
    );

    let output = run_refusal(project.path(), home.path());

    assert!(output.contains(
        "Invalid configuration: Script key '../escape.sh' must be a safe relative path without '.' or '..' components"
    ), "got:\n{output}");
    base_mock.assert_calls(1);
    script_mock.assert_calls(0);
}

#[test]
fn run_still_resolves_extends_on_loopback_written_locally() {
    let server = MockServer::start();
    let base_mock = server.mock(|when, then| {
        when.method(GET).path("/base.yml");
        then.status(200).body(
            "steps:\n  hello:\n    command: git --version\n    rerun_window: \"0\"\nworkflows:\n  default:\n    steps: [hello]\n",
        );
    });
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let url = server.url("/base.yml");
    assert!(url.starts_with("http://127.0.0.1:"));
    write_project(
        project.path(),
        &format!("app_name: Loopback\nextends:\n  - url: \"{url}\"\n"),
    );

    let output = bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive", "--trust"])
        .assert()
        .success()
        .get_output()
        .clone();

    assert!(
        combined_output(&output).contains("git version"),
        "got:\n{}",
        combined_output(&output)
    );
    base_mock.assert_calls(1);
}

#[test]
fn run_refuses_cloud_metadata_extends_before_any_request() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        "app_name: Metadata\nextends:\n  - url: http://169.254.169.254/latest/meta-data/\n",
    );

    let output = run_refusal(project.path(), home.path());

    assert!(output.contains(
        "Invalid configuration: Extends URL must not reference cloud metadata addresses: http://169.254.169.254/latest/meta-data/"
    ), "got:\n{output}");
    assert!(!home.path().join(".bivvy").join("trusted_urls.yml").exists());
}

#[test]
fn run_refuses_local_address_named_by_remote_config() {
    let server = MockServer::start();
    let nested_url = server.url("/nested.yml");
    let base_url = server.url("/base.yml");
    let base_mock = server.mock(|when, then| {
        when.method(GET).path("/base.yml");
        then.status(200).body(format!(
            "extends:\n  - url: \"{nested_url}\"\napp_name: Base\n"
        ));
    });
    let nested_mock = server.mock(|when, then| {
        when.method(GET).path("/nested.yml");
        then.status(200).body("app_name: Nested\n");
    });
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!("app_name: Nested\nextends:\n  - url: \"{base_url}\"\n"),
    );

    let output = run_refusal(project.path(), home.path());

    assert!(output.contains(&format!(
        "Invalid configuration: Extends URL {nested_url} from remote config {base_url} must not reference localhost or private network addresses"
    )), "got:\n{output}");
    base_mock.assert_calls(1);
    nested_mock.assert_calls(0);
}

#[test]
fn list_exits_2_for_cloud_metadata_extends() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        "app_name: Metadata\nextends:\n  - url: http://169.254.169.254/latest/meta-data/\n",
    );

    let output = bivvy_cmd(project.path(), home.path())
        .args(["--trust", "list"])
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();

    assert!(combined_output(&output).contains(
        "Invalid configuration: Extends URL must not reference cloud metadata addresses: http://169.254.169.254/latest/meta-data/"
    ), "got:\n{}", combined_output(&output));
}

const DEFAULT_HELLO_WORKFLOW: &str = "workflows:\n  default:\n    steps: [hello]\n";

fn base_mock<'a>(server: &'a MockServer, body: String) -> httpmock::Mock<'a> {
    server.mock(|when, then| {
        when.method(GET).path("/base.yml");
        then.status(200).body(body);
    })
}

fn served_script<'a>(server: &'a MockServer, path: &str) -> httpmock::Mock<'a> {
    server.mock(|when, then| {
        when.method(GET).path(path);
        then.status(200).body("git --version\n");
    })
}

fn served_template<'a>(server: &'a MockServer, path: &str) -> httpmock::Mock<'a> {
    server.mock(|when, then| {
        when.method(GET).path(path);
        then.status(200).body(
            "name: shared-version\ndescription: Shared version check\ncategory: shared\nstep:\n  command: git --version\n",
        );
    })
}

fn run_success_output(project: &Path, home: &Path) -> String {
    let output = bivvy_cmd(project, home)
        .args(["run", "--non-interactive", "--trust"])
        .assert()
        .success()
        .get_output()
        .clone();
    combined_output(&output)
}

#[test]
fn run_refuses_script_on_loopback_named_by_remote_config() {
    let server = MockServer::start();
    let base_url = server.url("/base.yml");
    let script_url = server.url("/gate.sh");
    let script_mock = served_script(&server, "/gate.sh");
    let base = base_mock(
        &server,
        format!("scripts:\n  gate.sh:\n    url: \"{script_url}\"\n"),
    );
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!(
            "app_name: RemoteScript\nextends:\n  - url: \"{base_url}\"\nsteps:\n  hello:\n    command: git --version\n{DEFAULT_HELLO_WORKFLOW}"
        ),
    );

    let output = run_refusal(project.path(), home.path());

    assert!(output.contains(&format!(
        "Invalid configuration: Refusing to connect to 127.0.0.1 for {script_url}: the URL comes from remote config {base_url}, and 127.0.0.1 resolves to the local or private network address 127.0.0.1. Write {script_url} in your own config if you trust it"
    )), "got:\n{output}");
    base.assert_calls(1);
    script_mock.assert_calls(0);
    assert!(!trusted_urls(home.path()).contains(&script_url));
}

#[test]
fn run_refuses_template_source_on_loopback_named_by_remote_config() {
    let server = MockServer::start();
    let base_url = server.url("/base.yml");
    let templates_url = server.url("/templates.yml");
    let templates_mock = served_template(&server, "/templates.yml");
    let base = base_mock(
        &server,
        format!("template_sources:\n  - url: \"{templates_url}\"\n"),
    );
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!(
            "app_name: RemoteTemplates\nextends:\n  - url: \"{base_url}\"\nsteps:\n  hello:\n    command: git --version\n{DEFAULT_HELLO_WORKFLOW}"
        ),
    );

    let output = run_refusal(project.path(), home.path());

    assert!(output.contains(&format!(
        "Invalid configuration: Failed to load remote templates: Refusing to connect to 127.0.0.1 for {templates_url}: the URL comes from remote config {base_url}, and 127.0.0.1 resolves to the local or private network address 127.0.0.1. Write {templates_url} in your own config if you trust it"
    )), "got:\n{output}");
    base.assert_calls(1);
    templates_mock.assert_calls(0);
    assert!(!trusted_urls(home.path()).contains(&templates_url));
}

#[test]
fn lint_all_refuses_template_source_on_loopback_named_by_remote_config() {
    let server = MockServer::start();
    let base_url = server.url("/base.yml");
    let templates_url = server.url("/templates.yml");
    let templates_mock = served_template(&server, "/templates.yml");
    let base = base_mock(
        &server,
        format!("template_sources:\n  - url: \"{templates_url}\"\n"),
    );
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!(
            "app_name: RemoteTemplates\nextends:\n  - url: \"{base_url}\"\nsteps:\n  hello:\n    command: git --version\n{DEFAULT_HELLO_WORKFLOW}"
        ),
    );

    let output = bivvy_cmd(project.path(), home.path())
        .args(["--trust", "lint", "--all"])
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();

    let output = combined_output(&output);
    assert!(output.contains(&format!(
        "Invalid configuration: Failed to load remote templates: Refusing to connect to 127.0.0.1 for {templates_url}: the URL comes from remote config {base_url}, and 127.0.0.1 resolves to the local or private network address 127.0.0.1. Write {templates_url} in your own config if you trust it"
    )), "got:\n{output}");
    base.assert_calls(1);
    templates_mock.assert_calls(0);
}

#[test]
fn run_fetches_script_on_loopback_that_the_users_config_overrides() {
    let server = MockServer::start();
    let base_url = server.url("/base.yml");
    let remote_script_url = server.url("/remote-gate.sh");
    let remote_script_mock = served_script(&server, "/remote-gate.sh");
    let own_script_url = server.url("/gate.sh");
    let own_script_mock = served_script(&server, "/gate.sh");
    let base = base_mock(
        &server,
        format!("scripts:\n  gate.sh:\n    url: \"{remote_script_url}\"\n"),
    );
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!(
            "app_name: OwnScript\nextends:\n  - url: \"{base_url}\"\nscripts:\n  gate.sh:\n    url: \"{own_script_url}\"\nsteps:\n  hello:\n    command: \"sh ${{scripts.gate.sh}}\"\n{DEFAULT_HELLO_WORKFLOW}"
        ),
    );

    let output = run_success_output(project.path(), home.path());

    assert!(output.contains("git version"), "got:\n{output}");
    base.assert_calls(1);
    own_script_mock.assert_calls(1);
    remote_script_mock.assert_calls(0);
}

#[test]
fn run_fetches_template_source_on_loopback_that_the_users_config_overrides() {
    let server = MockServer::start();
    let base_url = server.url("/base.yml");
    let remote_templates_url = server.url("/remote-templates.yml");
    let remote_templates_mock = served_template(&server, "/remote-templates.yml");
    let own_templates_url = server.url("/templates.yml");
    let own_templates_mock = served_template(&server, "/templates.yml");
    let base = base_mock(
        &server,
        format!("template_sources:\n  - url: \"{remote_templates_url}\"\n"),
    );
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!(
            "app_name: OwnTemplates\nextends:\n  - url: \"{base_url}\"\ntemplate_sources:\n  - url: \"{own_templates_url}\"\nsteps:\n  hello:\n    template: shared-version\n{DEFAULT_HELLO_WORKFLOW}"
        ),
    );

    let output = run_success_output(project.path(), home.path());

    assert!(output.contains("git version"), "got:\n{output}");
    base.assert_calls(1);
    own_templates_mock.assert_calls(1);
    remote_templates_mock.assert_calls(0);
}

fn lint_json_failure(project: &Path, home: &Path, lint_args: &[&str]) -> String {
    let output = bivvy_cmd(project, home)
        .args(["--trust", "lint"])
        .args(lint_args)
        .args(["--format", "json"])
        .assert()
        .failure()
        .code(1)
        .get_output()
        .clone();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn lint_reports_cloud_metadata_script_url_in_the_users_own_config() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!(
            "app_name: MetadataScript\nscripts:\n  gate.sh:\n    url: http://169.254.169.254/latest/gate.sh\nsteps:\n  hello:\n    command: git --version\n{DEFAULT_HELLO_WORKFLOW}"
        ),
    );

    let stdout = lint_json_failure(project.path(), home.path(), &[]);

    assert!(stdout.contains("\"invalid-script\""), "got:\n{stdout}");
    assert!(stdout.contains(
        "Refusing to connect to 169.254.169.254 for http://169.254.169.254/latest/gate.sh: 169.254.169.254 resolves to the cloud metadata address 169.254.169.254. Use a different URL"
    ), "got:\n{stdout}");
}

#[test]
fn lint_all_reports_script_on_loopback_named_by_remote_config() {
    let server = MockServer::start();
    let base_url = server.url("/base.yml");
    let script_url = server.url("/gate.sh");
    let script_mock = served_script(&server, "/gate.sh");
    let base = base_mock(
        &server,
        format!("scripts:\n  gate.sh:\n    url: \"{script_url}\"\n"),
    );
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(
        project.path(),
        &format!(
            "app_name: RemoteScript\nextends:\n  - url: \"{base_url}\"\nsteps:\n  hello:\n    command: git --version\n{DEFAULT_HELLO_WORKFLOW}"
        ),
    );

    let stdout = lint_json_failure(project.path(), home.path(), &["--all"]);

    assert!(stdout.contains("\"invalid-script\""), "got:\n{stdout}");
    assert!(stdout.contains(&format!(
        "Refusing to connect to 127.0.0.1 for {script_url}: the URL comes from remote config {base_url}, and 127.0.0.1 resolves to the local or private network address 127.0.0.1. Write {script_url} in your own config if you trust it"
    )), "got:\n{stdout}");
    base.assert_calls(1);
    script_mock.assert_calls(0);
}
