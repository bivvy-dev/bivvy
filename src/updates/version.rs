//! Version checking against latest release.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;

/// Current version of bivvy.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const GITHUB_RELEASES_LATEST_URL: &str = "https://github.com/bivvy-dev/bivvy/releases/latest";
const CRATES_IO_API_URL: &str = "https://crates.io/api/v1/crates/bivvy";
const GITHUB_RELEASES_URL: &str = "https://github.com/bivvy-dev/bivvy/releases";
const CHECK_INTERVAL_SECS: i64 = 86400;
const DEFAULT_TIMEOUT_SECS: u64 = 10;
const MAX_REDIRECTS: usize = 5;

/// Type of remote endpoint used to discover the latest release version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionSourceKind {
    /// GitHub web redirect from `/releases/latest` to `/releases/tag/<version>`.
    GitHubRedirect,
    /// Crates.io JSON API endpoint for the `bivvy` crate.
    CratesIo,
    /// Accepts either a redirect to `/releases/tag/<version>` or a JSON payload.
    Auto,
}

/// Configured version source endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionSource {
    /// Expected response shape for this source.
    pub kind: VersionSourceKind,
    /// Endpoint URL to query.
    pub url: String,
}

/// Errors encountered while checking for the latest bivvy version.
#[derive(Debug, Error)]
pub enum VersionCheckError {
    /// The version source rejected the request due to rate limiting.
    #[error("{}", format_rate_limit_message(.url, .retry_after.as_deref()))]
    RateLimited {
        /// URL that rejected the request.
        url: String,
        /// Retry delay reported by the server, if any.
        retry_after: Option<String>,
    },
    /// The version source returned a 5xx server error.
    #[error(
        "Update server returned HTTP {status} ({reason}) from {url}. This is a temporary server error; try again later."
    )]
    ServerError {
        /// URL that returned the error.
        url: String,
        /// HTTP status code.
        status: u16,
        /// HTTP status reason phrase.
        reason: String,
    },
    /// The version source returned an unexpected non-success HTTP status.
    #[error(
        "HTTP {status} ({reason}) from {url}. Check your network or proxy settings, or check https://github.com/bivvy-dev/bivvy/releases"
    )]
    HttpError {
        /// URL that returned the error.
        url: String,
        /// HTTP status code.
        status: u16,
        /// HTTP status reason phrase.
        reason: String,
    },
    /// The HTTP request timed out before receiving a response.
    #[error(
        "Request timed out while checking {url}. Check your internet connection and try again."
    )]
    Timeout {
        /// URL that timed out.
        url: String,
    },
    /// A network or transport error prevented reaching the version source.
    #[error(
        "Could not reach {url}: {details}. Check your internet connection or proxy settings and try again."
    )]
    Network {
        /// URL that failed to connect.
        url: String,
        /// Underlying transport error description.
        details: String,
    },
    /// The response body was not valid JSON.
    #[error(
        "Received invalid JSON from {url}: {details}. Try again later or check https://github.com/bivvy-dev/bivvy/releases"
    )]
    InvalidJson {
        /// URL that returned invalid JSON.
        url: String,
        /// JSON parser error description.
        details: String,
    },
    /// The response succeeded but did not contain a valid version.
    #[error(
        "Could not determine the latest version from {url}: {details}. Check https://github.com/bivvy-dev/bivvy/releases"
    )]
    InvalidResponse {
        /// URL that returned the unexpected payload.
        url: String,
        /// Explanation of what was missing or unexpected.
        details: String,
    },
    /// Building the HTTP client failed.
    #[error("Failed to initialize HTTP client: {details}")]
    ClientBuild {
        /// Underlying client initialization error.
        details: String,
    },
    /// Every configured version source failed.
    #[error("Could not reach any update source: {details}")]
    AllSourcesFailed {
        /// Summary of each source failure.
        details: String,
    },
}

fn format_rate_limit_message(source: &str, retry_after: Option<&str>) -> String {
    match retry_after {
        Some(delay) => format!(
            "Rate limit exceeded when checking {source} (retry after {delay}). Wait and try again, or check {GITHUB_RELEASES_URL}"
        ),
        None => format!(
            "Rate limit exceeded when checking {source}. Wait a few minutes and try again, or check {GITHUB_RELEASES_URL}"
        ),
    }
}

