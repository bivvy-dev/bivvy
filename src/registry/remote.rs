//! Remote template loading from HTTP and Git sources.
//!
//! Fetches templates from URLs defined in `template_sources` using ETag
//! revalidation on every run (no time-based expiry), optional HTTPS-only
//! token authentication, and offline fallback to cached copies with warnings.

use anyhow::{anyhow, Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use super::fetch::git::reject_backslashes;
use super::fetch::{GitFetcher, HttpFetchError, HttpFetcher};
use super::template::Template;
use crate::cache::CacheStore;
use crate::config::address_refusal::AddressRefusal;
use crate::config::connect_guard::{check_written_url, PinnedGitAddress};
use crate::config::remote::{resolve_auth_config, validate_auth_https_url};
use crate::config::requires_passed::{describe_unlisted_requirement, YamlFile};
use crate::config::schema::{TemplateSource as TemplateSourceConfig, TemplateSourceKind};

enum SourceLoadError {
    AuthConfig(anyhow::Error),
    Untrusted(anyhow::Error),
    RefusedAddress(AddressRefusal),
    Fetch(anyhow::Error),
}

impl From<HttpFetchError> for SourceLoadError {
    fn from(error: HttpFetchError) -> Self {
        match error {
            HttpFetchError::RefusedAddress(refusal) => Self::RefusedAddress(refusal),
            other => Self::Fetch(other.into()),
        }
    }
}

/// Approves a template source URL before it is fetched.
pub type TrustCheck<'a> = dyn FnMut(&str) -> Result<()> + 'a;

struct LoadedSource {
    templates: Vec<Template>,
    warning: Option<String>,
}

/// Loads templates from remote sources with ETag revalidation and offline fallback.
#[derive(Debug, Clone)]
pub struct RemoteLoader {
    templates: HashMap<String, (Template, u32)>,
    warnings: Vec<String>,
    source_errors: Vec<String>,
}

impl RemoteLoader {
    /// Create a new remote loader by fetching templates from the given sources.
    ///
    /// HTTP sources always check the remote server via ETag (`If-None-Match`)
    /// with no time-based cache bypass. Authentication configuration errors
    /// (plain HTTP with auth or missing token environment variable) fail
    /// immediately; unreachable remotes fall back to a cached copy with a
    /// warning, or record an error when no cached copy exists.
    ///
    /// `trust_check` runs for each source URL after its auth settings are
    /// checked and before anything is fetched. An error from it stops
    /// loading right away.
    pub fn new(
        sources: &[TemplateSourceConfig],
        http_fetcher: &HttpFetcher,
        git_fetcher: &GitFetcher,
        cache: &CacheStore,
        trust_check: &mut TrustCheck<'_>,
    ) -> Result<Self> {
        Self::new_with_env(
            sources,
            http_fetcher,
            git_fetcher,
            cache,
            &HashMap::new(),
            trust_check,
        )
    }

    pub(crate) fn new_with_env(
        sources: &[TemplateSourceConfig],
        http_fetcher: &HttpFetcher,
        git_fetcher: &GitFetcher,
        cache: &CacheStore,
        env_vars: &HashMap<String, String>,
        trust_check: &mut TrustCheck<'_>,
    ) -> Result<Self> {
        let mut templates = HashMap::new();
        let mut warnings = Vec::new();
        let mut source_errors = Vec::new();

        let mut ordered: Vec<&TemplateSourceConfig> = sources.iter().collect();
        ordered.sort_by_key(|s| s.priority);
        for source in &ordered {
            check_source_url(source)?;
        }

        for source in ordered {
            let result = match source.effective_kind() {
                TemplateSourceKind::Http => {
                    Self::load_http_source(source, http_fetcher, cache, env_vars, trust_check)
                }
                TemplateSourceKind::Git => Self::load_git_source(source, git_fetcher, trust_check)
                    .map(|loaded| LoadedSource {
                        templates: loaded,
                        warning: None,
                    }),
            };

            match result {
                Ok(loaded) => {
                    if let Some(warning) = loaded.warning {
                        tracing::warn!("{}", warning);
                        warnings.push(warning);
                    }
                    for template in loaded.templates {
                        let key = format!("{}/{}", template.category, template.name);
                        templates.entry(key).or_insert((template, source.priority));
                    }
                }
                Err(SourceLoadError::AuthConfig(e)) | Err(SourceLoadError::Untrusted(e)) => {
                    return Err(e);
                }
                Err(SourceLoadError::RefusedAddress(refusal)) => {
                    return Err(refusal.into());
                }
                Err(SourceLoadError::Fetch(e)) => {
                    let msg = e.to_string();
                    tracing::warn!("Failed to load templates from {}: {}", source.url, msg);
                    source_errors.push(msg);
                }
            }
        }

        Ok(Self {
            templates,
            warnings,
            source_errors,
        })
    }

    /// Create an empty remote loader (no sources).
    pub fn empty() -> Self {
        Self {
            templates: HashMap::new(),
            warnings: Vec::new(),
            source_errors: Vec::new(),
        }
    }

    /// Offline-fallback warnings collected while loading remote template sources.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Errors recorded for remote sources that failed without a cached copy.
    pub fn source_errors(&self) -> &[String] {
        &self.source_errors
    }

    fn load_http_source(
        source: &TemplateSourceConfig,
        fetcher: &HttpFetcher,
        cache: &CacheStore,
        env_vars: &HashMap<String, String>,
        trust_check: &mut TrustCheck<'_>,
    ) -> std::result::Result<LoadedSource, SourceLoadError> {
        let auth_header = match &source.auth {
            Some(auth_cfg) => {
                if !fetcher.allows_insecure_http() {
                    validate_auth_https_url(&source.url).map_err(SourceLoadError::AuthConfig)?;
                }
                let header = resolve_auth_config(auth_cfg, &source.url, env_vars)
                    .map_err(SourceLoadError::AuthConfig)?;
                Some(header)
            }
            None => None,
        };
        trust_check(&source.url).map_err(SourceLoadError::Untrusted)?;

        let token_env_hint = source.auth.as_ref().map(|a| a.token_env.as_str());
        let source_id = format!("http:{}", source.url);

        let existing_entry = cache
            .load(&source_id, "_index")
            .map_err(SourceLoadError::Fetch)?;
        let cached_content = match &existing_entry {
            Some(entry) if entry.content_path.exists() => {
                Some(cache.read_content(entry).map_err(SourceLoadError::Fetch)?)
            }
            _ => None,
        };
        let cached_etag = existing_entry
            .as_ref()
            .and_then(|entry| entry.metadata.etag.as_deref())
            .filter(|_| cached_content.is_some());

        let timeout = Some(Duration::from_secs(source.timeout));
        match fetcher.fetch_with_options_from(
            &source.url,
            cached_etag,
            auth_header.as_ref(),
            token_env_hint,
            timeout,
            &source.origin,
        ) {
            Ok(None) => {
                let content = match cached_content {
                    Some(c) => c,
                    None => {
                        let fresh = fetcher
                            .fetch_with_options_from(
                                &source.url,
                                None,
                                auth_header.as_ref(),
                                token_env_hint,
                                timeout,
                                &source.origin,
                            )
                            .map_err(SourceLoadError::from)?
                            .ok_or_else(|| {
                                SourceLoadError::Fetch(anyhow!(
                                    "Unexpected 304 Not Modified fetching {}",
                                    source.url
                                ))
                            })?;
                        Self::store_cached(cache, &source_id, &fresh.content, fresh.etag)
                            .map_err(SourceLoadError::Fetch)?;
                        fresh.content
                    }
                };
                let templates = Self::parse_templates(&content).map_err(SourceLoadError::Fetch)?;
                Ok(LoadedSource {
                    templates,
                    warning: None,
                })
            }
            Ok(Some(response)) => {
                Self::store_cached(cache, &source_id, &response.content, response.etag)
                    .map_err(SourceLoadError::Fetch)?;
                let templates =
                    Self::parse_templates(&response.content).map_err(SourceLoadError::Fetch)?;
                Ok(LoadedSource {
                    templates,
                    warning: None,
                })
            }
            Err(HttpFetchError::InsecureHttp { url }) => Err(SourceLoadError::AuthConfig(anyhow!(
                "Refusing to send auth headers over insecure HTTP: {}. Use HTTPS instead",
                url
            ))),
            Err(HttpFetchError::Unreachable { url, reason }) => {
                if let Some(content) = cached_content {
                    let warning = format!(
                        "Could not reach {} ({}); using cached copy, which may be out of date.",
                        url, reason
                    );
                    let templates =
                        Self::parse_templates(&content).map_err(SourceLoadError::Fetch)?;
                    Ok(LoadedSource {
                        templates,
                        warning: Some(warning),
                    })
                } else {
                    Err(SourceLoadError::Fetch(anyhow!(
                        "Could not reach {} and no cached copy is available: {}",
                        url,
                        reason
                    )))
                }
            }
            Err(err) => Err(err.into()),
        }
    }

    fn store_cached(
        cache: &CacheStore,
        source_id: &str,
        content: &str,
        etag: Option<String>,
    ) -> Result<()> {
        let mut entry = cache.store(source_id, "_index", content, u64::MAX)?;
        entry.metadata.etag = etag;
        cache.update(&entry)?;
        Ok(())
    }

    fn load_git_source(
        source: &TemplateSourceConfig,
        fetcher: &GitFetcher,
        trust_check: &mut TrustCheck<'_>,
    ) -> std::result::Result<Vec<Template>, SourceLoadError> {
        trust_check(&source.url).map_err(SourceLoadError::Untrusted)?;
        let pinned_address = fetcher
            .check_source_address(&source.url, &source.origin)
            .map_err(|refusal| SourceLoadError::RefusedAddress(refusal.into()))?;
        Self::clone_git_templates(source, fetcher, pinned_address.as_ref())
            .map_err(SourceLoadError::Fetch)
    }

    fn clone_git_templates(
        source: &TemplateSourceConfig,
        fetcher: &GitFetcher,
        pinned_address: Option<&PinnedGitAddress>,
    ) -> Result<Vec<Template>> {
        let result = fetcher
            .fetch_checked_source(&source.url, source.git_ref.as_deref(), pinned_address)
            .with_context(|| format!("Failed to clone git source: {}", source.url))?;

        let walk_root = match &source.path {
            Some(sub) => result.local_path.join(sub),
            None => result.local_path.clone(),
        };

        if !walk_root.exists() {
            anyhow::bail!(
                "Git source path does not exist: {} (in {})",
                source.path.as_deref().unwrap_or(""),
                source.url
            );
        }

        let mut templates = Vec::new();
        Self::walk_templates(&walk_root, &mut templates);
        Ok(templates)
    }

    fn walk_templates(dir: &Path, out: &mut Vec<Template>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };

        for entry in entries.flatten() {
            let path = entry.path();

            if path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with('.'))
                .unwrap_or(false)
            {
                continue;
            }

            if path.is_dir() {
                Self::walk_templates(&path, out);
                continue;
            }

            let is_yaml = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e == "yml" || e == "yaml")
                .unwrap_or(false);
            if !is_yaml {
                continue;
            }

            match fs::read_to_string(&path) {
                Ok(content) => match Self::parse_templates(&content) {
                    Ok(parsed) => out.extend(parsed),
                    Err(e) => {
                        tracing::warn!("Failed to parse template at {}: {}", path.display(), e);
                    }
                },
                Err(e) => {
                    tracing::warn!("Failed to read template at {}: {}", path.display(), e);
                }
            }
        }
    }

    fn parse_templates(content: &str) -> Result<Vec<Template>> {
        if let Ok(templates) = serde_yaml::from_str::<Vec<Template>>(content) {
            return Ok(templates);
        }

        if let Ok(template) = serde_yaml::from_str::<Template>(content) {
            return Ok(vec![template]);
        }

        let problem = serde_yaml::from_str(content)
            .ok()
            .and_then(|value| describe_unlisted_requirement(&value, YamlFile::Template));
        if let Some(problem) = problem {
            anyhow::bail!(problem);
        }

        anyhow::bail!(
            "Remote source returned content that is neither a template nor a list of templates"
        )
    }

    /// Get a template by name (unqualified: returns first match).
    pub fn get(&self, name: &str) -> Option<&Template> {
        if let Some((t, _)) = self.templates.get(name) {
            return Some(t);
        }
        self.templates
            .values()
            .find(|(t, _)| t.name == name)
            .map(|(t, _)| t)
    }

    /// Get a template with its priority (unqualified: returns first match).
    pub fn get_with_priority(&self, name: &str) -> Option<(&Template, u32)> {
        if let Some((t, p)) = self.templates.get(name) {
            return Some((t, *p));
        }
        self.templates
            .values()
            .find(|(t, _)| t.name == name)
            .map(|(t, p)| (t, *p))
    }

    /// Get a template with its priority, filtering by category.
    pub fn get_with_priority_by_category(
        &self,
        name: &str,
        category: &str,
    ) -> Option<(&Template, u32)> {
        let key = format!("{}/{}", category, name);
        self.templates.get(&key).map(|(t, p)| (t, *p))
    }

    /// Check if a template exists (by unqualified name).
    pub fn has(&self, name: &str) -> bool {
        self.templates.contains_key(name) || self.templates.values().any(|(t, _)| t.name == name)
    }

    /// Get all template names (qualified as `category/name`).
    pub fn template_names(&self) -> Vec<&str> {
        self.templates.keys().map(|s| s.as_str()).collect()
    }
}

