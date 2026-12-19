//! Configuration inheritance resolution.
//!
//! This module handles the `extends:` configuration feature, which allows
//! configs to inherit from remote base configurations with optional
//! authentication and ETag revalidation on every run.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{anyhow, Result};

use super::merger::deep_merge_with_leaves;
use super::remote::{validate_auth_config_url, RemoteFetcher};
use super::schema::{BivvyConfig, ExtendsConfig};

/// Resolves configuration inheritance chains.
///
/// # Example
///
/// ```no_run
/// use bivvy::config::{BivvyConfig, ExtendsResolver};
///
/// let resolver = ExtendsResolver::new();
///
/// let config: BivvyConfig = serde_yaml::from_str(r#"
/// extends:
///   - url: https://example.com/base-config.yml
/// app_name: MyApp
/// "#).unwrap();
///
/// let resolved = resolver.resolve(&config).unwrap();
/// ```
pub struct ExtendsResolver {
    fetcher: RemoteFetcher,
    max_depth: usize,
    env_vars: HashMap<String, String>,
}

impl ExtendsResolver {
    /// Create a resolver with default settings.
    pub fn new() -> Self {
        Self {
            fetcher: RemoteFetcher::new(Duration::from_secs(30)),
            max_depth: 10,
            env_vars: HashMap::new(),
        }
    }

    /// Create a resolver with a custom fetcher.
    pub fn with_fetcher(fetcher: RemoteFetcher) -> Self {
        Self {
            fetcher,
            max_depth: 10,
            env_vars: HashMap::new(),
        }
    }

    /// Provide explicit environment variables for resolving auth tokens without
    /// mutating the process environment.
    #[cfg(test)]
    pub fn with_env_vars(mut self, env_vars: HashMap<String, String>) -> Self {
        self.env_vars = env_vars;
        self
    }

    /// Create a resolver with custom max depth.
    pub fn with_max_depth(max_depth: usize) -> Self {
        Self {
            fetcher: RemoteFetcher::default(),
            max_depth,
            env_vars: HashMap::new(),
        }
    }

    /// Resolve all extends references and merge configs.
    pub fn resolve(&self, config: &BivvyConfig) -> Result<BivvyConfig> {
        let (resolved, warnings) = self.resolve_with_trust_and_warnings(config, &mut |_| Ok(()))?;
        for warning in warnings {
            tracing::warn!("{}", warning);
        }
        Ok(resolved)
    }

    /// Resolve extends with a trust checker.
    ///
    /// The `trust_check` closure is called for each URL before it is fetched.
    /// It should return `Ok(())` if the URL is trusted, or an error to abort.
    pub fn resolve_with_trust<F>(
        &self,
        config: &BivvyConfig,
        trust_check: &mut F,
    ) -> Result<BivvyConfig>
    where
        F: FnMut(&str) -> Result<()>,
    {
        let (resolved, warnings) = self.resolve_with_trust_and_warnings(config, trust_check)?;
        for warning in warnings {
            tracing::warn!("{}", warning);
        }
        Ok(resolved)
    }

    /// Resolve extends with a trust checker and return any offline-fallback warnings.
    pub fn resolve_with_trust_and_warnings<F>(
        &self,
        config: &BivvyConfig,
        trust_check: &mut F,
    ) -> Result<(BivvyConfig, Vec<String>)>
    where
        F: FnMut(&str) -> Result<()>,
    {
        let mut warnings = Vec::new();
        let resolved =
            self.resolve_with_visited(config, &mut HashSet::new(), 0, trust_check, &mut warnings)?;
        Ok((resolved, warnings))
    }