/// Information about an available update.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInfo {
    /// Current version.
    pub current: String,
    /// Latest available version.
    pub latest: String,
    /// Whether an update is available.
    pub update_available: bool,
    /// Release URL.
    pub release_url: Option<String>,
    /// When this check was performed.
    pub checked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UpdateCache {
    info: UpdateInfo,
    cached_at: DateTime<Utc>,
}

/// Return whether automatic background update checks are disabled via environment.
pub fn is_update_check_disabled_by_env() -> bool {
    is_env_flag_enabled(env::var("BIVVY_NO_UPDATE_CHECK").ok().as_deref())
}

fn is_env_flag_enabled(value: Option<&str>) -> bool {
    value
        .map(|v| {
            let trimmed = v.trim();
            !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
        })
        .unwrap_or(false)
}

/// Check for available updates.
///
/// Returns cached result if within check interval. Logs fetch errors at debug level.
pub fn check_for_updates() -> Option<UpdateInfo> {
    if is_update_check_disabled_by_env() {
        return None;
    }

    let path = cache_path();
    check_for_updates_with_cache(path.as_deref(), fetch_latest_version)
}

fn check_for_updates_with_cache<F>(cache_file: Option<&Path>, fetch: F) -> Option<UpdateInfo>
where
    F: FnOnce() -> std::result::Result<UpdateInfo, VersionCheckError>,
{
    if let Some(cached) = cache_file.and_then(load_cache_from_path) {
        let age = Utc::now()
            .signed_duration_since(cached.cached_at)
            .num_seconds();
        if age < CHECK_INTERVAL_SECS {
            return Some(cached.info);
        }
    }

    match fetch() {
        Ok(info) => {
            if let Some(path) = cache_file {
                if let Err(err) = save_cache_to_path(path, &info) {
                    tracing::debug!("Failed to save update check cache: {}", err);
                }
            }
            Some(info)
        }
        Err(err) => {
            tracing::debug!("Background update check failed: {}", err);
            cache_file.and_then(load_cache_from_path).map(|c| c.info)
        }
    }
}

/// Check for updates without using cache.
pub fn check_for_updates_fresh() -> Result<UpdateInfo> {
    let info = fetch_latest_version()?;
    if let Err(err) = save_cache(&info) {
        tracing::debug!("Failed to refresh update check cache: {}", err);
    }
    Ok(info)
}

/// Default ordered list of version sources used when no override is configured.
pub fn default_version_sources() -> Vec<VersionSource> {
    vec![
        VersionSource {
            kind: VersionSourceKind::GitHubRedirect,
            url: GITHUB_RELEASES_LATEST_URL.to_string(),
        },
        VersionSource {
            kind: VersionSourceKind::CratesIo,
            url: CRATES_IO_API_URL.to_string(),
        },
    ]
}

fn configured_version_sources() -> Vec<VersionSource> {
    if let Ok(primary) = env::var("BIVVY_UPDATE_URL") {
        let trimmed = primary.trim();
        if !trimmed.is_empty() {
            let mut sources = vec![VersionSource {
                kind: VersionSourceKind::Auto,
                url: trimmed.to_string(),
            }];
            if let Ok(fallback) = env::var("BIVVY_UPDATE_FALLBACK_URL") {
                let fallback_trimmed = fallback.trim();
                if !fallback_trimmed.is_empty() {
                    sources.push(VersionSource {
                        kind: VersionSourceKind::Auto,
                        url: fallback_trimmed.to_string(),
                    });
                }
            }
            return sources;
        }
    }

    default_version_sources()
}

fn configured_timeout() -> Duration {
    if let Ok(raw) = env::var("BIVVY_UPDATE_TIMEOUT_MS") {
        if let Ok(ms) = raw.trim().parse::<u64>() {
            if ms > 0 {
                return Duration::from_millis(ms);
            }
        }
    }
    Duration::from_secs(DEFAULT_TIMEOUT_SECS)
}

fn fetch_latest_version() -> std::result::Result<UpdateInfo, VersionCheckError> {
    let sources = configured_version_sources();
    let timeout = configured_timeout();
    fetch_latest_version_from_sources(&sources, timeout)
}

