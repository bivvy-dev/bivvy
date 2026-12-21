//! `bivvy run` and `bivvy lint` refuse the same remote destinations with the same messages.

use std::path::Path;

use httpmock::prelude::*;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, combined_output, write_project};

const PUBLIC_HOST: &str = "203.0.113.10";
const HELLO_STEPS: &str =
    "steps:\n  hello:\n    command: git --version\nworkflows:\n  default:\n    steps: [hello]\n";

struct CommandRefusals {
    run: String,
    lint: String,
}

fn refusal_line(output: &str) -> String {
    let start = output
        .find("Invalid configuration: ")
        .unwrap_or_else(|| panic!("no refusal in output:\n{output}"));
    output[start..]
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

fn refusal_of(project: &Path, home: &Path, args: &[&str], proxy: Option<&MockServer>) -> String {
    let mut cmd = bivvy_cmd(project, home);
    if let Some(proxy) = proxy {
        cmd.env("HTTP_PROXY", proxy.base_url());
    }
    let output = cmd
        .args(args)
        .assert()
        .failure()
        .code(2)
        .get_output()
        .clone();
    refusal_line(&combined_output(&output))
}

fn run_and_lint_refusals(
    config: &str,
    lint_args: &[&str],
    proxy: Option<&MockServer>,
) -> CommandRefusals {
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    write_project(project.path(), config);
    let lint_command: Vec<&str> = ["--trust", "lint"]
        .iter()
        .chain(lint_args)
        .copied()
        .collect();

    CommandRefusals {
        run: refusal_of(
            project.path(),
            home.path(),
            &["run", "--non-interactive", "--trust"],
            proxy,
        ),
        lint: refusal_of(project.path(), home.path(), &lint_command, proxy),
    }
}

fn assert_both_refuse_with(refusals: &CommandRefusals, expected: &str) {
    assert_eq!(refusals.run, expected, "bivvy run");
    assert_eq!(refusals.lint, expected, "bivvy lint");
}

#[test]
fn run_and_lint_refuse_the_same_git_sources_named_by_a_downloaded_config() {
    let server = MockServer::start();
    let base_url = server.url("/base.yml");
    let loopback_git_url = format!("https://127.0.0.1:{}/templates.git", server.port());
    let cases = [
        (
            loopback_git_url.clone(),
            format!("Invalid configuration: Failed to load remote templates: Refusing to connect to 127.0.0.1 for {loopback_git_url}: the URL comes from remote config {base_url}, and 127.0.0.1 resolves to the local or private network address 127.0.0.1. Write {loopback_git_url} in your own config if you trust it"),
        ),
        (
            "https://169.254.169.254/templates.git".to_string(),
            "Invalid configuration: Failed to load remote templates: Refusing to connect to 169.254.169.254 for https://169.254.169.254/templates.git: 169.254.169.254 resolves to the cloud metadata address 169.254.169.254. Use a different URL".to_string(),
        ),
        (
            "ssh://git@10.0.0.5/org/templates.git".to_string(),
            format!("Invalid configuration: Failed to load remote templates: Refusing to connect to 10.0.0.5 for ssh://10.0.0.5/org/templates.git: the URL comes from remote config {base_url}, and 10.0.0.5 resolves to the local or private network address 10.0.0.5. Write ssh://10.0.0.5/org/templates.git in your own config if you trust it"),
        ),
        (
            "git@localhost:org/templates.git".to_string(),
            format!("Invalid configuration: Failed to load remote templates: Refusing to connect to localhost for ssh://localhost/org/templates.git: the URL comes from remote config {base_url}, and localhost names localhost or a private network. Write ssh://localhost/org/templates.git in your own config if you trust it"),
        ),
    ];

    for (git_url, expected) in cases {
        let mut base = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body(format!(
                "template_sources:\n  - url: \"{git_url}\"\n    type: git\n"
            ));
        });
        let config =
            format!("app_name: GitSources\nextends:\n  - url: \"{base_url}\"\n{HELLO_STEPS}");

        let refusals = run_and_lint_refusals(&config, &["--all"], None);

        assert_both_refuse_with(&refusals, &expected);
        base.assert_calls(2);
        base.delete();
    }
}