    fn resolve_with_visited<F>(
        &self,
        config: &BivvyConfig,
        visited: &mut HashSet<String>,
        depth: usize,
        trust_check: &mut F,
        warnings: &mut Vec<String>,
    ) -> Result<BivvyConfig>
    where
        F: FnMut(&str) -> Result<()>,
    {
        if depth > self.max_depth {
            return Err(anyhow!(
                "Config extends depth exceeds maximum of {}",
                self.max_depth
            ));
        }

        let extends = match &config.extends {
            Some(e) if !e.is_empty() => e,
            _ => return Ok(config.clone()),
        };

        let config_value = serde_yaml::to_value(config)?;
        let leaf_keys = std::collections::HashSet::from(["environments"]);
        let mut merged = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());

        for ext in extends {
            if visited.contains(&ext.url) {
                return Err(anyhow!("Circular extends detected: {}", ext.url));
            }
            visited.insert(ext.url.clone());

            trust_check(&ext.url)?;

            let fetch_result =
                self.fetcher
                    .fetch_with_options(&ext.url, ext.auth.as_ref(), &self.env_vars)?;
            if let Some(warning) = fetch_result.warning {
                warnings.push(warning);
            }

            let base_config: BivvyConfig = serde_yaml::from_str(&fetch_result.content)?;

            let resolved_base =
                self.resolve_with_visited(&base_config, visited, depth + 1, trust_check, warnings)?;

            let base_value = serde_yaml::to_value(&resolved_base)?;
            merged = deep_merge_with_leaves(&merged, &base_value, &leaf_keys);
        }

        let final_value = deep_merge_with_leaves(&merged, &config_value, &leaf_keys);
        let mut final_config: BivvyConfig = serde_yaml::from_value(final_value)?;
        final_config.extends = None;

        Ok(final_config)
    }

    /// Get the maximum extends depth.
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }
}

impl Default for ExtendsResolver {
    fn default() -> Self {
        Self::new()
    }
}

const BLOCKED_HOSTS: &[&str] = &["localhost", "127.0.0.1", "0.0.0.0", "[::1]"];

const BLOCKED_IPS: &[&str] = &["169.254.169.254", "100.100.100.200"];

fn extract_host(url: &str) -> Option<String> {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host_port = without_scheme.split('/').next()?;
    let host = if host_port.starts_with('[') {
        host_port.split(']').next().map(|h| format!("{}]", h))
    } else {
        Some(host_port.split(':').next().unwrap_or(host_port).to_string())
    };
    host
}

