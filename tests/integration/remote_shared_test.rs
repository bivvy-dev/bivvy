//! End-to-end integration tests for remote shared workflows (`extends:`),
//! shared steps (`template_sources:`), and shared scripts (`scripts:`).

use std::fs;
use std::net::TcpListener;
use std::path::Path;

use httpmock::prelude::*;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, serve_once};

fn write_project_config(project: &Path, yaml: &str) {
    let bivvy_dir = project.join(".bivvy");
    fs::create_dir_all(&bivvy_dir).unwrap();
    fs::write(bivvy_dir.join("config.yml"), yaml).unwrap();
}

fn closed_port_url(path: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}{path}")
}

#[cfg(unix)]
#[test]
fn extends_and_scripts_first_download_unchanged_304_and_changed_200_run_fetched_script() {
    let server = MockServer::start();
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let gate_url = server.url("/repos/example-org/example-config/contents/scripts/gate.sh");
    let helper_url =
        server.url("/repos/example-org/example-config/contents/scripts/gate/helper.sh");
    let workflow_url =
        server.url("/repos/example-org/example-config/contents/workflows/commit.yml");

    let remote_workflow_v1 = format!(
        r#"
scripts:
  gate.sh:
    url: "{gate_url}"
  gate/helper.sh:
    url: "{helper_url}"
    executable: false
steps:
  gate-check:
    title: "Run shared gate script"
    command: "${{scripts_dir}}/gate.sh check && ${{scripts.gate.sh}} direct && gate.sh from-path"
    rerun_window: "0"
workflows:
  commit:
    steps: [gate-check]
"#
    );

    let remote_workflow_v2 = format!(
        r#"
scripts:
  gate.sh:
    url: "{gate_url}"
  gate/helper.sh:
    url: "{helper_url}"
    executable: false
steps:
  gate-check:
    title: "Run shared gate script v2"
    command: "${{scripts_dir}}/gate.sh wf-v2"
    rerun_window: "0"
workflows:
  commit:
    steps: [gate-check]
"#
    );

    let mut wf_mock1 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/workflows/commit.yml")
            .header("Accept", "application/vnd.github.raw+json")
            .header("User-Agent", "bivvy");
        then.status(200)
            .header("ETag", "\"wf-v1\"")
            .body(&remote_workflow_v1);
    });
    let mut gate_mock1 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/scripts/gate.sh")
            .header("Accept", "application/vnd.github.raw+json");
        then.status(200)
            .header("ETag", "\"gate-v1\"")
            .body("#!/bin/sh\nset -eu\n. \"$(dirname \"$0\")/gate/helper.sh\"\nrun_gate \"$1\"\n");
    });
    let mut helper_mock1 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/scripts/gate/helper.sh")
            .header("Accept", "application/vnd.github.raw+json");
        then.status(200)
            .header("ETag", "\"helper-v1\"")
            .body("run_gate() { printf 'GATE_V1:%s\\n' \"$1\"; }\n");
    });

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: ConsumerRepo
extends:
  - url: "{workflow_url}"
