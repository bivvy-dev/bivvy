//! HTTP template fetching.
//!
//! Provides an HTTP client for fetching templates from URLs with
//! ETag-based conditional requests, GitHub Contents API headers,
//! and HTTPS-only authentication.

use anyhow::Result;
use reqwest::blocking::Client;
use std::time::Duration;
use thiserror::Error;

use crate::config::address_refusal::{address_refusal_in, AddressRefusal};
use crate::config::connect_guard::{ConnectGuard, HostLookup, UrlSource};
use crate::config::remote::{
    apply_github_headers, build_http_client, extract_cache_validators, sanitize_secret,
    validate_auth_https_url, AuthHeader, DEFAULT_MAX_RESPONSE_SIZE,
};

/// Structured error returned by [`HttpFetcher::fetch_with_options`].
#[derive(Debug, Error)]
pub enum HttpFetchError {
    /// Refused to transmit authentication headers over plain HTTP.
    #[error("Refusing to send auth headers over insecure HTTP: {url}. Use HTTPS instead")]
    InsecureHttp { url: String },

    /// Remote host could not be reached (DNS, connect, timeout, or transport reset).
    #[error("Could not reach {url}: {reason}")]
    Unreachable { url: String, reason: String },

    /// Remote returned a non-success HTTP status code.
    #[error("HTTP {status} fetching {url}{hint}")]
    HttpStatus {
        url: String,
        status: u16,
        hint: String,
    },

    /// A redirect or a resolved host name pointed at an address Bivvy refuses to fetch.
    #[error(transparent)]
    RefusedAddress(#[from] AddressRefusal),

    /// Response exceeded the configured maximum byte limit.
    #[error("Response too large ({size} bytes, max {max} bytes) from {url}")]
    TooLarge { url: String, size: u64, max: u64 },
}

/// Fetches templates over HTTP/HTTPS.
pub struct HttpFetcher {
    host_lookup: HostLookup,
    timeout: Duration,
    max_response_size: u64,
    #[cfg(test)]
    allow_insecure_http: bool,
}

/// Response from fetching a template.
#[derive(Debug)]
pub struct FetchResponse {
    /// The template content.
    pub content: String,
    /// ETag header if present.
    pub etag: Option<String>,
    /// Last-Modified header if present.
    pub last_modified: Option<String>,
}

impl HttpFetcher {
    /// Create a new HTTP fetcher with default 30-second timeout.
    pub fn new() -> Self {
        Self::with_timeout(Duration::from_secs(30))
    }

