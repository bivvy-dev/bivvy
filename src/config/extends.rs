//! Configuration inheritance resolution.
//!
//! This module handles the `extends:` configuration feature, which allows
//! configs to inherit from remote base configurations with optional
//! authentication and ETag revalidation on every run.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use anyhow::{anyhow, Result};
use reqwest::Url;

use super::connect_guard::UrlSource;
use super::entry_origin::record_entry_origins;
use super::merger::deep_merge_with_leaves;
use super::remote::{validate_auth_config_url, RemoteFetcher};
use super::requires_passed::{describe_unlisted_requirement, YamlFile};
use super::schema::{BivvyConfig, ExtendsConfig};

/// A setting in a base configuration that has to be written differently.
#[derive(Debug, thiserror::Error)]
#[error("in a base configuration from extends: {0}")]
pub struct UnreadableBaseConfig(String);

fn parse_base_config(content: &str) -> Result<BivvyConfig> {
    let problem = serde_yaml::from_str(content)
        .ok()
        .and_then(|value| describe_unlisted_requirement(&value, YamlFile::Config));
    match problem {
        Some(problem) => Err(UnreadableBaseConfig(problem).into()),
        None => Ok(serde_yaml::from_str(content)?),
    }
}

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
    #[cfg(test)]
    allow_local_nested: bool,
}

impl ExtendsResolver {
    /// Create a resolver with default settings.
    pub fn new() -> Self {
        Self {
            fetcher: RemoteFetcher::new(Duration::from_secs(30)),
            max_depth: 10,
            env_vars: HashMap::new(),
            #[cfg(test)]
            allow_local_nested: false,
        }
    }

    /// Create a resolver with a custom fetcher.
    pub fn with_fetcher(fetcher: RemoteFetcher) -> Self {
        Self {
            fetcher,
            max_depth: 10,
            env_vars: HashMap::new(),
            #[cfg(test)]
            allow_local_nested: false,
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
            #[cfg(test)]
            allow_local_nested: false,
        }
    }

    /// Let downloaded configs name local mock servers in unit tests.
    #[cfg(test)]
    fn allowing_local_nested_for_tests(mut self) -> Self {
        self.allow_local_nested = true;
        self
    }

    fn refuses_local_nested(&self) -> bool {
        #[cfg(test)]
        {
            !self.allow_local_nested
        }
        #[cfg(not(test))]
        {
            true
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
        let resolved = self.resolve_with_visited(
            config,
            None,
            &mut HashSet::new(),
            0,
            trust_check,
            &mut warnings,
        )?;
        Ok((resolved, warnings))
    }

    fn resolve_with_visited<F>(
        &self,
        config: &BivvyConfig,
        parent_url: Option<&str>,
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

        let own_origin = url_source(parent_url);
        let extends = match &config.extends {
            Some(e) if !e.is_empty() => e,
            _ => {
                let mut unextended = config.clone();
                record_entry_origins(&mut unextended, config, &own_origin, &[]);
                return Ok(unextended);
            }
        };

        let config_value = serde_yaml::to_value(config)?;
        let leaf_keys = std::collections::HashSet::from(["environments"]);
        let mut merged = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
        let mut resolved_bases = Vec::with_capacity(extends.len());

        for ext in extends {
            validate_extends_url(ext)?;
            if let Some(parent_url) = parent_url.filter(|_| self.refuses_local_nested()) {
                refuse_local_address_from_remote(&ext.url, parent_url)?;
            }
            if visited.contains(&ext.url) {
                return Err(anyhow!("Circular extends detected: {}", ext.url));
            }
            visited.insert(ext.url.clone());

            trust_check(&ext.url)?;

            let fetch_result = self.fetcher.fetch_with_options_from(
                &ext.url,
                ext.auth.as_ref(),
                &self.env_vars,
                &url_source(parent_url.filter(|_| self.refuses_local_nested())),
            )?;
            if let Some(warning) = fetch_result.warning {
                warnings.push(warning);
            }

            let base_config = parse_base_config(&fetch_result.content)?;

            let resolved_base = self.resolve_with_visited(
                &base_config,
                Some(&ext.url),
                visited,
                depth + 1,
                trust_check,
                warnings,
            )?;

            let base_value = serde_yaml::to_value(&resolved_base)?;
            merged = deep_merge_with_leaves(&merged, &base_value, &leaf_keys);
            resolved_bases.push(resolved_base);
        }

        let final_value = deep_merge_with_leaves(&merged, &config_value, &leaf_keys);
        let mut final_config: BivvyConfig = serde_yaml::from_value(final_value)?;
        final_config.extends = None;
        record_entry_origins(&mut final_config, config, &own_origin, &resolved_bases);

        Ok(final_config)
    }

    /// Get the maximum extends depth.
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }
}