fn check_source_url(source: &TemplateSourceConfig) -> Result<()> {
    if source.effective_kind() == TemplateSourceKind::Git {
        reject_backslashes(&source.url)?;
    }
    check_written_url(&source.url, &source.origin).map_err(AddressRefusal::from)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::connect_guard::UrlSource;
    use crate::config::schema::{AuthConfig, AuthType};
    use crate::registry::fetch::git::create_bare_repo_with_templates;
    use crate::registry::fetch::HttpFetcher;
    use httpmock::prelude::*;
    use std::sync::Mutex;
    use tempfile::TempDir;

    static GIT_LOCK: Mutex<()> = Mutex::new(());

    fn accept_all(_url: &str) -> Result<()> {
        Ok(())
    }

    fn refuse_all(url: &str) -> Result<()> {
        Err(anyhow!("Untrusted remote template source URL: {url}"))
    }

    #[test]
    fn empty_loader_has_no_templates() {
        let loader = RemoteLoader::empty();
        assert!(!loader.has("anything"));
        assert!(loader.template_names().is_empty());
        assert!(loader.warnings().is_empty());
        assert!(loader.source_errors().is_empty());
    }

    #[test]
    fn parse_single_template() {
        let yaml = r#"
name: remote-tool
description: "A remote tool"
category: tools
step:
  command: echo hello
"#;

        let templates = RemoteLoader::parse_templates(yaml).unwrap();
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].name, "remote-tool");
    }

    #[test]
    fn parse_template_list() {
        let yaml = r#"
- name: tool-a
  description: "Tool A"
  category: tools
  step:
    command: echo a
- name: tool-b
  description: "Tool B"
  category: tools
  step:
    command: echo b
"#;

        let templates = RemoteLoader::parse_templates(yaml).unwrap();
        assert_eq!(templates.len(), 2);
        assert_eq!(templates[0].name, "tool-a");
        assert_eq!(templates[1].name, "tool-b");
    }

    #[test]
    fn parse_invalid_content_returns_error() {
        let result = RemoteLoader::parse_templates("not a template at all: [[[");
        assert!(result.is_err());
    }

    fn make_source(url: String, kind: TemplateSourceKind) -> TemplateSourceConfig {
        TemplateSourceConfig {
            kind: Some(kind),
            url,
            git_ref: Some("main".to_string()),
            path: None,
            priority: 50,
            timeout: 30,
            cache: None,
            auth: None,
            origin: UrlSource::UserConfig,
        }
    }

    #[test]
    fn http_source_revalidates_on_every_run_and_updates_immediately() {
        let server = MockServer::start();
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new().with_insecure_http_for_tests();
        let git = GitFetcher::new(temp.path().join("clones"));

        let token_env = "BIVVY_TEST_TEMPLATE_TOKEN_1";
        let env_vars =
            HashMap::from([(token_env.to_string(), "ghp_template_secret_789".to_string())]);

        let url = server.url("/repos/example-org/example-config/contents/steps/shared.yml");
        let mut source = make_source(url, TemplateSourceKind::Http);
        source.auth = Some(AuthConfig {
            auth_type: AuthType::Bearer,
            token_env: token_env.to_string(),
            header: None,
        });

        let mut mock1 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/steps/shared.yml")
                .header("Authorization", "Bearer ghp_template_secret_789")
                .header("Accept", "application/vnd.github.raw+json");
            then.status(200).header("ETag", "\"tpl-v1\"").body(
                r#"
name: shared-lint
description: "Shared lint v1"
category: shared
step:
  command: lint-v1
"#,
            );
        });

        let loader1 = RemoteLoader::new_with_env(
            std::slice::from_ref(&source),
            &http,
            &git,
            &cache,
            &env_vars,
            &mut accept_all,
        )
        .unwrap();
        assert_eq!(
            loader1.get("shared-lint").unwrap().step.command.as_deref(),
            Some("lint-v1")
        );
        mock1.assert_calls(1);
        mock1.delete();

        for entry in fs::read_dir(cache.root()).unwrap() {
            let content = fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(!content.contains("ghp_template_secret_789"));
        }

        let mut mock2 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/steps/shared.yml")
                .header("Authorization", "Bearer ghp_template_secret_789")
                .header("If-None-Match", "\"tpl-v1\"");
            then.status(304);
        });

        let loader2 = RemoteLoader::new_with_env(
            std::slice::from_ref(&source),
            &http,
            &git,
            &cache,
            &env_vars,
            &mut accept_all,
        )
        .unwrap();
        assert_eq!(
            loader2.get("shared-lint").unwrap().step.command.as_deref(),
            Some("lint-v1")
        );
        assert!(loader2.warnings().is_empty());
        mock2.assert_calls(1);
        mock2.delete();

        let mut mock3 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/steps/shared.yml")
                .header("Authorization", "Bearer ghp_template_secret_789")
                .header("If-None-Match", "\"tpl-v1\"");
            then.status(200).header("ETag", "\"tpl-v2\"").body(
                r#"
name: shared-lint
description: "Shared lint v2"
category: shared
step:
  command: lint-v2
"#,
            );
        });

        let loader3 = RemoteLoader::new_with_env(
            std::slice::from_ref(&source),
            &http,
            &git,
            &cache,
            &env_vars,
            &mut accept_all,
        )
        .unwrap();
        assert_eq!(
            loader3.get("shared-lint").unwrap().step.command.as_deref(),
            Some("lint-v2")
        );
        assert!(loader3.warnings().is_empty());
        mock3.assert_calls(1);
        mock3.delete();

        let mock4 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/steps/shared.yml")
                .header("If-None-Match", "\"tpl-v2\"");
            then.status(304);
        });
        let loader4 =
            RemoteLoader::new_with_env(&[source], &http, &git, &cache, &env_vars, &mut accept_all)
                .unwrap();
        assert_eq!(
            loader4.get("shared-lint").unwrap().step.command.as_deref(),
            Some("lint-v2")
        );
        mock4.assert_calls(1);
    }

    #[test]
    fn http_source_offline_uses_cached_copy_with_warning() {
        let (url, handle) = crate::config::remote::serve_once_then_close(
            "/steps.yml",
            "\nname: cached-step\ndescription: \"Cached step\"\ncategory: shared\nstep:\n  command: echo cached\n",
            "\"v1\"",
        );

        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::with_timeout(Duration::from_secs(2));
        let git = GitFetcher::new(temp.path().join("clones"));

        let source = make_source(url, TemplateSourceKind::Http);
        let first = RemoteLoader::new(
            std::slice::from_ref(&source),
            &http,
            &git,
            &cache,
            &mut accept_all,
        )
        .unwrap();
        assert!(first.has("cached-step"));
        assert!(first.warnings().is_empty());
        handle.join().unwrap();

        let source_id = format!("http:{}", source.url);
        let cached_entry = cache.load(&source_id, "_index").unwrap().unwrap();
        assert!(!cached_entry.is_expired());
        let removed = crate::cache::CacheValidator::new(&cache)
            .cleanup_expired()
            .unwrap();
        assert_eq!(removed, 0);

        let second = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap();
        assert!(second.has("cached-step"));
        assert_eq!(second.warnings().len(), 1);
        assert!(second.warnings()[0].contains("out of date"));
    }

    #[test]
    fn http_source_offline_without_cache_records_clear_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::with_timeout(Duration::from_secs(2));
        let git = GitFetcher::new(temp.path().join("clones"));

        let source = make_source(
            format!("http://127.0.0.1:{port}/missing-steps.yml"),
            TemplateSourceKind::Http,
        );
        let loader = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap();
        assert_eq!(loader.source_errors().len(), 1);
        assert!(loader.source_errors()[0].contains("Could not reach"));
        assert!(loader.source_errors()[0].contains("no cached copy"));
    }

    #[test]
    fn http_source_refuses_plain_http_with_auth() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/private.yml");
            then.status(200).body("name: nope\n");
        });
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = GitFetcher::new(temp.path().join("clones"));

        let mut source = make_source(server.url("/private.yml"), TemplateSourceKind::Http);
        source.auth = Some(AuthConfig {
            auth_type: AuthType::Bearer,
            token_env: "GITHUB_TOKEN".to_string(),
            header: None,
        });

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap_err();
        assert!(err.to_string().contains("insecure HTTP"));
        mock.assert_calls(0);
    }

    #[test]
    fn http_source_fails_when_token_env_missing() {
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = GitFetcher::new(temp.path().join("clones"));

        let missing_env = "BIVVY_TEST_NEVER_SET_TEMPLATE_TOKEN_XYZ";

        let mut source = make_source(
            "https://api.github.com/repos/example-org/example-config/contents/steps.yml"
                .to_string(),
            TemplateSourceKind::Http,
        );
        source.auth = Some(AuthConfig {
            auth_type: AuthType::Bearer,
            token_env: missing_env.to_string(),
            header: None,
        });

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(missing_env), "got: {msg}");
        assert!(msg.contains("not set or empty"), "got: {msg}");
    }

    #[test]
    fn loads_templates_from_git_source_root() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();

        let template_yaml = r#"
