//! Remote configuration and script fetching.
//!
//! This module fetches remote YAML configurations and scripts over HTTP/HTTPS
//! with ETag-based conditional revalidation on every run, optional token
//! authentication over HTTPS, GitHub Contents API support, and offline
//! fallback to the last downloaded copy with a warning.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::address_refusal::{address_refusal_in, AddressRefusal};
use super::connect_guard::{ConnectGuard, HostLookup, UrlSource};
use super::redirect_guard::redirect_policy;
use super::schema::{AuthConfig, AuthType};

pub(crate) const DEFAULT_MAX_RESPONSE_SIZE: u64 = 10 * 1024 * 1024;
pub(crate) const GITHUB_RAW_ACCEPT: &str = "application/vnd.github.raw+json";
pub(crate) const GITHUB_API_VERSION: &str = "2022-11-28";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Outcome status of a conditional remote fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchStatus {
    /// Fresh content was downloaded from the remote server (HTTP 2xx).
    Downloaded,
    /// Server confirmed cached content is still current (HTTP 304).
    NotModified,
    /// Server could not be reached; cached copy was returned with a warning.
    OfflineFallback,
}

/// Result of fetching a remote file with ETag revalidation.
#[derive(Debug, Clone)]
pub struct FetchResult {
    /// File contents.
    pub content: String,
    /// How the content was obtained.
    pub status: FetchStatus,
    /// ETag associated with this content, if provided by the server.
    pub etag: Option<String>,
    /// Warning message when falling back to an offline cached copy.
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RemoteCacheMetadata {
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_modified: Option<String>,
}

/// Returns true when `url` targets GitHub's repository Contents API
/// (`/repos/{owner}/{repo}/contents/{path}` or GitHub Enterprise
/// `/api/v3/repos/{owner}/{repo}/contents/{path}`).
pub fn is_github_contents_api_url(url: &str) -> bool {
    let Some(without_scheme) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };

    let without_query = without_scheme
        .split(['?', '#'])
        .next()
        .unwrap_or(without_scheme);

    let Some(slash_idx) = without_query.find('/') else {
        return false;
    };
    let path = &without_query[slash_idx..];

    (path.starts_with("/repos/") || path.starts_with("/api/v3/repos/"))
        && path.contains("/contents/")
}

/// Scrub secret token values from any string before logging or returning errors.
pub fn sanitize_secret(text: &str, secret: Option<&str>) -> String {
    match secret {
        Some(value) if !value.is_empty() => text.replace(value, "[REDACTED]"),
        _ => text.to_string(),
    }
}

/// Default cache directory for fetched remote scripts.
pub fn default_scripts_cache_dir() -> PathBuf {
    crate::sys::cache_dir()
        .unwrap_or_else(|| PathBuf::from("~/.cache"))
        .join("bivvy")
        .join("remote-scripts")
}

/// Fetches remote configuration and script files with ETag revalidation.
///
/// Every fetch checks the remote server for changes using `If-None-Match`
/// (or `If-Modified-Since`) with no time-based cache expiry. If the remote
/// cannot be reached and a cached copy exists, the cached copy is returned
/// alongside a warning.
///
/// # Example
///
/// ```no_run
/// use bivvy::config::RemoteFetcher;
/// use std::time::Duration;
///
/// let fetcher = RemoteFetcher::new(Duration::from_secs(30));
/// let content = fetcher.fetch("https://example.com/config.yml").unwrap();
/// ```
pub struct RemoteFetcher {
    timeout: Duration,
    cache_dir: PathBuf,
    host_lookup: HostLookup,
    max_response_size: u64,
    #[cfg(test)]
    allow_insecure_http: bool,
}

/// Attach GitHub Contents API raw-content headers when `url` targets GitHub's file API.
pub(crate) fn apply_github_headers(
    request: reqwest::blocking::RequestBuilder,
    url: &str,
) -> reqwest::blocking::RequestBuilder {
    if is_github_contents_api_url(url) {
        request
            .header("Accept", GITHUB_RAW_ACCEPT)
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
    } else {
        request
    }
}

/// Extract `(etag, last_modified)` header values from an HTTP response.
pub(crate) fn extract_cache_validators(
    headers: &reqwest::header::HeaderMap,
) -> (Option<String>, Option<String>) {
    let etag = headers
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let last_modified = headers
        .get("last-modified")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    (etag, last_modified)
}

/// Validate that an authenticated request URL uses `https://`.
pub(crate) fn validate_auth_https_url(url: &str) -> Result<()> {
    if !url.starts_with("https://") {
        return Err(anyhow!(
            "Refusing to send auth headers over insecure HTTP: {}. Use HTTPS instead",
            url
        ));
    }
    Ok(())
}

/// A problem with the `auth:` settings of a remote URL.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthConfigError {
    /// Auth headers would be sent over plain HTTP.
    #[error("Refusing to send auth headers over insecure HTTP: {url}. Use HTTPS instead")]
    InsecureUrl {
        /// The URL that does not use HTTPS.
        url: String,
    },
    /// `token_env` is empty.
    #[error("Authentication for {url} must specify a non-empty token_env")]
    EmptyTokenEnv {
        /// The URL whose auth settings name no token variable.
        url: String,
    },
}

/// Validate that an authenticated configuration entry uses `https://` and a non-empty `token_env`.
pub(crate) fn validate_auth_config_url(
    url: &str,
    auth: &AuthConfig,
) -> std::result::Result<(), AuthConfigError> {
    if !url.starts_with("https://") {
        return Err(AuthConfigError::InsecureUrl {
            url: url.to_string(),
        });
    }
    if auth.token_env.trim().is_empty() {
        return Err(AuthConfigError::EmptyTokenEnv {
            url: url.to_string(),
        });
    }
    Ok(())
}

/// Validate a redirect target for an authenticated request, rejecting excessive
/// redirects, HTTPS-to-HTTP downgrades, and cross-host/cross-port redirects so
/// custom authentication headers are never forwarded to another origin.
pub(crate) fn validate_auth_redirect(
    original: &reqwest::Url,
    target: &reqwest::Url,
    previous_redirects: usize,
    require_https: bool,
) -> std::result::Result<(), &'static str> {
    if previous_redirects >= 10 {
        return Err("too many redirects");
    }
    if require_https && target.scheme() != "https" {
        return Err("refusing to follow redirect from HTTPS to insecure HTTP");
    }
    if target.host_str() != original.host_str()
        || target.port_or_known_default() != original.port_or_known_default()
    {
        return Err("refusing to follow authenticated redirect to a different host or port");
    }
    Ok(())
}

/// Build an HTTP client for one download with Bivvy's `User-Agent`, timeout,
/// redirect rules, optional same-origin/HTTPS redirect protection for
/// authenticated requests, and `guard` as its DNS resolver.
pub(crate) fn build_http_client(
    timeout: Duration,
    auth_redirects: bool,
    require_https_redirects: bool,
    guard: ConnectGuard,
) -> reqwest::Result<reqwest::blocking::Client> {
    let guard = Arc::new(guard);
    let builder = reqwest::blocking::Client::builder()
        .user_agent("bivvy")
        .timeout(timeout)
        .redirect(redirect_policy(
            auth_redirects,
            require_https_redirects,
            Arc::clone(&guard),
        ))
        .dns_resolver(guard);
    #[cfg(test)]
    let builder = builder.no_proxy();
    builder.build()
}

/// Spawn a single-request local HTTP server that serves `body` with `etag` once
/// and then closes its socket so subsequent requests fail with connection refused.
#[cfg(test)]
pub(crate) fn serve_once_then_close(
    path: &str,
    body: &str,
    etag: &str,
) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        etag,
        body
    );
    let handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    return;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return,
            }
        }
    });
    (format!("http://127.0.0.1:{port}{path}"), handle)
}

impl RemoteFetcher {
    /// Create a fetcher with the specified timeout using the default cache directory.
    pub fn new(timeout: Duration) -> Self {
        let cache_dir = crate::sys::cache_dir()
            .unwrap_or_else(|| PathBuf::from("~/.cache"))
            .join("bivvy")
            .join("remote-configs");

        Self::with_cache_dir(timeout, cache_dir)
    }