"#
        ),
    );

    let out1 = bivvy_cmd(project.path(), home.path())
        .args(["run", "-w", "commit", "--trust", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined1 = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(combined1.contains("GATE_V1:check"), "got:\n{combined1}");
    assert!(combined1.contains("GATE_V1:direct"), "got:\n{combined1}");
    assert!(combined1.contains("GATE_V1:from-path"), "got:\n{combined1}");
    wf_mock1.assert_calls(1);
    gate_mock1.assert_calls(1);
    helper_mock1.assert_calls(1);
    wf_mock1.delete();
    gate_mock1.delete();
    helper_mock1.delete();

    let mut wf_304 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/workflows/commit.yml")
            .header("If-None-Match", "\"wf-v1\"");
        then.status(304);
    });
    let mut gate_304 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/scripts/gate.sh")
            .header("If-None-Match", "\"gate-v1\"");
        then.status(304);
    });
    let mut helper_304 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/scripts/gate/helper.sh")
            .header("If-None-Match", "\"helper-v1\"");
        then.status(304);
    });

    let out2 = bivvy_cmd(project.path(), home.path())
        .args(["run", "-w", "commit", "--trust", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined2 = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(combined2.contains("GATE_V1:check"), "got:\n{combined2}");
    wf_304.assert_calls(1);
    gate_304.assert_calls(1);
    helper_304.assert_calls(1);
    wf_304.delete();
    gate_304.delete();
    helper_304.delete();

    let mut wf_200 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/workflows/commit.yml")
            .header("If-None-Match", "\"wf-v1\"");
        then.status(200)
            .header("ETag", "\"wf-v2\"")
            .body(&remote_workflow_v2);
    });
    let mut gate_304_again = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/scripts/gate.sh")
            .header("If-None-Match", "\"gate-v1\"");
        then.status(304);
    });
    let mut helper_200 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/scripts/gate/helper.sh")
            .header("If-None-Match", "\"helper-v1\"");
        then.status(200)
            .header("ETag", "\"helper-v2\"")
            .body("run_gate() { printf 'GATE_V2:%s\\n' \"$1\"; }\n");
    });

    let out3 = bivvy_cmd(project.path(), home.path())
        .args(["run", "-w", "commit", "--trust", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined3 = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out3.stdout),
        String::from_utf8_lossy(&out3.stderr)
    );
    assert!(
        combined3.contains("GATE_V2:wf-v2"),
        "expected both updated workflow and script on same run, got:\n{combined3}"
    );
    wf_200.assert_calls(1);
    gate_304_again.assert_calls(1);
    helper_200.assert_calls(1);
    wf_200.delete();
    gate_304_again.delete();
    helper_200.delete();

    let wf_304_v2 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/workflows/commit.yml")
            .header("If-None-Match", "\"wf-v2\"");
        then.status(304);
    });
    let gate_304_v1 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/scripts/gate.sh")
            .header("If-None-Match", "\"gate-v1\"");
        then.status(304);
    });
    let helper_304_v2 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/scripts/gate/helper.sh")
            .header("If-None-Match", "\"helper-v2\"");
        then.status(304);
    });

    bivvy_cmd(project.path(), home.path())
        .args(["run", "-w", "commit", "--trust", "--non-interactive"])
        .assert()
        .success();
    wf_304_v2.assert_calls(1);
    gate_304_v1.assert_calls(1);
    helper_304_v2.assert_calls(1);
}

#[test]
fn template_sources_checks_etag_every_run_without_time_based_cache() {
    let server = MockServer::start();
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let url = server.url("/repos/example-org/example-config/contents/templates/shared.yml");

    let mut mock1 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/templates/shared.yml")
            .header("Accept", "application/vnd.github.raw+json");
        then.status(200).header("ETag", "\"tpl-1\"").body(
            r#"
name: shared-step
description: "Shared step v1"
category: shared
step:
  command: "echo TEMPLATE_V1_RAN"
"#,
        );
    });

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: ConsumerRepo
template_sources:
  - url: "{url}"
    cache:
      ttl: "7d"
      strategy: etag
steps:
  run-shared:
    template: shared-step
    rerun_window: "0"
workflows:
  default:
    steps: [run-shared]
"#
        ),
    );

    let out1 = bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(
        String::from_utf8_lossy(&out1.stdout).contains("TEMPLATE_V1_RAN")
            || String::from_utf8_lossy(&out1.stderr).contains("TEMPLATE_V1_RAN")
    );
    mock1.assert_calls(1);
    mock1.delete();

    let mut mock2 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/templates/shared.yml")
            .header("If-None-Match", "\"tpl-1\"");
        then.status(304);
    });

    let out2 = bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(
        String::from_utf8_lossy(&out2.stdout).contains("TEMPLATE_V1_RAN")
            || String::from_utf8_lossy(&out2.stderr).contains("TEMPLATE_V1_RAN")
    );
    mock2.assert_calls(1);
    mock2.delete();

    let mut mock3 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/templates/shared.yml")
            .header("If-None-Match", "\"tpl-1\"");
        then.status(200).header("ETag", "\"tpl-2\"").body(
            r#"
name: shared-step
description: "Shared step v2"
category: shared
step:
  command: "echo TEMPLATE_V2_RAN"
"#,
        );
    });

    let out3 = bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined3 = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out3.stdout),
        String::from_utf8_lossy(&out3.stderr)
    );
    assert!(
        combined3.contains("TEMPLATE_V2_RAN"),
        "expected immediate v2 update with no 7-day TTL delay, got:\n{combined3}"
    );
    mock3.assert_calls(1);
    mock3.delete();

    let mock4 = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/example-org/example-config/contents/templates/shared.yml")
            .header("If-None-Match", "\"tpl-2\"");
        then.status(304);
    });
    bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive"])
        .assert()
        .success();
    mock4.assert_calls(1);
}