    /// Create a new HTTP fetcher with custom timeout.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            host_lookup: HostLookup::default(),
            timeout,
            max_response_size: DEFAULT_MAX_RESPONSE_SIZE,
            #[cfg(test)]
            allow_insecure_http: false,
        }
    }

    /// Create a new HTTP fetcher with custom timeout and max response size.
    #[cfg(test)]
    pub fn with_max_size(timeout: Duration, max_response_size: u64) -> Self {
        Self {
            host_lookup: HostLookup::default(),
            timeout,
            max_response_size,
            allow_insecure_http: false,
        }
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

    fn client_for(
        &self,
        url: &str,
        source: &UrlSource,
        authenticated: bool,
    ) -> std::result::Result<Client, HttpFetchError> {
        let guard = ConnectGuard::new(url, source.clone(), self.host_lookup.clone());
        guard
            .check_before_connecting()
            .map_err(|refusal| HttpFetchError::RefusedAddress(refusal.into()))?;
        let require_https_redirects = authenticated && !self.allows_insecure_http();
        build_http_client(self.timeout, authenticated, require_https_redirects, guard).map_err(
            |err| HttpFetchError::Unreachable {
                url: url.to_string(),
                reason: format!("could not create an HTTP client: {err}"),
            },
        )
    }

    pub(crate) fn allows_insecure_http(&self) -> bool {
        #[cfg(test)]
        {
            self.allow_insecure_http
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    /// Get the configured timeout.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Fetch a template from a URL without conditional headers or auth.
    pub fn fetch(&self, url: &str) -> Result<FetchResponse> {
        let resp = self.fetch_with_options(url, None, None, None, None)?;
        resp.ok_or_else(|| anyhow::anyhow!("Unexpected 304 Not Modified fetching {}", url))
    }

    /// Fetch with conditional request (`If-None-Match`) without auth.
    ///
    /// Returns `None` if content is unchanged (`304 Not Modified`).
    pub fn fetch_if_changed(&self, url: &str, etag: Option<&str>) -> Result<Option<FetchResponse>> {
        self.fetch_with_options(url, etag, None, None, None)
            .map_err(Into::into)
    }

    /// Fetch with optional conditional `If-None-Match`, optional authentication,
    /// and optional per-request timeout.
    ///
    /// Returns `Ok(None)` on `304 Not Modified`, `Ok(Some(response))` on `2xx`,
    /// or a structured [`HttpFetchError`] distinguishing auth scheme refusal,
    /// network unreachability, HTTP error status, and oversized responses.
    pub fn fetch_with_options(
        &self,
        url: &str,
        etag: Option<&str>,
        auth: Option<&AuthHeader>,
        token_env_hint: Option<&str>,
        timeout: Option<Duration>,
    ) -> std::result::Result<Option<FetchResponse>, HttpFetchError> {
        self.fetch_with_options_from(
            url,
            etag,
            auth,
            token_env_hint,
            timeout,
            &UrlSource::UserConfig,
        )
    }

    /// Fetch like [`HttpFetcher::fetch_with_options`], applying the address
    /// rules for a URL written in `source` to every host the download connects to.
    pub(crate) fn fetch_with_options_from(
        &self,
        url: &str,
        etag: Option<&str>,
        auth: Option<&AuthHeader>,
        token_env_hint: Option<&str>,
        timeout: Option<Duration>,
        source: &UrlSource,
    ) -> std::result::Result<Option<FetchResponse>, HttpFetchError> {
        if auth.is_some() && !self.allows_insecure_http() && validate_auth_https_url(url).is_err() {
            return Err(HttpFetchError::InsecureHttp {
                url: url.to_string(),
            });
        }

        let secret = auth.map(|h| h.secret_value());
        let client = self.client_for(url, source, auth.is_some())?;
        let mut request = apply_github_headers(client.get(url), url);

        if let Some(t) = timeout {
            request = request.timeout(t);
        }

        if let Some(header) = auth {
            request = request.header(&header.header_name, &header.header_value);
        }

        if let Some(tag) = etag {
            request = request.header("If-None-Match", tag);
        }

        let response = request
            .send()
            .map_err(|err| match address_refusal_in(&err) {
                Some(refusal) => HttpFetchError::RefusedAddress(refusal),
                None => HttpFetchError::Unreachable {
                    url: url.to_string(),
                    reason: sanitize_secret(&err.to_string(), secret),
                },
            })?;

        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(None);
        }

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let hint = match (status, token_env_hint) {
                (401 | 403, Some(env_name)) => format!(
                    " (check that '{}' is valid and has permission to access this repository)",
                    env_name
                ),
                (404, Some(env_name)) => format!(
                    " (check that the URL exists and '{}' has access to the repository)",
                    env_name
                ),
                _ => String::new(),
            };
            return Err(HttpFetchError::HttpStatus {
                url: url.to_string(),
                status,
                hint,
            });
        }

        if let Some(len) = response.content_length() {
            if len > self.max_response_size {
                return Err(HttpFetchError::TooLarge {
                    url: url.to_string(),
                    size: len,
                    max: self.max_response_size,
                });
            }
        }

        let (new_etag, last_modified) = extract_cache_validators(response.headers());

        let content = response.text().map_err(|err| HttpFetchError::Unreachable {
            url: url.to_string(),
            reason: sanitize_secret(&err.to_string(), secret),
        })?;

        if content.len() as u64 > self.max_response_size {
            return Err(HttpFetchError::TooLarge {
                url: url.to_string(),
                size: content.len() as u64,
                max: self.max_response_size,
            });
        }

        Ok(Some(FetchResponse {
            content,
            etag: new_etag,
            last_modified,
        }))
    }
}