    /// Create a fetcher with a custom cache directory.
    pub fn with_cache_dir(timeout: Duration, cache_dir: PathBuf) -> Self {
        Self {
            timeout,
            cache_dir,
            host_lookup: HostLookup::default(),
            max_response_size: DEFAULT_MAX_RESPONSE_SIZE,
            #[cfg(test)]
            allow_insecure_http: false,
        }
    }

    /// Create a fetcher with a custom cache directory for remote scripts.
    pub fn for_scripts(timeout: Duration) -> Self {
        Self::with_cache_dir(timeout, default_scripts_cache_dir())
    }

    /// Allow plain HTTP with auth headers in unit tests against a local mock server.
    #[cfg(test)]
    pub fn with_insecure_http_for_tests(mut self) -> Self {
        self.allow_insecure_http = true;
        self
    }

    /// Resolve each of `hosts` to `address` in unit tests, so a mock server can stand in for public hosts.
    #[cfg(test)]
    pub fn with_hosts_resolved_for_tests(
        mut self,
        hosts: &[&str],
        address: std::net::SocketAddr,
    ) -> Self {
        self.host_lookup = self.host_lookup.with_public_stand_ins(hosts, address);
        self
    }

    /// Send requests for `host` to `connect_to` in unit tests, judging `host` as resolving to `resolves_to`.
    #[cfg(test)]
    pub(crate) fn with_host_resolving_for_tests(
        mut self,
        host: &str,
        connect_to: std::net::SocketAddr,
        resolves_to: std::net::IpAddr,
    ) -> Self {
        self.host_lookup = self
            .host_lookup
            .with_stand_in(host, connect_to, resolves_to);
        self
    }

    /// Make each lookup of `host` take `delay` before sending its requests to `connect_to` as a public host, in unit tests.
    #[cfg(test)]
    pub(crate) fn with_slow_host_for_tests(
        mut self,
        host: &str,
        delay: Duration,
        connect_to: std::net::SocketAddr,
    ) -> Self {
        self.host_lookup = self.host_lookup.with_slow_stand_in(
            host,
            delay,
            connect_to,
            std::net::IpAddr::from([203, 0, 113, 10]),
        );
        self
    }

    /// Set a custom maximum response size in unit tests.
    #[cfg(test)]
    pub fn with_max_response_size_for_tests(mut self, max_bytes: u64) -> Self {
        self.max_response_size = max_bytes;
        self
    }

    /// Get the cache directory root.
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    fn allows_insecure_http(&self) -> bool {
        #[cfg(test)]
        {
            self.allow_insecure_http
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    fn client_for(
        &self,
        url: &str,
        source: &UrlSource,
        authenticated: bool,
    ) -> Result<reqwest::blocking::Client> {
        let guard = ConnectGuard::new(url, source.clone(), self.host_lookup.clone());
        guard
            .check_before_connecting()
            .map_err(AddressRefusal::from)?;
        let require_https_redirects = authenticated && !self.allows_insecure_http();
        build_http_client(self.timeout, authenticated, require_https_redirects, guard)
            .map_err(|e| anyhow!("Failed to create HTTP client for {}: {}", url, e))
    }

    fn validate_auth_scheme(&self, url: &str) -> Result<()> {
        if self.allows_insecure_http() {
            return Ok(());
        }
        validate_auth_https_url(url)
    }

    /// Fetch a remote file using ETag revalidation without authentication.
    pub fn fetch(&self, url: &str) -> Result<String> {
        let result = self.fetch_with_options(url, None, &HashMap::new())?;
        if let Some(ref warning) = result.warning {
            tracing::warn!("{}", warning);
        }
        Ok(result.content)
    }

    /// Fetch a remote file unconditionally, bypassing conditional headers and cache.
    pub fn fetch_fresh(&self, url: &str) -> Result<String> {
        let client = self.client_for(url, &UrlSource::UserConfig, false)?;
        let request = apply_github_headers(client.get(url), url);

        let response = request
            .send()
            .map_err(|e| refused_address_or(e, |e| anyhow!("Failed to fetch {}: {}", url, e)))?;

        if !response.status().is_success() {
            return Err(anyhow!("HTTP {} fetching {}", response.status(), url));
        }

        self.read_checked_body(response, url, None)
    }

    /// Fetch with an explicit authentication header, bypassing the cache.
    ///
    /// Requires HTTPS to prevent credential leakage over plain HTTP.
    pub fn fetch_with_auth(&self, url: &str, auth: &AuthHeader) -> Result<String> {
        self.validate_auth_scheme(url)?;

        let client = self.client_for(url, &UrlSource::UserConfig, true)?;
        let request = apply_github_headers(
            client
                .get(url)
                .header(&auth.header_name, &auth.header_value),
            url,
        );

        let response = request.send().map_err(|e| {
            refused_address_or(e, |e| {
                let msg = sanitize_secret(&e.to_string(), Some(auth.secret_value()));
                anyhow!("Failed to fetch {}: {}", url, msg)
            })
        })?;

        if !response.status().is_success() {
            return Err(anyhow!("HTTP {} fetching {}", response.status(), url));
        }

        self.read_checked_body(response, url, Some(auth.secret_value()))
    }

    /// Fetch a remote file with optional authentication and ETag revalidation.
    ///
    /// Every invocation asks the server whether the file changed via
    /// `If-None-Match` (or `If-Modified-Since`). Unchanged files (`304`) reuse
    /// the cached copy without downloading the body again; changed files (`200`)
    /// update the cache immediately. When the server cannot be reached, an
    /// existing cached copy is returned with a warning; if no cached copy
    /// exists, an error is returned.
    pub fn fetch_with_options(
        &self,
        url: &str,
        auth: Option<&AuthConfig>,
        env_vars: &HashMap<String, String>,
    ) -> Result<FetchResult> {
        self.fetch_with_options_from(url, auth, env_vars, &UrlSource::UserConfig)
    }

    /// Fetch like [`RemoteFetcher::fetch_with_options`], applying the address
    /// rules for a URL written in `source` to every host the download connects to.
    pub(crate) fn fetch_with_options_from(
        &self,
        url: &str,
        auth: Option<&AuthConfig>,
        env_vars: &HashMap<String, String>,
        source: &UrlSource,
    ) -> Result<FetchResult> {
        let auth_header = match auth {
            Some(auth_cfg) => {
                self.validate_auth_scheme(url)?;
                Some(resolve_auth_config(auth_cfg, url, env_vars)?)
            }
            None => None,
        };

        let secret = auth_header.as_ref().map(|h| h.secret_value());
        let cached_content = self.read_cached_content(url)?;
        let cached_meta = self.read_cached_metadata(url)?;

        let client = self.client_for(url, source, auth_header.is_some())?;
        let mut request = apply_github_headers(client.get(url), url);

        if let Some(ref header) = auth_header {
            request = request.header(&header.header_name, &header.header_value);
        }

        if cached_content.is_some() {
            if let Some(ref meta) = cached_meta {
                if let Some(ref etag) = meta.etag {
                    request = request.header("If-None-Match", etag);
                } else if let Some(ref last_modified) = meta.last_modified {
                    request = request.header("If-Modified-Since", last_modified);
                }
            }
        }

        let response = match request.send() {
            Ok(resp) => resp,
            Err(err) => {
                if let Some(refusal) = address_refusal_in(&err) {
                    return Err(refusal.into());
                }
                let sanitized = sanitize_secret(&err.to_string(), secret);
                return self.handle_unreachable(url, cached_content, cached_meta, &sanitized);
            }
        };

        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            if let Some(content) = cached_content {
                return Ok(FetchResult {
                    content,
                    status: FetchStatus::NotModified,
                    etag: cached_meta.and_then(|m| m.etag),
                    warning: None,
                });
            }
            let content = self.fetch_unconditional(url, auth_header.as_ref(), source)?;
            return Ok(FetchResult {
                content,
                status: FetchStatus::Downloaded,
                etag: None,
                warning: None,
            });
        }

        if !response.status().is_success() {
            let status = response.status();
            let hint = match (status.as_u16(), auth) {
                (401 | 403, Some(cfg)) => format!(
                    " (check that '{}' is valid and has permission to access this repository)",
                    cfg.token_env
                ),
                (404, Some(cfg)) => format!(
                    " (check that the URL exists and '{}' has access to the repository)",
                    cfg.token_env
                ),
                _ => String::new(),
            };
            return Err(anyhow!("HTTP {} fetching {}{}", status, url, hint));
        }

        let (etag, last_modified) = extract_cache_validators(response.headers());

        let content = match self.read_checked_body(response, url, secret) {
            Ok(body) => body,
            Err(err) => {
                let sanitized = sanitize_secret(&err.to_string(), secret);
                if sanitized.contains("Response too large") {
                    return Err(anyhow!("{}", sanitized));
                }
                return self.handle_unreachable(url, cached_content, cached_meta, &sanitized);
            }
        };

        self.save_cache_with_meta(
            url,
            &content,
            &RemoteCacheMetadata {
                url: url.to_string(),
                etag: etag.clone(),
                last_modified,
            },
        )?;

        Ok(FetchResult {
            content,
            status: FetchStatus::Downloaded,
            etag,
            warning: None,
        })
    }

    fn fetch_unconditional(
        &self,
        url: &str,
        auth_header: Option<&AuthHeader>,
        source: &UrlSource,
    ) -> Result<String> {
        let client = self.client_for(url, source, auth_header.is_some())?;
        let secret = auth_header.as_ref().map(|h| h.secret_value());

        let mut request = apply_github_headers(client.get(url), url);
        if let Some(header) = auth_header {
            request = request.header(&header.header_name, &header.header_value);
        }

        let response = request.send().map_err(|e| {
            refused_address_or(e, |e| {
                let msg = sanitize_secret(&e.to_string(), secret);
                anyhow!(
                    "Could not reach {} and no cached copy is available: {}",
                    url,
                    msg
                )
            })
        })?;

        if !response.status().is_success() {
            return Err(anyhow!("HTTP {} fetching {}", response.status(), url));
        }

        let (etag, last_modified) = extract_cache_validators(response.headers());

        let content = self.read_checked_body(response, url, secret)?;
        self.save_cache_with_meta(
            url,
            &content,
            &RemoteCacheMetadata {
                url: url.to_string(),
                etag,
                last_modified,
            },
        )?;
        Ok(content)
    }

    fn handle_unreachable(
        &self,
        url: &str,
        cached_content: Option<String>,
        cached_meta: Option<RemoteCacheMetadata>,
        reason: &str,
    ) -> Result<FetchResult> {
        if let Some(content) = cached_content {
            let warning = format!(
                "Could not reach {} ({}); using cached copy, which may be out of date.",
                url, reason
            );
            Ok(FetchResult {
                content,
                status: FetchStatus::OfflineFallback,
                etag: cached_meta.and_then(|m| m.etag),
                warning: Some(warning),
            })
        } else {
            Err(anyhow!(
                "Could not reach {} and no cached copy is available: {}",
                url,
                reason
            ))
        }
    }

    fn read_checked_body(
        &self,
        response: reqwest::blocking::Response,
        url: &str,
        secret: Option<&str>,
    ) -> Result<String> {
        if let Some(len) = response.content_length() {
            if len > self.max_response_size {
                return Err(anyhow!(
                    "Response too large ({} bytes, max {} bytes) from {}",
                    len,
                    self.max_response_size,
                    url
                ));
            }
        }

        let content = response.text().map_err(|e| {
            let msg = sanitize_secret(&e.to_string(), secret);
            anyhow!("Failed to read response from {}: {}", url, msg)
        })?;

        if content.len() as u64 > self.max_response_size {
            return Err(anyhow!(
                "Response too large ({} bytes, max {} bytes) from {}",
                content.len(),
                self.max_response_size,
                url
            ));
        }

        Ok(content)
    }

    fn read_cached_content(&self, url: &str) -> Result<Option<String>> {
        let cache_path = self.cache_path(url);
        if cache_path.exists() {
            let content = std::fs::read_to_string(&cache_path)?;
            Ok(Some(content))
        } else {
            Ok(None)
        }
    }

    fn read_cached_metadata(&self, url: &str) -> Result<Option<RemoteCacheMetadata>> {
        let meta_path = self.meta_path(url);
        if !meta_path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&meta_path)?;
        Ok(serde_json::from_str(&raw).ok())
    }