#[test]
fn offline_with_cached_extends_uses_cached_copy_and_warns() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let base_yaml = r#"
steps:
  hello:
    command: "echo OFFLINE_EXTENDS_OK"
    rerun_window: "0"
workflows:
  default:
    steps: [hello]
"#;
    let (url, handle) = serve_once("/base.yml", base_yaml, "\"v1\"");

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: OfflineTest
extends:
  - url: "{url}"
"#
        ),
    );

    let out1 = bivvy_cmd(project.path(), home.path())
        .args(["run", "--trust", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined1 = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(
        combined1.contains("OFFLINE_EXTENDS_OK"),
        "got:\n{combined1}"
    );
    assert!(!combined1.contains("out of date"), "got:\n{combined1}");
    handle.join().unwrap();

    let out2 = bivvy_cmd(project.path(), home.path())
        .args(["run", "--trust", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined2 = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(
        combined2.contains("OFFLINE_EXTENDS_OK"),
        "got:\n{combined2}"
    );
    assert!(combined2.contains("out of date"), "got:\n{combined2}");
}

#[cfg(unix)]
#[test]
fn offline_with_cached_script_uses_cached_copy_and_warns() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let (url, handle) = serve_once("/gate.sh", "#!/bin/sh\necho OFFLINE_SCRIPT_OK\n", "\"s1\"");

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: OfflineScriptTest
scripts:
  gate.sh:
    url: "{url}"
steps:
  run-gate:
    command: "${{scripts.gate.sh}}"
    rerun_window: "0"
workflows:
  default:
    steps: [run-gate]
"#
        ),
    );

    let out1 = bivvy_cmd(project.path(), home.path())
        .args(["run", "--trust", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined1 = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(combined1.contains("OFFLINE_SCRIPT_OK"), "got:\n{combined1}");
    assert!(!combined1.contains("out of date"), "got:\n{combined1}");
    handle.join().unwrap();

    let out2 = bivvy_cmd(project.path(), home.path())
        .args(["run", "--trust", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined2 = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(combined2.contains("OFFLINE_SCRIPT_OK"), "got:\n{combined2}");
    assert!(combined2.contains("out of date"), "got:\n{combined2}");
}

#[test]
fn offline_with_cached_template_source_uses_cached_copy_and_warns() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let tpl_yaml = r#"
name: cached-tpl
description: "Cached template"
category: shared
step:
  command: "echo OFFLINE_TEMPLATE_OK"
"#;
    let (url, handle) = serve_once("/tpl.yml", tpl_yaml, "\"t1\"");

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: OfflineTemplateTest
template_sources:
  - url: "{url}"
steps:
  go:
    template: cached-tpl
    rerun_window: "0"
workflows:
  default:
    steps: [go]
"#
        ),
    );

    let out1 = bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined1 = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(
        combined1.contains("OFFLINE_TEMPLATE_OK"),
        "got:\n{combined1}"
    );
    assert!(!combined1.contains("out of date"), "got:\n{combined1}");
    handle.join().unwrap();

    let out2 = bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined2 = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(
        combined2.contains("OFFLINE_TEMPLATE_OK"),
        "got:\n{combined2}"
    );
    assert!(combined2.contains("out of date"), "got:\n{combined2}");
}

#[test]
fn offline_without_cached_copy_fails_clearly_for_extends_scripts_and_template_sources() {
    let dead_extends = closed_port_url("/base.yml");
    let dead_script = closed_port_url("/gate.sh");
    let dead_template = closed_port_url("/templates.yml");

    let cases = [
        (
            "extends",
            format!(
                r#"
app_name: OfflineFailExtends
extends:
  - url: "{dead_extends}"
"#
            ),
        ),
        (
            "scripts",
            format!(
                r#"
app_name: OfflineFailScripts
scripts:
  gate.sh:
    url: "{dead_script}"
steps:
  go:
    command: "${{scripts.gate.sh}}"
workflows:
  default:
    steps: [go]
"#
            ),
        ),
        (
            "template_sources",
            format!(
                r#"
app_name: OfflineFailTemplates
template_sources:
  - url: "{dead_template}"
    timeout: 2
steps:
  go:
    template: remote-only-step
workflows:
  default:
    steps: [go]
"#
            ),
        ),
    ];

    for (label, config) in cases {
        let project = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        write_project_config(project.path(), &config);

        let out = bivvy_cmd(project.path(), home.path())
            .args(["run", "--trust", "--non-interactive"])
            .assert()
            .failure()
            .get_output()
            .clone();
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("Could not reach") && combined.contains("no cached copy"),
            "{label}: expected clear offline error without cached copy, got:\n{combined}"
        );
    }
}