/// Fetch the latest version by querying `sources` in order until one succeeds.
pub fn fetch_latest_version_from_sources(
    sources: &[VersionSource],
    timeout: Duration,
) -> std::result::Result<UpdateInfo, VersionCheckError> {
    if sources.is_empty() {
        return Err(VersionCheckError::AllSourcesFailed {
            details: "no update sources configured".to_string(),
        });
    }

    let mut errors = Vec::new();
    for source in sources {
        match fetch_from_source(source, timeout) {
            Ok(info) => return Ok(info),
            Err(err) => {
                tracing::debug!("Version check failed for {}: {}", source.url, err);
                errors.push(err);
            }
        }
    }

    if errors.len() == 1 {
        return Err(errors.remove(0));
    }

    let summary = errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    Err(VersionCheckError::AllSourcesFailed { details: summary })
}

fn fetch_from_source(
    source: &VersionSource,
    timeout: Duration,
) -> std::result::Result<UpdateInfo, VersionCheckError> {
    let user_agent = format!("bivvy/{} (https://github.com/bivvy-dev/bivvy)", VERSION);
    let client = reqwest::blocking::Client::builder()
        .user_agent(user_agent)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| VersionCheckError::ClientBuild {
            details: err.to_string(),
        })?;

    let mut current_url = source.url.clone();
    for _ in 0..=MAX_REDIRECTS {
        let response = client
            .get(&current_url)
            .send()
            .map_err(|err| classify_request_error(&current_url, err))?;

        let status = response.status();

        if status.is_redirection() {
            let location = header_string(&response, "location").ok_or_else(|| {
                VersionCheckError::InvalidResponse {
                    url: current_url.clone(),
                    details: "redirect response did not include a Location header".to_string(),
                }
            })?;

            let next_url = resolve_redirect_url(&current_url, &location).ok_or_else(|| {
                VersionCheckError::InvalidResponse {
                    url: current_url.clone(),
                    details: format!("redirect Location '{}' is not a valid HTTP URL", location),
                }
            })?;

            if let Some(tag) = extract_tag_from_redirect_url(&next_url) {
                return Ok(build_update_info(&tag, Some(next_url)));
            }

            current_url = next_url;
            continue;
        }

        if !status.is_success() {
            return Err(classify_http_error(&current_url, response));
        }

        if source.kind == VersionSourceKind::GitHubRedirect {
            return Err(VersionCheckError::InvalidResponse {
                url: current_url,
                details: "expected a redirect to a release tag but received HTTP 200".to_string(),
            });
        }

        let body = response
            .text()
            .map_err(|err| classify_request_error(&current_url, err))?;
        return parse_version_from_json(&current_url, &source.kind, &body);
    }

    Err(VersionCheckError::InvalidResponse {
        url: source.url.clone(),
        details: "exceeded maximum number of redirects without reaching a release tag".to_string(),
    })
}