fn url_source(parent_url: Option<&str>) -> UrlSource {
    match parent_url {
        Some(config_url) => UrlSource::DownloadedConfig {
            config_url: config_url.to_string(),
        },
        None => UrlSource::UserConfig,
    }
}

impl Default for ExtendsResolver {
    fn default() -> Self {
        Self::new()
    }
}

/// A problem with the address of an `extends:` URL.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExtendsUrlError {
    /// The URL is empty.
    #[error("Extends URL cannot be empty")]
    Empty,
    /// The URL does not use `http://` or `https://`.
    #[error("Extends URL must be HTTP/HTTPS: {url}")]
    NotHttp {
        /// The URL as written.
        url: String,
    },
    /// The URL points at a cloud metadata service.
    #[error("Extends URL must not reference cloud metadata addresses: {url}")]
    CloudMetadata {
        /// The URL as written.
        url: String,
    },
    /// A downloaded config names a local or private address.
    #[error("Extends URL {url} from remote config {parent_url} must not reference localhost or private network addresses")]
    LocalFromRemote {
        /// The URL as written in the downloaded config.
        url: String,
        /// The URL of the downloaded config that names it.
        parent_url: String,
    },
}

/// Check the shape of one `extends:` URL and refuse cloud metadata addresses.
///
/// Local and private addresses are allowed here, because a URL the user
/// wrote in their own config may point at an internal host.
pub(crate) fn validate_extends_url(
    ext: &ExtendsConfig,
) -> std::result::Result<(), ExtendsUrlError> {
    if ext.url.is_empty() {
        return Err(ExtendsUrlError::Empty);
    }
    if !ext.url.starts_with("http://") && !ext.url.starts_with("https://") {
        return Err(ExtendsUrlError::NotHttp {
            url: ext.url.clone(),
        });
    }
    if is_cloud_metadata_url(&ext.url) {
        return Err(ExtendsUrlError::CloudMetadata {
            url: ext.url.clone(),
        });
    }
    Ok(())
}

fn refuse_local_address_from_remote(
    url: &str,
    parent_url: &str,
) -> std::result::Result<(), ExtendsUrlError> {
    if is_local_or_private_url(url) {
        return Err(ExtendsUrlError::LocalFromRemote {
            url: url.to_string(),
            parent_url: parent_url.to_string(),
        });
    }
    Ok(())
}

/// How Bivvy treats an address a download could reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AddressClass {
    /// Reachable on the public internet.
    Public,
    /// Localhost, a loopback or unspecified address, or a private network address.
    LocalOrPrivate,
    /// A cloud metadata service.
    CloudMetadata,
}

/// Whether `url` names a cloud metadata service by host name or address.
pub(crate) fn is_cloud_metadata_url(url: &str) -> bool {
    url_address_class(url) == Some(AddressClass::CloudMetadata)
}

/// Whether `url` names localhost, a loopback or unspecified address, or a private network address.
pub(crate) fn is_local_or_private_url(url: &str) -> bool {
    url_address_class(url) == Some(AddressClass::LocalOrPrivate)
}

fn url_address_class(url: &str) -> Option<AddressClass> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    Some(match bare.parse::<IpAddr>() {
        Ok(ip) => classify_ip(ip),
        Err(_) => classify_host_name(&bare.trim_end_matches('.').to_ascii_lowercase()),
    })
}