#[test]
fn missing_or_empty_token_env_fails_for_extends_scripts_and_template_sources() {
    let missing_var = "BIVVY_INT_TEST_UNSET_TOKEN_98765";

    let cases = [
        (
            "extends",
            format!(
                r#"
app_name: MissingTokenExtends
extends:
  - url: "https://api.github.com/repos/example-org/example-config/contents/workflows/commit.yml"
    auth:
      type: bearer
      token_env: "{missing_var}"
"#
            ),
        ),
        (
            "scripts",
            format!(
                r#"
app_name: MissingTokenScripts
scripts:
  gate.sh:
    url: "https://api.github.com/repos/example-org/example-config/contents/scripts/gate.sh"
    auth:
      type: bearer
      token_env: "{missing_var}"
steps:
  run-gate:
    command: "${{scripts.gate.sh}}"
workflows:
  default:
    steps: [run-gate]
"#
            ),
        ),
        (
            "template_sources",
            format!(
                r#"
app_name: MissingTokenTemplates
template_sources:
  - url: "https://api.github.com/repos/example-org/example-config/contents/templates/shared.yml"
    auth:
      type: bearer
      token_env: "{missing_var}"
steps:
  run-step:
    template: shared-step
workflows:
  default:
    steps: [run-step]
"#
            ),
        ),
    ];

    for (label, config) in cases {
        let project = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        write_project_config(project.path(), &config);

        let out_missing = bivvy_cmd(project.path(), home.path())
            .env_remove(missing_var)
            .args(["run", "--trust", "--non-interactive"])
            .assert()
            .failure()
            .get_output()
            .clone();
        let combined_missing = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out_missing.stdout),
            String::from_utf8_lossy(&out_missing.stderr)
        );
        assert!(
            combined_missing.contains(missing_var) && combined_missing.contains("not set or empty"),
            "{label} (unset): expected clear missing-token error, got:\n{combined_missing}"
        );

        let out_empty = bivvy_cmd(project.path(), home.path())
            .env(missing_var, "   ")
            .args(["run", "--trust", "--non-interactive"])
            .assert()
            .failure()
            .get_output()
            .clone();
        let combined_empty = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out_empty.stdout),
            String::from_utf8_lossy(&out_empty.stderr)
        );
        assert!(
            combined_empty.contains(missing_var) && combined_empty.contains("not set or empty"),
            "{label} (empty): expected clear missing-token error, got:\n{combined_empty}"
        );
    }
}

#[test]
fn plain_http_with_auth_is_refused_without_sending_or_leaking_token() {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(GET);
        then.status(200).body("should never be hit");
    });

    let token_var = "BIVVY_INT_TEST_PLAIN_HTTP_TOKEN";
    let token_val = "ghp_never_leak_this_secret_token_value";

    let cases = [
        (
            "extends",
            format!(
                r#"
app_name: PlainHttpExtends
extends:
  - url: "{}"
    auth:
      type: bearer
      token_env: "{token_var}"
"#,
                server.url("/base.yml")
            ),
        ),
        (
            "scripts",
            format!(
                r#"
app_name: PlainHttpScripts
scripts:
  gate.sh:
    url: "{}"
    auth:
      type: header
      token_env: "{token_var}"
      header: X-Private-Token
steps:
  run-gate:
    command: "${{scripts.gate.sh}}"
workflows:
  default:
    steps: [run-gate]
"#,
                server.url("/gate.sh")
            ),
        ),
        (
            "template_sources",
            format!(
                r#"
app_name: PlainHttpTemplates
template_sources:
  - url: "{}"
    auth:
      type: bearer
      token_env: "{token_var}"
steps:
  run-step:
    template: shared-step
workflows:
  default:
    steps: [run-step]
"#,
                server.url("/templates.yml")
            ),
        ),
    ];

    for (label, config) in cases {
        let project = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        write_project_config(project.path(), &config);

        let out = bivvy_cmd(project.path(), home.path())
            .env(token_var, token_val)
            .args(["run", "--trust", "--non-interactive"])
            .assert()
            .failure()
            .get_output()
            .clone();
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("insecure HTTP"),
            "{label}: expected insecure HTTP refusal, got:\n{combined}"
        );
        assert!(
            !combined.contains(token_val),
            "{label}: token value must never appear in output/errors:\n{combined}"
        );
    }

    mock.assert_calls(0);
}

