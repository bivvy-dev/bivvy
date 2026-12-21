use super::*;
use crate::config::connect_guard::UrlSource;
use crate::config::schema::{AuthType, ExtendsConfig, TemplateSource, TemplateSourceKind};

fn bearer(token_env: &str) -> Option<AuthConfig> {
    Some(AuthConfig {
        auth_type: AuthType::Bearer,
        token_env: token_env.to_string(),
        header: None,
    })
}

fn script(url: &str, auth: Option<AuthConfig>) -> ScriptConfig {
    ScriptConfig {
        url: url.to_string(),
        auth,
        executable: true,
        origin: UrlSource::UserConfig,
    }
}

fn template_source(url: &str, auth: Option<AuthConfig>) -> TemplateSource {
    TemplateSource {
        kind: None,
        url: url.to_string(),
        git_ref: None,
        path: None,
        priority: 50,
        timeout: 30,
        cache: None,
        auth,
        origin: UrlSource::UserConfig,
    }
}

fn issue(problem: RemoteSourceProblem, message: &str) -> RemoteSourceIssue {
    RemoteSourceIssue::new(problem, message)
}

#[test]
fn rule_ids_are_stable() {
    let ids: Vec<&str> = RemoteSourceProblem::ALL
        .iter()
        .map(|p| p.rule_id())
        .collect();
    assert_eq!(
        ids,
        vec![
            "invalid-script",
            "invalid-extends-url",
            "insecure-auth-url",
            "invalid-auth"
        ]
    );
}

#[test]
fn clean_config_has_no_issues() {
    let mut config = BivvyConfig::default();
    config.scripts.insert(
        "gate.sh".to_string(),
        script("https://example.com/gate.sh", bearer("GITHUB_TOKEN")),
    );
    config.extends = Some(vec![ExtendsConfig {
        url: "http://10.0.0.5/base.yml".to_string(),
        auth: None,
    }]);
    config.template_sources = vec![template_source(
        "https://example.com/templates.yml",
        bearer("GITHUB_TOKEN"),
    )];

    assert!(collect_remote_source_issues(&config).is_empty());
}

#[test]
fn script_problems_come_out_in_key_order_with_exact_messages() {
    let mut config = BivvyConfig::default();
    config.scripts.insert(
        "plain.sh".to_string(),
        script("http://example.com/gate.sh", bearer("GITHUB_TOKEN")),
    );
    config
        .scripts
        .insert("empty.sh".to_string(), script("", bearer("   ")));
    config.scripts.insert(
        "badscheme.sh".to_string(),
        script("ftp://example.com/a.sh", None),
    );
    config.scripts.insert(
        "emptyenv.sh".to_string(),
        script("https://example.com/a.sh", bearer("   ")),
    );
    config.scripts.insert(
        "../bad.sh".to_string(),
        script("https://example.com/a.sh", None),
    );

    assert_eq!(
        collect_remote_source_issues(&config),
        vec![
            issue(
                RemoteSourceProblem::InvalidScript,
                "Script key '../bad.sh' must be a safe relative path without '.' or '..' components",
            ),
            issue(
                RemoteSourceProblem::InvalidScript,
                "Script 'badscheme.sh' URL must be HTTP/HTTPS: ftp://example.com/a.sh",
            ),
            issue(RemoteSourceProblem::InvalidScript, "Script 'empty.sh' URL cannot be empty"),
            issue(
                RemoteSourceProblem::InvalidAuth,
                "Script 'emptyenv.sh': Authentication for https://example.com/a.sh must specify a non-empty token_env",
            ),
            issue(
                RemoteSourceProblem::InsecureAuthUrl,
                "Script 'plain.sh': Refusing to send auth headers over insecure HTTP: http://example.com/gate.sh. Use HTTPS instead",
            ),
        ]
    );
}

#[test]
fn extends_problems_split_between_url_and_auth_rules() {
    let config = BivvyConfig {
        extends: Some(vec![
            ExtendsConfig {
                url: String::new(),
                auth: None,
            },
            ExtendsConfig {
                url: "file:///etc/base.yml".to_string(),
                auth: None,
            },
            ExtendsConfig {
                url: "http://169.254.169.254/latest/meta-data/".to_string(),
                auth: None,
            },
            ExtendsConfig {
                url: "http://example.com/base.yml".to_string(),
                auth: bearer("GITHUB_TOKEN"),
            },
        ]),
        ..Default::default()
    };

    assert_eq!(
        collect_remote_source_issues(&config),
        vec![
            issue(RemoteSourceProblem::InvalidExtendsUrl, "Extends URL cannot be empty"),
            issue(
                RemoteSourceProblem::InvalidExtendsUrl,
                "Extends URL must be HTTP/HTTPS: file:///etc/base.yml",
            ),
            issue(
                RemoteSourceProblem::InvalidExtendsUrl,
                "Extends URL must not reference cloud metadata addresses: http://169.254.169.254/latest/meta-data/",
            ),
            issue(
                RemoteSourceProblem::InsecureAuthUrl,
                "Refusing to send auth headers over insecure HTTP: http://example.com/base.yml. Use HTTPS instead",
            ),
        ]
    );
}