/// Validate extends configuration.
pub fn validate_extends(extends: &[ExtendsConfig]) -> Result<()> {
    for ext in extends {
        if ext.url.is_empty() {
            return Err(anyhow!("Extends URL cannot be empty"));
        }
        if !ext.url.starts_with("http://") && !ext.url.starts_with("https://") {
            return Err(anyhow!("Extends URL must be HTTP/HTTPS: {}", ext.url));
        }
        if let Some(ref auth) = ext.auth {
            validate_auth_config_url(&ext.url, auth)?;
        }
        if let Some(host) = extract_host(&ext.url) {
            let host_lower = host.to_lowercase();
            if BLOCKED_HOSTS.iter().any(|&h| host_lower == h) {
                return Err(anyhow!(
                    "Extends URL must not reference localhost or loopback addresses: {}",
                    ext.url
                ));
            }
            if BLOCKED_IPS.iter().any(|&ip| host_lower == ip) {
                return Err(anyhow!(
                    "Extends URL must not reference internal/metadata IP addresses: {}",
                    ext.url
                ));
            }
            if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
                if ip.is_private() || ip.is_loopback() || ip.is_link_local() {
                    return Err(anyhow!(
                        "Extends URL must not reference private IP addresses: {}",
                        ext.url
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::schema::{AuthConfig, AuthType, EnvironmentScopingConfig, ExecutionConfig};
    use super::*;
    use httpmock::prelude::*;
    use tempfile::TempDir;

    fn extends_url(url: impl Into<String>) -> ExtendsConfig {
        ExtendsConfig {
            url: url.into(),
            auth: None,
        }
    }

    fn bearer_auth(token_env: &str) -> AuthConfig {
        AuthConfig {
            auth_type: AuthType::Bearer,
            token_env: token_env.to_string(),
            header: None,
        }
    }

    #[test]
    fn resolver_has_default_max_depth() {
        let resolver = ExtendsResolver::new();
        assert_eq!(resolver.max_depth(), 10);
    }

    #[test]
    fn resolver_custom_max_depth() {
        let resolver = ExtendsResolver::with_max_depth(5);
        assert_eq!(resolver.max_depth(), 5);
    }

    #[test]
    fn config_without_extends_unchanged() {
        let resolver = ExtendsResolver::new();
        let config = BivvyConfig {
            app_name: Some("test".to_string()),
            ..Default::default()
        };

        let resolved = resolver.resolve(&config).unwrap();

        assert_eq!(resolved.app_name, Some("test".to_string()));
    }

    #[test]
    fn empty_extends_unchanged() {
        let resolver = ExtendsResolver::new();
        let config = BivvyConfig {
            app_name: Some("test".to_string()),
            extends: Some(vec![]),
            ..Default::default()
        };

        let resolved = resolver.resolve(&config).unwrap();

        assert_eq!(resolved.app_name, Some("test".to_string()));
    }

    #[test]
    fn validate_extends_accepts_valid_urls() {
        let extends = vec![
            extends_url("https://example.com/config.yml"),
            extends_url("http://internal.example.com/base.yml"),
        ];

        assert!(validate_extends(&extends).is_ok());
    }

    #[test]
    fn validate_extends_rejects_plain_http_with_auth() {
        let extends = vec![ExtendsConfig {
            url: "http://example.com/config.yml".to_string(),
            auth: Some(bearer_auth("GITHUB_TOKEN")),
        }];

        let err = validate_extends(&extends).unwrap_err();
        assert!(err.to_string().contains("insecure HTTP"));
    }

    #[test]
    fn validate_extends_rejects_empty_token_env() {
        let extends = vec![ExtendsConfig {
            url: "https://api.github.com/repos/o/r/contents/base.yml".to_string(),
            auth: Some(bearer_auth("   ")),
        }];

        let err = validate_extends(&extends).unwrap_err();
        assert!(err.to_string().contains("token_env"));
    }

    #[test]
    fn validate_extends_rejects_empty_url() {
        let extends = vec![extends_url("")];

        let result = validate_extends(&extends);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("cannot be empty"));
    }

    #[test]
    fn validate_extends_rejects_non_http_url() {
        let extends = vec![extends_url("file:///etc/config.yml")];

        let result = validate_extends(&extends);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("HTTP/HTTPS"));
    }

    #[test]
    fn validate_extends_rejects_relative_path() {
        let extends = vec![extends_url("./base-config.yml")];

        let result = validate_extends(&extends);
        assert!(result.is_err());
    }

    #[test]
    fn validate_extends_blocks_localhost() {
        let extends = vec![extends_url("http://localhost/config.yml")];

        let result = validate_extends(&extends);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("localhost"));
    }

    #[test]
    fn validate_extends_blocks_127_0_0_1() {
        let extends = vec![extends_url("http://127.0.0.1/config.yml")];

        let result = validate_extends(&extends);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("localhost"));
    }

    #[test]
    fn validate_extends_blocks_metadata_ip() {
        let extends = vec![extends_url("http://169.254.169.254/latest/meta-data/")];

        let result = validate_extends(&extends);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("metadata"));
    }

    #[test]
    fn validate_extends_blocks_private_10_range() {
        let extends = vec![extends_url("http://10.0.0.1/config.yml")];

        let result = validate_extends(&extends);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("private"));
    }

    #[test]
    fn validate_extends_blocks_private_192_168_range() {
        let extends = vec![extends_url("http://192.168.1.1/config.yml")];

        let result = validate_extends(&extends);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("private"));
    }

    #[test]
    fn validate_extends_allows_public_ip() {
        let extends = vec![extends_url("https://1.2.3.4/config.yml")];

        assert!(validate_extends(&extends).is_ok());
    }

    fn resolver_with_temp() -> (TempDir, ExtendsResolver) {
        let temp = TempDir::new().unwrap();
        let cache_dir = temp.path().join("cache");
        let fetcher = RemoteFetcher::with_cache_dir(Duration::from_secs(10), cache_dir);
        (temp, ExtendsResolver::with_fetcher(fetcher))
    }

    #[test]
    fn single_extends_merges_base() {
        let server = MockServer::start();

        let base_yaml = r#"
app_name: BaseApp
steps:
  install:
    command: npm install
    title: Install dependencies
"#;

        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body(base_yaml);
        });

        let config = BivvyConfig {
            extends: Some(vec![extends_url(server.url("/base.yml"))]),
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&config).unwrap();

        assert!(resolved.steps.contains_key("install"));
        assert_eq!(
            resolved.steps["install"].execution.command,
            Some("npm install".to_string())
        );
    }

    #[test]
    fn extends_with_auth_sends_token_revalidates_and_updates_immediately() {
        let server = MockServer::start();
        let temp = TempDir::new().unwrap();
        let token_env = "BIVVY_TEST_EXTENDS_TOKEN_1";
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().join("cache"))
                .with_insecure_http_for_tests();
        let resolver = ExtendsResolver::with_fetcher(fetcher).with_env_vars(HashMap::from([(
            token_env.to_string(),
            "ghp_extends_secret_123".to_string(),
        )]));

        let url = server.url("/repos/example-org/example-config/contents/workflows/commit.yml");
        let config = BivvyConfig {
            extends: Some(vec![ExtendsConfig {
                url: url.clone(),
                auth: Some(bearer_auth(token_env)),
            }]),
            ..Default::default()
        };

        let mut mock1 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/workflows/commit.yml")
                .header("Authorization", "Bearer ghp_extends_secret_123")
                .header("Accept", "application/vnd.github.raw+json");
            then.status(200)
                .header("ETag", "\"rev1\"")
                .body("steps:\n  check:\n    command: echo v1\n");
        });

        let (resolved1, warnings1) = resolver
            .resolve_with_trust_and_warnings(&config, &mut |_| Ok(()))
            .unwrap();
        assert!(warnings1.is_empty());
        assert_eq!(
            resolved1.steps["check"].execution.command.as_deref(),
            Some("echo v1")
        );
        mock1.assert_calls(1);
        mock1.delete();

        let mut mock2 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/workflows/commit.yml")
                .header("Authorization", "Bearer ghp_extends_secret_123")
                .header("If-None-Match", "\"rev1\"");
            then.status(304);
        });

        let (resolved2, warnings2) = resolver
            .resolve_with_trust_and_warnings(&config, &mut |_| Ok(()))
            .unwrap();
        assert!(warnings2.is_empty());
        assert_eq!(
            resolved2.steps["check"].execution.command.as_deref(),
            Some("echo v1")
        );
        mock2.assert_calls(1);
        mock2.delete();

        let mut mock3 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/workflows/commit.yml")
                .header("Authorization", "Bearer ghp_extends_secret_123")
                .header("If-None-Match", "\"rev1\"");
            then.status(200)
                .header("ETag", "\"rev2\"")
                .body("steps:\n  check:\n    command: echo v2\n");
        });

        let (resolved3, warnings3) = resolver
            .resolve_with_trust_and_warnings(&config, &mut |_| Ok(()))
            .unwrap();
        assert!(warnings3.is_empty());
        assert_eq!(
            resolved3.steps["check"].execution.command.as_deref(),
            Some("echo v2")
        );
        mock3.assert_calls(1);
        mock3.delete();

        let mock4 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/workflows/commit.yml")
                .header("If-None-Match", "\"rev2\"");
            then.status(304);
        });
        let (resolved4, warnings4) = resolver
            .resolve_with_trust_and_warnings(&config, &mut |_| Ok(()))
            .unwrap();
        assert!(warnings4.is_empty());
        assert_eq!(
            resolved4.steps["check"].execution.command.as_deref(),
            Some("echo v2")
        );
        mock4.assert_calls(1);
    }

    #[test]
    fn extends_offline_fallback_returns_cached_config_and_warning() {
        let (url, handle) = crate::config::remote::serve_once_then_close(
            "/base-offline.yml",
            "steps:\n  lint:\n    command: cargo clippy\n",
            "\"v1\"",
        );

        let (_temp, resolver) = resolver_with_temp();

        let config = BivvyConfig {
            extends: Some(vec![extends_url(url)]),
            ..Default::default()
        };

        let (first, first_warnings) = resolver
            .resolve_with_trust_and_warnings(&config, &mut |_| Ok(()))
            .unwrap();
        assert!(first.steps.contains_key("lint"));
        assert!(first_warnings.is_empty());
        handle.join().unwrap();

        let (second, second_warnings) = resolver
            .resolve_with_trust_and_warnings(&config, &mut |_| Ok(()))
            .unwrap();
        assert!(second.steps.contains_key("lint"));
        assert_eq!(second_warnings.len(), 1);
        assert!(second_warnings[0].contains("out of date"));
    }

    #[test]
    fn extends_offline_without_cache_fails_clearly() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let (_temp, resolver) = resolver_with_temp();
        let config = BivvyConfig {
            extends: Some(vec![extends_url(format!(
                "http://127.0.0.1:{port}/missing.yml"
            ))]),
            ..Default::default()
        };

        let err = resolver.resolve(&config).unwrap_err().to_string();
        assert!(err.contains("Could not reach"), "got: {err}");
        assert!(err.contains("no cached copy"), "got: {err}");
    }

    #[test]
    fn extends_with_auth_over_plain_http_is_refused() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body("app_name: nope\n");
        });
        let (_temp, resolver) = resolver_with_temp();
        let config = BivvyConfig {
            extends: Some(vec![ExtendsConfig {
                url: server.url("/base.yml"),
                auth: Some(bearer_auth("BIVVY_TEST_HTTP_REFUSED_TOKEN")),
            }]),
            ..Default::default()
        };

        let err = resolver.resolve(&config).unwrap_err();
        assert!(err.to_string().contains("insecure HTTP"));
        mock.assert_calls(0);
    }

    #[test]
    fn local_overrides_base() {
        let server = MockServer::start();

        let base_yaml = r#"
app_name: BaseApp
steps:
  install:
    command: npm install
    title: Base install
"#;

        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body(base_yaml);
        });

        let mut steps = std::collections::HashMap::new();
        steps.insert(
            "install".to_string(),
            super::super::schema::StepConfig {
                execution: ExecutionConfig {
                    command: Some("yarn install".to_string()),
                    ..Default::default()
                },
                title: Some("Local install".to_string()),
                ..Default::default()
            },
        );

        let config = BivvyConfig {
            app_name: Some("LocalApp".to_string()),
            extends: Some(vec![extends_url(server.url("/base.yml"))]),
            steps,
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&config).unwrap();

        assert_eq!(resolved.app_name, Some("LocalApp".to_string()));
        assert_eq!(
            resolved.steps["install"].execution.command,
            Some("yarn install".to_string())
        );
        assert_eq!(
            resolved.steps["install"].title,
            Some("Local install".to_string())
        );
    }

    #[test]
    fn chained_extends() {
        let server = MockServer::start();

        let c_yaml = r#"
app_name: AppC
steps:
  lint:
    command: eslint .
"#;

        let b_yaml = format!(
            r#"
extends:
  - url: {}
app_name: AppB
steps:
  test:
    command: jest
"#,
            server.url("/c.yml")
        );

        server.mock(|when, then| {
            when.method(GET).path("/c.yml");
            then.status(200).body(c_yaml);
        });

        server.mock(|when, then| {
            when.method(GET).path("/b.yml");
            then.status(200).body(b_yaml);
        });

        let config = BivvyConfig {
            app_name: Some("AppA".to_string()),
            extends: Some(vec![extends_url(server.url("/b.yml"))]),
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&config).unwrap();

        assert_eq!(resolved.app_name, Some("AppA".to_string()));
        assert!(resolved.steps.contains_key("lint"));
        assert!(resolved.steps.contains_key("test"));
    }

    #[test]
    fn circular_extends_detected() {
        let server = MockServer::start();

        let b_yaml = format!(
            r#"
extends:
  - url: {}
app_name: AppB
"#,
            server.url("/a.yml")
        );

        let a_yaml = format!(
            r#"
extends:
  - url: {}
app_name: AppA
"#,
            server.url("/b.yml")
        );

        server.mock(|when, then| {
            when.method(GET).path("/a.yml");
            then.status(200).body(a_yaml);
        });

        server.mock(|when, then| {
            when.method(GET).path("/b.yml");
            then.status(200).body(b_yaml);
        });

        let config = BivvyConfig {
            extends: Some(vec![extends_url(server.url("/a.yml"))]),
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let result = resolver.resolve(&config);

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("Circular extends"),
            "Error should mention circular: {}",
            err
        );
    }

    #[test]
    fn depth_limit_enforced() {
        let server = MockServer::start();

        let depth3_yaml = "app_name: depth3\n";
        let depth2_yaml = format!(
            "extends:\n  - url: {}\napp_name: depth2\n",
            server.url("/depth3.yml")
        );
        let depth1_yaml = format!(
            "extends:\n  - url: {}\napp_name: depth1\n",
            server.url("/depth2.yml")
        );

        server.mock(|when, then| {
            when.method(GET).path("/depth3.yml");
            then.status(200).body(depth3_yaml);
        });
        server.mock(|when, then| {
            when.method(GET).path("/depth2.yml");
            then.status(200).body(depth2_yaml);
        });
        server.mock(|when, then| {
            when.method(GET).path("/depth1.yml");
            then.status(200).body(depth1_yaml);
        });

        let config = BivvyConfig {
            extends: Some(vec![extends_url(server.url("/depth1.yml"))]),
            ..Default::default()
        };

        let temp = TempDir::new().unwrap();
        let cache_dir = temp.path().join("cache");
        let fetcher = RemoteFetcher::with_cache_dir(Duration::from_secs(10), cache_dir);
        let resolver = ExtendsResolver {
            fetcher,
            max_depth: 2,
            env_vars: HashMap::new(),
        };

        let result = resolver.resolve(&config);

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("depth exceeds"),
            "Error should mention depth: {}",
            err
        );
    }

    #[test]
    fn unreachable_url_reports_which_url() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/good.yml");
            then.status(200).body("app_name: good\n");
        });

        server.mock(|when, then| {
            when.method(GET).path("/bad.yml");
            then.status(404).body("Not Found");
        });

        let config = BivvyConfig {
            extends: Some(vec![
                extends_url(server.url("/good.yml")),
                extends_url(server.url("/bad.yml")),
            ]),
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let result = resolver.resolve(&config);

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("404"), "Error should contain 404: {}", err);
    }

    #[test]
    fn invalid_yaml_response() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/invalid.yml");
            then.status(200).body("not: valid: yaml: [{{{{");
        });

        let config = BivvyConfig {
            extends: Some(vec![extends_url(server.url("/invalid.yml"))]),
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let result = resolver.resolve(&config);

        assert!(result.is_err());
    }

    #[test]
    fn extends_cleared_from_result() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body("app_name: base\n");
        });

        let config = BivvyConfig {
            extends: Some(vec![extends_url(server.url("/base.yml"))]),
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&config).unwrap();

        assert!(resolved.extends.is_none());
    }

    #[test]
    fn multiple_extends_merge_in_order() {
        let server = MockServer::start();

        let first_yaml = r#"
app_name: First
steps:
  step_a:
    command: from-first
  step_shared:
    command: from-first
"#;

        let second_yaml = r#"
app_name: Second
steps:
  step_b:
    command: from-second
  step_shared:
    command: from-second
"#;

        server.mock(|when, then| {
            when.method(GET).path("/first.yml");
            then.status(200).body(first_yaml);
        });

        server.mock(|when, then| {
            when.method(GET).path("/second.yml");
            then.status(200).body(second_yaml);
        });

        let config = BivvyConfig {
            extends: Some(vec![
                extends_url(server.url("/first.yml")),
                extends_url(server.url("/second.yml")),
            ]),
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&config).unwrap();

        assert!(resolved.steps.contains_key("step_a"));
        assert!(resolved.steps.contains_key("step_b"));
        assert_eq!(
            resolved.steps["step_shared"].execution.command,
            Some("from-second".to_string())
        );
    }

    #[test]
    fn extends_env_override_replaces_ci_block() {
        let server = MockServer::start();

        let base_yaml = r#"
app_name: BaseApp
steps:
  db:
    command: "db-setup"
    environments:
      ci:
        command: "pg_isready"
        env:
          A: "1"
"#;

        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body(base_yaml);
        });

        let mut steps = std::collections::HashMap::new();
        let mut envs = std::collections::HashMap::new();
        let mut env_vars = std::collections::HashMap::new();
        env_vars.insert("FOO".to_string(), Some("1".to_string()));
        envs.insert(
            "ci".to_string(),
            super::super::schema::StepEnvironmentOverride {
                env: env_vars,
                ..Default::default()
            },
        );
        steps.insert(
            "db".to_string(),
            super::super::schema::StepConfig {
                scoping: EnvironmentScopingConfig {
                    environments: envs,
                    ..Default::default()
                },
                ..Default::default()
            },
        );

        let config = BivvyConfig {
            extends: Some(vec![extends_url(server.url("/base.yml"))]),
            steps,
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&config).unwrap();

        let ci = &resolved.steps["db"].scoping.environments["ci"];
        assert_eq!(ci.env.get("FOO"), Some(&Some("1".to_string())));
        assert!(ci.command.is_none());
        assert!(!ci.env.contains_key("A"));
    }

    #[test]
    fn extends_env_override_adds_new_environment() {
        let server = MockServer::start();

        let base_yaml = r#"
app_name: BaseApp
steps:
  db:
    command: "db-setup"
    environments:
      ci:
        command: "ci-cmd"
"#;

        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body(base_yaml);
        });

        let mut steps = std::collections::HashMap::new();
        let mut envs = std::collections::HashMap::new();
        envs.insert(
            "staging".to_string(),
            super::super::schema::StepEnvironmentOverride {
                command: Some("staging-cmd".to_string()),
                ..Default::default()
            },
        );
        steps.insert(
            "db".to_string(),
            super::super::schema::StepConfig {
                scoping: EnvironmentScopingConfig {
                    environments: envs,
                    ..Default::default()
                },
                ..Default::default()
            },
        );

        let config = BivvyConfig {
            extends: Some(vec![extends_url(server.url("/base.yml"))]),
            steps,
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&config).unwrap();

        assert_eq!(
            resolved.steps["db"].scoping.environments["ci"].command,
            Some("ci-cmd".to_string())
        );
        assert_eq!(
            resolved.steps["db"].scoping.environments["staging"].command,
            Some("staging-cmd".to_string())
        );
    }

    #[test]
    fn extends_env_override_preserves_unmentioned_environments() {
        let server = MockServer::start();

        let base_yaml = r#"
app_name: BaseApp
steps:
  db:
    command: "db-setup"
    environments:
      ci:
        command: "ci-cmd"
      staging:
        command: "staging-cmd"
"#;

        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body(base_yaml);
        });

        let mut steps = std::collections::HashMap::new();
        let mut envs = std::collections::HashMap::new();
        envs.insert(
            "ci".to_string(),
            super::super::schema::StepEnvironmentOverride {
                command: Some("new-ci-cmd".to_string()),
                ..Default::default()
            },
        );
        steps.insert(
            "db".to_string(),
            super::super::schema::StepConfig {
                scoping: EnvironmentScopingConfig {
                    environments: envs,
                    ..Default::default()
                },
                ..Default::default()
            },
        );

        let config = BivvyConfig {
            extends: Some(vec![extends_url(server.url("/base.yml"))]),
            steps,
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&config).unwrap();

        assert_eq!(
            resolved.steps["db"].scoping.environments["ci"].command,
            Some("new-ci-cmd".to_string())
        );
        assert_eq!(
            resolved.steps["db"].scoping.environments["staging"].command,
            Some("staging-cmd".to_string())
        );
    }

    #[test]
    fn extends_only_environments_replaces_list() {
        let server = MockServer::start();

        let base_yaml = r#"
app_name: BaseApp
steps:
  db:
    command: "db-setup"
    only_environments:
      - dev
"#;

        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body(base_yaml);
        });

        let mut steps = std::collections::HashMap::new();
        steps.insert(
            "db".to_string(),
            super::super::schema::StepConfig {
                scoping: EnvironmentScopingConfig {
                    only_environments: vec!["dev".to_string(), "ci".to_string()],
                    ..Default::default()
                },
                ..Default::default()
            },
        );

        let config = BivvyConfig {
            extends: Some(vec![extends_url(server.url("/base.yml"))]),
            steps,
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&config).unwrap();

        assert_eq!(
            resolved.steps["db"].scoping.only_environments,
            vec!["dev".to_string(), "ci".to_string()]
        );
    }

    #[test]
    fn extends_child_yaml_replaces_parent_ci_environment_block() {
        let server = MockServer::start();

        let parent_yaml = r#"
app_name: ParentApp
steps:
  setup:
    command: "parent-default-cmd"
    environments:
      ci:
        command: "parent-ci-cmd"
        env:
          PARENT_VAR: "from-parent"
"#;

        server.mock(|when, then| {
            when.method(GET).path("/parent.yml");
            then.status(200).body(parent_yaml);
        });

        let child_yaml = format!(
            r#"
extends:
  - url: {}
app_name: ChildApp
steps:
  setup:
    environments:
      ci:
        command: "child-ci-cmd"
"#,
            server.url("/parent.yml")
        );

        let child_config: BivvyConfig = serde_yaml::from_str(&child_yaml).unwrap();

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&child_config).unwrap();

        assert_eq!(resolved.app_name, Some("ChildApp".to_string()));
        let ci = &resolved.steps["setup"].scoping.environments["ci"];
        assert_eq!(ci.command, Some("child-ci-cmd".to_string()));
        assert!(!ci.env.contains_key("PARENT_VAR"));
        assert_eq!(
            resolved.steps["setup"].execution.command,
            Some("parent-default-cmd".to_string())
        );
    }

    #[test]
    fn extends_inherits_only_environments_when_unset() {
        let server = MockServer::start();

        let base_yaml = r#"
app_name: BaseApp
steps:
  db:
    command: "db-setup"
    only_environments:
      - dev
"#;

        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body(base_yaml);
        });

        let mut steps = std::collections::HashMap::new();
        steps.insert(
            "db".to_string(),
            super::super::schema::StepConfig {
                execution: ExecutionConfig {
                    command: Some("custom-cmd".to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
        );

        let config = BivvyConfig {
            extends: Some(vec![extends_url(server.url("/base.yml"))]),
            steps,
            ..Default::default()
        };

        let (_temp, resolver) = resolver_with_temp();
        let resolved = resolver.resolve(&config).unwrap();

        assert_eq!(
            resolved.steps["db"].execution.command,
            Some("custom-cmd".to_string())
        );
        assert_eq!(
            resolved.steps["db"].scoping.only_environments,
            vec!["dev".to_string()]
        );
    }
}