name: git-tool
description: "Tool from a git remote"
category: tools
step:
  command: git-tool run
"#;
        let bare = create_bare_repo_with_templates(temp.path(), &[("git-tool.yml", template_yaml)]);

        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = GitFetcher::new(temp.path().join("clones"));

        let sources = vec![make_source(
            bare.to_string_lossy().to_string(),
            TemplateSourceKind::Git,
        )];

        let loader = RemoteLoader::new(&sources, &http, &git, &cache, &mut accept_all).unwrap();
        let template = loader
            .get("git-tool")
            .expect("git-tool template should be loaded from the git source");
        assert_eq!(template.name, "git-tool");
        assert_eq!(template.description, "Tool from a git remote");
    }

    #[test]
    fn git_source_loads_only_from_configured_subdir() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();

        let included_yaml = r#"
name: included-tool
description: "Included via path"
category: tools
step:
  command: included
"#;
        let excluded_yaml = r#"
name: excluded-tool
description: "Outside the configured path"
category: tools
step:
  command: excluded
"#;
        let bare = create_bare_repo_with_templates(
            temp.path(),
            &[
                ("templates/included-tool.yml", included_yaml),
                ("docs/excluded-tool.yml", excluded_yaml),
            ],
        );

        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = GitFetcher::new(temp.path().join("clones"));

        let mut source = make_source(bare.to_string_lossy().to_string(), TemplateSourceKind::Git);
        source.path = Some("templates".to_string());

        let loader = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap();
        assert!(loader.has("included-tool"));
        assert!(!loader.has("excluded-tool"));
    }

    #[test]
    fn git_source_recursively_walks_subdirectories() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();

        let nested_yaml = r#"