#[test]
fn template_source_auth_problems_are_reported() {
    let config = BivvyConfig {
        template_sources: vec![
            template_source("http://example.com/templates.yml", bearer("GITHUB_TOKEN")),
            template_source("https://example.com/other.yml", bearer("")),
            template_source("http://example.com/public.yml", None),
        ],
        ..Default::default()
    };

    assert_eq!(
        collect_remote_source_issues(&config),
        vec![
            issue(
                RemoteSourceProblem::InsecureAuthUrl,
                "Refusing to send auth headers over insecure HTTP: http://example.com/templates.yml. Use HTTPS instead",
            ),
            issue(
                RemoteSourceProblem::InvalidAuth,
                "Authentication for https://example.com/other.yml must specify a non-empty token_env",
            ),
        ]
    );
}

#[test]
fn git_template_sources_with_auth_report_nothing() {
    let config = BivvyConfig {
        template_sources: vec![
            template_source("git@example.com:org/templates.git", bearer("GITHUB_TOKEN")),
            template_source("ssh://git@example.com/org/templates.git", bearer("")),
            template_source(
                "git://example.com/org/templates.git",
                bearer("GITHUB_TOKEN"),
            ),
            TemplateSource {
                kind: Some(TemplateSourceKind::Git),
                ..template_source("http://example.com/org/templates", bearer("   "))
            },
        ],
        ..Default::default()
    };

    assert!(collect_remote_source_issues(&config).is_empty());
}

#[test]
fn http_template_source_with_auth_over_plain_http_is_reported_even_with_a_git_suffix() {
    let config = BivvyConfig {
        template_sources: vec![TemplateSource {
            kind: Some(TemplateSourceKind::Http),
            ..template_source(
                "http://example.com/org/templates.git",
                bearer("GITHUB_TOKEN"),
            )
        }],
        ..Default::default()
    };

    assert_eq!(
        collect_remote_source_issues(&config),
        vec![issue(
            RemoteSourceProblem::InsecureAuthUrl,
            "Refusing to send auth headers over insecure HTTP: http://example.com/org/templates.git. Use HTTPS instead",
        )]
    );
}

fn downloaded_script(url: &str, config_url: &str) -> ScriptConfig {
    ScriptConfig {
        origin: UrlSource::DownloadedConfig {
            config_url: config_url.to_string(),
        },
        ..script(url, None)
    }
}

#[test]
fn script_urls_that_name_cloud_metadata_are_reported_in_the_users_own_config() {
    let mut config = BivvyConfig::default();
    config.scripts.insert(
        "gate.sh".to_string(),
        script("http://169.254.169.254/latest/gate.sh", None),
    );
    config.scripts.insert(
        "named.sh".to_string(),
        script("http://metadata.google.internal/gate.sh", None),
    );

    assert_eq!(
        collect_remote_source_issues(&config),
        vec![
            issue(
                RemoteSourceProblem::InvalidScript,
                "Refusing to connect to 169.254.169.254 for http://169.254.169.254/latest/gate.sh: 169.254.169.254 resolves to the cloud metadata address 169.254.169.254. Use a different URL",
            ),
            issue(
                RemoteSourceProblem::InvalidScript,
                "Refusing to connect to metadata.google.internal for http://metadata.google.internal/gate.sh: metadata.google.internal is a cloud metadata service. Use a different URL",
            ),
        ]
    );
}

#[test]
fn script_urls_on_local_hosts_are_allowed_in_the_users_own_config() {
    let mut config = BivvyConfig::default();
    config.scripts.insert(
        "loopback.sh".to_string(),
        script("http://127.0.0.1:8080/gate.sh", None),
    );
    config.scripts.insert(
        "private.sh".to_string(),
        script("http://10.0.0.5/gate.sh", None),
    );

    assert!(collect_remote_source_issues(&config).is_empty());
}

#[test]
fn script_urls_on_local_hosts_named_by_a_downloaded_config_are_reported() {
    let mut config = BivvyConfig::default();
    config.scripts.insert(
        "gate.sh".to_string(),
        downloaded_script(
            "http://127.0.0.1:8080/gate.sh",
            "https://configs.example/base.yml",
        ),
    );
    config.scripts.insert(
        "public.sh".to_string(),
        downloaded_script(
            "https://scripts.example/gate.sh",
            "https://configs.example/base.yml",
        ),
    );

    assert_eq!(
        collect_remote_source_issues(&config),
        vec![issue(
            RemoteSourceProblem::InvalidScript,
            "Refusing to connect to 127.0.0.1 for http://127.0.0.1:8080/gate.sh: the URL comes from remote config https://configs.example/base.yml, and 127.0.0.1 resolves to the local or private network address 127.0.0.1. Write http://127.0.0.1:8080/gate.sh in your own config if you trust it",
        )]
    );
}
