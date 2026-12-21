//! Redirects that remote downloads refuse to follow.

use std::fs;
use std::path::Path;

use httpmock::prelude::*;
use tempfile::TempDir;

use crate::support::bivvy_cmd;

const PUBLIC_HOST: &str = "203.0.113.10";
const PROXY_VARS: &[&str] = &[
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "REQUEST_METHOD",
];

fn write_project(project: &Path, config: &str) {
    let bivvy_dir = project.join(".bivvy");
    fs::create_dir_all(&bivvy_dir).unwrap();
    fs::write(bivvy_dir.join("config.yml"), config).unwrap();
}

fn run_through_proxy(project: &Path, home: &Path, proxy: &MockServer) -> String {
    let mut cmd = bivvy_cmd(project, home);
    cmd.env("HTTP_PROXY", proxy.base_url());
    for var in PROXY_VARS {
        cmd.env_remove(var);
    }
    let output = cmd
        .args(["run", "--non-interactive", "--trust"])
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn run_refuses_redirect_from_trusted_public_url_to_loopback() {
    let proxy = MockServer::start();
    let loopback_target = proxy.url("/internal.yml");
    let internal = proxy.mock(|when, then| {
        when.method(GET).path("/internal.yml");
        then.status(200).body("app_name: Internal\n");
    });
    let public_paths = ["/base.yml", "/gate.sh", "/templates.yml"];
    let redirects: Vec<_> = public_paths
        .iter()
        .map(|path| {
            proxy.mock(|when, then| {
                when.method(GET).path(*path);
                then.status(302).header("Location", &loopback_target);
            })
        })
        .collect();
    let public = |path: &str| format!("http://{PUBLIC_HOST}{path}");
    let refusal = |origin: String| {
        format!("Refusing to follow redirect from {origin} to {loopback_target}: a public URL must not redirect to localhost or private network addresses. Ask the owner of {origin} to remove the redirect, or write {loopback_target} in your own config if you trust it")
    };
    let steps = "steps:\n  hello:\n    command: git --version\nworkflows:\n  default:\n    steps: [hello]\n";
    let cases = [
        (
            format!(
                "app_name: Extends\nextends:\n  - url: \"{}\"\n{steps}",
                public("/base.yml")
            ),
            format!("Invalid configuration: {}", refusal(public("/base.yml"))),
        ),
        (
            format!(
                "app_name: Scripts\nscripts:\n  gate.sh:\n    url: \"{}\"\n{steps}",
                public("/gate.sh")
            ),
            format!("Invalid configuration: {}", refusal(public("/gate.sh"))),
        ),
        (
            format!(
                "app_name: Templates\ntemplate_sources:\n  - url: \"{}\"\n{steps}",
                public("/templates.yml")
            ),
            format!(
                "Invalid configuration: Failed to load remote templates: {}",
                refusal(public("/templates.yml"))
            ),
        ),
    ];

    for (config, expected) in cases {
        let project = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        write_project(project.path(), &config);

        let output = run_through_proxy(project.path(), home.path(), &proxy);

        assert!(
            output.contains(&expected),
            "expected {expected:?}, got:\n{output}"
        );
    }
    for redirect in &redirects {
        redirect.assert_calls(1);
    }
    internal.assert_calls(0);
}