#[test]
fn extends_without_auth_still_works_with_custom_local_workflow() {
    let server = MockServer::start();
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let shared_steps_url = server.url("/shared-steps.yml");
    server.mock(|when, then| {
        when.method(GET).path("/shared-steps.yml");
        then.status(200).header("ETag", "\"steps-1\"").body(
            r#"
steps:
  shared-check:
    title: "Shared check"
    command: "echo SHARED_STEP_FROM_EXTENDS_NO_AUTH"
    rerun_window: "0"
"#,
        );
    });

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: CustomWorkflowRepo
extends:
  - url: "{shared_steps_url}"
steps:
  local-step:
    command: "echo LOCAL_STEP_RAN"
    rerun_window: "0"
workflows:
  custom:
    steps: [shared-check, local-step]
"#
        ),
    );

    let out = bivvy_cmd(project.path(), home.path())
        .args(["run", "-w", "custom", "--trust", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("SHARED_STEP_FROM_EXTENDS_NO_AUTH"),
        "expected shared step output, got:\n{combined}"
    );
    assert!(
        combined.contains("LOCAL_STEP_RAN"),
        "expected local step output, got:\n{combined}"
    );
}

#[test]
fn list_enforces_trust_and_shows_remote_workflows_and_steps_from_extends() {
    let server = MockServer::start();
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let base_url = server.url("/shared-list-base.yml");
    let mock = server.mock(|when, then| {
        when.method(GET).path("/shared-list-base.yml");
        then.status(200).header("ETag", "\"list-1\"").body(
            r#"
steps:
  remote-lint:
    title: "Remote lint step"
    command: "echo lint"
workflows:
  shared-gate:
    description: "Shared gate workflow"
    steps: [remote-lint]
"#,
        );
    });

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: ListExtendsRepo
extends:
  - url: "{base_url}"
"#
        ),
    );

    let untrusted_out = bivvy_cmd(project.path(), home.path())
        .arg("list")
        .assert()
        .failure()
        .get_output()
        .clone();
    let untrusted_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&untrusted_out.stdout),
        String::from_utf8_lossy(&untrusted_out.stderr)
    );
    assert!(
        untrusted_combined.contains("Untrusted remote config URL"),
        "expected untrusted refusal for bivvy list without --trust, got:\n{untrusted_combined}"
    );
    mock.assert_calls(0);

    let list_out = bivvy_cmd(project.path(), home.path())
        .args(["--trust", "list"])
        .assert()
        .success()
        .get_output()
        .clone();
    let list_stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(
        list_stdout.contains("shared-gate"),
        "expected remote workflow in bivvy --trust list:\n{list_stdout}"
    );
    assert!(
        list_stdout.contains("remote-lint"),
        "expected remote step in bivvy --trust list:\n{list_stdout}"
    );

    let detail_out = bivvy_cmd(project.path(), home.path())
        .args(["list", "shared-gate"])
        .assert()
        .success()
        .get_output()
        .clone();
    let detail_stdout = String::from_utf8_lossy(&detail_out.stdout);
    assert!(
        detail_stdout.contains("shared-gate") && detail_stdout.contains("remote-lint"),
        "expected remote workflow details in bivvy list shared-gate:\n{detail_stdout}"
    );
}