impl Default for HttpFetcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::remote::{GITHUB_API_VERSION, GITHUB_RAW_ACCEPT};
    use crate::config::RedirectRefusal;
    use httpmock::prelude::*;

    #[test]
    fn default_timeout_is_30_seconds() {
        let fetcher = HttpFetcher::new();
        assert_eq!(fetcher.timeout(), Duration::from_secs(30));
    }

    #[test]
    fn custom_timeout() {
        let fetcher = HttpFetcher::with_timeout(Duration::from_secs(60));
        assert_eq!(fetcher.timeout(), Duration::from_secs(60));
    }

    #[test]
    fn default_creates_fetcher() {
        let fetcher = HttpFetcher::default();
        assert_eq!(fetcher.timeout(), Duration::from_secs(30));
    }

    #[test]
    fn fetch_response_fields() {
        let response = FetchResponse {
            content: "test content".to_string(),
            etag: Some("\"abc123\"".to_string()),
            last_modified: Some("Sat, 01 Jan 2000 00:00:00 GMT".to_string()),
        };

        assert_eq!(response.content, "test content");
        assert_eq!(response.etag, Some("\"abc123\"".to_string()));
        assert!(response.last_modified.is_some());
    }

    #[test]
    fn fetch_response_optional_fields() {
        let response = FetchResponse {
            content: "test".to_string(),
            etag: None,
            last_modified: None,
        };

        assert!(response.etag.is_none());
        assert!(response.last_modified.is_none());
    }

    #[test]
    fn fetch_captures_etag() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/template.yml");
            then.status(200)
                .header("ETag", "\"v1-abc123\"")
                .body("template: content");
        });

        let fetcher = HttpFetcher::new();
        let resp = fetcher.fetch(&server.url("/template.yml")).unwrap();

        assert_eq!(resp.content, "template: content");
        assert_eq!(resp.etag, Some("\"v1-abc123\"".to_string()));
    }

    #[test]
    fn fetch_captures_last_modified() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/template.yml");
            then.status(200)
                .header("Last-Modified", "Sat, 01 Jan 2025 00:00:00 GMT")
                .body("template: content");
        });

        let fetcher = HttpFetcher::new();
        let resp = fetcher.fetch(&server.url("/template.yml")).unwrap();

        assert_eq!(
            resp.last_modified,
            Some("Sat, 01 Jan 2025 00:00:00 GMT".to_string())
        );
    }

    #[test]
    fn fetch_if_changed_sends_if_none_match() {
        let server = MockServer::start();

        let mock = server.mock(|when, then| {
            when.method(GET)
                .path("/template.yml")
                .header("If-None-Match", "\"v1-abc123\"");
            then.status(304);
        });

        let fetcher = HttpFetcher::new();
        let result = fetcher
            .fetch_if_changed(&server.url("/template.yml"), Some("\"v1-abc123\""))
            .unwrap();

        assert!(result.is_none());
        mock.assert();
    }

    #[test]
    fn fetch_if_changed_returns_none_on_304() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/unchanged.yml");
            then.status(304);
        });

        let fetcher = HttpFetcher::new();
        let result = fetcher
            .fetch_if_changed(&server.url("/unchanged.yml"), Some("\"old-etag\""))
            .unwrap();

        assert!(result.is_none());
    }

    #[test]
    fn fetch_if_changed_returns_content_on_200() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/changed.yml");
            then.status(200)
                .header("ETag", "\"v2-new\"")
                .body("updated: content");
        });

        let fetcher = HttpFetcher::new();
        let result = fetcher
            .fetch_if_changed(&server.url("/changed.yml"), Some("\"v1-old\""))
            .unwrap();

        assert!(result.is_some());
        let resp = result.unwrap();
        assert_eq!(resp.content, "updated: content");
        assert_eq!(resp.etag, Some("\"v2-new\"".to_string()));
    }

    #[test]
    fn fetch_with_options_refuses_auth_over_plain_http() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body("nope");
        });
        let fetcher = HttpFetcher::new();
        let auth = AuthHeader::bearer("ghp_plain_http_secret");

        let err = fetcher
            .fetch_with_options(
                &server.url("/templates.yml"),
                None,
                Some(&auth),
                Some("GITHUB_TOKEN"),
                None,
            )
            .unwrap_err();

        assert!(matches!(err, HttpFetchError::InsecureHttp { .. }));
        let msg = err.to_string();
        assert!(msg.contains("insecure HTTP"));
        assert!(!msg.contains("ghp_plain_http_secret"));
        mock.assert_calls(0);
    }

    #[test]
    fn fetch_with_options_sends_github_headers_and_auth() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/steps/lint.yml")
                .header("Authorization", "Bearer ghp_step_secret")
                .header("Accept", GITHUB_RAW_ACCEPT)
                .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
                .header("User-Agent", "bivvy");
            then.status(200)
                .header("ETag", "\"step-v1\"")
                .body("name: lint\n");
        });

        let fetcher = HttpFetcher::new().with_insecure_http_for_tests();
        let auth = AuthHeader::bearer("ghp_step_secret");
        let resp = fetcher
            .fetch_with_options(
                &server.url("/repos/example-org/example-config/contents/steps/lint.yml"),
                None,
                Some(&auth),
                Some("GITHUB_TOKEN"),
                None,
            )
            .unwrap()
            .unwrap();

        assert_eq!(resp.content, "name: lint\n");
        assert_eq!(resp.etag.as_deref(), Some("\"step-v1\""));
        mock.assert_calls(1);
    }

    #[test]
    fn fetch_with_options_auth_http_errors_hint_token_env_without_leaking_secret() {
        let server = MockServer::start();
        let fetcher = HttpFetcher::new().with_insecure_http_for_tests();
        let auth = AuthHeader::custom("X-Token", "secret_custom_value");

        for status in [401u16, 403, 404] {
            let mut mock = server.mock(|when, then| {
                when.method(GET)
                    .path("/private.yml")
                    .header("X-Token", "secret_custom_value");
                then.status(status);
            });
            let err = fetcher
                .fetch_with_options(
                    &server.url("/private.yml"),
                    None,
                    Some(&auth),
                    Some("MY_TPL_TOKEN"),
                    None,
                )
                .unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains(&status.to_string()), "got: {msg}");
            assert!(msg.contains("MY_TPL_TOKEN"), "got: {msg}");
            assert!(!msg.contains("secret_custom_value"), "leaked: {msg}");
            mock.delete();
        }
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
            when.method(GET).path("/redirect-tpl");
            then.status(302).header("Location", other.url("/stolen"));
        });

        let fetcher = HttpFetcher::new().with_insecure_http_for_tests();
        let auth = AuthHeader::custom("X-Private-Token", "tpl_redirect_secret");

        let err = fetcher
            .fetch_with_options(
                &origin.url("/redirect-tpl"),
                None,
                Some(&auth),
                Some("TPL_TOKEN"),
                None,
            )
            .unwrap_err()
            .to_string();
        assert!(!err.contains("tpl_redirect_secret"), "token leaked: {err}");
        other_mock.assert_calls(0);
    }

    #[test]
    fn fetch_handles_missing_etag() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/no-etag.yml");
            then.status(200).body("no etag here");
        });

        let fetcher = HttpFetcher::new();
        let resp = fetcher.fetch(&server.url("/no-etag.yml")).unwrap();

        assert_eq!(resp.content, "no etag here");
        assert!(resp.etag.is_none());
        assert!(resp.last_modified.is_none());
    }

    #[test]
    fn fetch_returns_error_on_404() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/missing.yml");
            then.status(404).body("Not Found");
        });

        let fetcher = HttpFetcher::new();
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
            then.status(500).body("Server Error");
        });

        let fetcher = HttpFetcher::new();
        let result = fetcher.fetch(&server.url("/error.yml"));

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("500"), "Error should mention 500: {}", err);
    }

    #[test]
    fn wrong_content_type_still_returns_body() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/html-response");
            then.status(200)
                .header("Content-Type", "text/html")
                .body("<html><body>Not YAML</body></html>");
        });

        let fetcher = HttpFetcher::new();
        let resp = fetcher.fetch(&server.url("/html-response")).unwrap();
        assert!(resp.content.contains("<html>"));
    }

    #[test]
    fn utf8_content_preserved() {
        let server = MockServer::start();

        let utf8_yaml = "name: テスト\ndescription: \"日本語テンプレート\"\ncategory: 国際化\n";

        server.mock(|when, then| {
            when.method(GET).path("/utf8.yml");
            then.status(200).body(utf8_yaml);
        });

        let fetcher = HttpFetcher::new();
        let resp = fetcher.fetch(&server.url("/utf8.yml")).unwrap();

        assert!(resp.content.contains("テスト"));
        assert!(resp.content.contains("日本語テンプレート"));
        assert!(resp.content.contains("国際化"));
    }

    #[test]
    fn fetch_if_changed_without_etag_does_normal_fetch() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/no-etag-check.yml");
            then.status(200)
                .header("ETag", "\"new-etag\"")
                .body("content");
        });

        let fetcher = HttpFetcher::new();
        let result = fetcher
            .fetch_if_changed(&server.url("/no-etag-check.yml"), None)
            .unwrap();

        assert!(result.is_some());
        assert_eq!(result.unwrap().etag, Some("\"new-etag\"".to_string()));
    }

    #[test]
    fn large_response_rejected() {
        let server = MockServer::start();

        let large_body = "x".repeat(100);
        server.mock(|when, then| {
            when.method(GET).path("/huge.yml");
            then.status(200).body(&large_body);
        });

        let fetcher = HttpFetcher::with_max_size(Duration::from_secs(10), 50);
        let result = fetcher.fetch(&server.url("/huge.yml"));

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("too large"), "got: {}", err);
    }

    #[test]
    fn redirect_followed_by_default() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/redirect.yml");
            then.status(301)
                .header("Location", server.url("/actual.yml"));
        });

        server.mock(|when, then| {
            when.method(GET).path("/actual.yml");
            then.status(200).body("redirected: true");
        });

        let fetcher = HttpFetcher::new();
        let resp = fetcher.fetch(&server.url("/redirect.yml")).unwrap();
        assert_eq!(resp.content, "redirected: true");
    }

    #[test]
    fn sends_bivvy_user_agent() {
        let server = MockServer::start();

        let mock = server.mock(|when, then| {
            when.method(GET)
                .path("/ua-check.yml")
                .header("User-Agent", "bivvy");
            then.status(200).body("ua: ok");
        });

        let fetcher = HttpFetcher::new();
        let resp = fetcher.fetch(&server.url("/ua-check.yml")).unwrap();
        assert_eq!(resp.content, "ua: ok");
        mock.assert();
    }

    #[test]
    fn empty_response_body_returned() {
        let server = MockServer::start();

        server.mock(|when, then| {
            when.method(GET).path("/empty.yml");
            then.status(200).body("");
        });

        let fetcher = HttpFetcher::new();
        let resp = fetcher.fetch(&server.url("/empty.yml")).unwrap();
        assert_eq!(resp.content, "");
    }

    #[test]
    fn template_redirect_from_public_host_to_loopback_is_refused_before_request() {
        let server = MockServer::start();
        let secret = server.mock(|when, then| {
            when.method(GET).path("/secret.yml");
            then.status(200).body("secret: true");
        });
        server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(302)
                .header("Location", server.url("/secret.yml"));
        });
        let fetcher = HttpFetcher::with_timeout(Duration::from_secs(5))
            .with_hosts_resolved_for_tests(&["templates.example"], *server.address());
        let origin = format!("http://templates.example:{}/templates.yml", server.port());

        let err = fetcher.fetch(&origin).unwrap_err();

        assert!(matches!(
            err.downcast_ref::<HttpFetchError>(),
            Some(HttpFetchError::RefusedAddress(AddressRefusal::Redirect(
                RedirectRefusal::LocalFromPublic { .. }
            )))
        ));
        let target = server.url("/secret.yml");
        assert_eq!(
            err.to_string(),
            format!("Refusing to follow redirect from {origin} to {target}: a public URL must not redirect to localhost or private network addresses. Ask the owner of {origin} to remove the redirect, or write {target} in your own config if you trust it")
        );
        secret.assert_calls(0);
    }

    #[test]
    fn template_redirect_to_cloud_metadata_is_refused() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(301)
                .header("Location", "http://[fd00:ec2::254]/latest/meta-data/");
        });
        let fetcher = HttpFetcher::with_timeout(Duration::from_secs(2));
        let origin = server.url("/templates.yml");

        let err = fetcher.fetch(&origin).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Refusing to follow redirect from {origin} to http://[fd00:ec2::254]/latest/meta-data/: redirects must not reach cloud metadata addresses. Ask the owner of {origin} to remove the redirect, or use a different URL")
        );
    }

    #[test]
    fn template_host_resolving_to_cloud_metadata_is_refused_before_connecting() {
        let server = MockServer::start();
        let metadata = server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body("name: x");
        });
        let fetcher = HttpFetcher::with_timeout(Duration::from_secs(5))
            .with_host_resolving_for_tests(
                "templates.example",
                *server.address(),
                "169.254.169.254".parse().unwrap(),
            );
        let url = format!("http://templates.example:{}/templates.yml", server.port());

        let err = fetcher.fetch(&url).unwrap_err();

        assert!(matches!(
            err.downcast_ref::<HttpFetchError>(),
            Some(HttpFetchError::RefusedAddress(AddressRefusal::Connect(
                crate::config::ConnectRefusal::CloudMetadata { .. }
            )))
        ));
        assert_eq!(
            err.to_string(),
            format!("Refusing to connect to templates.example for {url}: templates.example resolves to the cloud metadata address 169.254.169.254. Use a different URL")
        );
        metadata.assert_calls(0);
    }

    #[test]
    fn template_host_resolving_to_loopback_in_the_users_config_is_fetched() {
        let server = MockServer::start();
        let templates = server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body("name: internal");
        });
        let fetcher = HttpFetcher::with_timeout(Duration::from_secs(5))
            .with_host_resolving_for_tests(
                "templates.internal",
                *server.address(),
                "127.0.0.1".parse().unwrap(),
            );

        let response = fetcher
            .fetch(&format!(
                "http://templates.internal:{}/templates.yml",
                server.port()
            ))
            .unwrap();

        assert_eq!(response.content, "name: internal");
        templates.assert_calls(1);
    }

    #[test]
    fn template_url_naming_a_metadata_address_is_refused_before_connecting() {
        let fetcher = HttpFetcher::with_timeout(Duration::from_secs(2));

        let err = fetcher
            .fetch_with_options(
                "http://[fd00:ec2::254]/templates.yml",
                None,
                None,
                None,
                None,
            )
            .unwrap_err();

        assert!(matches!(
            err,
            HttpFetchError::RefusedAddress(AddressRefusal::Connect(
                crate::config::ConnectRefusal::CloudMetadata { .. }
            ))
        ));
        assert_eq!(
            err.to_string(),
            "Refusing to connect to fd00:ec2::254 for http://[fd00:ec2::254]/templates.yml: fd00:ec2::254 resolves to the cloud metadata address fd00:ec2::254. Use a different URL"
        );
    }
}