    fn save_cache_with_meta(
        &self,
        url: &str,
        content: &str,
        meta: &RemoteCacheMetadata,
    ) -> Result<()> {
        let cache_path = self.cache_path(url);
        let meta_path = self.meta_path(url);
        if let Some(parent) = cache_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        atomic_write(&cache_path, content.as_bytes())?;
        let meta_json = serde_json::to_string_pretty(meta)?;
        atomic_write(&meta_path, meta_json.as_bytes())?;
        Ok(())
    }

    fn url_hash(url: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(url.as_bytes());
        hex::encode(hasher.finalize())
    }

    fn cache_path(&self, url: &str) -> PathBuf {
        self.cache_dir.join(format!("{}.yml", Self::url_hash(url)))
    }

    fn meta_path(&self, url: &str) -> PathBuf {
        self.cache_dir
            .join(format!("{}.meta.json", Self::url_hash(url)))
    }

    /// Clear the cache for a specific URL.
    pub fn clear_cache(&self, url: &str) -> Result<()> {
        let cache_path = self.cache_path(url);
        if cache_path.exists() {
            std::fs::remove_file(&cache_path)?;
        }
        let meta_path = self.meta_path(url);
        if meta_path.exists() {
            std::fs::remove_file(&meta_path)?;
        }
        Ok(())
    }

    /// Clear all cached configurations.
    pub fn clear_all_cache(&self) -> Result<()> {
        if self.cache_dir.exists() {
            std::fs::remove_dir_all(&self.cache_dir)?;
        }
        Ok(())
    }

    /// Get the request timeout.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}

fn refused_address_or(
    error: reqwest::Error,
    describe: impl FnOnce(&reqwest::Error) -> anyhow::Error,
) -> anyhow::Error {
    match address_refusal_in(&error) {
        Some(refusal) => refusal.into(),
        None => describe(&error),
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("Cache path has no parent directory: {}", path.display()))?;
    std::fs::create_dir_all(parent)?;
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("cache");
    let temp_path = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));
    std::fs::write(&temp_path, bytes)?;
    if let Err(err) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(err.into());
    }
    Ok(())
}

impl Default for RemoteFetcher {
    fn default() -> Self {
        Self::new(Duration::from_secs(30))
    }
}

/// Authentication header for remote fetching.
///
/// The `Debug` implementation redacts `header_value` so tokens are never
/// written to logs or formatted diagnostics.
#[derive(Clone)]
pub struct AuthHeader {
    /// Header name (e.g., "Authorization").
    pub header_name: String,
    /// Header value (e.g., "Bearer token123").
    pub header_value: String,
    raw_token: String,
}

impl fmt::Debug for AuthHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthHeader")
            .field("header_name", &self.header_name)
            .field("header_value", &"[REDACTED]")
            .finish()
    }
}

impl AuthHeader {
    /// Create a Bearer token auth header.
    pub fn bearer(token: &str) -> Self {
        Self {
            header_name: "Authorization".to_string(),
            header_value: format!("Bearer {}", token),
            raw_token: token.to_string(),
        }
    }

    /// Create a custom header auth.
    pub fn custom(name: impl Into<String>, value: impl Into<String>) -> Self {
        let val = value.into();
        Self {
            header_name: name.into(),
            header_value: val.clone(),
            raw_token: val,
        }
    }

    /// Raw secret token value for redacting from errors and logs.
    pub fn secret_value(&self) -> &str {
        &self.raw_token
    }
}

/// Resolve an [`AuthConfig`] into an [`AuthHeader`], failing clearly if the
/// configured environment variable is missing or empty.
pub fn resolve_auth_config(
    auth: &AuthConfig,
    url: &str,
    env_vars: &HashMap<String, String>,
) -> Result<AuthHeader> {
    if auth.token_env.trim().is_empty() {
        return Err(anyhow!(
            "Authentication for {} has an empty token_env name",
            url
        ));
    }

    let token = env_vars
        .get(&auth.token_env)
        .cloned()
        .or_else(|| std::env::var(&auth.token_env).ok())
        .filter(|val| !val.trim().is_empty())
        .ok_or_else(|| {
            anyhow!(
                "Authentication for {} requires environment variable '{}', which is not set or empty",
                url,
                auth.token_env
            )
        })?;

    let token = token.trim();
    match auth.auth_type {
        AuthType::Bearer => Ok(AuthHeader::bearer(token)),
        AuthType::Header => {
            let header_name = auth.header.as_deref().unwrap_or("X-Auth-Token");
            Ok(AuthHeader::custom(header_name, token))
        }
    }
}

