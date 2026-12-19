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

use super::fetch::{GitFetcher, HttpFetchError, HttpFetcher};
use super::template::Template;
use crate::cache::CacheStore;
use crate::config::remote::{resolve_auth_config, validate_auth_https_url};
use crate::config::schema::{TemplateSource as TemplateSourceConfig, TemplateSourceKind};

enum SourceLoadError {
    AuthConfig(anyhow::Error),
    Fetch(anyhow::Error),
}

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
    pub fn new(
        sources: &[TemplateSourceConfig],
        http_fetcher: &HttpFetcher,
        git_fetcher: &GitFetcher,
        cache: &CacheStore,
    ) -> Result<Self> {
        Self::new_with_env(sources, http_fetcher, git_fetcher, cache, &HashMap::new())
    }

    pub(crate) fn new_with_env(
        sources: &[TemplateSourceConfig],
        http_fetcher: &HttpFetcher,
        git_fetcher: &GitFetcher,
        cache: &CacheStore,
        env_vars: &HashMap<String, String>,
    ) -> Result<Self> {
        let mut templates = HashMap::new();
        let mut warnings = Vec::new();
        let mut source_errors = Vec::new();

        let mut ordered: Vec<&TemplateSourceConfig> = sources.iter().collect();
        ordered.sort_by_key(|s| s.priority);

        for source in ordered {
            let result = match source.effective_kind() {
                TemplateSourceKind::Http => {
                    Self::load_http_source(source, http_fetcher, cache, env_vars)
                }
                TemplateSourceKind::Git => Self::load_git_source(source, git_fetcher)
                    .map(|loaded| LoadedSource {
                        templates: loaded,
                        warning: None,
                    })
                    .map_err(SourceLoadError::Fetch),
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
                Err(SourceLoadError::AuthConfig(e)) => {
                    return Err(e);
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
        match fetcher.fetch_with_options(
            &source.url,
            cached_etag,
            auth_header.as_ref(),
            token_env_hint,
            timeout,
        ) {
            Ok(None) => {
                let content = match cached_content {
                    Some(c) => c,
                    None => {
                        let fresh = fetcher
                            .fetch_with_options(
                                &source.url,
                                None,
                                auth_header.as_ref(),
                                token_env_hint,
                                timeout,
                            )
                            .map_err(|e| SourceLoadError::Fetch(e.into()))?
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
            Err(err) => Err(SourceLoadError::Fetch(err.into())),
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
    ) -> Result<Vec<Template>> {
        let result = fetcher
            .fetch_unchecked(&source.url, source.git_ref.as_deref())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::schema::{AuthConfig, AuthType};
    use crate::registry::fetch::git::create_bare_repo_with_templates;
    use crate::registry::fetch::HttpFetcher;
    use httpmock::prelude::*;
    use std::sync::Mutex;
    use tempfile::TempDir;

    static GIT_LOCK: Mutex<()> = Mutex::new(());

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
            RemoteLoader::new_with_env(&[source], &http, &git, &cache, &env_vars).unwrap();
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
        let first = RemoteLoader::new(std::slice::from_ref(&source), &http, &git, &cache).unwrap();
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

        let second = RemoteLoader::new(&[source], &http, &git, &cache).unwrap();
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
        let loader = RemoteLoader::new(&[source], &http, &git, &cache).unwrap();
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

        let err = RemoteLoader::new(&[source], &http, &git, &cache).unwrap_err();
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

        let err = RemoteLoader::new(&[source], &http, &git, &cache).unwrap_err();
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

        let loader = RemoteLoader::new(&sources, &http, &git, &cache).unwrap();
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

        let loader = RemoteLoader::new(&[source], &http, &git, &cache).unwrap();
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

        let loader = RemoteLoader::new(&[source], &http, &git, &cache).unwrap();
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

        let loader = RemoteLoader::new(&sources, &http, &git, &cache).unwrap();
        assert!(loader.has("ok-tool"));
    }
}