fn header_string(response: &reqwest::blocking::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn classify_request_error(source_url: &str, err: reqwest::Error) -> VersionCheckError {
    if err.is_timeout() {
        return VersionCheckError::Timeout {
            url: source_url.to_string(),
        };
    }

    VersionCheckError::Network {
        url: source_url.to_string(),
        details: err.to_string(),
    }
}

fn classify_http_error(
    source_url: &str,
    response: reqwest::blocking::Response,
) -> VersionCheckError {
    let status = response.status();
    let code = status.as_u16();
    let reason = status.canonical_reason().unwrap_or("Unknown").to_string();
    let retry_after = header_string(&response, "retry-after");
    let remaining = header_string(&response, "x-ratelimit-remaining");

    if code == 429 {
        return VersionCheckError::RateLimited {
            url: source_url.to_string(),
            retry_after,
        };
    }

    if code == 403 {
        let body = response.text().unwrap_or_default();
        let body_mentions_limit = body.to_ascii_lowercase().contains("rate limit");
        if remaining.as_deref() == Some("0") || retry_after.is_some() || body_mentions_limit {
            return VersionCheckError::RateLimited {
                url: source_url.to_string(),
                retry_after,
            };
        }
    }

    if status.is_server_error() {
        return VersionCheckError::ServerError {
            url: source_url.to_string(),
            status: code,
            reason,
        };
    }

    VersionCheckError::HttpError {
        url: source_url.to_string(),
        status: code,
        reason,
    }
}

fn parse_version_from_json(
    source_url: &str,
    kind: &VersionSourceKind,
    body: &str,
) -> std::result::Result<UpdateInfo, VersionCheckError> {
    let json: serde_json::Value =
        serde_json::from_str(body).map_err(|err| VersionCheckError::InvalidJson {
            url: source_url.to_string(),
            details: err.to_string(),
        })?;

    let extracted = match kind {
        VersionSourceKind::CratesIo => extract_crates_io_version(&json),
        VersionSourceKind::Auto => {
            extract_crates_io_version(&json).or_else(|| extract_github_api_version(&json))
        }
        VersionSourceKind::GitHubRedirect => None,
    };

    let (raw_version, release_url) =
        extracted.ok_or_else(|| VersionCheckError::InvalidResponse {
            url: source_url.to_string(),
            details: "response did not include a release version".to_string(),
        })?;

    let version =
        normalize_version(&raw_version).ok_or_else(|| VersionCheckError::InvalidResponse {
            url: source_url.to_string(),
            details: format!("release version '{}' is not valid", raw_version),
        })?;

    Ok(build_update_info(&version, release_url))
}

fn extract_crates_io_version(json: &serde_json::Value) -> Option<(String, Option<String>)> {
    let crate_obj = json.get("crate")?;
    let raw = crate_obj
        .get("max_stable_version")
        .and_then(|v| v.as_str())
        .or_else(|| crate_obj.get("max_version").and_then(|v| v.as_str()))
        .or_else(|| crate_obj.get("newest_version").and_then(|v| v.as_str()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let version = trimmed.trim_start_matches(['v', 'V']);
    let release_url = Some(format!("{}/tag/{}", GITHUB_RELEASES_URL, version));
    Some((trimmed.to_string(), release_url))
}

fn extract_github_api_version(json: &serde_json::Value) -> Option<(String, Option<String>)> {
    let raw = json.get("tag_name").and_then(|v| v.as_str())?.trim();
    if raw.is_empty() {
        return None;
    }
    let release_url = json
        .get("html_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            let version = raw.trim_start_matches(['v', 'V']);
            Some(format!("{}/tag/{}", GITHUB_RELEASES_URL, version))
        });
    Some((raw.to_string(), release_url))
}

fn normalize_version(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(trimmed.to_string())
}

fn extract_tag_from_redirect_url(url: &str) -> Option<String> {
    let marker = "/releases/tag/";
    let idx = url.find(marker)?;
    let rest = &url[idx + marker.len()..];
    let segment = rest.split(['?', '#', '/']).next()?;
    normalize_version(segment)
}

fn resolve_redirect_url(base: &str, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.starts_with("https://") || loc.starts_with("http://") {
        return Some(loc.to_string());
    }

    let scheme_end = base.find("://")?;
    let scheme = &base[..scheme_end];
    if scheme != "http" && scheme != "https" {
        return None;
    }

    if loc.starts_with("//") {
        return Some(format!("{}:{}", scheme, loc));
    }

    let after_scheme = &base[scheme_end + 3..];
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let origin = &base[..scheme_end + 3 + authority_end];

    if loc.starts_with('/') {
        return Some(format!("{}{}", origin, loc));
    }

    let path_end = base.find(['?', '#']).unwrap_or(base.len());
    let base_without_query = &base[..path_end];
    let parent = match base_without_query.rfind('/') {
        Some(idx) if idx >= scheme_end + 3 => &base_without_query[..=idx],
        _ => return Some(format!("{}/{}", origin, loc)),
    };
    Some(format!("{}{}", parent, loc))
}

fn build_update_info(latest: &str, release_url: Option<String>) -> UpdateInfo {
    let update_available = is_newer_version(latest, VERSION);
    UpdateInfo {
        current: VERSION.to_string(),
        latest: latest.to_string(),
        update_available,
        release_url,
        checked_at: Utc::now(),
    }
}

fn is_newer_version(latest: &str, current: &str) -> bool {
    let parse_version = |v: &str| -> Vec<u32> {
        v.split('.')
            .take(3)
            .filter_map(|s| s.parse().ok())
            .collect()
    };

    let latest_parts = parse_version(latest);
    let current_parts = parse_version(current);

    for (l, c) in latest_parts.iter().zip(current_parts.iter()) {
        if l > c {
            return true;
        }
        if l < c {
            return false;
        }
    }

    latest_parts.len() > current_parts.len()
}

fn cache_path() -> Option<PathBuf> {
    crate::sys::cache_dir().map(|d| d.join("bivvy").join("update_check.json"))
}

fn reconcile_cached_info(mut info: UpdateInfo, running_version: &str) -> UpdateInfo {
    info.current = running_version.to_string();
    info.update_available = is_newer_version(&info.latest, running_version);
    info
}

fn load_cache_from_path(path: &Path) -> Option<UpdateCache> {
    let content = fs::read_to_string(path).ok()?;
    let mut cached: UpdateCache = serde_json::from_str(&content).ok()?;
    cached.info = reconcile_cached_info(cached.info, VERSION);
    Some(cached)
}

fn save_cache(info: &UpdateInfo) -> Result<()> {
    let path = cache_path().context("No cache directory")?;
    save_cache_to_path(&path, info)
}

fn save_cache_to_path(path: &Path, info: &UpdateInfo) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let cache = UpdateCache {
        info: info.clone(),
        cached_at: Utc::now(),
    };

    let content = serde_json::to_string_pretty(&cache)?;
    fs::write(path, content)?;

    Ok(())
}

/// Clear the update check cache.
pub fn clear_cache() -> Result<()> {
    if let Some(path) = cache_path() {
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use httpmock::prelude::*;

    #[test]
    fn version_constant_exists() {
        assert!(!VERSION.is_empty());
    }

    #[test]
    fn default_sources_avoid_github_rest_api() {
        let sources = default_version_sources();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].kind, VersionSourceKind::GitHubRedirect);
        assert_eq!(sources[0].url, GITHUB_RELEASES_LATEST_URL);
        assert_eq!(sources[1].kind, VersionSourceKind::CratesIo);
        assert_eq!(sources[1].url, CRATES_IO_API_URL);
        assert!(sources.iter().all(|s| !s.url.contains("api.github.com")));
    }

    #[test]
    fn fetch_succeeds_from_github_redirect() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/releases/latest");
            then.status(302).header(
                "Location",
                "https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0",
            );
        });

        let sources = vec![VersionSource {
            kind: VersionSourceKind::GitHubRedirect,
            url: server.url("/releases/latest"),
        }];
        let info = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap();

        assert_eq!(info.latest, "99.0.0");
        assert!(info.update_available);
        assert_eq!(
            info.release_url.as_deref(),
            Some("https://github.com/bivvy-dev/bivvy/releases/tag/99.0.0")
        );
        mock.assert_calls(1);
    }

    #[test]
    fn fetch_succeeds_from_crates_io_json_when_up_to_date() {
        let server = MockServer::start();
        let body = format!(r#"{{"crate":{{"max_stable_version":"{VERSION}"}}}}"#);
        let mock = server.mock(|when, then| {
            when.method(GET).path("/api/v1/crates/bivvy");
            then.status(200)
                .header("Content-Type", "application/json")
                .body(body);
        });

        let sources = vec![VersionSource {
            kind: VersionSourceKind::CratesIo,
            url: server.url("/api/v1/crates/bivvy"),
        }];
        let info = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap();

        assert_eq!(info.latest, VERSION);
        assert!(!info.update_available);
        mock.assert_calls(1);
    }

    #[test]
    fn fetch_falls_back_to_secondary_source_after_rate_limit_403() {
        let server = MockServer::start();
        let primary = server.mock(|when, then| {
            when.method(GET).path("/primary");
            then.status(403)
                .header("X-RateLimit-Remaining", "0")
                .body(r#"{"message":"API rate limit exceeded"}"#);
        });
        let fallback = server.mock(|when, then| {
            when.method(GET).path("/fallback");
            then.status(200)
                .header("Content-Type", "application/json")
                .body(r#"{"crate":{"max_stable_version":"99.1.0"}}"#);
        });

        let sources = vec![
            VersionSource {
                kind: VersionSourceKind::Auto,
                url: server.url("/primary"),
            },
            VersionSource {
                kind: VersionSourceKind::CratesIo,
                url: server.url("/fallback"),
            },
        ];
        let info = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap();

        assert_eq!(info.latest, "99.1.0");
        assert!(info.update_available);
        primary.assert_calls(1);
        fallback.assert_calls(1);
    }

    #[test]
    fn fetch_reports_rate_limit_403_with_actionable_message() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/limited");
            then.status(403)
                .header("X-RateLimit-Remaining", "0")
                .header("Retry-After", "60")
                .body(r#"{"message":"API rate limit exceeded"}"#);
        });

        let sources = vec![VersionSource {
            kind: VersionSourceKind::Auto,
            url: server.url("/limited"),
        }];
        let err = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap_err();
        let msg = err.to_string();

        assert!(matches!(err, VersionCheckError::RateLimited { .. }));
        assert!(msg.contains("Rate limit exceeded"), "got: {msg}");
        assert!(msg.contains("retry after 60"), "got: {msg}");
        assert!(!msg.contains("No tag_name in response"), "got: {msg}");
    }

    #[test]
    fn fetch_reports_429_as_rate_limited() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/too-many");
            then.status(429).body("Too Many Requests");
        });

        let sources = vec![VersionSource {
            kind: VersionSourceKind::Auto,
            url: server.url("/too-many"),
        }];
        let err = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap_err();

        assert!(matches!(err, VersionCheckError::RateLimited { .. }));
    }

    #[test]
    fn fetch_reports_non_rate_limit_403_as_http_error() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/forbidden");
            then.status(403).body("Forbidden by corporate proxy");
        });

        let sources = vec![VersionSource {
            kind: VersionSourceKind::Auto,
            url: server.url("/forbidden"),
        }];
        let err = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap_err();

        assert!(matches!(
            err,
            VersionCheckError::HttpError { status: 403, .. }
        ));
    }

    #[test]
    fn fetch_reports_5xx_error_as_server_error() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/boom");
            then.status(502).body("Bad Gateway");
        });

        let sources = vec![VersionSource {
            kind: VersionSourceKind::Auto,
            url: server.url("/boom"),
        }];
        let err = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap_err();
        let msg = err.to_string();

        assert!(matches!(
            err,
            VersionCheckError::ServerError { status: 502, .. }
        ));
        assert!(msg.contains("HTTP 502"), "got: {msg}");
        assert!(msg.contains("try again later"), "got: {msg}");
    }

    #[test]
    fn fetch_reports_invalid_json_with_actionable_message() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/broken-json");
            then.status(200).body("<html>not json</html>");
        });

        let sources = vec![VersionSource {
            kind: VersionSourceKind::CratesIo,
            url: server.url("/broken-json"),
        }];
        let err = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap_err();
        let msg = err.to_string();

        assert!(matches!(err, VersionCheckError::InvalidJson { .. }));
        assert!(msg.contains("Received invalid JSON"), "got: {msg}");
    }

    #[test]
    fn fetch_reports_missing_version_without_tag_name_message() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/empty-json");
            then.status(200).body("{}");
        });

        let sources = vec![VersionSource {
            kind: VersionSourceKind::Auto,
            url: server.url("/empty-json"),
        }];
        let err = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap_err();
        let msg = err.to_string();

        assert!(matches!(err, VersionCheckError::InvalidResponse { .. }));
        assert!(!msg.contains("No tag_name in response"), "got: {msg}");
    }

    #[test]
    fn fetch_reports_timeout_actionably() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/slow");
            then.status(200)
                .delay(Duration::from_millis(500))
                .body(r#"{"tag_name":"99.0.0"}"#);
        });

        let sources = vec![VersionSource {
            kind: VersionSourceKind::Auto,
            url: server.url("/slow"),
        }];
        let err =
            fetch_latest_version_from_sources(&sources, Duration::from_millis(100)).unwrap_err();

        assert!(matches!(err, VersionCheckError::Timeout { .. }));
        assert!(err.to_string().contains("timed out"));
    }

    #[test]
    fn fetch_combines_errors_when_all_sources_fail() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/first");
            then.status(403)
                .header("X-RateLimit-Remaining", "0")
                .body(r#"{"message":"API rate limit exceeded"}"#);
        });
        server.mock(|when, then| {
            when.method(GET).path("/second");
            then.status(503).body("Service Unavailable");
        });

        let sources = vec![
            VersionSource {
                kind: VersionSourceKind::GitHubRedirect,
                url: server.url("/first"),
            },
            VersionSource {
                kind: VersionSourceKind::CratesIo,
                url: server.url("/second"),
            },
        ];
        let err = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap_err();
        let msg = err.to_string();

        assert!(matches!(err, VersionCheckError::AllSourcesFailed { .. }));
        assert!(msg.contains("Rate limit exceeded"), "got: {msg}");
        assert!(msg.contains("HTTP 503"), "got: {msg}");
    }

    #[test]
    fn fetch_follows_intermediate_redirect_to_release_tag() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/start");
            then.status(301).header("Location", "/releases/latest");
        });
        server.mock(|when, then| {
            when.method(GET).path("/releases/latest");
            then.status(302)
                .header("Location", "/bivvy-dev/bivvy/releases/tag/v99.2.0");
        });

        let sources = vec![VersionSource {
            kind: VersionSourceKind::GitHubRedirect,
            url: server.url("/start"),
        }];
        let info = fetch_latest_version_from_sources(&sources, Duration::from_secs(2)).unwrap();

        assert_eq!(info.latest, "99.2.0");
        assert!(info.update_available);
    }

    #[test]
    fn resolve_redirect_url_handles_absolute_and_relative_locations() {
        assert_eq!(
            resolve_redirect_url(
                "https://github.com/bivvy-dev/bivvy/releases/latest",
                "https://github.com/bivvy-dev/bivvy/releases/tag/1.12.0"
            ),
            Some("https://github.com/bivvy-dev/bivvy/releases/tag/1.12.0".to_string())
        );
        assert_eq!(
            resolve_redirect_url(
                "https://github.com/bivvy-dev/bivvy/releases/latest",
                "/bivvy-dev/bivvy/releases/tag/1.12.0"
            ),
            Some("https://github.com/bivvy-dev/bivvy/releases/tag/1.12.0".to_string())
        );
        assert_eq!(
            resolve_redirect_url(
                "https://github.com/bivvy-dev/bivvy/releases/latest",
                "//github.com/bivvy-dev/bivvy/releases/tag/1.12.0"
            ),
            Some("https://github.com/bivvy-dev/bivvy/releases/tag/1.12.0".to_string())
        );
        assert_eq!(
            resolve_redirect_url("https://example.com/a/b", "c"),
            Some("https://example.com/a/c".to_string())
        );
    }

    #[test]
    fn extract_tag_from_redirect_url_strips_v_prefix_and_query() {
        assert_eq!(
            extract_tag_from_redirect_url("https://github.com/bivvy-dev/bivvy/releases/tag/1.12.0"),
            Some("1.12.0".to_string())
        );
        assert_eq!(
            extract_tag_from_redirect_url(
                "https://github.com/bivvy-dev/bivvy/releases/tag/v1.12.0?foo=bar"
            ),
            Some("1.12.0".to_string())
        );
        assert_eq!(
            extract_tag_from_redirect_url("https://github.com/bivvy-dev/bivvy/releases"),
            None
        );
    }

    #[test]
    fn is_newer_version_basic() {
        assert!(is_newer_version("0.2.0", "0.1.0"));
        assert!(is_newer_version("1.0.0", "0.9.0"));
        assert!(is_newer_version("0.1.1", "0.1.0"));
    }

    #[test]
    fn is_newer_version_same() {
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("1.0.0", "1.0.0"));
    }

    #[test]
    fn is_newer_version_older() {
        assert!(!is_newer_version("0.1.0", "0.2.0"));
        assert!(!is_newer_version("0.9.0", "1.0.0"));
    }

    #[test]
    fn update_info_creation() {
        let info = UpdateInfo {
            current: "0.1.0".to_string(),
            latest: "0.2.0".to_string(),
            update_available: true,
            release_url: Some("https://github.com/bivvy-dev/bivvy/releases".to_string()),
            checked_at: Utc::now(),
        };

        assert!(info.update_available);
        assert_eq!(info.current, "0.1.0");
        assert_eq!(info.latest, "0.2.0");
    }

    #[test]
    fn cache_path_is_valid() {
        if let Some(p) = cache_path() {
            assert!(p.ends_with("update_check.json"));
        }
    }

    #[test]
    fn is_newer_version_handles_prerelease() {
        assert!(!is_newer_version("0.1.0.1", "0.1.0"));
    }

    #[test]
    fn is_newer_version_major_bump() {
        assert!(is_newer_version("2.0.0", "1.9.9"));
        assert!(is_newer_version("10.0.0", "9.99.99"));
    }

    #[test]
    fn is_newer_version_minor_bump() {
        assert!(is_newer_version("1.2.0", "1.1.99"));
        assert!(!is_newer_version("1.1.0", "1.2.0"));
    }

    #[test]
    fn is_newer_version_patch_bump() {
        assert!(is_newer_version("1.0.5", "1.0.4"));
        assert!(!is_newer_version("1.0.4", "1.0.5"));
    }

    #[test]
    fn is_newer_version_with_single_component() {
        assert!(is_newer_version("2", "1"));
        assert!(!is_newer_version("1", "2"));
    }

    #[test]
    fn is_newer_version_with_two_components() {
        assert!(is_newer_version("1.1", "1.0"));
        assert!(!is_newer_version("1.0", "1.1"));
    }

    #[test]
    fn clear_cache_works() {
        let result = clear_cache();
        assert!(result.is_ok());
    }

    #[test]
    fn update_info_serialization() {
        let info = UpdateInfo {
            current: "0.1.0".to_string(),
            latest: "0.2.0".to_string(),
            update_available: true,
            release_url: None,
            checked_at: Utc::now(),
        };

        let json = serde_json::to_string(&info).unwrap();
        let parsed: UpdateInfo = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.current, info.current);
        assert_eq!(parsed.latest, info.latest);
        assert_eq!(parsed.update_available, info.update_available);
    }

    #[test]
    fn update_info_with_no_release_url() {
        let info = UpdateInfo {
            current: "0.1.0".to_string(),
            latest: "0.2.0".to_string(),
            update_available: false,
            release_url: None,
            checked_at: Utc::now(),
        };

        assert!(!info.update_available);
        assert!(info.release_url.is_none());
    }

    #[test]
    fn is_newer_version_empty_string() {
        assert!(!is_newer_version("", "0.1.0"));
        assert!(is_newer_version("0.1.0", ""));
    }

    #[test]
    fn is_newer_version_invalid_format() {
        assert!(!is_newer_version("abc", "0.1.0"));
        assert!(is_newer_version("0.1.0", "abc"));
    }

    #[test]
    fn cached_update_recomputes_availability_against_running_version() {
        let temp = tempfile::TempDir::new().unwrap();
        let cache_file = temp.path().join("update_check.json");
        let stale_entry = UpdateCache {
            info: UpdateInfo {
                current: "0.0.1".to_string(),
                latest: VERSION.to_string(),
                update_available: true,
                release_url: Some(format!("{}/tag/{}", GITHUB_RELEASES_URL, VERSION)),
                checked_at: Utc::now(),
            },
            cached_at: Utc::now(),
        };
        fs::write(&cache_file, serde_json::to_string(&stale_entry).unwrap()).unwrap();

        let result = check_for_updates_with_cache(Some(&cache_file), || {
            panic!("should return reconciled fresh cache without fetching")
        })
        .unwrap();

        assert_eq!(result.current, VERSION);
        assert_eq!(result.latest, VERSION);
        assert!(!result.update_available);
    }

    #[test]
    fn is_env_flag_enabled_parses_all_values() {
        assert!(!is_env_flag_enabled(None));
        assert!(!is_env_flag_enabled(Some("")));
        assert!(!is_env_flag_enabled(Some("   ")));
        assert!(!is_env_flag_enabled(Some("0")));
        assert!(!is_env_flag_enabled(Some(" 0 ")));
        assert!(!is_env_flag_enabled(Some("false")));
        assert!(!is_env_flag_enabled(Some("FALSE")));
        assert!(!is_env_flag_enabled(Some("False")));
        assert!(is_env_flag_enabled(Some("1")));
        assert!(is_env_flag_enabled(Some("true")));
        assert!(is_env_flag_enabled(Some("yes")));
    }
}