const CLOUD_METADATA_HOSTNAMES: &[&str] = &["metadata.google.internal"];
const LOCAL_HOSTNAMES: &[&str] = &["localhost", "metadata", "instance-data"];
const LOCAL_NAME_SUFFIX: &str = ".localhost";
const ALIBABA_METADATA: Ipv4Addr = Ipv4Addr::new(100, 100, 100, 200);
const AWS_IPV6_METADATA: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

/// Classify a host name by the name alone, without resolving it.
pub(crate) fn classify_host_name(name: &str) -> AddressClass {
    if CLOUD_METADATA_HOSTNAMES.contains(&name) {
        AddressClass::CloudMetadata
    } else if LOCAL_HOSTNAMES.contains(&name) || name.ends_with(LOCAL_NAME_SUFFIX) {
        AddressClass::LocalOrPrivate
    } else {
        AddressClass::Public
    }
}

/// Classify one IP address, such as an address a host name resolved to.
pub(crate) fn classify_ip(ip: IpAddr) -> AddressClass {
    match ip {
        IpAddr::V4(ip) => classify_ipv4(ip),
        IpAddr::V6(ip) => match embedded_ipv4(ip) {
            Some(embedded) => classify_ipv4(embedded),
            None => classify_ipv6(ip),
        },
    }
}

const NAT64_PREFIX: [u16; 6] = [0x64, 0xff9b, 0, 0, 0, 0];
const IPV4_COMPATIBLE_PREFIX: [u16; 6] = [0; 6];

/// The IPv4 address carried in the last 32 bits of an IPv4-mapped
/// (`::ffff:0:0/96`), NAT64 (`64:ff9b::/96`) or IPv4-compatible (`::/96`,
/// apart from `::` and `::1`) IPv6 address.
fn embedded_ipv4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let prefix = &ip.segments()[..6];
    let is_ipv4_compatible =
        prefix == IPV4_COMPATIBLE_PREFIX && !ip.is_loopback() && !ip.is_unspecified();
    if prefix == NAT64_PREFIX || is_ipv4_compatible {
        let [.., a, b, c, d] = ip.octets();
        Some(Ipv4Addr::new(a, b, c, d))
    } else {
        ip.to_ipv4_mapped()
    }
}

/// Classify an address a host name resolved to.
///
/// Like [`classify_ip`], except that IPv6 link-local addresses count as local
/// or private: hosts on the local network, such as `.local` names, resolve
/// to them, and no cloud metadata service answers on them.
pub(crate) fn classify_resolved_ip(ip: IpAddr) -> AddressClass {
    match ip {
        IpAddr::V6(ip) if is_ipv6_link_local(&ip) => AddressClass::LocalOrPrivate,
        other => classify_ip(other),
    }
}

fn classify_ipv4(ip: Ipv4Addr) -> AddressClass {
    if ip.is_link_local() || ip == ALIBABA_METADATA {
        AddressClass::CloudMetadata
    } else if ip.is_loopback() || ip.is_unspecified() || ip.is_private() || is_shared_address(ip) {
        AddressClass::LocalOrPrivate
    } else {
        AddressClass::Public
    }
}

fn classify_ipv6(ip: Ipv6Addr) -> AddressClass {
    if ip == AWS_IPV6_METADATA || is_ipv6_link_local(&ip) {
        AddressClass::CloudMetadata
    } else if ip.is_loopback() || ip.is_unspecified() || is_ipv6_unique_local(&ip) {
        AddressClass::LocalOrPrivate
    } else {
        AddressClass::Public
    }
}

fn is_shared_address(ip: Ipv4Addr) -> bool {
    let [first, second, ..] = ip.octets();
    first == 100 && second & 0xc0 == 64
}

fn is_ipv6_link_local(ip: &Ipv6Addr) -> bool {
    ip.segments()[0] & 0xffc0 == 0xfe80
}

fn is_ipv6_unique_local(ip: &Ipv6Addr) -> bool {
    ip.segments()[0] & 0xfe00 == 0xfc00
}