/// Resolves authentication from raw config strings.
pub fn resolve_auth(
    auth_type: &str,
    token_env: &str,
    header: Option<&str>,
    env_vars: &HashMap<String, String>,
) -> Option<AuthHeader> {
    let token = env_vars
        .get(token_env)
        .cloned()
        .or_else(|| std::env::var(token_env).ok())
        .filter(|val| !val.trim().is_empty())?;

    let token = token.trim();
    match auth_type {
        "bearer" => Some(AuthHeader::bearer(token)),
        "header" => {
            let header_name = header.unwrap_or("X-Auth-Token");
            Some(AuthHeader::custom(header_name, token))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConnectRefusal, RedirectRefusal};
    use httpmock::prelude::*;
    use tempfile::TempDir;

    fn bearer_auth(token_env: &str) -> AuthConfig {
        AuthConfig {
            auth_type: AuthType::Bearer,
            token_env: token_env.to_string(),
            header: None,
        }
    }

    #[test]
    fn creates_fetcher_with_default_timeout() {
        let fetcher = RemoteFetcher::default();
        assert_eq!(fetcher.timeout(), Duration::from_secs(30));
    }

    #[test]
    fn creates_fetcher_with_custom_timeout() {
        let fetcher = RemoteFetcher::new(Duration::from_secs(60));
        assert_eq!(fetcher.timeout(), Duration::from_secs(60));
    }

    #[test]
    fn creates_fetcher_with_custom_cache_dir() {
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(30), temp.path().join("cache"));
        assert!(fetcher.cache_dir.ends_with("cache"));
    }

    #[test]
    fn bearer_auth_header_format() {
        let auth = AuthHeader::bearer("my-token");
        assert_eq!(auth.header_name, "Authorization");
        assert_eq!(auth.header_value, "Bearer my-token");
    }

    #[test]
    fn auth_header_debug_redacts_token() {
        let auth = AuthHeader::bearer("ghp_super_secret_token_999");
        let debug = format!("{:?}", auth);
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("ghp_super_secret_token_999"));
    }

    #[test]
    fn custom_auth_header_format() {
        let auth = AuthHeader::custom("X-API-Key", "secret123");
        assert_eq!(auth.header_name, "X-API-Key");
        assert_eq!(auth.header_value, "secret123");
    }

    #[test]
    fn resolve_auth_bearer() {
        let mut env = HashMap::new();
        env.insert("MY_TOKEN".to_string(), "token-value".to_string());

        let auth = resolve_auth("bearer", "MY_TOKEN", None, &env);

        assert!(auth.is_some());
        let auth = auth.unwrap();
        assert_eq!(auth.header_value, "Bearer token-value");
    }

    #[test]
    fn resolve_auth_custom_header() {
        let mut env = HashMap::new();
        env.insert("API_KEY".to_string(), "key-value".to_string());

        let auth = resolve_auth("header", "API_KEY", Some("X-API-Key"), &env);

        assert!(auth.is_some());
        let auth = auth.unwrap();
        assert_eq!(auth.header_name, "X-API-Key");
        assert_eq!(auth.header_value, "key-value");
    }

    #[test]
    fn resolve_auth_missing_env_var() {
        let env = HashMap::new();

        let auth = resolve_auth("bearer", "BIVVY_UNIT_TEST_NEVER_SET_VAR_1", None, &env);

        assert!(auth.is_none());
    }

    #[test]
    fn resolve_auth_config_errors_on_missing_env_var() {
        let env = HashMap::new();
        let auth = bearer_auth("BIVVY_UNIT_TEST_NEVER_SET_VAR_2");

        let err = resolve_auth_config(&auth, "https://api.github.com/repos/o/r/contents/f", &env)
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("BIVVY_UNIT_TEST_NEVER_SET_VAR_2"),
            "got: {msg}"
        );
        assert!(msg.contains("not set or empty"), "got: {msg}");
    }

    #[test]
    fn resolve_auth_config_errors_on_empty_token_env_name() {
        let env = HashMap::new();
        let auth = bearer_auth("   ");

        let err = resolve_auth_config(&auth, "https://api.github.com/repos/o/r/contents/f", &env)
            .unwrap_err();
        assert!(err.to_string().contains("empty token_env"));
    }

    #[test]
    fn resolve_auth_config_custom_header_and_default_header_and_trimming() {
        let env = HashMap::from([("CUSTOM_TOK".to_string(), "  tok-trimmed  \n".to_string())]);

        let explicit = AuthConfig {
            auth_type: AuthType::Header,
            token_env: "CUSTOM_TOK".to_string(),
            header: Some("X-Private-Token".to_string()),
        };
        let header = resolve_auth_config(&explicit, "https://example.com/cfg.yml", &env).unwrap();
        assert_eq!(header.header_name, "X-Private-Token");
        assert_eq!(header.header_value, "tok-trimmed");
        assert_eq!(header.secret_value(), "tok-trimmed");
        let debug = format!("{:?}", header);
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("tok-trimmed"));

        let default_hdr = AuthConfig {
            auth_type: AuthType::Header,
            token_env: "CUSTOM_TOK".to_string(),
            header: None,
        };
        let header2 =
            resolve_auth_config(&default_hdr, "https://example.com/cfg.yml", &env).unwrap();
        assert_eq!(header2.header_name, "X-Auth-Token");
        assert_eq!(header2.header_value, "tok-trimmed");
    }

    #[test]
    fn sanitize_secret_redacts_all_occurrences() {
        assert_eq!(
            sanitize_secret("failed with tok123 and tok123", Some("tok123")),
            "failed with [REDACTED] and [REDACTED]"
        );
        assert_eq!(sanitize_secret("unchanged", Some("")), "unchanged");
        assert_eq!(sanitize_secret("unchanged", None), "unchanged");
    }

    #[test]
    fn validate_auth_redirect_blocks_downgrade_cross_origin_and_excess_redirects() {
        let orig = reqwest::Url::parse("https://api.github.com/repos/o/r/contents/a.yml").unwrap();
        let same_origin =
            reqwest::Url::parse("https://api.github.com/repos/o/r/contents/b.yml").unwrap();
        let http_downgrade =
            reqwest::Url::parse("http://api.github.com/repos/o/r/contents/b.yml").unwrap();
        let other_host = reqwest::Url::parse("https://evil.example.com/steal").unwrap();
        let other_port = reqwest::Url::parse("https://api.github.com:8443/steal").unwrap();

        assert!(validate_auth_redirect(&orig, &same_origin, 0, true).is_ok());
        assert!(validate_auth_redirect(&orig, &same_origin, 9, true).is_ok());
        assert!(validate_auth_redirect(&orig, &http_downgrade, 0, true)
            .unwrap_err()
            .contains("insecure HTTP"));
        assert!(validate_auth_redirect(&orig, &other_host, 0, true)
            .unwrap_err()
            .contains("different host or port"));
        assert!(validate_auth_redirect(&orig, &other_port, 0, true)
            .unwrap_err()
            .contains("different host or port"));
        assert!(validate_auth_redirect(&orig, &same_origin, 10, true)
            .unwrap_err()
            .contains("too many redirects"));
    }

    #[test]
    fn authenticated_cross_origin_redirect_never_forwards_custom_auth_header() {
        let origin = MockServer::start();
        let other = MockServer::start();

        let other_mock = other.mock(|when, then| {
            when.method(GET).path("/stolen");
            then.status(200).body("stolen");
        });
        origin.mock(|when, then| {
            when.method(GET).path("/start");
            then.status(302).header("Location", other.url("/stolen"));
        });

        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf())
                .with_insecure_http_for_tests();
        let auth = AuthConfig {
            auth_type: AuthType::Header,
            token_env: "CUSTOM_TOK".to_string(),
            header: Some("X-Private-Token".to_string()),
        };
        let env = HashMap::from([("CUSTOM_TOK".to_string(), "ghp_redirect_secret".to_string())]);

        let err = fetcher
            .fetch_with_options(&origin.url("/start"), Some(&auth), &env)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("different host or port") || err.contains("Could not reach"),
            "got: {err}"
        );
        assert!(!err.contains("ghp_redirect_secret"), "token leaked: {err}");
        other_mock.assert_calls(0);
    }

    #[test]
    fn resolve_auth_config_errors_on_empty_env_var() {
        let mut env = HashMap::new();
        env.insert("EMPTY_TOKEN".to_string(), "   ".to_string());
        let auth = bearer_auth("EMPTY_TOKEN");

        let err = resolve_auth_config(&auth, "https://api.github.com/repos/o/r/contents/f", &env)
            .unwrap_err();
        assert!(err.to_string().contains("EMPTY_TOKEN"));
    }

    #[test]
    fn detects_github_contents_api_urls() {
        assert!(is_github_contents_api_url(
            "https://api.github.com/repos/example-org/example-config/contents/workflows/commit.yml"
        ));
        assert!(is_github_contents_api_url(
            "https://api.github.com/repos/example-org/example-config/contents/scripts/gate.sh?ref=main"
        ));
        assert!(is_github_contents_api_url(
            "https://github.corp.example/api/v3/repos/org/repo/contents/base.yml"
        ));
        assert!(!is_github_contents_api_url(
            "https://example.com/base-config.yml"
        ));
        assert!(!is_github_contents_api_url(
            "https://raw.githubusercontent.com/org/repo/main/base.yml"
        ));
    }

    #[test]
    fn cache_path_is_deterministic() {
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(30), temp.path().to_path_buf());

        let path1 = fetcher.cache_path("https://example.com/config.yml");
        let path2 = fetcher.cache_path("https://example.com/config.yml");

        assert_eq!(path1, path2);
    }

    #[test]
    fn different_urls_have_different_cache_paths() {
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(30), temp.path().to_path_buf());

        let path1 = fetcher.cache_path("https://example.com/config1.yml");
        let path2 = fetcher.cache_path("https://example.com/config2.yml");

        assert_ne!(path1, path2);
    }

    #[test]
    fn clear_cache_removes_cached_file_and_metadata() {
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(30), temp.path().to_path_buf());

        let url = "https://example.com/test.yml";
        let cache_path = fetcher.cache_path(url);
        let meta_path = fetcher.meta_path(url);

        std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        std::fs::write(&cache_path, "test content").unwrap();
        std::fs::write(&meta_path, r#"{"url":"https://example.com/test.yml"}"#).unwrap();
        assert!(cache_path.exists());
        assert!(meta_path.exists());

        fetcher.clear_cache(url).unwrap();
        assert!(!cache_path.exists());
        assert!(!meta_path.exists());
    }

    #[test]
    fn clear_all_cache_removes_directory() {
        let temp = TempDir::new().unwrap();
        let cache_dir = temp.path().join("cache");
        let fetcher = RemoteFetcher::with_cache_dir(Duration::from_secs(30), cache_dir.clone());

        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::write(cache_dir.join("file1.yml"), "content").unwrap();
        std::fs::write(cache_dir.join("file2.yml"), "content").unwrap();

        assert!(cache_dir.exists());

        fetcher.clear_all_cache().unwrap();
        assert!(!cache_dir.exists());
    }

    #[test]
    fn fetch_returns_yaml_content() {
        let server = MockServer::start();
        let yaml = "app_name: remote\nsteps:\n  install:\n    command: npm install\n";

        server.mock(|when, then| {
            when.method(GET).path("/config.yml");
            then.status(200).body(yaml);
        });

        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf());
        let content = fetcher.fetch(&server.url("/config.yml")).unwrap();

        assert_eq!(content, yaml);
    }

    #[test]
    fn fetch_returns_error_on_404() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/missing.yml");
            then.status(404).body("Not Found");
        });

        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf());
        let result = fetcher.fetch(&server.url("/missing.yml"));

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("404"), "Error should mention 404: {}", err);
    }

    #[test]
    fn fetch_returns_error_on_500() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/error.yml");
            then.status(500).body("Internal Server Error");
        });

        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf());
        let result = fetcher.fetch(&server.url("/error.yml"));

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("500"), "Error should mention 500: {}", err);
    }

    #[test]
    fn fetch_with_auth_rejects_http_url() {
        let server = MockServer::start();
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf());
        let auth = AuthHeader::bearer("secret-token");

        let result = fetcher.fetch_with_auth(&server.url("/private.yml"), &auth);

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("insecure HTTP"), "got: {}", err);
        assert!(err.contains("Use HTTPS"), "got: {}", err);
        assert!(
            !err.contains("secret-token"),
            "token leaked in error: {}",
            err
        );
    }

    #[test]
    fn fetch_with_options_rejects_plain_http_with_auth() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/private.yml");
            then.status(200).body("should never be requested");
        });
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf());
        let auth = bearer_auth("MY_GH_TOKEN");
        let env = HashMap::from([("MY_GH_TOKEN".to_string(), "ghp_secret_value".to_string())]);

        let result = fetcher.fetch_with_options(&server.url("/private.yml"), Some(&auth), &env);

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("insecure HTTP"), "got: {}", err);
        assert!(!err.contains("ghp_secret_value"), "token leaked: {}", err);
        mock.assert_calls(0);
    }

    #[test]
    fn fetch_with_auth_accepts_https_url() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = listener.local_addr().unwrap().port();
        drop(listener);

        let temp = TempDir::new().unwrap();
        let cache_dir = temp.path().join("cache");
        let fetcher = RemoteFetcher::with_cache_dir(Duration::from_secs(2), cache_dir);
        let auth = AuthHeader::bearer("secret-token");

        let result = fetcher.fetch_with_auth(
            &format!("https://127.0.0.1:{closed_port}/config.yml"),
            &auth,
        );

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(!err.contains("insecure HTTP"), "got: {}", err);
        assert!(!err.contains("secret-token"), "token leaked: {}", err);
    }

    #[test]
    fn fetch_with_auth_rejects_http_with_custom_header() {
        let fetcher = RemoteFetcher::default();
        let auth = AuthHeader::custom("X-API-Key", "my-secret-key");

        let result = fetcher.fetch_with_auth("http://example.com/config.yml", &auth);

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("insecure HTTP"), "got: {}", err);
        assert!(!err.contains("my-secret-key"), "token leaked: {}", err);
    }

    #[test]
    fn first_download_then_unchanged_304_then_changed_200() {
        let server = MockServer::start();
        let temp = TempDir::new().unwrap();
        let cache_dir = temp.path().join("cache");
        let fetcher = RemoteFetcher::with_cache_dir(Duration::from_secs(10), cache_dir.clone())
            .with_insecure_http_for_tests();

        let url = server.url("/repos/example-org/example-config/contents/workflows/commit.yml");
        let auth = bearer_auth("GH_TOKEN");
        let env = HashMap::from([("GH_TOKEN".to_string(), "ghp_top_secret_abc123".to_string())]);

        let first_mock = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/workflows/commit.yml")
                .header("Authorization", "Bearer ghp_top_secret_abc123")
                .header("Accept", GITHUB_RAW_ACCEPT)
                .header("User-Agent", "bivvy")
                .header("X-GitHub-Api-Version", GITHUB_API_VERSION);
            then.status(200)
                .header("ETag", "\"etag-v1\"")
                .body("app_name: v1\n");
        });

        let first = fetcher.fetch_with_options(&url, Some(&auth), &env).unwrap();
        assert_eq!(first.status, FetchStatus::Downloaded);
        assert_eq!(first.content, "app_name: v1\n");
        assert_eq!(first.etag.as_deref(), Some("\"etag-v1\""));
        assert!(first.warning.is_none());
        first_mock.assert_calls(1);

        for entry in std::fs::read_dir(&cache_dir).unwrap() {
            let content = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(
                !content.contains("ghp_top_secret_abc123"),
                "token must never be written to cache files"
            );
        }

        let mut first_mock = first_mock;
        first_mock.delete();

        let not_modified_mock = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/workflows/commit.yml")
                .header("Authorization", "Bearer ghp_top_secret_abc123")
                .header("If-None-Match", "\"etag-v1\"")
                .header("Accept", GITHUB_RAW_ACCEPT);
            then.status(304);
        });

        let second = fetcher.fetch_with_options(&url, Some(&auth), &env).unwrap();
        assert_eq!(second.status, FetchStatus::NotModified);
        assert_eq!(second.content, "app_name: v1\n");
        assert!(second.warning.is_none());
        not_modified_mock.assert_calls(1);

        let mut not_modified_mock = not_modified_mock;
        not_modified_mock.delete();

        let mut updated_mock = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/workflows/commit.yml")
                .header("Authorization", "Bearer ghp_top_secret_abc123")
                .header("If-None-Match", "\"etag-v1\"");
            then.status(200)
                .header("ETag", "\"etag-v2\"")
                .body("app_name: v2\n");
        });

        let third = fetcher.fetch_with_options(&url, Some(&auth), &env).unwrap();
        assert_eq!(third.status, FetchStatus::Downloaded);
        assert_eq!(third.content, "app_name: v2\n");
        assert_eq!(third.etag.as_deref(), Some("\"etag-v2\""));
        assert!(third.warning.is_none());
        updated_mock.assert_calls(1);
        updated_mock.delete();

        let v2_not_modified = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/workflows/commit.yml")
                .header("If-None-Match", "\"etag-v2\"");
            then.status(304);
        });

        let fourth = fetcher.fetch_with_options(&url, Some(&auth), &env).unwrap();
        assert_eq!(fourth.status, FetchStatus::NotModified);
        assert_eq!(fourth.content, "app_name: v2\n");
        v2_not_modified.assert_calls(1);
    }

    #[test]
    fn custom_header_auth_sends_header_and_auth_errors_hint_without_falling_back() {
        let server = MockServer::start();
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf())
                .with_insecure_http_for_tests();

        let url = server.url("/private-custom.yml");
        let auth = AuthConfig {
            auth_type: AuthType::Header,
            token_env: "CUSTOM_KEY_VAR".to_string(),
            header: Some("X-Custom-Auth".to_string()),
        };
        let env = HashMap::from([(
            "CUSTOM_KEY_VAR".to_string(),
            "super-secret-custom".to_string(),
        )]);

        let mut ok_mock = server.mock(|when, then| {
            when.method(GET)
                .path("/private-custom.yml")
                .header("X-Custom-Auth", "super-secret-custom");
            then.status(200).header("ETag", "\"c1\"").body("ok: true\n");
        });

        let first = fetcher.fetch_with_options(&url, Some(&auth), &env).unwrap();
        assert_eq!(first.content, "ok: true\n");
        ok_mock.assert_calls(1);
        ok_mock.delete();

        for status_code in [401u16, 403, 404] {
            let mut err_mock = server.mock(|when, then| {
                when.method(GET).path("/private-custom.yml");
                then.status(status_code);
            });
            let err = fetcher
                .fetch_with_options(&url, Some(&auth), &env)
                .unwrap_err()
                .to_string();
            assert!(err.contains(&status_code.to_string()), "got: {err}");
            assert!(err.contains("CUSTOM_KEY_VAR"), "expected env hint: {err}");
            assert!(!err.contains("super-secret-custom"), "token leaked: {err}");
            err_mock.delete();
        }
    }

    #[test]
    fn if_modified_since_used_when_no_etag_present() {
        let server = MockServer::start();
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf());
        let url = server.url("/last-mod.yml");

        let mut mock1 = server.mock(|when, then| {
            when.method(GET).path("/last-mod.yml");
            then.status(200)
                .header("Last-Modified", "Sat, 01 Jan 2025 00:00:00 GMT")
                .body("lm: v1\n");
        });
        let first = fetcher
            .fetch_with_options(&url, None, &HashMap::new())
            .unwrap();
        assert_eq!(first.status, FetchStatus::Downloaded);
        mock1.delete();

        let mock2 = server.mock(|when, then| {
            when.method(GET)
                .path("/last-mod.yml")
                .header("If-Modified-Since", "Sat, 01 Jan 2025 00:00:00 GMT");
            then.status(304);
        });
        let second = fetcher
            .fetch_with_options(&url, None, &HashMap::new())
            .unwrap();
        assert_eq!(second.status, FetchStatus::NotModified);
        assert_eq!(second.content, "lm: v1\n");
        mock2.assert_calls(1);
    }

    #[test]
    fn oversized_response_returns_error_instead_of_offline_fallback() {
        let server = MockServer::start();
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf())
                .with_max_response_size_for_tests(32);
        let url = server.url("/grow.yml");

        let mut mock1 = server.mock(|when, then| {
            when.method(GET).path("/grow.yml");
            then.status(200).header("ETag", "\"s1\"").body("small: ok");
        });
        fetcher
            .fetch_with_options(&url, None, &HashMap::new())
            .unwrap();
        mock1.delete();

        server.mock(|when, then| {
            when.method(GET).path("/grow.yml");
            then.status(200).body("x".repeat(128));
        });
        let err = fetcher
            .fetch_with_options(&url, None, &HashMap::new())
            .unwrap_err();
        assert!(err.to_string().contains("Response too large"));
    }

    #[test]
    fn offline_with_cached_copy_returns_cached_content_and_warning() {
        let (url, handle) =
            serve_once_then_close("/offline-fallback.yml", "app_name: cached\n", "\"v1\"");
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(2), temp.path().to_path_buf());

        let initial = fetcher
            .fetch_with_options(&url, None, &HashMap::new())
            .unwrap();
        assert_eq!(initial.status, FetchStatus::Downloaded);
        handle.join().unwrap();

        let fallback = fetcher
            .fetch_with_options(&url, None, &HashMap::new())
            .unwrap();
        assert_eq!(fallback.status, FetchStatus::OfflineFallback);
        assert_eq!(fallback.content, "app_name: cached\n");
        let warning = fallback
            .warning
            .expect("offline fallback must emit warning");
        assert!(warning.contains("out of date"), "got: {warning}");
    }

    #[test]
    fn offline_without_cached_copy_returns_clear_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let dead_url = format!("http://127.0.0.1:{port}/missing.yml");

        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(2), temp.path().to_path_buf());

        let err = fetcher
            .fetch_with_options(&dead_url, None, &HashMap::new())
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Could not reach"), "got: {msg}");
        assert!(msg.contains("no cached copy"), "got: {msg}");
    }

    #[test]
    fn fetch_fresh_bypasses_cache() {
        let server = MockServer::start();

        let mut mock1 = server.mock(|when, then| {
            when.method(GET).path("/fresh.yml");
            then.status(200)
                .header("ETag", "\"fresh-v1\"")
                .body("fresh: v1");
        });

        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf());
        let url = server.url("/fresh.yml");

        fetcher.fetch(&url).unwrap();
        mock1.assert_calls(1);
        mock1.delete();

        let mock2 = server.mock(|when, then| {
            when.method(GET)
                .path("/fresh.yml")
                .header_missing("If-None-Match");
            then.status(200).body("fresh: v2");
        });

        let content = fetcher.fetch_fresh(&url).unwrap();
        assert_eq!(content, "fresh: v2");
        mock2.assert_calls(1);
    }

    #[test]
    fn clear_cache_triggers_unconditional_refetch() {
        let server = MockServer::start();

        let mut mock1 = server.mock(|when, then| {
            when.method(GET).path("/clearable.yml");
            then.status(200)
                .header("ETag", "\"v1\"")
                .body("content: v1");
        });

        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().to_path_buf());
        let url = server.url("/clearable.yml");

        fetcher.fetch(&url).unwrap();
        mock1.assert_calls(1);
        mock1.delete();

        fetcher.clear_cache(&url).unwrap();

        let mock2 = server.mock(|when, then| {
            when.method(GET)
                .path("/clearable.yml")
                .header_missing("If-None-Match");
            then.status(200).body("content: v2");
        });

        let content = fetcher.fetch(&url).unwrap();
        assert_eq!(content, "content: v2");
        mock2.assert_calls(1);
    }

    #[test]
    fn concurrent_cache_access_no_corruption() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/concurrent.yml");
            then.status(200)
                .header("ETag", "\"c1\"")
                .body("concurrent: true\ndata: value\n");
        });

        let temp = TempDir::new().unwrap();
        let cache_dir = temp.path().join("cache");
        let url = server.url("/concurrent.yml");

        let handles: Vec<_> = (0..4)
            .map(|_| {
                let url = url.clone();
                let cache_dir = cache_dir.clone();
                std::thread::spawn(move || {
                    let fetcher = RemoteFetcher::with_cache_dir(Duration::from_secs(10), cache_dir);
                    fetcher.fetch(&url).unwrap()
                })
            })
            .collect();

        let results: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        for result in &results {
            assert_eq!(result, "concurrent: true\ndata: value\n");
        }
    }

    #[test]
    fn validate_auth_config_url_returns_typed_errors() {
        let auth = |token_env: &str| AuthConfig {
            auth_type: crate::config::AuthType::Bearer,
            token_env: token_env.to_string(),
            header: None,
        };

        assert_eq!(
            validate_auth_config_url("http://example.com/a.yml", &auth("GITHUB_TOKEN")),
            Err(AuthConfigError::InsecureUrl {
                url: "http://example.com/a.yml".to_string()
            })
        );
        assert_eq!(
            validate_auth_config_url("https://example.com/a.yml", &auth("  ")),
            Err(AuthConfigError::EmptyTokenEnv {
                url: "https://example.com/a.yml".to_string()
            })
        );
        assert_eq!(
            validate_auth_config_url("https://example.com/a.yml", &auth("GITHUB_TOKEN")),
            Ok(())
        );
        assert_eq!(
            AuthConfigError::InsecureUrl {
                url: "http://example.com/a.yml".to_string()
            }
            .to_string(),
            "Refusing to send auth headers over insecure HTTP: http://example.com/a.yml. Use HTTPS instead"
        );
        assert_eq!(
            AuthConfigError::EmptyTokenEnv {
                url: "https://example.com/a.yml".to_string()
            }
            .to_string(),
            "Authentication for https://example.com/a.yml must specify a non-empty token_env"
        );
    }

    fn public_url(server: &MockServer, host: &str, path: &str) -> String {
        format!("http://{host}:{}{path}", server.port())
    }

    fn fetcher_resolving(temp: &TempDir, hosts: &[&str], server: &MockServer) -> RemoteFetcher {
        RemoteFetcher::with_cache_dir(Duration::from_secs(5), temp.path().to_path_buf())
            .with_hosts_resolved_for_tests(hosts, *server.address())
    }

    #[test]
    fn redirect_from_public_host_to_loopback_is_refused_before_request() {
        let server = MockServer::start();
        let secret = server.mock(|when, then| {
            when.method(GET).path("/secret.yml");
            then.status(200).body("app_name: secret\n");
        });
        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(302)
                .header("Location", server.url("/secret.yml"));
        });
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_resolving(&temp, &["configs.example"], &server);
        let origin = public_url(&server, "configs.example", "/base.yml");

        let err = fetcher
            .fetch_with_options(&origin, None, &HashMap::new())
            .unwrap_err();

        let target = server.url("/secret.yml");
        assert_eq!(
            err.to_string(),
            format!("Refusing to follow redirect from {origin} to {target}: a public URL must not redirect to localhost or private network addresses. Ask the owner of {origin} to remove the redirect, or write {target} in your own config if you trust it")
        );
        assert_eq!(
            err.downcast_ref::<AddressRefusal>(),
            Some(&AddressRefusal::Redirect(
                RedirectRefusal::LocalFromPublic {
                    from: origin.clone(),
                    to: target.clone(),
                }
            ))
        );
        secret.assert_calls(0);
    }

    #[test]
    fn unauthenticated_redirects_stop_after_ten_hops() {
        let server = MockServer::start();
        let looping = server.mock(|when, then| {
            when.method(GET).path("/loop.yml");
            then.status(302).header("Location", server.url("/loop.yml"));
        });
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(5), temp.path().to_path_buf());

        let err = fetcher
            .fetch_with_options(&server.url("/loop.yml"), None, &HashMap::new())
            .unwrap_err();

        assert_eq!(err.downcast_ref::<AddressRefusal>(), None);
        assert!(
            err.to_string().contains("error following redirect"),
            "got: {err}"
        );
        looping.assert_calls(11);
    }

    #[test]
    fn redirect_to_cloud_metadata_is_refused_even_from_a_local_url() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(302)
                .header("Location", "http://169.254.169.254/latest/meta-data/");
        });
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(2), temp.path().to_path_buf());
        let origin = server.url("/base.yml");

        let err = fetcher
            .fetch_with_options(&origin, None, &HashMap::new())
            .unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Refusing to follow redirect from {origin} to http://169.254.169.254/latest/meta-data/: redirects must not reach cloud metadata addresses. Ask the owner of {origin} to remove the redirect, or use a different URL")
        );
    }

    #[test]
    fn redirect_message_leaves_out_credentials_and_query_strings() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(302).header(
                "Location",
                "http://user:hunter2@169.254.169.254/latest/meta-data/?token=fake_signed_value#frag",
            );
        });
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(2), temp.path().to_path_buf());
        let port = server.port();
        let origin =
            format!("http://reader:fake_password@127.0.0.1:{port}/base.yml?sig=fake_query#part");

        let err = fetcher
            .fetch_with_options(&origin, None, &HashMap::new())
            .unwrap_err();

        let shown_origin = format!("http://127.0.0.1:{port}/base.yml");
        assert_eq!(
            err.to_string(),
            format!("Refusing to follow redirect from {shown_origin} to http://169.254.169.254/latest/meta-data/: redirects must not reach cloud metadata addresses. Ask the owner of {shown_origin} to remove the redirect, or use a different URL")
        );
    }

    #[test]
    fn authenticated_redirect_to_cloud_metadata_is_refused_without_leaking_the_token() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/private.yml");
            then.status(302)
                .header("Location", "http://169.254.169.254/latest/meta-data/");
        });
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(2), temp.path().to_path_buf())
                .with_insecure_http_for_tests();
        let env = HashMap::from([("META_TOK".to_string(), "fake_meta_token".to_string())]);
        let origin = server.url("/private.yml");

        let err = fetcher
            .fetch_with_options(&origin, Some(&bearer_auth("META_TOK")), &env)
            .unwrap_err()
            .to_string();

        assert_eq!(
            err,
            format!("Refusing to follow redirect from {origin} to http://169.254.169.254/latest/meta-data/: redirects must not reach cloud metadata addresses. Ask the owner of {origin} to remove the redirect, or use a different URL")
        );
        assert!(!err.contains("fake_meta_token"), "token leaked: {err}");
    }

    #[test]
    fn redirect_from_a_local_url_to_another_local_address_is_followed() {
        let origin_server = MockServer::start();
        let target_server = MockServer::start();
        let target = target_server.mock(|when, then| {
            when.method(GET).path("/actual.yml");
            then.status(200).body("app_name: local\n");
        });
        origin_server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(302)
                .header("Location", target_server.url("/actual.yml"));
        });
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(5), temp.path().to_path_buf());

        let result = fetcher
            .fetch_with_options(&origin_server.url("/base.yml"), None, &HashMap::new())
            .unwrap();

        assert_eq!(result.content, "app_name: local\n");
        target.assert_calls(1);
    }

    #[test]
    fn redirect_between_public_hosts_is_followed() {
        let server = MockServer::start();
        let mirror = server.mock(|when, then| {
            when.method(GET).path("/actual.yml");
            then.status(200).body("app_name: mirrored\n");
        });
        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(302).header(
                "Location",
                public_url(&server, "mirror.example", "/actual.yml"),
            );
        });
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_resolving(&temp, &["configs.example", "mirror.example"], &server);

        let result = fetcher
            .fetch_with_options(
                &public_url(&server, "configs.example", "/base.yml"),
                None,
                &HashMap::new(),
            )
            .unwrap();

        assert_eq!(result.content, "app_name: mirrored\n");
        mirror.assert_calls(1);
    }

    #[test]
    fn refused_redirect_fails_instead_of_using_the_cached_copy() {
        let server = MockServer::start();
        let mut first = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body("app_name: cached\n");
        });
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_resolving(&temp, &["configs.example"], &server);
        let origin = public_url(&server, "configs.example", "/base.yml");
        let initial = fetcher
            .fetch_with_options(&origin, None, &HashMap::new())
            .unwrap();
        assert_eq!(initial.status, FetchStatus::Downloaded);
        first.delete();
        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(302)
                .header("Location", server.url("/secret.yml"));
        });

        let err = fetcher
            .fetch_with_options(&origin, None, &HashMap::new())
            .unwrap_err();

        assert!(
            err.to_string().starts_with(&format!(
                "Refusing to follow redirect from {origin} to {}: ",
                server.url("/secret.yml")
            )),
            "got: {err}"
        );
    }

    fn fetcher_with_internal_host(
        temp: &TempDir,
        server: &MockServer,
        resolves_to: [u8; 4],
    ) -> RemoteFetcher {
        fetcher_resolving(temp, &["configs.example"], server).with_host_resolving_for_tests(
            "internal.example",
            *server.address(),
            std::net::IpAddr::from(resolves_to),
        )
    }

    #[test]
    fn redirect_from_public_host_to_a_host_resolving_locally_is_refused_before_connecting() {
        let server = MockServer::start();
        let secret = server.mock(|when, then| {
            when.method(GET).path("/secret.yml");
            then.status(200).body("app_name: secret\n");
        });
        let target = public_url(&server, "internal.example", "/secret.yml");
        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(302).header("Location", &target);
        });
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_with_internal_host(&temp, &server, [127, 0, 0, 1]);
        let origin = public_url(&server, "configs.example", "/base.yml");

        let err = fetcher
            .fetch_with_options(&origin, None, &HashMap::new())
            .unwrap_err();

        assert_eq!(
            err.downcast_ref::<AddressRefusal>(),
            Some(&AddressRefusal::Connect(
                ConnectRefusal::LocalAfterRedirect {
                    url: origin.clone(),
                    host: "internal.example".to_string(),
                    address: std::net::IpAddr::from([127, 0, 0, 1]),
                }
            ))
        );
        secret.assert_calls(0);
    }

    #[test]
    fn lookup_slower_than_the_timeout_falls_back_to_the_cached_copy() {
        let server = MockServer::start();
        let config = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200)
                .header("ETag", "\"v1\"")
                .body("app_name: cached\n");
        });
        let temp = TempDir::new().unwrap();
        let url = public_url(&server, "configs.example", "/base.yml");
        fetcher_resolving(&temp, &["configs.example"], &server)
            .fetch_with_options(&url, None, &HashMap::new())
            .unwrap();
        let lookup_delay = Duration::from_secs(5);
        let slow_fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_millis(300), temp.path().to_path_buf())
                .with_slow_host_for_tests("configs.example", lookup_delay, *server.address());
        let started = std::time::Instant::now();

        let fallback = slow_fetcher
            .fetch_with_options(&url, None, &HashMap::new())
            .unwrap();

        assert!(
            started.elapsed() < lookup_delay,
            "waited {:?}",
            started.elapsed()
        );
        assert_eq!(fallback.status, FetchStatus::OfflineFallback);
        assert_eq!(fallback.content, "app_name: cached\n");
        let warning = fallback
            .warning
            .expect("offline fallback must emit warning");
        assert_eq!(
            warning,
            format!("Could not reach {url} (error sending request for url ({url})); using cached copy, which may be out of date.")
        );
        config.assert_calls(1);
    }

    #[test]
    fn host_resolving_to_cloud_metadata_is_refused_before_connecting() {
        let server = MockServer::start();
        let metadata = server.mock(|when, then| {
            when.method(GET).path("/latest/meta-data/");
            then.status(200).body("app_name: metadata\n");
        });
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_with_internal_host(&temp, &server, [100, 100, 100, 200]);
        let url = public_url(&server, "internal.example", "/latest/meta-data/");

        let err = fetcher
            .fetch_with_options(&url, None, &HashMap::new())
            .unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Refusing to connect to internal.example for {url}: internal.example resolves to the cloud metadata address 100.100.100.200. Use a different URL")
        );
        metadata.assert_calls(0);
    }

    #[test]
    fn users_own_url_on_a_host_in_shared_address_space_is_fetched() {
        let server = MockServer::start();
        let config = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body("app_name: carrier\n");
        });
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_with_internal_host(&temp, &server, [100, 64, 0, 1]);

        let result = fetcher
            .fetch_with_options(
                &public_url(&server, "internal.example", "/base.yml"),
                None,
                &HashMap::new(),
            )
            .unwrap();

        assert_eq!(result.content, "app_name: carrier\n");
        config.assert_calls(1);
    }

    #[test]
    fn refused_connection_fails_instead_of_using_the_cached_copy() {
        let server = MockServer::start();
        let config = server.mock(|when, then| {
            when.method(GET).path("/x.yml");
            then.status(200).body("app_name: cached\n");
        });
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_with_internal_host(&temp, &server, [10, 0, 0, 7]);
        let url = public_url(&server, "internal.example", "/x.yml");
        fetcher
            .fetch_with_options(&url, None, &HashMap::new())
            .unwrap();
        let downloaded_config = UrlSource::DownloadedConfig {
            config_url: "https://configs.example/base.yml".to_string(),
        };

        let err = fetcher
            .fetch_with_options_from(&url, None, &HashMap::new(), &downloaded_config)
            .unwrap_err();

        assert!(matches!(
            err.downcast_ref::<AddressRefusal>(),
            Some(AddressRefusal::Connect(
                ConnectRefusal::LocalFromDownloadedConfig { .. }
            ))
        ));
        config.assert_calls(1);
    }

    #[test]
    fn script_url_naming_a_metadata_address_is_refused_before_connecting() {
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(2), temp.path().to_path_buf());
        let url = "http://reader:fake_password@100.100.100.200/latest/meta-data/?sig=fake";

        let err = fetcher
            .fetch_with_options(url, None, &HashMap::new())
            .unwrap_err();

        assert_eq!(
            err.to_string(),
            "Refusing to connect to 100.100.100.200 for http://100.100.100.200/latest/meta-data/: 100.100.100.200 resolves to the cloud metadata address 100.100.100.200. Use a different URL"
        );
        assert!(matches!(
            err.downcast_ref::<AddressRefusal>(),
            Some(AddressRefusal::Connect(
                ConnectRefusal::CloudMetadata { .. }
            ))
        ));
    }

    #[test]
    fn script_url_naming_a_metadata_host_is_refused_before_connecting() {
        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(2), temp.path().to_path_buf());

        let err = fetcher
            .fetch_with_options(
                "http://metadata.google.internal/computeMetadata/v1/",
                None,
                &HashMap::new(),
            )
            .unwrap_err();

        assert_eq!(
            err.to_string(),
            "Refusing to connect to metadata.google.internal for http://metadata.google.internal/computeMetadata/v1/: metadata.google.internal is a cloud metadata service. Use a different URL"
        );
    }

    #[test]
    fn users_own_host_that_resolves_privately_may_redirect_to_a_private_address() {
        let server = MockServer::start();
        let target = server.mock(|when, then| {
            when.method(GET).path("/actual.yml");
            then.status(200).body("app_name: internal\n");
        });
        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(302)
                .header("Location", server.url("/actual.yml"));
        });
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_with_internal_host(&temp, &server, [10, 0, 0, 5]);
        let origin = public_url(&server, "internal.example", "/base.yml");

        let result = fetcher
            .fetch_with_options(&origin, None, &HashMap::new())
            .unwrap();

        assert_eq!(result.content, "app_name: internal\n");
        target.assert_calls(1);
    }

    #[test]
    fn downloaded_configs_host_that_resolves_privately_is_refused_before_any_redirect() {
        let server = MockServer::start();
        let base = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(302)
                .header("Location", server.url("/actual.yml"));
        });
        let target = server.mock(|when, then| {
            when.method(GET).path("/actual.yml");
            then.status(200).body("app_name: internal\n");
        });
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_with_internal_host(&temp, &server, [10, 0, 0, 5]);
        let origin = public_url(&server, "internal.example", "/base.yml");
        let downloaded_config = UrlSource::DownloadedConfig {
            config_url: "https://configs.example/base.yml".to_string(),
        };

        let err = fetcher
            .fetch_with_options_from(&origin, None, &HashMap::new(), &downloaded_config)
            .unwrap_err();

        assert!(matches!(
            err.downcast_ref::<AddressRefusal>(),
            Some(AddressRefusal::Connect(
                ConnectRefusal::LocalFromDownloadedConfig { .. }
            ))
        ));
        base.assert_calls(0);
        target.assert_calls(0);
    }
}