#[test]
fn run_with_config_override_resolves_extends_and_unknown_workflow_errors_cleanly() {
    let server = MockServer::start();
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let base_url = server.url("/override-base.yml");
    server.mock(|when, then| {
        when.method(GET).path("/override-base.yml");
        then.status(200).header("ETag", "\"ovr-1\"").body(
            r#"
steps:
  remote-step:
    command: "echo OVERRIDE_EXTENDS_STEP_RAN"
    rerun_window: "0"
workflows:
  default:
    steps: [remote-step]
"#,
        );
    });

    let override_path = project.path().join("custom.yml");
    fs::write(
        &override_path,
        format!(
            r#"
app_name: OverrideExtendsRepo
extends:
  - url: "{base_url}"
"#
        ),
    )
    .unwrap();

    let out = bivvy_cmd(project.path(), home.path())
        .args([
            "--config",
            override_path.to_str().unwrap(),
            "run",
            "--trust",
            "--non-interactive",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("OVERRIDE_EXTENDS_STEP_RAN"),
        "expected remote step from --config override extends, got:\n{combined}"
    );

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: MissingWorkflowExtendsRepo
extends:
  - url: "{base_url}"
"#
        ),
    );

    let missing_out = bivvy_cmd(project.path(), home.path())
        .args(["run", "-w", "nonexistent", "--trust", "--non-interactive"])
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();
    let missing_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&missing_out.stdout),
        String::from_utf8_lossy(&missing_out.stderr)
    );
    assert!(
        missing_combined.contains("nonexistent")
            && missing_combined.to_lowercase().contains("workflow"),
        "expected clear unknown workflow config error, got:\n{missing_combined}"
    );
}

#[test]
fn offline_warnings_surfaced_in_list_templates_and_add_and_omitted_from_list_json() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let base_yaml = r#"
steps:
  remote-lint:
    command: "echo lint"
workflows:
  shared-gate:
    steps: [remote-lint]
"#;
    let (extends_url, extends_handle) = serve_once("/list-offline.yml", base_yaml, "\"l1\"");

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: ListOfflineRepo
extends:
  - url: "{extends_url}"
"#
        ),
    );

    bivvy_cmd(project.path(), home.path())
        .args(["--trust", "list"])
        .assert()
        .success();
    extends_handle.join().unwrap();

    let offline_list = bivvy_cmd(project.path(), home.path())
        .args(["--trust", "list"])
        .assert()
        .success()
        .get_output()
        .clone();
    let list_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&offline_list.stdout),
        String::from_utf8_lossy(&offline_list.stderr)
    );
    assert!(
        list_combined.contains("may be out of date"),
        "expected offline warning in bivvy list, got:\n{list_combined}"
    );

    let offline_json = bivvy_cmd(project.path(), home.path())
        .args(["--trust", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let json_stdout = String::from_utf8_lossy(&offline_json.stdout);
    assert!(
        !json_stdout.contains("may be out of date"),
        "warning must not corrupt JSON stdout:\n{json_stdout}"
    );
    let parsed = crate::support::parse_json_stdout(&offline_json);
    assert!(parsed.get("workflows").is_some());

    let tpl_project = TempDir::new().unwrap();
    let tpl_home = TempDir::new().unwrap();
    let tpl_yaml = r#"
name: cached-remote-tpl
description: "Cached remote template"
category: shared
step:
  command: "echo cached"
"#;
    let (tpl_url, tpl_handle) = serve_once("/tpl-offline.yml", tpl_yaml, "\"t1\"");
    write_project_config(
        tpl_project.path(),
        &format!(
            r#"
app_name: TemplateOfflineRepo
template_sources:
  - url: "{tpl_url}"
steps:
  init-step:
    command: "echo init"
workflows:
  default:
    steps: [init-step]
"#
        ),
    );

    bivvy_cmd(tpl_project.path(), tpl_home.path())
        .arg("templates")
        .assert()
        .success();
    tpl_handle.join().unwrap();

    let offline_templates = bivvy_cmd(tpl_project.path(), tpl_home.path())
        .arg("templates")
        .assert()
        .success()
        .get_output()
        .clone();
    let tpl_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&offline_templates.stdout),
        String::from_utf8_lossy(&offline_templates.stderr)
    );
    assert!(
        tpl_combined.contains("may be out of date"),
        "expected offline warning in bivvy templates, got:\n{tpl_combined}"
    );
    assert!(
        tpl_combined.contains("cached-remote-tpl"),
        "expected cached template in bivvy templates, got:\n{tpl_combined}"
    );

    let offline_add = bivvy_cmd(tpl_project.path(), tpl_home.path())
        .args(["add", "cached-remote-tpl"])
        .assert()
        .success()
        .get_output()
        .clone();
    let add_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&offline_add.stdout),
        String::from_utf8_lossy(&offline_add.stderr)
    );
    assert!(
        add_combined.contains("may be out of date"),
        "expected offline warning in bivvy add, got:\n{add_combined}"
    );
}