/// Check every `extends:` entry before anything is downloaded.
///
/// Each URL must use HTTP or HTTPS and must not name a cloud metadata
/// address, and any `auth:` setting must use HTTPS and name a token
/// environment variable. Local and private addresses are allowed, because
/// these URLs were written in the user's own config.
pub fn validate_extends(extends: &[ExtendsConfig]) -> Result<()> {
    for ext in extends {
        validate_extends_url(ext)?;
        if let Some(ref auth) = ext.auth {
            validate_auth_config_url(&ext.url, auth)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::schema::{AuthConfig, AuthType, EnvironmentScopingConfig, ExecutionConfig};
    use super::*;
    use crate::config::{AddressRefusal, ConnectRefusal};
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
    fn validate_extends_accepts_local_and_private_urls_the_user_wrote() {
        for url in [
            "http://localhost/config.yml",
            "http://127.0.0.1/config.yml",
            "http://0.0.0.0/config.yml",
            "http://[::1]/config.yml",
            "http://10.0.0.1/config.yml",
            "http://172.16.0.1/config.yml",
            "http://192.168.1.1/config.yml",
        ] {
            assert!(
                validate_extends(&[extends_url(url)]).is_ok(),
                "expected {url} to be accepted"
            );
        }
    }

    #[test]
    fn validate_extends_blocks_metadata_ip() {
        let extends = vec![extends_url("http://169.254.169.254/latest/meta-data/")];

        let result = validate_extends(&extends);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("metadata"));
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
        let resolver = resolver.allowing_local_nested_for_tests();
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
        let resolver = resolver.allowing_local_nested_for_tests();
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
            allow_local_nested: true,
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

    #[test]
    fn validate_extends_url_refuses_cloud_metadata_addresses() {
        for url in [
            "http://169.254.169.254/latest/meta-data/",
            "http://169.254.10.20/config.yml",
            "http://[fd00:ec2::254]/latest/meta-data/",
            "http://[fe80::1]/config.yml",
            "http://[febf::1]/config.yml",
            "http://[::ffff:169.254.169.254]/config.yml",
            "http://[64:ff9b::169.254.169.254]/latest/meta-data/",
            "http://[::169.254.169.254]/latest/meta-data/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://METADATA.GOOGLE.INTERNAL./computeMetadata/v1/",
        ] {
            assert_eq!(
                validate_extends_url(&extends_url(url)),
                Err(ExtendsUrlError::CloudMetadata {
                    url: url.to_string()
                }),
                "{url}"
            );
            assert_eq!(
                ExtendsUrlError::CloudMetadata {
                    url: url.to_string()
                }
                .to_string(),
                format!("Extends URL must not reference cloud metadata addresses: {url}")
            );
        }
    }

    #[test]
    fn validate_extends_url_allows_local_and_private_addresses_written_locally() {
        for url in [
            "http://localhost/config.yml",
            "http://127.0.0.1:8080/config.yml",
            "http://10.0.0.1/config.yml",
            "http://192.168.1.1/config.yml",
            "http://[::1]/config.yml",
            "http://[fd12::1]/config.yml",
            "https://example.com/config.yml",
        ] {
            assert_eq!(validate_extends_url(&extends_url(url)), Ok(()), "{url}");
        }
    }

    #[test]
    fn validate_extends_url_reports_empty_and_non_http_urls() {
        assert_eq!(
            validate_extends_url(&extends_url("")),
            Err(ExtendsUrlError::Empty)
        );
        assert_eq!(
            ExtendsUrlError::Empty.to_string(),
            "Extends URL cannot be empty"
        );
        assert_eq!(
            validate_extends_url(&extends_url("file:///etc/base.yml")),
            Err(ExtendsUrlError::NotHttp {
                url: "file:///etc/base.yml".to_string()
            })
        );
    }

    #[test]
    fn remote_configs_may_not_name_local_or_private_addresses() {
        let parent = "https://example.com/base.yml";
        for url in [
            "http://localhost/x.yml",
            "http://LOCALHOST./x.yml",
            "http://127.0.0.1/x.yml",
            "http://127.1/x.yml",
            "http://127.255.0.9/x.yml",
            "http://0.0.0.0/x.yml",
            "http://[::1]/x.yml",
            "http://10.1.2.3/x.yml",
            "http://172.16.0.1/x.yml",
            "http://172.31.255.255/x.yml",
            "http://192.168.0.1/x.yml",
            "http://[fc00::1]/x.yml",
            "http://[fd12:3456::1]/x.yml",
            "http://[::ffff:10.0.0.1]/x.yml",
            "http://[64:ff9b::a00:5]/x.yml",
            "http://[64:ff9b::192.168.1.20]/x.yml",
            "http://[::127.0.0.1]/x.yml",
            "http://[::10.0.0.5]/x.yml",
        ] {
            let refused = refuse_local_address_from_remote(url, parent).unwrap_err();
            assert_eq!(
                refused.to_string(),
                format!("Extends URL {url} from remote config {parent} must not reference localhost or private network addresses"),
            );
        }
        for url in [
            "http://172.32.0.1/x.yml",
            "http://8.8.8.8/x.yml",
            "https://example.com/x.yml",
            "http://[2001:db8::1]/x.yml",
            "http://[64:ff9b::808:808]/x.yml",
            "http://[::8.8.8.8]/x.yml",
            "http://localhost.example.com/x.yml",
        ] {
            assert_eq!(
                refuse_local_address_from_remote(url, parent),
                Ok(()),
                "{url}"
            );
        }
    }

    #[test]
    fn nested_local_extends_from_remote_config_is_refused_before_request() {
        let server = MockServer::start();
        let nested_url = server.url("/x.yml");
        let base_url = server.url("/base.yml");
        let base_mock = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200)
                .body(format!("extends:\n  - url: {nested_url}\napp_name: Base\n"));
        });
        let nested_mock = server.mock(|when, then| {
            when.method(GET).path("/x.yml");
            then.status(200).body("app_name: Nested\n");
        });
        let config = BivvyConfig {
            extends: Some(vec![extends_url(base_url.clone())]),
            ..Default::default()
        };
        let (_temp, resolver) = resolver_with_temp();
        let mut checked = Vec::new();

        let err = resolver
            .resolve_with_trust_and_warnings(&config, &mut |url: &str| {
                checked.push(url.to_string());
                Ok(())
            })
            .unwrap_err();

        assert_eq!(
            err.downcast_ref::<ExtendsUrlError>(),
            Some(&ExtendsUrlError::LocalFromRemote {
                url: nested_url,
                parent_url: base_url.clone(),
            })
        );
        assert_eq!(checked, vec![base_url]);
        base_mock.assert_calls(1);
        nested_mock.assert_calls(0);
    }

    #[test]
    fn local_config_naming_local_server_still_resolves() {
        let server = MockServer::start();
        let base_mock = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200)
                .body("steps:\n  lint:\n    command: cargo clippy\n");
        });
        let config = BivvyConfig {
            app_name: Some("Local".to_string()),
            extends: Some(vec![extends_url(server.url("/base.yml"))]),
            ..Default::default()
        };
        let (_temp, resolver) = resolver_with_temp();

        let resolved = resolver.resolve(&config).unwrap();

        assert!(resolved.steps.contains_key("lint"));
        base_mock.assert_calls(1);
    }

    #[test]
    fn metadata_extends_in_local_config_is_refused_before_trust_check() {
        let config = BivvyConfig {
            extends: Some(vec![extends_url(
                "http://169.254.169.254/latest/meta-data/",
            )]),
            ..Default::default()
        };
        let (_temp, resolver) = resolver_with_temp();
        let mut trust_checked = false;

        let err = resolver
            .resolve_with_trust_and_warnings(&config, &mut |_: &str| {
                trust_checked = true;
                Ok(())
            })
            .unwrap_err();

        assert!(matches!(
            err.downcast_ref::<ExtendsUrlError>(),
            Some(ExtendsUrlError::CloudMetadata { .. })
        ));
        assert!(!trust_checked);
    }

    const LOCAL_ONLY_ENTRIES: &[&str] = &[
        "http://metadata/computeMetadata/v1/",
        "http://instance-data/latest/meta-data/",
        "http://INSTANCE-DATA./latest/",
        "http://100.64.0.1/x.yml",
        "http://100.100.0.1/x.yml",
        "http://100.127.255.254/x.yml",
        "http://[::ffff:100.64.0.1]/x.yml",
        "http://app.localhost/x.yml",
        "http://api.dev.LOCALHOST./x.yml",
    ];

    #[test]
    fn alibaba_metadata_address_is_refused_in_any_config() {
        for url in [
            "http://100.100.100.200/latest/meta-data/",
            "http://[::ffff:100.100.100.200]/latest/meta-data/",
        ] {
            assert_eq!(
                validate_extends_url(&extends_url(url)),
                Err(ExtendsUrlError::CloudMetadata {
                    url: url.to_string()
                }),
                "{url}"
            );
        }
    }

    #[test]
    fn local_only_entries_are_allowed_in_the_users_own_config() {
        for url in LOCAL_ONLY_ENTRIES {
            assert_eq!(validate_extends_url(&extends_url(*url)), Ok(()), "{url}");
        }
    }

    #[test]
    fn local_only_entries_are_refused_from_remote_configs() {
        let parent = "https://example.com/base.yml";
        for url in LOCAL_ONLY_ENTRIES {
            assert_eq!(
                refuse_local_address_from_remote(url, parent),
                Err(ExtendsUrlError::LocalFromRemote {
                    url: url.to_string(),
                    parent_url: parent.to_string(),
                }),
                "{url}"
            );
        }
    }

    #[test]
    fn hosts_next_to_the_new_entries_stay_public() {
        let parent = "https://example.com/base.yml";
        for url in [
            "http://100.63.255.255/x.yml",
            "http://100.128.0.0/x.yml",
            "http://metadata.example.com/x.yml",
            "http://instance-data.example.com/x.yml",
            "http://notlocalhost/x.yml",
            "http://localhost.example.com/x.yml",
        ] {
            assert_eq!(
                refuse_local_address_from_remote(url, parent),
                Ok(()),
                "{url}"
            );
            assert_eq!(validate_extends_url(&extends_url(url)), Ok(()), "{url}");
        }
    }

    fn resolver_with_internal_host(temp: &TempDir, server: &MockServer) -> ExtendsResolver {
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(5), temp.path().to_path_buf())
                .with_hosts_resolved_for_tests(&["configs.example"], *server.address())
                .with_host_resolving_for_tests(
                    "internal.example",
                    *server.address(),
                    IpAddr::from([127, 0, 0, 1]),
                );
        ExtendsResolver::with_fetcher(fetcher)
    }

    #[test]
    fn downloaded_config_naming_a_host_that_resolves_to_loopback_is_refused_before_connecting() {
        let server = MockServer::start();
        let port = server.port();
        let base_url = format!("http://configs.example:{port}/base.yml");
        let nested_url = format!("http://internal.example:{port}/x.yml");
        let base_mock = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200)
                .body(format!("extends:\n  - url: {nested_url}\napp_name: Base\n"));
        });
        let nested_mock = server.mock(|when, then| {
            when.method(GET).path("/x.yml");
            then.status(200).body("app_name: Nested\n");
        });
        let config = BivvyConfig {
            extends: Some(vec![extends_url(base_url.clone())]),
            ..Default::default()
        };
        let temp = TempDir::new().unwrap();
        let resolver = resolver_with_internal_host(&temp, &server);

        let err = resolver.resolve(&config).unwrap_err();

        assert_eq!(
            err.downcast_ref::<AddressRefusal>(),
            Some(&AddressRefusal::Connect(
                ConnectRefusal::LocalFromDownloadedConfig {
                    url: nested_url.clone(),
                    host: "internal.example".to_string(),
                    address: IpAddr::from([127, 0, 0, 1]),
                    config_url: base_url.clone(),
                }
            ))
        );
        assert_eq!(
            err.to_string(),
            format!("Refusing to connect to internal.example for {nested_url}: the URL comes from remote config {base_url}, and internal.example resolves to the local or private network address 127.0.0.1. Write {nested_url} in your own config if you trust it")
        );
        base_mock.assert_calls(1);
        nested_mock.assert_calls(0);
    }

    #[test]
    fn users_own_config_naming_a_host_that_resolves_to_loopback_still_resolves() {
        let server = MockServer::start();
        let base_mock = server.mock(|when, then| {
            when.method(GET).path("/x.yml");
            then.status(200)
                .body("steps:\n  lint:\n    command: cargo clippy\n");
        });
        let config = BivvyConfig {
            extends: Some(vec![extends_url(format!(
                "http://internal.example:{}/x.yml",
                server.port()
            ))]),
            ..Default::default()
        };
        let temp = TempDir::new().unwrap();
        let resolver = resolver_with_internal_host(&temp, &server);

        let resolved = resolver.resolve(&config).unwrap();

        assert!(resolved.steps.contains_key("lint"));
        base_mock.assert_calls(1);
    }

    fn downloaded_from(config_url: &str) -> UrlSource {
        UrlSource::DownloadedConfig {
            config_url: config_url.to_string(),
        }
    }

    fn serve_base(server: &MockServer, path: &str, body: String) {
        server.mock(|when, then| {
            when.method(GET).path(path.to_string());
            then.status(200).body(body);
        });
    }

    fn config_extending(url: String, own_yaml: &str) -> BivvyConfig {
        let mut config: BivvyConfig = serde_yaml::from_str(own_yaml).unwrap();
        config.extends = Some(vec![extends_url(url)]);
        config
    }

    #[test]
    fn scripts_and_template_sources_from_a_remote_base_record_its_url() {
        let server = MockServer::start();
        let base_url = server.url("/base.yml");
        serve_base(
            &server,
            "/base.yml",
            "scripts:\n  gate.sh:\n    url: https://scripts.example/gate.sh\ntemplate_sources:\n  - url: https://templates.example/shared.yml\n".to_string(),
        );
        let (_temp, resolver) = resolver_with_temp();

        let resolved = resolver
            .resolve(&config_extending(base_url.clone(), "app_name: Consumer\n"))
            .unwrap();

        assert_eq!(
            resolved.scripts["gate.sh"].origin,
            downloaded_from(&base_url)
        );
        assert_eq!(resolved.template_sources.len(), 1);
        assert_eq!(
            resolved.template_sources[0].origin,
            downloaded_from(&base_url)
        );
    }

    #[test]
    fn entries_the_users_config_defines_or_overrides_keep_the_user_origin() {
        let server = MockServer::start();
        let base_url = server.url("/base.yml");
        serve_base(
            &server,
            "/base.yml",
            "scripts:\n  remote.sh:\n    url: https://scripts.example/remote.sh\n  shared.sh:\n    url: https://scripts.example/shared.sh\n    executable: false\ntemplate_sources:\n  - url: https://templates.example/remote.yml\n".to_string(),
        );
        let (_temp, resolver) = resolver_with_temp();
        let own_yaml = "scripts:\n  shared.sh:\n    url: https://own.example/shared.sh\n  own.sh:\n    url: https://own.example/own.sh\ntemplate_sources:\n  - url: https://own.example/templates.yml\n";

        let resolved = resolver
            .resolve(&config_extending(base_url.clone(), own_yaml))
            .unwrap();

        assert_eq!(
            resolved.scripts["remote.sh"].origin,
            downloaded_from(&base_url)
        );
        assert_eq!(
            resolved.scripts["shared.sh"].url,
            "https://own.example/shared.sh"
        );
        assert!(!resolved.scripts["shared.sh"].executable);
        assert_eq!(resolved.scripts["shared.sh"].origin, UrlSource::UserConfig);
        assert_eq!(resolved.scripts["own.sh"].origin, UrlSource::UserConfig);
        assert_eq!(resolved.template_sources.len(), 1);
        assert_eq!(
            resolved.template_sources[0].url,
            "https://own.example/templates.yml"
        );
        assert_eq!(resolved.template_sources[0].origin, UrlSource::UserConfig);
    }

    #[test]
    fn entries_from_a_nested_base_record_the_nested_config_url() {
        let server = MockServer::start();
        let outer_url = server.url("/outer.yml");
        let inner_url = server.url("/inner.yml");
        serve_base(
            &server,
            "/outer.yml",
            format!("extends:\n  - url: {inner_url}\nscripts:\n  outer.sh:\n    url: https://scripts.example/outer.sh\n"),
        );
        serve_base(
            &server,
            "/inner.yml",
            "scripts:\n  inner.sh:\n    url: https://scripts.example/inner.sh\ntemplate_sources:\n  - url: https://templates.example/inner.yml\n".to_string(),
        );
        let (_temp, resolver) = resolver_with_temp();
        let resolver = resolver.allowing_local_nested_for_tests();

        let resolved = resolver
            .resolve(&config_extending(outer_url.clone(), "app_name: Consumer\n"))
            .unwrap();

        assert_eq!(
            resolved.scripts["outer.sh"].origin,
            downloaded_from(&outer_url)
        );
        assert_eq!(
            resolved.scripts["inner.sh"].origin,
            downloaded_from(&inner_url)
        );
        assert_eq!(
            resolved.template_sources[0].origin,
            downloaded_from(&inner_url)
        );
    }

    #[test]
    fn a_later_base_supplies_the_origin_of_entries_it_names_again() {
        let server = MockServer::start();
        let first_url = server.url("/first.yml");
        let second_url = server.url("/second.yml");
        serve_base(
            &server,
            "/first.yml",
            "scripts:\n  gate.sh:\n    url: https://first.example/gate.sh\ntemplate_sources:\n  - url: https://first.example/templates.yml\n".to_string(),
        );
        serve_base(
            &server,
            "/second.yml",
            "scripts:\n  gate.sh:\n    url: https://second.example/gate.sh\ntemplate_sources:\n  - url: https://second.example/templates.yml\n".to_string(),
        );
        let mut config: BivvyConfig = serde_yaml::from_str("app_name: Consumer\n").unwrap();
        config.extends = Some(vec![
            extends_url(first_url),
            extends_url(second_url.clone()),
        ]);
        let (_temp, resolver) = resolver_with_temp();

        let resolved = resolver.resolve(&config).unwrap();

        assert_eq!(
            resolved.scripts["gate.sh"].url,
            "https://second.example/gate.sh"
        );
        assert_eq!(
            resolved.scripts["gate.sh"].origin,
            downloaded_from(&second_url)
        );
        assert_eq!(resolved.template_sources.len(), 1);
        assert_eq!(
            resolved.template_sources[0].url,
            "https://second.example/templates.yml"
        );
        assert_eq!(
            resolved.template_sources[0].origin,
            downloaded_from(&second_url)
        );
    }

    #[test]
    fn an_outer_base_that_overrides_a_nested_entry_supplies_its_origin() {
        let server = MockServer::start();
        let outer_url = server.url("/outer.yml");
        let inner_url = server.url("/inner.yml");
        serve_base(
            &server,
            "/outer.yml",
            format!("extends:\n  - url: {inner_url}\nscripts:\n  gate.sh:\n    url: https://outer.example/gate.sh\ntemplate_sources:\n  - url: https://outer.example/templates.yml\n"),
        );
        serve_base(
            &server,
            "/inner.yml",
            "scripts:\n  gate.sh:\n    url: https://inner.example/gate.sh\ntemplate_sources:\n  - url: https://inner.example/templates.yml\n".to_string(),
        );
        let (_temp, resolver) = resolver_with_temp();
        let resolver = resolver.allowing_local_nested_for_tests();

        let resolved = resolver
            .resolve(&config_extending(outer_url.clone(), "app_name: Consumer\n"))
            .unwrap();

        assert_eq!(
            resolved.scripts["gate.sh"].url,
            "https://outer.example/gate.sh"
        );
        assert_eq!(
            resolved.scripts["gate.sh"].origin,
            downloaded_from(&outer_url)
        );
        assert_eq!(resolved.template_sources.len(), 1);
        assert_eq!(
            resolved.template_sources[0].origin,
            downloaded_from(&outer_url)
        );
    }
}