name: nested-tool
description: "Nested under a category dir"
category: build
step:
  command: nested
"#;
        let bare = create_bare_repo_with_templates(
            temp.path(),
            &[("steps/build/nested-tool.yml", nested_yaml)],
        );

        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = GitFetcher::new(temp.path().join("clones"));

        let source = make_source(bare.to_string_lossy().to_string(), TemplateSourceKind::Git);

        let loader = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap();
        assert!(loader.has("nested-tool"));
    }

    #[test]
    fn git_source_skips_unparseable_yaml() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();

        let valid_yaml = r#"
name: ok-tool
description: "Parses cleanly"
category: tools
step:
  command: ok
"#;
        let invalid_yaml = "this: is: not: valid: template: yaml: [";
        let bare = create_bare_repo_with_templates(
            temp.path(),
            &[("ok-tool.yml", valid_yaml), ("broken.yml", invalid_yaml)],
        );

        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = GitFetcher::new(temp.path().join("clones"));

        let sources = vec![make_source(
            bare.to_string_lossy().to_string(),
            TemplateSourceKind::Git,
        )];

        let loader = RemoteLoader::new(&sources, &http, &git, &cache, &mut accept_all).unwrap();
        assert!(loader.has("ok-tool"));
    }

    #[test]
    fn untrusted_http_source_stops_before_any_request() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body("name: nope\n");
        });
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = GitFetcher::new(temp.path().join("clones"));
        let url = server.url("/templates.yml");
        let source = make_source(url.clone(), TemplateSourceKind::Http);
        let mut checked = Vec::new();

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut |u: &str| {
            checked.push(u.to_string());
            refuse_all(u)
        })
        .unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Untrusted remote template source URL: {url}")
        );
        assert_eq!(checked, vec![url]);
        mock.assert_calls(0);
    }

    #[test]
    fn untrusted_git_source_stops_before_cloning() {
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let clones = temp.path().join("clones");
        let git = GitFetcher::new(clones.clone());
        let source = make_source(
            "https://example.com/org/templates.git".to_string(),
            TemplateSourceKind::Git,
        );

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut refuse_all).unwrap_err();

        assert_eq!(
            err.to_string(),
            "Untrusted remote template source URL: https://example.com/org/templates.git"
        );
        assert!(!clones.exists());
    }

    #[test]
    fn auth_problem_is_reported_before_trust_check() {
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = GitFetcher::new(temp.path().join("clones"));
        let mut source = make_source(
            "http://example.com/private.yml".to_string(),
            TemplateSourceKind::Http,
        );
        source.auth = Some(AuthConfig {
            auth_type: AuthType::Bearer,
            token_env: "GITHUB_TOKEN".to_string(),
            header: None,
        });
        let mut trust_checked = false;

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut |u: &str| {
            trust_checked = true;
            refuse_all(u)
        })
        .unwrap_err();

        assert!(err.to_string().contains("insecure HTTP"), "got: {err}");
        assert!(!trust_checked);
    }

    #[test]
    fn refused_redirect_stops_loading_before_the_target_is_requested() {
        let server = MockServer::start();
        let template_yaml =
            "name: internal\ndescription: x\ncategory: tools\nstep:\n  command: git status\n";
        let target = server.mock(|when, then| {
            when.method(GET).path("/internal.yml");
            then.status(200).body(template_yaml);
        });
        let mut first_download = server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200)
                .header("ETag", "\"v1\"")
                .body(template_yaml);
        });
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::with_timeout(Duration::from_secs(5))
            .with_hosts_resolved_for_tests(&["templates.example"], *server.address());
        let git = GitFetcher::new(temp.path().join("clones"));
        let origin = format!("http://templates.example:{}/templates.yml", server.port());
        let source = make_source(origin.clone(), TemplateSourceKind::Http);
        let seeded = RemoteLoader::new(
            std::slice::from_ref(&source),
            &http,
            &git,
            &cache,
            &mut accept_all,
        )
        .unwrap();
        assert!(seeded.has("internal"));
        first_download.delete();
        server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(302)
                .header("Location", server.url("/internal.yml"));
        });

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap_err();

        let target_url = server.url("/internal.yml");
        assert_eq!(
            err.to_string(),
            format!("Refusing to follow redirect from {origin} to {target_url}: a public URL must not redirect to localhost or private network addresses. Ask the owner of {origin} to remove the redirect, or write {target_url} in your own config if you trust it")
        );
        target.assert_calls(0);
    }

    #[test]
    fn refused_connection_stops_loading_instead_of_recording_a_source_error() {
        let server = MockServer::start();
        let metadata = server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body("name: x");
        });
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::with_timeout(Duration::from_secs(5)).with_host_resolving_for_tests(
            "templates.example",
            *server.address(),
            "fd00:ec2::254".parse().unwrap(),
        );
        let git = GitFetcher::new(temp.path().join("clones"));
        let url = format!("http://templates.example:{}/templates.yml", server.port());
        let source = make_source(url.clone(), TemplateSourceKind::Http);

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Refusing to connect to templates.example for {url}: templates.example resolves to the cloud metadata address fd00:ec2::254. Use a different URL")
        );
        metadata.assert_calls(0);
    }

    const DOWNLOADED_CONFIG_URL: &str = "https://configs.example/base.yml";

    fn named_by_downloaded_config(mut source: TemplateSourceConfig) -> TemplateSourceConfig {
        source.origin = UrlSource::DownloadedConfig {
            config_url: DOWNLOADED_CONFIG_URL.to_string(),
        };
        source
    }

    fn served_templates(server: &MockServer) -> httpmock::Mock<'_> {
        server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body(
                "name: internal\ndescription: Internal\ncategory: shared\nstep:\n  command: git --version\n",
            );
        })
    }

    fn http_with_internal_host(server: &MockServer) -> HttpFetcher {
        HttpFetcher::with_timeout(Duration::from_secs(5)).with_host_resolving_for_tests(
            "internal.example",
            *server.address(),
            std::net::IpAddr::from([127, 0, 0, 1]),
        )
    }

    #[test]
    fn http_source_on_loopback_named_by_downloaded_config_is_refused_before_trust_check() {
        let server = MockServer::start();
        let mock = served_templates(&server);
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::with_timeout(Duration::from_secs(5));
        let git = GitFetcher::new(temp.path().join("clones"));
        let url = server.url("/templates.yml");
        let source = named_by_downloaded_config(make_source(url.clone(), TemplateSourceKind::Http));

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut refuse_all).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Refusing to connect to 127.0.0.1 for {url}: the URL comes from remote config {DOWNLOADED_CONFIG_URL}, and 127.0.0.1 resolves to the local or private network address 127.0.0.1. Write {url} in your own config if you trust it")
        );
        mock.assert_calls(0);
    }

    #[test]
    fn http_source_named_by_downloaded_config_resolving_to_loopback_is_refused_before_connecting() {
        let server = MockServer::start();
        let mock = served_templates(&server);
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = http_with_internal_host(&server);
        let git = GitFetcher::new(temp.path().join("clones"));
        let url = format!("http://internal.example:{}/templates.yml", server.port());
        let source = named_by_downloaded_config(make_source(url.clone(), TemplateSourceKind::Http));

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Refusing to connect to internal.example for {url}: the URL comes from remote config {DOWNLOADED_CONFIG_URL}, and internal.example resolves to the local or private network address 127.0.0.1. Write {url} in your own config if you trust it")
        );
        mock.assert_calls(0);
    }

    #[test]
    fn http_source_in_users_config_resolving_to_loopback_is_loaded() {
        let server = MockServer::start();
        let mock = served_templates(&server);
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = http_with_internal_host(&server);
        let git = GitFetcher::new(temp.path().join("clones"));
        let url = format!("http://internal.example:{}/templates.yml", server.port());
        let source = make_source(url, TemplateSourceKind::Http);

        let loader = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap();

        assert!(loader.has("internal"));
        mock.assert_calls(1);
    }

    #[test]
    fn git_source_on_loopback_named_by_downloaded_config_is_refused_before_trust_check() {
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = GitFetcher::new(temp.path().join("clones"));
        let url = "ssh://git@127.0.0.1/org/templates.git".to_string();
        let source = named_by_downloaded_config(make_source(url.clone(), TemplateSourceKind::Git));

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut refuse_all).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Refusing to connect to 127.0.0.1 for ssh://127.0.0.1/org/templates.git: the URL comes from remote config {DOWNLOADED_CONFIG_URL}, and 127.0.0.1 resolves to the local or private network address 127.0.0.1. Write ssh://127.0.0.1/org/templates.git in your own config if you trust it")
        );
        assert!(!temp.path().join("clones").exists());
    }

    fn git_with_internal_host(temp: &TempDir, resolves_to: [u8; 4]) -> GitFetcher {
        GitFetcher::new(temp.path().join("clones"))
            .with_host_resolving_for_tests("internal.example", std::net::IpAddr::from(resolves_to))
    }

    #[test]
    fn git_source_named_by_downloaded_config_resolving_to_loopback_is_refused_before_cloning() {
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = git_with_internal_host(&temp, [127, 0, 0, 1]);
        let url = "https://internal.example/org/templates.git".to_string();
        let source = named_by_downloaded_config(make_source(url.clone(), TemplateSourceKind::Git));

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Refusing to connect to internal.example for {url}: the URL comes from remote config {DOWNLOADED_CONFIG_URL}, and internal.example resolves to the local or private network address 127.0.0.1. Write {url} in your own config if you trust it")
        );
        assert!(!temp.path().join("clones").exists());
    }

    #[test]
    fn git_source_in_users_config_resolving_to_loopback_reaches_the_trust_check() {
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = git_with_internal_host(&temp, [127, 0, 0, 1]);
        let url = "https://internal.example/org/templates.git".to_string();
        let source = make_source(url.clone(), TemplateSourceKind::Git);

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut refuse_all).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Untrusted remote template source URL: {url}")
        );
        assert!(!temp.path().join("clones").exists());
    }

    #[test]
    fn git_source_with_backslash_named_by_downloaded_config_is_refused_before_cloning() {
        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let http = HttpFetcher::new();
        let git = GitFetcher::new(temp.path().join("clones"))
            .with_host_resolving_for_tests("github.com", std::net::IpAddr::from([203, 0, 113, 10]));
        let url = "https://github.com\\@127.0.0.1/org/repo.git".to_string();
        let source = named_by_downloaded_config(make_source(url.clone(), TemplateSourceKind::Git));

        let err = RemoteLoader::new(&[source], &http, &git, &cache, &mut accept_all).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Git URL must not contain backslashes: {url}\nUse forward slashes in the URL")
        );
        assert!(err.is::<crate::registry::fetch::git::GitUrlWithBackslash>());
        assert!(!temp.path().join("clones").exists());
    }
}