struct RefusedRedirect<'a> {
    origin: String,
    target: String,
    redirect: httpmock::Mock<'a>,
}

fn redirect_to<'a>(proxy: &'a MockServer, path: &str, target: &str) -> RefusedRedirect<'a> {
    let redirect = proxy.mock(|when, then| {
        when.method(GET).path(path);
        then.status(302).header("Location", target);
    });
    RefusedRedirect {
        origin: format!("http://{PUBLIC_HOST}{path}"),
        target: target.to_string(),
        redirect,
    }
}

fn loopback_refusal(redirect: &RefusedRedirect<'_>) -> String {
    let (from, to) = (&redirect.origin, &redirect.target);
    format!("Refusing to follow redirect from {from} to {to}: a public URL must not redirect to localhost or private network addresses. Ask the owner of {from} to remove the redirect, or write {to} in your own config if you trust it")
}

fn metadata_refusal(redirect: &RefusedRedirect<'_>) -> String {
    let (from, to) = (&redirect.origin, &redirect.target);
    format!("Refusing to follow redirect from {from} to {to}: redirects must not reach cloud metadata addresses. Ask the owner of {from} to remove the redirect, or use a different URL")
}

const METADATA_TARGET: &str = "http://169.254.169.254/latest/meta-data/";

#[test]
fn run_and_lint_refuse_the_same_template_source_redirects() {
    let proxy = MockServer::start();
    let internal = proxy.mock(|when, then| {
        when.method(GET).path("/internal.yml");
        then.status(200).body("name: internal\n");
    });
    let loopback_target = proxy.url("/internal.yml");
    let redirects = [
        redirect_to(&proxy, "/loopback-templates.yml", &loopback_target),
        redirect_to(&proxy, "/metadata-templates.yml", METADATA_TARGET),
    ];
    let expected = [
        loopback_refusal(&redirects[0]),
        metadata_refusal(&redirects[1]),
    ];

    for (redirect, refusal) in redirects.iter().zip(expected) {
        let config = format!(
            "app_name: Templates\ntemplate_sources:\n  - url: \"{}\"\n{HELLO_STEPS}",
            redirect.origin
        );

        let refusals = run_and_lint_refusals(&config, &[], Some(&proxy));

        assert_both_refuse_with(
            &refusals,
            &format!("Invalid configuration: Failed to load remote templates: {refusal}"),
        );
        redirect.redirect.assert_calls(2);
    }
    internal.assert_calls(0);
}

#[test]
fn run_and_lint_refuse_the_same_extends_redirects() {
    let proxy = MockServer::start();
    let internal = proxy.mock(|when, then| {
        when.method(GET).path("/internal.yml");
        then.status(200).body("app_name: Internal\n");
    });
    let loopback_target = proxy.url("/internal.yml");
    let redirects = [
        redirect_to(&proxy, "/loopback-base.yml", &loopback_target),
        redirect_to(&proxy, "/metadata-base.yml", METADATA_TARGET),
    ];
    let expected = [
        loopback_refusal(&redirects[0]),
        metadata_refusal(&redirects[1]),
    ];

    for (redirect, refusal) in redirects.iter().zip(expected) {
        let config = format!(
            "app_name: Extends\nextends:\n  - url: \"{}\"\n{HELLO_STEPS}",
            redirect.origin
        );

        let refusals = run_and_lint_refusals(&config, &["--all"], Some(&proxy));

        assert_both_refuse_with(&refusals, &format!("Invalid configuration: {refusal}"));
        redirect.redirect.assert_calls(2);
    }
    internal.assert_calls(0);
}