#[test]
fn add_surfaces_remote_source_error_when_unreachable_without_cache() {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let dead_url = closed_port_url("/unreachable-tpl.yml");

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: AddOfflineFailRepo
template_sources:
  - url: "{dead_url}"
    timeout: 2
steps:
  init-step:
    command: "echo init"
workflows:
  default:
    steps: [init-step]
"#
        ),
    );

    let out = bivvy_cmd(project.path(), home.path())
        .args(["add", "missing-remote-template"])
        .assert()
        .failure()
        .get_output()
        .clone();
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("Remote template source error(s)")
            && combined.contains("Could not reach")
            && combined.contains("no cached copy"),
        "expected remote source error from bivvy add, got:\n{combined}"
    );
}

#[test]
fn run_enforces_script_trust_persists_approval_and_rejects_invalid_script_key() {
    let server = MockServer::start();
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    let script_url = server.url("/scripts/check.sh");
    let mut mock_initial = server.mock(|when, then| {
        when.method(GET).path("/scripts/check.sh");
        then.status(200)
            .header("ETag", "\"script-trust-v1\"")
            .body("#!/bin/sh\necho SCRIPT_BODY\n");
    });

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: ScriptTrustRepo
scripts:
  check.sh:
    url: "{script_url}"
steps:
  verify:
    command: "echo SCRIPT_PATH=${{scripts.check.sh}}"
    rerun_window: "0"
workflows:
  default:
    steps: [verify]
"#
        ),
    );

    let untrusted_out = bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive"])
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();
    let untrusted_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&untrusted_out.stdout),
        String::from_utf8_lossy(&untrusted_out.stderr)
    );
    let expected_untrusted = format!(
        "Untrusted remote script URL: {script_url}. Use --trust to auto-approve or run interactively to confirm."
    );
    assert!(
        untrusted_combined.contains(&expected_untrusted),
        "expected exact untrusted script URL message, got:\n{untrusted_combined}"
    );
    mock_initial.assert_calls(0);

    let trusted_out = bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive", "--trust"])
        .assert()
        .success()
        .get_output()
        .clone();
    let trusted_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&trusted_out.stdout),
        String::from_utf8_lossy(&trusted_out.stderr)
    );
    assert!(
        trusted_combined.contains("SCRIPT_PATH=") && trusted_combined.contains("check.sh"),
        "expected materialized script path in output, got:\n{trusted_combined}"
    );
    mock_initial.assert_calls(1);
    mock_initial.delete();

    let mock_revalidated = server.mock(|when, then| {
        when.method(GET)
            .path("/scripts/check.sh")
            .header("If-None-Match", "\"script-trust-v1\"");
        then.status(304);
    });

    let reused_out = bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive"])
        .assert()
        .success()
        .get_output()
        .clone();
    let reused_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&reused_out.stdout),
        String::from_utf8_lossy(&reused_out.stderr)
    );
    assert!(
        reused_combined.contains("SCRIPT_PATH=") && reused_combined.contains("check.sh"),
        "expected second run without --trust to reuse stored trust, got:\n{reused_combined}"
    );
    mock_revalidated.assert_calls(1);

    let invalid_script_url = server.url("/scripts/bad-key.sh");
    let invalid_mock = server.mock(|when, then| {
        when.method(GET).path("/scripts/bad-key.sh");
        then.status(200).body("#!/bin/sh\necho BAD\n");
    });

    write_project_config(
        project.path(),
        &format!(
            r#"
app_name: InvalidScriptKeyRepo
scripts:
  "../escape.sh":
    url: "{invalid_script_url}"
steps:
  verify:
    command: "echo SHOULD_NOT_RUN"
    rerun_window: "0"
workflows:
  default:
    steps: [verify]
"#
        ),
    );

    let invalid_out = bivvy_cmd(project.path(), home.path())
        .args(["run", "--non-interactive", "--trust"])
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();
    let invalid_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&invalid_out.stdout),
        String::from_utf8_lossy(&invalid_out.stderr)
    );
    assert!(
        invalid_combined.contains(
            "Invalid configuration: Script key '../escape.sh' must be a safe relative path without '.' or '..' components"
        ),
        "expected config validation error for invalid script key, got:\n{invalid_combined}"
    );
    invalid_mock.assert_calls(0);
}
